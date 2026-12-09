//! (FIX-374) The create and edit cards of both Jira apps of the shipped Atlassian package show
//! every member of `fields`: in a row of its own or in Other fields.
#![allow(clippy::panic)]
use aurora_registry::manifest::{Decoder, Manifest, Source};
use aurora_summary::ApprovalSummary;
use aurora_summary::template::{Input, Unshown, summarize, unshown};
use serde_json::{Value, json};

fn manifest() -> Manifest {
    let path = format!(
        "{}/../../plugins/builtin/atlassian/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    Manifest::parse(&std::fs::read_to_string(path).unwrap(), "9.9.9").unwrap()
}

const CARDS: [(&str, &str); 4] = [
    ("jira", "create_issue"),
    ("jira", "edit_issue"),
    ("jira-dc", "create_issue"),
    ("jira-dc", "edit_issue"),
];

fn card(app: &str, tool: &str, body: &Value) -> (ApprovalSummary, Option<Unshown>) {
    let m = manifest();
    let section = m.apps.iter().find(|a| a.about.id == app).unwrap();
    let approval = &section.approvals[tool];
    let body = serde_json::to_vec(body).unwrap();
    let header = |_: &str| None;
    let (host, path) = match (app, tool) {
        ("jira", "create_issue") => ("api.atlassian.com", "/ex/jira/c1/rest/api/3/issue"),
        ("jira", _) => ("api.atlassian.com", "/ex/jira/c1/rest/api/3/issue/DEMO-7"),
        (_, "create_issue") => ("jira.example.com", "/rest/api/2/issue"),
        _ => ("jira.example.com", "/rest/api/2/issue/DEMO-7"),
    };
    let inp = Input {
        method: if tool == "create_issue" {
            "POST"
        } else {
            "PUT"
        },
        host,
        base_path: None,
        path,
        query: None,
        header: &header,
        body_prefix: &body,
        truncated: false,
        declared_hosts: &[],
        web_hosts: &[],
        injected_headers: &[],
        raw_path: path,
        lookups: aurora_summary::template::no_lookups(),
        hints: aurora_summary::template::no_hints(),
        push: None,
    };
    (summarize(approval, &inp), unshown(approval, &inp))
}

/// A body with only the named fields has the rows it had before the card gained Other fields.
#[test]
fn a_body_with_only_the_named_fields_shows_the_rows_it_showed_before() {
    for (app, tool) in CARDS {
        let mut fields = json!({"summary": "S", "description": "D"});
        if tool == "create_issue" {
            fields["project"] = json!({"key": "DEMO"});
            fields["issuetype"] = json!({"name": "Task"});
        }
        let (s, why) = card(app, tool, &json!({ "fields": fields }));
        assert_eq!(why, None, "{app}/{tool}: {s:?}");
        let other = s.fields.iter().find(|f| f.label == "Other fields");
        if tool == "create_issue" {
            assert_eq!(
                other.map(|f| f.value.as_str()),
                Some("\"project\" = {\"key\":\"DEMO\"}\n\"issuetype\" = {\"name\":\"Task\"}"),
                "{app}/{tool}"
            );
        } else {
            assert!(other.is_none(), "{app}/{tool}: {s:?}");
        }
    }
}

#[test]
fn members_names_a_field_of_a_request_in_other_fields_and_never_one_a_row_shows() {
    for (app, tool) in CARDS {
        let (s, why) = card(
            app,
            tool,
            &json!({"fields": {"summary": "S", "project": {"key": "DEMO"}, "assignee": {"name": "x"},
                               "customfield_10010": "Sprint 42"}}),
        );
        assert_eq!(why, None, "{app}/{tool}: {s:?}");
        let other = s.fields.iter().find(|f| f.label == "Other fields").unwrap();
        // `project` is no row's whole member (the Project row reads its key), so it is in Other
        // fields whole, on a create card as on an edit card.
        assert!(
            other.value.contains(r#""project" = {"key":"DEMO"}"#),
            "{app}/{tool}: {other:?}"
        );
        assert!(other.value.contains("\"assignee\""), "{app}/{tool}");
        assert!(
            other
                .value
                .contains("\"customfield_10010\" = \"Sprint 42\"")
        );
        assert!(!other.value.contains("\"summary\""), "{app}/{tool}");
    }
}

/// Every name left off Other fields has a row of its own on the same card (what the linter
/// checks as `card_except_unshown`, proved here on the shipped cards), and the row is a
/// `whole` one.
#[test]
fn every_name_left_off_other_fields_has_its_own_row_on_the_card() {
    let m = manifest();
    for (app, tool) in CARDS {
        let a = &m.apps.iter().find(|a| a.about.id == app).unwrap().approvals[tool];
        let others: Vec<_> = a
            .fields
            .iter()
            .filter(|f| f.label == "Other fields")
            .collect();
        assert_eq!(others.len(), 1, "{app}/{tool}");
        let Source::Body { steps } = &others[0].source else {
            panic!("{app}/{tool}: a body row")
        };
        let [Decoder::Members(mm)] = steps.as_slice() else {
            panic!("{app}/{tool}: one members step")
        };
        assert!(others[0].whole, "{app}/{tool}: whole");
        assert_eq!(mm.at, "/fields");
        for name in &mm.except {
            let own = format!("/fields/{name}");
            assert!(
                a.fields.iter().any(|r| matches!(&r.source,
                    Source::Body { steps } if matches!(steps.as_slice(),
                        [Decoder::Json(p) | Decoder::JsonText(p)]
                            if *p == own || p.starts_with(&format!("{own}/"))))),
                "{app}/{tool}: no row for `{name}`"
            );
        }
        // And exactly these two on both cards: project and issue type are shown whole too.
        let mut names = mm.except.clone();
        names.sort();
        assert_eq!(names, ["description", "summary"], "{app}/{tool}");
    }
}

#[test]
fn fields_too_long_for_the_card_refuse_the_request() {
    for (app, tool) in CARDS {
        let many: serde_json::Map<String, Value> = (0..201)
            .map(|i| (format!("customfield_{i}"), json!("v")))
            .collect();
        let (_, why) = card(app, tool, &json!({ "fields": many }));
        assert_eq!(
            why,
            Some(Unshown::TooLong("Other fields".into())),
            "{app}/{tool}"
        );
    }
}

/// The project and the issue type are sent whole, in whatever shape: a Type row that reads only
/// the name, or a Project row that reads only the key, never stands for the member.
#[test]
fn project_and_issue_type_reach_jira_only_on_the_card() {
    for app in ["jira", "jira-dc"] {
        for fields in [
            json!({"summary": "S", "issuetype": {"id": "10002"}}),
            json!({"summary": "S", "project": {"key": "DEMO", "id": "10001"}}),
            json!({"summary": "S", "project": {"id": "10001"}}),
        ] {
            let (s, why) = card(app, "create_issue", &json!({ "fields": fields }));
            assert_eq!(why, None, "{app}: {s:?}");
            let other = s.fields.iter().find(|f| f.label == "Other fields").unwrap();
            for member in ["project", "issuetype"] {
                if let Some(v) = fields.get(member) {
                    assert!(
                        other.value.contains(&format!("\"{member}\" = {v}")),
                        "{app}: {member} in {other:?}"
                    );
                }
            }
        }
    }
}

/// A description or summary cleared on an edit (`null` or empty) is not on any row, so Other
/// fields says it.
#[test]
fn a_cleared_description_on_edit_is_on_the_card() {
    for app in ["jira", "jira-dc"] {
        for cleared in [json!(null), json!("")] {
            let (s, why) = card(
                app,
                "edit_issue",
                &json!({"fields": {"description": cleared}}),
            );
            assert_eq!(why, None, "{app}: {s:?}");
            let other = s.fields.iter().find(|f| f.label == "Other fields").unwrap();
            assert_eq!(other.value, format!("\"description\" = {cleared}"), "{app}");
        }
    }
}
