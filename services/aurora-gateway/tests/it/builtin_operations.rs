//! (FIX-362, D-583) Every operation a built-in package documents, called as documented, passes
//! its own route's checks. The request of each operation is built by `aurora-agent`'s own
//! `build_operation` from type-valid example arguments (the required ones only, then every optional
//! one too) and run through the gateway's offline runner, `check_snapshot::run`: the same matcher,
//! app-level refusals, `body_check`, `refuse_query` and near-miss rule the live gateway applies and
//! the package tests (`plugins/builtin/*/tests/*.yaml`, `check-builtin`) go through.
//!
//! It lives here because this crate can reach the gateway's runner and `aurora-supervisor`
//! (dev-dependency) can build the request; `aurora-registry` can reach neither. A refusal by grant
//! or approval, by a card's lookup and by a tool's condition is out of scope: only what the request itself is checked
//! against counts.
//!
//! The example of a field follows its declared type: a string is `1`, an integer is `1`, a boolean
//! is `true`, and a list is tried as integers, then strings, then `{key, value}` objects (an
//! operation says what a list holds only in its description). A field that holds a structured
//! value (an object typed `string` because the operations file has no object type, or a list of
//! nested steps) takes the example its description gives, kept in [`documented`].
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use aurora_gateway::check_snapshot::run;
use aurora_registry::app_folder::{AppAccount, AppSkills, GrantAccess, render_with_operations};
use aurora_registry::snapshot::{ActivePackage, AppEntry, Snapshot, compile};
use aurora_registry::{Manifest, operations};
use aurora_supervisor::agent_cli::api::{Operation, Param};
use aurora_supervisor::agent_cli::request::{Arg, build_operation};
use serde_json::{Value, json};

const INSTANCE_HOST: &str = "inst.example.test";

/// The three steps of a Grafana alert rule (query, reduce, threshold) as the grafana-alerts
/// script builds them.
fn alert_steps() -> Value {
    json!([
        {"refId":"A","datasourceUid":"prom-main","queryType":"","relativeTimeRange":{"from":300,"to":0},
         "model":{"editorMode":"code","expr":"up","instant":true,"legendFormat":"__auto","refId":"A"}},
        {"refId":"B","datasourceUid":"__expr__","queryType":"","relativeTimeRange":{"from":300,"to":0},
         "model":{"conditions":[{"evaluator":{"params":[],"type":"gt"},"operator":{"type":"and"},
           "query":{"params":["B"]},"reducer":{"params":[],"type":"last"},"type":"query"}],
           "datasource":{"type":"__expr__","uid":"__expr__"},"expression":"A","reducer":"last",
           "refId":"B","type":"reduce"}},
        {"refId":"C","datasourceUid":"__expr__","queryType":"","relativeTimeRange":{"from":300,"to":0},
         "model":{"conditions":[{"evaluator":{"params":[2],"type":"gt"},"operator":{"type":"and"},
           "query":{"params":["C"]},"reducer":{"params":[],"type":"last"},"type":"query"}],
           "datasource":{"type":"__expr__","uid":"__expr__"},"expression":"B","refId":"C",
           "type":"threshold"}}
    ])
}

/// The value a field's description gives for a structured field, by operation id and field name.
fn documented(op: &str, field: &str) -> Option<Value> {
    let person = json!({"name":"n","email":"n@example.test"});
    Some(match (op, field) {
        ("create_alert_rule" | "update_alert_rule", "data") => alert_steps(),
        ("create_alert_rule" | "update_alert_rule", "labels") => {
            json!({"managed_by":"night","expires":"2026-12-09"})
        }
        ("create_alert_rule" | "update_alert_rule", "annotations") => {
            json!({"summary":"s","expires":"2026-12-09"})
        }
        ("create_alert_rule" | "update_alert_rule", "notification_settings") => {
            json!({"receiver":"oncall"})
        }
        ("create_commit", "actions") => {
            json!([{"action":"create","file_path":"a.txt","content":"x"}])
        }
        ("update_dashboard", "dashboard") => json!({"title":"t","uid":"u"}),
        ("create_silence", "matchers") => {
            json!([{"name":"alertname","value":"HighErrors","isRegex":false,"isEqual":true}])
        }
        ("query_datasources", "queries") => {
            json!([{"refId":"A","datasource":{"uid":"u","type":"prometheus"},"expr":"up"}])
        }
        ("repos_delete_file" | "repos_create_or_update_file_contents", "author" | "committer") => {
            person
        }
        _ => return None,
    })
}

