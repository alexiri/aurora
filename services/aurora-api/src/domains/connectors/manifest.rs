//! Connector manifest handling (docs/13 §3): canonical digest, string/asset validation and the
//! widening diff against the last approved manifest.
//!
//! The stored `connectors.manifest` jsonb holds the announced manifest plus two private envelope
//! keys that never leave this module's API:
//! * `_approved` — the last approved manifest (icon stripped), the baseline of the widening diff;
//! * `_widening` — the human-readable reasons the announced manifest needs approval.

use aurora_core::{FieldError, sanitize};
use aurora_protocol::connector::{ConnectorManifest, DoorbellSecretIn, ManifestDoorbell};
use aurora_registry::package::{check_guide, check_png};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const APPROVED: &str = "_approved";
const WIDENING: &str = "_widening";

/// `sha256(canonical JSON of the manifest)`: the bytes that are signed and the approval digest.
pub fn digest(m: &ConnectorManifest) -> Result<[u8; 32], serde_json::Error> {
    let v = serde_json::to_value(m)?;
    Ok(Sha256::digest(aurora_registry::snapshot::canonical_bytes(&v)).into())
}

pub use ::hex::encode as hex;

/// The manifest as announced (envelope keys removed).
pub fn public(stored: &Value) -> Value {
    let mut v = stored.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove(APPROVED);
        o.remove(WIDENING);
    }
    v
}

