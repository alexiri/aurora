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

fn labels(s: &ApprovalSummary) -> Vec<&str> {
    s.fields.iter().map(|f| f.label.as_str()).collect()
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
        assert!(!labels(&s).contains(&"Other fields"), "{app}/{tool}: {s:?}");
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
        // `project` has its own row on a create card; on an edit card it is another field.
        let has_project = other.value.contains("\"project\"");
        assert_eq!(has_project, tool == "edit_issue", "{app}/{tool}: {other:?}");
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
        // And exactly these: create leaves off the four it shows, edit the two.
        let mut names = mm.except.clone();
        names.sort();
        let expected: &[&str] = if tool == "create_issue" {
            &["description", "issuetype", "project", "summary"]
        } else {
            &["description", "summary"]
        };
        assert_eq!(names, expected, "{app}/{tool}");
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