/// A type-valid example of one parameter or field. `list` picks what a list holds.
fn example(op_id: &str, p: &Param, in_header: bool, list: usize) -> Arg {
    let name = p.name.clone();
    if let Some(v) = documented(op_id, &name) {
        return Arg::Raw(name, v);
    }
    if let Some(first) = p.values.as_ref().and_then(|v| v.first()) {
        return match first {
            Value::String(s) => Arg::Plain(name, s.clone()),
            other => Arg::Plain(name, other.to_string()),
        };
    }
    if in_header && name.eq_ignore_ascii_case("x-aurora-context") {
        return Arg::Plain(name, "project=1; merge_request=2".into());
    }
    match p.ty.as_str() {
        "json" | "object" => Arg::Raw(name, json!({})),
        "boolean" => Arg::Plain(name, "true".into()),
        "array" if in_header || p.location.is_some() => Arg::Plain(name, "1".into()),
        "array" => Arg::Raw(
            name,
            [json!([1]), json!(["1"]), json!([{"key":"A","value":"1"}])][list].clone(),
        ),
        _ => Arg::Plain(name, "1".into()),
    }
}

/// The arguments of one call: the required parameters and fields, and with `optional` the others.
fn arguments(op: &Operation, optional: bool, list: usize) -> Vec<Arg> {
    let mut out = Vec::new();
    for p in &op.params {
        if p.is_required() || optional {
            out.push(example(
                &op.id,
                p,
                p.location.as_deref() == Some("header"),
                list,
            ));
        }
    }
    if let Some(b) = &op.body {
        for f in &b.fields {
            if f.is_required() || optional {
                out.push(example(&op.id, f, false, list));
            }
        }
    }
    out
}

/// What `host` the request goes to, and whether the connection is bound to an instance.
struct Site<'a> {
    app: &'a AppEntry,
    static_host: Option<String>,
}

/// One call, built and run through the gateway's checks: `Ok` when it matches the operation's own
/// route and no query, body or path check refuses it.
fn try_call(
    snapshot_json: &[u8],
    site: &Site<'_>,
    op: &Operation,
    raw: &Value,
    optional: bool,
    list: usize,
) -> Result<(), String> {
    let app = site.app;
    let built = build_operation(op, &arguments(op, optional, list), None)
        .map_err(|e| format!("aurora-agent: {e}"))?;
    let instance = app.instances.is_some() && op.host.is_none();
    let host = if instance {
        INSTANCE_HOST.to_owned()
    } else {
        op.host
            .clone()
            .or_else(|| site.static_host.clone())
            .unwrap_or_else(|| INSTANCE_HOST.to_owned())
    };
    let query: String = built
        .query
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let url = format!(
        "https://{host}{}{}{query}",
        built.path,
        if query.is_empty() { "" } else { "?" }
    );
    let mut headers: BTreeMap<String, String> = built
        .headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    let mut request = json!({ "method": built.method, "url": url });
    if let Some(b) = &built.body {
        headers.insert("content-type".into(), b.content_type.clone());
        request["body"] = json!(String::from_utf8_lossy(&b.bytes));
    }
    request["headers"] = json!(headers);
    let mut connection = json!({ "credentials": { "access_token": "tok-fixture-1" } });
    if instance {
        connection["instance_host"] = json!(INSTANCE_HOST);
        connection["instance_app"] = json!(app.app_id);
    }
    let case =
        json!([{ "name": op.id, "connection": connection, "request": request, "expect": {} }]);
    let report = run(
        snapshot_json,
        &[(
            "case.yaml".to_owned(),
            serde_json::to_string(&case).unwrap(),
        )],
    )
    .unwrap();
    let observed = &report.json["results"][0]["observed"];
    let said = format!(
        "{} {}{}",
        built.method,
        url,
        built.body.as_ref().map_or(String::new(), |b| format!(
            " body {}",
            String::from_utf8_lossy(&b.bytes)
        ))
    );
    // A refusal by a card's lookup, or by a tool's condition (FIX-380: it reads the app, and the
    // case records no answer), is about what the app says, not about the request's own shape.
    if let Some(code) = observed["refused"]["code"].as_str()
        && !code.starts_with("card_")
        && code != "tool_condition_failed"
    {
        return Err(format!(
            "{said} refused: {code}: {}",
            observed["refused"]["message"]
        ));
    }
    if observed["app"] != json!(app.app_id) {
        return Err(format!("{said} matched app {}", observed["app"]));
    }
    // The route the operation names; else the tool the registry's matcher gave it.
    let (want, got) = match (raw["route"].as_str(), raw["tool"].as_str()) {
        (Some(r), _) => (r, observed["route"].as_str()),
        (None, Some(t)) => (t, observed["tool"].as_str()),
        (None, None) => return Ok(()),
    };
    if got == Some(want) {
        Ok(())
    } else {
        Err(format!(
            "{said} took `{}` and not `{want}`",
            got.unwrap_or("no route")
        ))
    }
}

