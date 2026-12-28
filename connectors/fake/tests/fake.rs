//! Fake connector: restricted replies and pasted account tokens.

use aurora_connector_fake::FakeConnector;
use aurora_connector_fake::platform::FakeItem;
use aurora_connector_sdk::Connector;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use uuid::Uuid;

type R = Result<(), Box<dyn std::error::Error>>;

fn op(kind: &str, payload: Value) -> Operation {
    Operation {
        op_id: Uuid::now_v7(),
        kind: OpKind::from_wire(kind).unwrap_or(OpKind::MessagePost),
        integration_id: None,
        presence_id: None,
        attempt: 1,
        maybe_sent: false,
        payload,
        credentials: None,
        user_credential: None,
    }
}

fn seed(f: &FakeConnector) {
    let mut p = f.platform.lock().unwrap_or_else(|e| e.into_inner());
    p.upsert_user(crate::user("U1", false));
    p.upsert_user(crate::user("B1", true));
    p.upsert_space(crate::space("C1", "channel", "general"));
}

fn user(r: &str, bot: bool) -> aurora_connector_fake::platform::FakeUser {
    aurora_connector_fake::platform::FakeUser {
        reference: r.into(),
        display_name: r.into(),
        handle: r.to_lowercase(),
        email: Some(format!("{r}@example.com")),
        email_verified: true,
        is_bot: bot,
    }
}

fn space(r: &str, kind: &str, label: &str) -> aurora_connector_fake::platform::FakeSpace {
    aurora_connector_fake::platform::FakeSpace {
        reference: r.into(),
        kind: kind.into(),
        label: label.into(),
        members: Default::default(),
        member_count: None,
        omit_member_count: false,
    }
}

fn posted(f: &FakeConnector) -> Vec<aurora_connector_fake::platform::PostedMessage> {
    f.platform
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .messages
        .clone()
}

/// A "Working…" comment that answers a restricted comment is restricted the same way, and keeps
/// that restriction when it is edited into the answer.
#[tokio::test]
async fn a_restricted_comments_placeholder_keeps_its_visibility_as_the_answer() -> R {
    let f = FakeConnector::open_spaces(&["edits", "history", "presence_dedicated"]);
    seed(&f);
    let restricted = json!({"type": "role", "value": "Developers"});
    {
        let mut p = f.platform.lock().unwrap_or_else(|e| e.into_inner());
        p.put_item(
            FakeItem {
                reference: "C1#1".into(),
                space_ref: "C1".into(),
                kind: "issue".into(),
                title: "t".into(),
                url: "https://tracker.test/C1/1".into(),
            },
            "U1",
            "description",
        );
        let mut comment = p.messages[0].clone();
        comment.message_ref = "n1".into();
        comment.visibility = Some(restricted.clone());
        p.messages.push(comment);
    }
    let placeholder = f
        .execute(op(
            "message.post",
            json!({
                "target": {"space_ref": "C1", "thread_ref": "C1#1"}, "sender": "shared",
                "content": {"text": "Working…"}, "op_marker": "m1", "reply_to": "n1",
                "mention_speaker": {"handle": "@u1"}
            }),
        ))
        .await;
    assert_eq!(placeholder.outcome, Outcome::Ok, "{placeholder:?}");
    let reference = placeholder.data.ok_or("no data")?["message_ref"].clone();
    let edited = f
        .execute(op(
            "message.update",
            json!({"space_ref": "C1", "message_ref": reference, "sender": "shared",
                   "content": {"text": "the answer"}}),
        ))
        .await;
    assert_eq!(edited.outcome, Outcome::Ok, "{edited:?}");
    let all = posted(&f);
    let answer = all.last().ok_or("no answer")?;
    assert!(answer.text.contains("the answer"), "{}", answer.text);
    assert_eq!(answer.visibility, Some(restricted));
    // A question that is gone takes no answer: nothing can say who may see one.
    f.platform
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .find("n1")
        .ok_or("no comment")?
        .deleted = true;
    let before = posted(&f).len();
    let orphan = f
        .execute(op(
            "message.post",
            json!({
                "target": {"space_ref": "C1", "thread_ref": "C1#1"}, "sender": "shared",
                "content": {"text": "the answer"}, "op_marker": "m3", "reply_to": "n1"
            }),
        ))
        .await;
    assert_eq!(
        orphan.error.map(|e| e.code),
        Some(ErrorCode::Invalid),
        "a reply to a deleted comment is refused"
    );
    assert_eq!(posted(&f).len(), before);
    // An answer to an unrestricted message is unrestricted.
    let open = f
        .execute(op(
            "message.post",
            json!({
                "target": {"space_ref": "C1", "thread_ref": "C1#1"}, "sender": "shared",
                "content": {"text": "hello"}, "op_marker": "m2", "reply_to": "C1#1"
            }),
        ))
        .await;
    assert_eq!(open.outcome, Outcome::Ok);
    assert_eq!(posted(&f).last().ok_or("no post")?.visibility, None);
    Ok(())
}

/// (C-1233) Pasted presence fields are checked as an existing account's token, and a pasted
/// account is left alone when it is detached.
#[tokio::test]
async fn a_pasted_account_token_is_validated_and_never_deprovisioned() -> R {
    let f = FakeConnector::default();
    seed(&f);
    let token = f
        .platform
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .new_account_token("B1", None);
    let manifest = f.manifest();
    assert_eq!(
        manifest.presence_setup["dedicated"]["fields_optional"],
        true
    );
    let validate = |config: Value, token: &str| {
        let mut o = op(
            "credentials.validate",
            json!({"config": config, "credentials": {"bot_token": token}}),
        );
        o.kind = OpKind::CredentialsValidate;
        o.presence_id = Some(Uuid::now_v7());
        o
    };
    let r = f.execute(validate(json!({}), &token)).await;
    let data = r.data.ok_or("no data")?;
    assert_eq!(
        data["presence_identity"],
        json!({"platform_user_ref": "B1", "handle": "b1", "is_bot": true})
    );
    let r = f
        .execute(validate(json!({"_shared_bot_refs": ["B0", "B1"]}), &token))
        .await;
    assert_eq!(r.error.map(|e| e.code), Some(ErrorCode::BotInUse));
    let r = f.execute(validate(json!({}), "unknown")).await;
    assert_eq!(r.error.map(|e| e.code), Some(ErrorCode::CredentialDead));
    let mut gone = op(
        "presence.deprovision",
        json!({"presence_id": Uuid::now_v7(), "reason": "detached", "platform_user_ref": "B1",
               "tenant_ref": "t", "tenant_label": "T", "origin": "pasted"}),
    );
    gone.kind = OpKind::PresenceDeprovision;
    assert_eq!(f.execute(gone).await.outcome, Outcome::Ok);
    let p = f.platform.lock().unwrap_or_else(|e| e.into_inner());
    assert!(p.users.contains_key("B1"), "the account is still there");
    Ok(())
}