/// Reasons recorded when the stored manifest was announced (empty once approved).
pub fn stored_widening(stored: &Value) -> Vec<String> {
    stored
        .get(WIDENING)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// (D-369, SEC-134) Whether the announced manifest waits for approval next to an approved
/// baseline: the connector keeps running at the baseline until an instance admin approves.
pub fn update_pending(stored: &Value) -> bool {
    stored.get(APPROVED).is_some() && !stored_widening(stored).is_empty()
}

/// (D-369, SEC-134) The one effective manifest: **every reader that grants, routes or assigns
/// something uses this.** While an update is pending it is the approved baseline, otherwise the
/// announced manifest. Review screens use [`public`] (the announced one) instead.
pub fn effective(stored: &Value) -> &Value {
    if update_pending(stored)
        && let Some(approved) = stored.get(APPROVED)
    {
        return approved;
    }
    stored
}

/// The last approved manifest, if any.
pub fn baseline(stored: &Value) -> Option<ConnectorManifest> {
    serde_json::from_value(stored.get(APPROVED)?.clone()).ok()
}

/// The last approved manifest as stored (already icon-stripped), if any.
pub fn approved_value(stored: &Value) -> Option<Value> {
    stored.get(APPROVED).cloned()
}

fn without_icon(m: &Value) -> Value {
    let mut v = m.clone();
    if let Some(about) = v.get_mut("about").and_then(Value::as_object_mut) {
        about.remove("icon_png_b64");
    }
    v
}

/// Stored form of a freshly announced manifest. `approved` is the baseline to keep.
pub fn to_stored(
    m: &ConnectorManifest,
    approved: Option<&ConnectorManifest>,
    widening: &[String],
) -> Result<Value, serde_json::Error> {
    let mut v = serde_json::to_value(m)?;
    if let Some(o) = v.as_object_mut() {
        if let Some(a) = approved {
            o.insert(APPROVED.to_owned(), without_icon(&serde_json::to_value(a)?));
        }
        if !widening.is_empty() {
            o.insert(WIDENING.to_owned(), json!(widening));
        }
    }
    Ok(v)
}

/// Stored form after approval: the announced manifest becomes the baseline.
pub fn to_approved(stored: &Value) -> Value {
    let mut v = public(stored);
    let base = without_icon(&v);
    if let Some(o) = v.as_object_mut() {
        o.insert(APPROVED.to_owned(), base);
    }
    v
}

fn enabled(m: &ConnectorManifest) -> BTreeSet<&str> {
    m.enabled_capabilities().into_iter().collect()
}

fn field_key(f: &Value) -> String {
    let k = f
        .get("name")
        .or_else(|| f.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("?");
    sanitize::one_line(k, 64)
}

/// Form fields declared in `integration_setup.fields` and `presence_setup.dedicated.fields`.
fn setup_fields(m: &ConnectorManifest) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    let arr = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
    for f in arr(m.integration_setup.get("fields")) {
        out.push(("integration", f));
    }
    for f in arr(m
        .presence_setup
        .get("dedicated")
        .and_then(|d| d.get("fields")))
    {
        out.push(("presence", f));
    }
    // (P4-MCON) a new or changed `instance_setup` field is a widening too.
    for f in m
        .instance_setup
        .as_ref()
        .map(|s| s.fields.clone())
        .unwrap_or_default()
    {
        out.push(("instance", f));
    }
    out
}

/// Reasons `new` needs approval relative to the approved baseline; empty = accept
/// automatically (unchanged or narrowed). Without a baseline every registration waits.
pub fn widening(base: Option<&ConnectorManifest>, new: &ConnectorManifest) -> Vec<String> {
    let Some(base) = base else {
        return vec!["Awaiting first approval of this connector.".to_owned()];
    };
    let mut out = Vec::new();
    let was = enabled(base);
    for c in enabled(new) {
        // `dm` is on when absent: judged below.
        if !was.contains(c) && c != "dm" {
            out.push(format!("New capability: {}.", sanitize::one_line(c, 64)));
        }
    }
    // (P6-PINGS, C-1182) Taking `dm: false` back gives the connector a private channel again.
    if !base.has_dm() && new.has_dm() {
        out.push("New capability: dm.".to_owned());
    }
    // (SEC-185) Dropping `account_scope: "host"` would stop asking whose an account is across
    // a server's integrations.
    let host_wide = |m: &ConnectorManifest| {
        m.capabilities.get("account_scope").and_then(Value::as_str) == Some("host")
    };
    if host_wide(base) && !host_wide(new) {
        out.push("Accounts are no longer checked across a server's connections.".to_owned());
    }
    // (C-1180) A new `item.addressed` reason, and (C-1185) a new or changed backing app
    // connection, are widenings.
    let reasons = base.addressed_reasons();
    for r in new.addressed_reasons() {
        if !reasons.contains(&r) {
            out.push(format!(
                "New capability: addressed ({}).",
                sanitize::one_line(&r, 64)
            ));
        }
    }
    let connection = |m: &ConnectorManifest| m.presence_connection().ok().flatten();
    if let Some(c) = connection(new)
        && connection(base).as_ref() != Some(&c)
    {
        out.push(format!(
            "New or changed presence connection: the token of {} connections.",
            sanitize::one_line(&c.app_id, 64)
        ));
    }
    // (C-1190) A new or moved public address that rings the connector.
    if new.doorbell.is_some() && base.doorbell != new.doorbell {
        out.push("New or changed doorbell address.".to_owned());
    }
    // (D-530) By what a field says: the approved one comes back from the database with its members
    // in the database's order.
    let said = aurora_core::canonical_json::to_bytes;
    let had: BTreeSet<(&str, Vec<u8>)> = setup_fields(base)
        .into_iter()
        .map(|(k, f)| (k, said(&f)))
        .collect();
    for (kind, f) in setup_fields(new) {
        if !had.contains(&(kind, said(&f))) {
            out.push(format!(
                "New or changed {kind} setup field: {}.",
                field_key(&f)
            ));
        }
    }
    let cb: BTreeSet<&str> = base.public_callbacks.iter().map(String::as_str).collect();
    for c in &new.public_callbacks {
        if !cb.contains(c.as_str()) {
            out.push(format!(
                "New public callback: {}.",
                sanitize::one_line(c, 64)
            ));
        }
    }
    if base.package.publisher != new.package.publisher {
        out.push(format!(
            "Publisher changed to {}.",
            sanitize::one_line(&new.package.publisher, 64)
        ));
    }
    out
}

fn clean(field: &str, s: &str, max: usize, errs: &mut Vec<FieldError>) {
    if s.is_empty() || sanitize::one_line(s, max) != s {
        errs.push(FieldError::new(
            field,
            "must be non-empty single-line text without control characters",
        ));
    }
}

/// The `integration_setup` field whose value the core generates for a doorbell.
pub const DOORBELL_FIELD: &str = "doorbell_secret";
const DOORBELL_PATH_MAX: usize = 200;

/// (C-1190) The path is appended to the connector's public address and shown to people, so it
/// is a plain path: no query, fragment, escape, authority or dot segment can be written in it.
fn check_doorbell(m: &ConnectorManifest, d: &ManifestDoorbell) -> Result<(), &'static str> {
    if !m.public_callbacks.iter().any(|c| c == "doorbell") {
        return Err("needs the `doorbell` public callback");
    }
    if !m
        .integration_setup
        .get("fields")
        .and_then(Value::as_array)
        .is_some_and(|a| {
            a.iter().any(|f| {
                f.get("name").and_then(Value::as_str) == Some(DOORBELL_FIELD)
                    && f.get("type").and_then(Value::as_str) == Some("generated_secret")
            })
        })
    {
        return Err("needs a `doorbell_secret` integration field of type `generated_secret`");
    }
    let wanted = usize::from(d.secret_in == DoorbellSecretIn::Path);
    if d.path.matches("{integration_id}").count() != 1
        || d.path.matches("{secret}").count() != wanted
    {
        return Err(
            "the path needs {integration_id} once, and {secret} once only for secret_in `path`",
        );
    }
    // The placeholders become plain letters, so any other brace is refused below.
    let plain = d
        .path
        .replace("{integration_id}", "i")
        .replace("{secret}", "s");
    let segments_ok = plain.strip_prefix('/').is_some_and(|rest| {
        rest.split('/').all(|seg| {
            !matches!(seg, "" | "." | "..")
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
    });
    if d.path.len() > DOORBELL_PATH_MAX || !segments_ok {
        return Err("must be a plain path starting with / (at most 200 characters)");
    }
    Ok(())
}

/// String and asset rules (docs/13 §3: "strings are sanitized; the icon and guide follow
/// app-package asset rules"). Values are validated, never rewritten: the signature covers them.
pub fn validate(m: &ConnectorManifest) -> Vec<FieldError> {
    let mut errs = Vec::new();
    clean(
        "/manifest/package/version",
        &m.package.version,
        64,
        &mut errs,
    );
    clean(
        "/manifest/package/publisher",
        &m.package.publisher,
        64,
        &mut errs,
    );
    clean("/manifest/about/name", &m.about.name, 120, &mut errs);
    for (i, c) in m.public_callbacks.iter().enumerate() {
        clean(&format!("/manifest/public_callbacks/{i}"), c, 64, &mut errs);
    }
    for name in m.capabilities.keys() {
        clean(
            &format!("/manifest/capabilities/{name}"),
            name,
            64,
            &mut errs,
        );
    }
    // (C-1185) A backing connection is complete or refused.
    match m.presence_connection() {
        Ok(None) => {}
        Ok(Some(c))
            if [
                &c.app_id,
                &c.method_id,
                &c.credential_field,
                &c.account_metadata,
            ]
            .iter()
            .all(|v| !v.is_empty() && sanitize::one_line(v, 64) == **v) => {}
        _ => errs.push(FieldError::new(
            "/manifest/presence_setup/dedicated/connection",
            "needs app_id, method_id, credential_field and account_metadata",
        )),
    }
    // (C-1190) A doorbell is complete or refused.
    if let Some(d) = &m.doorbell
        && let Err(why) = check_doorbell(m, d)
    {
        errs.push(FieldError::new("/manifest/doorbell", why));
    }
    if let Err(why) = super::setup::parse_fields(m) {
        errs.push(FieldError::new(
            "/manifest/instance_setup",
            sanitize::one_line(&why, 200),
        ));
    }
    let limits = aurora_registry::Limits::default();
    let mut vio = Vec::new();
    if let Some(icon) = &m.about.icon_png_b64 {
        match STANDARD.decode(icon) {
            Ok(bytes) => check_png("about.icon_png_b64", &bytes, limits.icon_max, &mut vio),
            Err(_) => errs.push(FieldError::new(
                "/manifest/about/icon_png_b64",
                "must be base64",
            )),
        }
    }
    if let Some(g) = &m.about.setup_guide_md {
        check_guide(g.as_bytes(), limits.guide_max, &mut vio);
    }
    errs.extend(vio.into_iter().map(|v| {
        FieldError::new(
            format!(
                "/manifest/about/{}",
                v.path.rsplit('.').next().unwrap_or("")
            ),
            format!("{}: {}", v.code, v.message),
        )
    }));
    errs
}

/// Decoded icon bytes of a stored manifest.
pub fn icon_bytes(stored: &Value) -> Option<Vec<u8>> {
    let b64 = stored.get("about")?.get("icon_png_b64")?.as_str()?;
    STANDARD.decode(b64).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod widening_tests {
    use super::*;

    fn manifest(capabilities: Value, presence_setup: Value) -> ConnectorManifest {
        serde_json::from_value(json!({
            "package": {"id": "t", "version": "1.0.0", "contract": 1, "publisher": "acme"},
            "about": {"name": "t"}, "capabilities": capabilities,
            "integration_setup": {"fields": []}, "presence_setup": presence_setup,
            "limits": {}, "public_callbacks": []
        }))
        .unwrap()
    }

    fn doorbell_manifest(doorbell: Value) -> ConnectorManifest {
        serde_json::from_value(json!({
            "package": {"id": "t", "version": "1.0.0", "contract": 1, "publisher": "acme"},
            "about": {"name": "t"}, "capabilities": {},
            "integration_setup": {"fields": [
                {"name": "doorbell_secret", "label": "Secret", "type": "generated_secret"}]},
            "presence_setup": {}, "limits": {}, "public_callbacks": ["doorbell"],
            "doorbell": doorbell
        }))
        .unwrap()
    }

    /// (D-530) The approved manifest comes back from the database with its members in the
    /// database's order, and the announced one has the connector's: a field that says the same is
    /// the same field, or every restart of a connector would wait for approval again.
    #[test]
    fn a_setup_field_written_in_another_order_is_no_widening() {
        let with = |field: &str| {
            let mut m = manifest(json!({}), json!({}));
            m.integration_setup =
                serde_json::from_str(&format!(r#"{{"fields":[{field}]}}"#)).unwrap();
            m
        };
        let approved = with(
            r#"{"name":"url","type":"url","label":"URL","options":[{"label":"A","value":"a"}]}"#,
        );
        let announced = with(
            r#"{"options":[{"value":"a","label":"A"}],"label":"URL","type":"url","name":"url"}"#,
        );
        assert_eq!(widening(Some(&approved), &announced), Vec::<String>::new());
        let changed = with(r#"{"name":"url","type":"secret","label":"URL"}"#);
        assert!(!widening(Some(&approved), &changed).is_empty());
    }

    /// (C-1190) A doorbell's address template is a plain path that names the integration, holds
    /// the secret exactly when it travels in the path, and comes with its callback and field.
    #[test]
    fn a_doorbell_declaration_is_complete_or_refused() {
        let refused =
            |m: &ConnectorManifest| validate(m).iter().any(|e| e.path == "/manifest/doorbell");
        for good in [
            json!({"path": "/t/doorbell/{integration_id}", "secret_in": "header"}),
            json!({"path": "/t/doorbell/{integration_id}/{secret}", "secret_in": "path"}),
        ] {
            let m = doorbell_manifest(good.clone());
            assert!(!refused(&m), "{good}");
            let mut no_callback = m.clone();
            no_callback.public_callbacks.clear();
            assert!(refused(&no_callback), "{good}");
            let mut no_field = m;
            no_field.integration_setup = json!({"fields": []});
            assert!(refused(&no_field), "{good}");
        }
        for (path, secret_in) in [
            ("/d", "header"),
            ("d/{integration_id}", "header"),
            ("/d/{integration_id}/{integration_id}", "header"),
            ("/d/{integration_id}/{secret}", "header"),
            ("/d/{integration_id}", "path"),
            ("/d/{integration_id}/{secret}/{secret}", "path"),
            ("/d/{integration_id}/{other}", "header"),
            ("/d/{integration_id}?k=1", "header"),
            ("/d/{integration_id}#f", "header"),
            ("/../{integration_id}", "header"),
            ("//evil.example/{integration_id}", "header"),
            ("/d d/{integration_id}", "header"),
            ("/d/%2e%2e/{integration_id}", "header"),
        ] {
            let m = doorbell_manifest(json!({"path": path, "secret_in": secret_in}));
            assert!(refused(&m), "{path} {secret_in}");
        }
    }

    /// (C-1190) A new or changed doorbell waits for approval; dropping one does not.
    #[test]
    fn a_new_or_changed_doorbell_is_a_widening() {
        let with = doorbell_manifest(
            json!({"path": "/t/doorbell/{integration_id}", "secret_in": "header"}),
        );
        let moved =
            doorbell_manifest(json!({"path": "/other/{integration_id}", "secret_in": "header"}));
        let mut without = with.clone();
        without.doorbell = None;
        let reason = vec!["New or changed doorbell address.".to_owned()];
        assert_eq!(widening(Some(&without), &with), reason);
        assert_eq!(widening(Some(&with), &moved), reason);
        assert!(widening(Some(&with), &with).is_empty());
        assert!(widening(Some(&with), &without).is_empty());
    }

    fn connection(app: &str) -> Value {
        json!({"dedicated": {"connection": {"app_id": app, "method_id": "token",
               "credential_field": "access_token", "account_metadata": "username"}}})
    }

    /// (C-1180, C-1182, C-1185) Taking back `dm: false`, a new reason a person's action may
    /// start a turn, and a new or changed backing connection each wait for approval; declaring
    /// `dm: false`, fewer reasons or no connection do not.
    #[test]
    fn what_widens_a_connectors_reach_waits_for_approval() {
        let base = manifest(
            json!({"dm": false, "addressed": ["assigned"]}),
            connection("a"),
        );
        assert!(widening(Some(&base), &base).is_empty());
        for narrower in [
            manifest(json!({"dm": false, "addressed": []}), connection("a")),
            manifest(json!({"dm": false}), json!({})),
        ] {
            assert!(widening(Some(&base), &narrower).is_empty());
        }
        for (new, reason) in [
            (
                manifest(json!({"addressed": ["assigned"]}), connection("a")),
                "New capability: dm.",
            ),
            (
                manifest(
                    json!({"dm": true, "addressed": ["assigned"]}),
                    connection("a"),
                ),
                "New capability: dm.",
            ),
            (
                manifest(
                    json!({"dm": false, "addressed": ["assigned", "review_requested"]}),
                    connection("a"),
                ),
                "New capability: addressed (review_requested).",
            ),
            (
                manifest(
                    json!({"dm": false, "addressed": ["assigned"]}),
                    connection("b"),
                ),
                "New or changed presence connection: the token of b connections.",
            ),
        ] {
            assert_eq!(widening(Some(&base), &new), vec![reason.to_owned()]);
        }
        // Declaring one server-wide account scope only adds checks; dropping it removes them.
        let hosted = manifest(json!({"account_scope": "host"}), json!({}));
        let unhosted = manifest(json!({}), json!({}));
        assert!(widening(Some(&unhosted), &hosted).is_empty());
        assert_eq!(
            widening(Some(&hosted), &unhosted),
            vec!["Accounts are no longer checked across a server's connections.".to_owned()]
        );
        // A platform that had a private channel loses nothing by saying it has none.
        let chat = manifest(json!({}), json!({}));
        assert!(widening(Some(&chat), &manifest(json!({"dm": false}), json!({}))).is_empty());
    }
}