struct Checked {
    count: usize,
    failures: Vec<String>,
}

/// One package: every operation of every app that has an operations file.
fn check_package(dir: &Path, out: &mut Checked) {
    let yaml = std::fs::read_to_string(dir.join("plugin.yaml")).unwrap();
    let manifest = Manifest::parse(&yaml, "9.9.9").unwrap();
    // The operations file of each app, by its path in the package.
    let mut pkg_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for app in &manifest.apps {
        let id = &app.about.id;
        if let Some(f) = app.agent.as_ref().and_then(|a| a.operations.as_ref()) {
            let rel = format!("agent/{id}/{f}");
            pkg_files.insert(rel.clone(), std::fs::read(dir.join(&rel)).unwrap());
        }
    }
    if pkg_files.is_empty() {
        return;
    }
    // The gateway never reads the files: the snapshot is compiled without them.
    let mut for_gateway = manifest.clone();
    for app in &mut for_gateway.apps {
        if let Some(g) = app.agent.as_mut() {
            g.operations = None;
        }
    }
    let active = ActivePackage {
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
        manifest: for_gateway,
    };
    let compiled = compile(&[active], &[], &[], 1).unwrap();
    let snap = Snapshot::from_slice(&compiled.json).unwrap();
    for app in &snap.apps {
        let prefix = format!("agent/{}/", app.app_id);
        let Some((_, file)) = pkg_files.iter().find(|(p, _)| p.starts_with(&prefix)) else {
            continue;
        };
        let ops = operations::parse(file).unwrap();
        let account = AppAccount {
            id: "c_1".into(),
            label: "Main".into(),
            host: Some(INSTANCE_HOST.into()),
            base_path: None,
            service: None,
            access: GrantAccess::Full,
            webhook: None,
        };
        let rendered = render_with_operations(
            app,
            &[],
            &[account],
            "9.9.9",
            &AppSkills::default(),
            Some(&ops),
        );
        let api: Value = serde_json::from_str(&rendered.api_json.unwrap()).unwrap();
        let site = Site {
            app,
            static_host: snap
                .hosts
                .iter()
                .find(|h| h.app_id == app.app_id)
                .map(|h| h.host.clone()),
        };
        for raw in api["operations"].as_array().unwrap() {
            if raw["source"] != "package" {
                continue;
            }
            let op: Operation = serde_json::from_value(raw.clone()).unwrap();
            for optional in [false, true] {
                out.count += 1;
                // A list's items are not typed: it passes with the first kind of item that does.
                let tries: Vec<Result<(), String>> = (0..3)
                    .map(|list| try_call(&compiled.json, &site, &op, raw, optional, list))
                    .scan(false, |done, r| {
                        if *done {
                            return None;
                        }
                        *done = r.is_ok();
                        Some(r)
                    })
                    .collect();
                if tries.last().is_some_and(Result::is_err) {
                    out.failures.push(format!(
                        "{}/{} ({}): {}",
                        app.app_id,
                        op.id,
                        if optional {
                            "all fields"
                        } else {
                            "required only"
                        },
                        tries
                            .iter()
                            .map(|t| t.as_ref().unwrap_err().as_str())
                            .collect::<Vec<_>>()
                            .join("\n        or ")
                    ));
                }
            }
        }
    }
}

#[test]
fn every_built_in_operation_called_as_documented_passes_its_routes_checks() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/builtin");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("plugin.yaml").is_file())
        .collect();
    dirs.sort();
    let mut out = Checked {
        count: 0,
        failures: Vec::new(),
    };
    for d in &dirs {
        check_package(d, &mut out);
    }
    assert!(out.count > 400, "only {} calls were checked", out.count);
    assert!(
        out.failures.is_empty(),
        "{} of {} calls fail:\n{}",
        out.failures.len(),
        out.count,
        out.failures.join("\n")
    );
}
