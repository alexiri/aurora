//! W8 connector contract: round trips, validation, open vocabularies.

use aurora_protocol::common::Validate;
use aurora_protocol::connector::*;
use serde_json::json;
use uuid::Uuid;

type R = Result<(), Box<dyn std::error::Error>>;

/// (P4-MCON) `instance_setup` is optional and absent from the wire when unset, so the digest of
/// a manifest without it is unchanged.
#[test]
fn manifest_instance_setup_is_optional_and_not_serialized_when_absent() -> R {
    let base = json!({
        "package": {"id": "x", "version": "1", "contract": 1, "publisher": "p"},
        "about": {"name": "X"}
    });
    let m: ConnectorManifest = serde_json::from_value(base)?;
    assert!(m.instance_setup.is_none());
    assert!(serde_json::to_value(&m)?.get("instance_setup").is_none());
    let with: ConnectorManifest = serde_json::from_value(json!({
        "package": {"id": "x", "version": "1", "contract": 1, "publisher": "p"},
        "about": {"name": "X"},
        "instance_setup": {"fields": [{"name": "k", "type": "generated_secret"}]}
    }))?;
    assert_eq!(
        with.instance_setup.as_ref().map(|s| s.fields.len()),
        Some(1)
    );
    with.validate()?;
    Ok(())
}

/// (P4-MCON, SEC-70) The decrypted secrets of an assignment never print.
#[test]
fn assignment_debug_redacts_secrets() {
    use aurora_protocol::host::{Assignment, AssignmentsResponse};
    let a = AssignmentsResponse {
        revision: 1,
        connectors: vec![Assignment {
            id: "a".into(),
            type_id: "a".into(),
            display_name: "A".into(),
            settings: json!({}),
            secrets: [("k".to_owned(), "hunter2-secret".to_owned())].into(),
            status: "active".into(),
        }],
    };
    let shown = format!("{a:?}");
    assert!(!shown.contains("hunter2"), "{shown}");
    assert!(shown.contains("redacted"));
}

fn space() -> Space {
    Space {
        reference: "C1".into(),
        kind: SpaceKind::Channel,
        label: "general".into(),
        member_count: None,
    }
}

/// (C-1226) A space's member count is optional and absent from the wire when unknown, and
/// `space.info` is an operation of its own whose answer is one space.
#[test]
fn space_member_count_is_optional_and_space_info_parses() -> R {
    let without = serde_json::to_value(space())?;
    assert!(without.get("member_count").is_none(), "{without}");
    let old: Space = serde_json::from_value(json!({"ref": "C1", "kind": "channel"}))?;
    assert_eq!(old.member_count, None);
    let with: SpaceInfoResult = serde_json::from_value(json!({
        "space": {"ref": "C1", "kind": "channel", "label": "general", "member_count": 0}
    }))?;
    assert_eq!(with.space.member_count, Some(0));
    assert_eq!(
        serde_json::to_value(&with)?["space"]["member_count"],
        json!(0)
    );
    let op: Operation = serde_json::from_value(json!({
        "op_id": "018f6a80-0000-7000-8000-000000000001",
        "integration_id": "018f6a80-0000-7000-8000-000000000002",
        "kind": "space.info",
        "payload": {"space_ref": "C1"}
    }))?;
    assert_eq!(op.kind, OpKind::SpaceInfo);
    assert!(
        matches!(op.parse()?, OpPayload::SpaceInfo(i) if i.space_ref == "C1"),
        "space.info parses as its own payload"
    );
    Ok(())
}

/// (C-1146) `handle` and `label` are optional and absent from the wire when unset.
#[test]
fn mention_handle_and_label_are_optional() -> R {
    let old: Mention = serde_json::from_value(json!({"kind": "user", "ref": "u1"}))?;
    assert_eq!((old.handle.as_deref(), old.label.as_deref()), (None, None));
    assert_eq!(
        serde_json::to_value(&old)?,
        json!({"kind": "user", "ref": "u1"})
    );
    let new: Mention = serde_json::from_value(
        json!({"kind": "space", "ref": "c1", "handle": "~town-square", "label": "Town Square"}),
    )?;
    assert_eq!(new.handle.as_deref(), Some("~town-square"));
    assert_eq!(new.label.as_deref(), Some("Town Square"));
    assert_eq!(
        serde_json::from_value::<Mention>(serde_json::to_value(&new)?)?,
        new
    );
    Ok(())
}

#[test]
fn message_posted_event_roundtrip() -> R {
    let body = MessagePosted {
        space: space(),
        thread_ref: Some("t1".into()),
        message_ref: "m1".into(),
        author: Author {
            reference: "U1".into(),
            kind: AuthorKind::Person,
            display_name: "Ann".into(),
            email: None,
            email_verified: Some(true),
            handle: None,
        },
        text: "hi <@bot:B1>".into(),
        mentions: vec![Mention {
            kind: MentionKind::Bot,
            reference: "B1".into(),
            handle: None,
            label: None,
        }],
        bot_mentioned: true,
        addressed_bot_ref: "B1".into(),
        files: vec![],
        location: None,
    };
    let ev = InboundEvent::new(
        "e1",
        Uuid::nil(),
        EventKind::MessagePosted,
        "2026-01-01T00:00:00Z",
        &body,
    )?;
    let wire = serde_json::to_string(&ev)?;
    let back: InboundEvent = serde_json::from_str(&wire)?;
    assert_eq!(back, ev);
    assert_eq!(back.parse()?, EventPayload::MessagePosted(body));
    assert_eq!(
        serde_json::to_value(&ev)?["payload"]["space"]["ref"],
        json!("C1")
    );
    Ok(())
}

/// (C-1235) The location is optional both ways. An older connector sends none. An older
/// reader, which has no such field, ignores it (these structs are what it had). One that does
/// not parse is absent, and never costs the event.
#[test]
fn a_location_is_optional_ignored_by_an_older_reader_and_never_costs_the_event() -> R {
    let old_wire = json!({
        "space": {"ref": "C1", "kind": "channel", "label": "general"},
        "message_ref": "m1",
        "author": {"ref": "U1", "kind": "person", "display_name": "Ann"},
        "text": "hi",
    });
    let m: MessagePosted = serde_json::from_value(old_wire.clone())?;
    assert_eq!(m.location, None);
    assert_eq!(serde_json::to_value(&m)?.get("location"), None);

    let location = json!({
        "url": "https://git.test/g/p/-/merge_requests/1#note_5",
        "item": {"kind": "merge_request", "label": "!1", "title": "Add a"},
        "discussion_ref": "abc", "reply": true,
        "code": {"content": "text", "new_path": "a.rs", "line": {"new": 14}},
        "ids": [{"name": "iid", "value": "1"}],
        "something_newer": {"x": 1},
    });
    let mut new_wire = old_wire.clone();
    new_wire["location"] = location;
    let m: MessagePosted = serde_json::from_value(new_wire.clone())?;
    let l = m.location.ok_or("location")?;
    assert_eq!(l.code.and_then(|c| c.line).and_then(|p| p.new), Some(14));
    assert_eq!(l.ids.len(), 1);

    #[derive(serde::Deserialize)]
    struct OlderMessagePosted {
        message_ref: String,
        text: String,
    }
    let older: OlderMessagePosted = serde_json::from_value(new_wire.clone())?;
    assert_eq!(
        (older.message_ref.as_str(), older.text.as_str()),
        ("m1", "hi")
    );

    for broken in [
        json!("nowhere"),
        json!({"ids": "all of them"}),
        json!({"code": {"line": {"new": -1}}}),
        json!({"item": {"kind": "x".repeat(200)}}),
        json!(null),
    ] {
        new_wire["location"] = broken.clone();
        let m: MessagePosted = serde_json::from_value(new_wire.clone())?;
        assert_eq!((m.location, m.text.as_str()), (None, "hi"), "{broken}");
    }

    // A history message likewise: the old shape reads, and the new fields are extra.
    let h: HistoryMessage = serde_json::from_value(json!({
        "message_ref": "m1", "author": {"ref": "U1", "kind": "person", "display_name": "Ann"},
        "text": "hi", "at": "2026-01-01T00:00:00Z",
    }))?;
    assert_eq!(
        (h.reply, h.discussion_ref.as_deref(), h.code),
        (None, None, None)
    );
    Ok(())
}

#[test]
fn unknown_event_and_op_kinds_degrade() -> R {
    let ev: InboundEvent = serde_json::from_value(json!({
        "event_id": "e", "integration_id": Uuid::nil(), "kind": "pin.added",
        "occurred_at": "x", "payload": {"anything": 1}
    }))?;
    assert!(matches!(ev.kind, EventKind::Other(_)));
    assert_eq!(ev.parse()?, EventPayload::Other);
    let op: Operation = serde_json::from_value(json!({
        "op_id": Uuid::nil(), "kind": "poll.create", "payload": {}
    }))?;
    assert_eq!(op.attempt, 1);
    assert!(!op.maybe_sent);
    assert_eq!(op.parse()?, OpPayload::Other);
    Ok(())
}

#[test]
fn sender_and_target_shapes() -> R {
    let p: MessagePostOp = serde_json::from_value(json!({
        "target": {"space_ref": "C1", "thread_ref": "t"}, "sender": "shared",
        "content": {"text": "x"}, "op_marker": "m"
    }))?;
    assert_eq!(p.sender, Sender::shared());
    assert!(matches!(p.target, Target::Space { .. }));
    let q: MessagePostOp = serde_json::from_value(json!({
        "target": {"user_ref": "U1"}, "sender": {"presence_id": Uuid::nil()},
        "content": {}, "op_marker": "m"
    }))?;
    assert!(matches!(q.target, Target::User { .. }));
    assert!(matches!(q.sender, Sender::Presence { .. }));
    assert_eq!(serde_json::to_value(Sender::shared())?, json!("shared"));
    Ok(())
}

#[test]
fn validation_bounds() {
    let ev = |n: usize| EventsRequest {
        events: (0..n)
            .map(|i| InboundEvent {
                event_id: format!("e{i}"),
                integration_id: Uuid::nil(),
                kind: EventKind::MessagePosted,
                occurred_at: "t".into(),
                payload: json!({}),
            })
            .collect(),
    };
    assert!(ev(100).validate().is_ok());
    assert!(ev(101).validate().is_err());
    assert!(
        ClaimRequest {
            max: 0,
            wait_secs: 0
        }
        .validate()
        .is_err()
    );
    assert!(
        ClaimRequest {
            max: 101,
            wait_secs: 0
        }
        .validate()
        .is_err()
    );
    assert!(
        ClaimRequest {
            max: 5,
            wait_secs: 26
        }
        .validate()
        .is_err()
    );
    assert!(
        ClaimRequest {
            max: 5,
            wait_secs: 25
        }
        .validate()
        .is_ok()
    );
    let bad = OpResult {
        op_id: Uuid::nil(),
        outcome: Outcome::Error,
        data: None,
        error: None,
    };
    assert!(bad.validate().is_err());
    assert!(
        OpResult::err(Uuid::nil(), OpError::new(ErrorCode::NotFound, "gone"))
            .validate()
            .is_ok()
    );
    let both = CredentialsRequest {
        target: CredentialTarget {
            integration_id: Some(Uuid::nil()),
            presence_id: Some(Uuid::nil()),
            connection_id: None,
        },
        expected_version: 1,
        credentials: json!({}),
        expires_at: None,
    };
    assert!(both.validate().is_err());
}

/// (C-1180) `item.addressed` round-trips; an empty or over-long title and a non-`https` URL are
/// invalid.
#[test]
fn item_addressed_round_trips_and_is_bounded() -> R {
    let body = ItemAddressed {
        space: space(),
        thread_ref: "proj#1".into(),
        item: Item {
            reference: "proj#1".into(),
            kind: ItemKind::MergeRequest,
            title: "Disk full".into(),
            url: "https://git.test/p/-/merge_requests/1".into(),
        },
        actor: Author {
            reference: "U1".into(),
            kind: AuthorKind::Person,
            display_name: "Ann".into(),
            email: None,
            email_verified: None,
            handle: Some("@ann".into()),
        },
        reason: AddressReason::ReviewRequested,
        message_ref: None,
        addressed_bot_ref: "bot".into(),
        location: None,
    };
    let ev = InboundEvent::new(
        "e1",
        Uuid::nil(),
        EventKind::ItemAddressed,
        "2026-01-01T00:00:00Z",
        &body,
    )?;
    let back: InboundEvent = serde_json::from_str(&serde_json::to_string(&ev)?)?;
    assert_eq!(back.parse()?, EventPayload::ItemAddressed(body.clone()));
    assert_eq!(serde_json::to_value(&ev)?["kind"], json!("item.addressed"));
    assert_eq!(ev.payload["reason"], json!("review_requested"));
    assert_eq!(ev.payload["item"]["kind"], json!("merge_request"));
    body.validate()?;
    let mut long = body.clone();
    long.item.title = "x".repeat(MAX_ITEM_TITLE_CHARS + 1);
    assert!(long.validate().is_err());
    let mut http = body.clone();
    http.item.url = "http://git.test/x".into();
    assert!(http.validate().is_err());
    let mut empty = body;
    empty.item.title = String::new();
    assert!(empty.validate().is_err());
    Ok(())
}

/// (C-1181, C-1185, C-1186) The new optional fields serialize only when set.
#[test]
fn reply_history_after_and_connection_targets_serialize() -> R {
    let h = HistoryReadOp {
        space_ref: "s".into(),
        thread_ref: Some("t".into()),
        limit: 20,
        before: None,
        after: Some("m1".into()),
    };
    assert_eq!(serde_json::to_value(&h)?["after"], json!("m1"));
    let p: MessagePostOp = serde_json::from_value(json!({
        "target": {"space_ref": "C1"}, "sender": "shared", "content": {}, "op_marker": "m",
        "reply_to": "m1", "mention_speaker": {"handle": "@ann"}
    }))?;
    assert_eq!(p.reply_to.as_deref(), Some("m1"));
    assert_eq!(
        p.mention_speaker.as_ref().map(|s| s.handle.as_str()),
        Some("@ann")
    );
    let plain: MessagePostOp = serde_json::from_value(json!({
        "target": {"space_ref": "C1"}, "sender": "shared", "content": {}, "op_marker": "m"
    }))?;
    let wire = serde_json::to_value(&plain)?;
    assert!(wire.get("reply_to").is_none() && wire.get("mention_speaker").is_none());
    // (C-1282) The receipt flag and the status result are left out unless set.
    assert!(wire.get("receipt").is_none());
    let seen: MessagePostOp = serde_json::from_value(json!({
        "target": {"space_ref": "C1"}, "sender": "shared", "content": {}, "op_marker": "m",
        "receipt": true
    }))?;
    assert!(seen.receipt);
    assert_eq!(serde_json::to_value(&seen)?["receipt"], json!(true));
    let shown: MessagePostResult =
        serde_json::from_value(json!({"message_ref": "", "shown_as": "status"}))?;
    assert_eq!(shown.shown_as.as_deref(), Some("status"));
    let made: MessagePostResult = serde_json::from_value(json!({"message_ref": "m1"}))?;
    assert!(
        serde_json::to_value(&made)?.get("shown_as").is_none(),
        "left out when not set"
    );
    let conn = CredentialsRequest {
        target: CredentialTarget {
            integration_id: None,
            presence_id: None,
            connection_id: Some(Uuid::nil()),
        },
        expected_version: 1,
        credentials: json!({"token": "t"}),
        expires_at: Some("2027-01-01T00:00:00Z".into()),
    };
    conn.validate()?;
    let mut wrong = conn.clone();
    wrong.target = CredentialTarget {
        integration_id: Some(Uuid::nil()),
        presence_id: None,
        connection_id: None,
    };
    assert!(
        wrong.validate().is_err(),
        "expires_at needs a connection target"
    );
    let report: PresenceReport = serde_json::from_value(json!({
        "presence_id": Uuid::nil(),
        "token": {"expires_at": null, "renewal": "manual", "reason": "no_expiry"},
        "poll": {"state": "slowed", "interval_secs": 60}
    }))?;
    report.validate()?;
    let bad: PresenceReport = serde_json::from_value(json!({
        "presence_id": Uuid::nil(), "token": {"expires_at": null, "renewal": "sometimes"}
    }))?;
    assert!(bad.validate().is_err());
    Ok(())
}

/// (C-1180, C-1182, C-1185) The three new capabilities and the backing connection.
#[test]
fn manifest_phase6_capabilities() -> R {
    let m: ConnectorManifest = serde_json::from_value(json!({
        "package": {"id": "x", "version": "1", "contract": 1, "publisher": "p"},
        "about": {"name": "X"},
        "capabilities": {"dm": false, "open_spaces": true, "addressed": ["assigned"]},
        "presence_setup": {"dedicated": {"fields": [], "connection": {
            "app_id": "a", "method_id": "token", "credential_field": "access_token",
            "account_metadata": "username"}}}
    }))?;
    assert!(!m.has_dm());
    assert!(m.open_spaces());
    assert_eq!(m.addressed_reasons(), vec!["assigned".to_owned()]);
    assert_eq!(
        m.presence_connection()?.map(|c| c.credential_field),
        Some("access_token".to_owned())
    );
    let old: ConnectorManifest = serde_json::from_value(json!({
        "package": {"id": "x", "version": "1", "contract": 1, "publisher": "p"},
        "about": {"name": "X"}, "capabilities": {"threads": true}
    }))?;
    assert!(old.has_dm() && !old.open_spaces() && old.addressed_reasons().is_empty());
    assert!(old.presence_connection()?.is_none());
    Ok(())
}

#[test]
fn manifest_capabilities_open_vocabulary() -> R {
    let m: ConnectorManifest = serde_json::from_value(json!({
        "package": {"id": "x", "version": "1", "contract": 1, "publisher": "p"},
        "about": {"name": "X"},
        "capabilities": {"threads": true, "edits": false, "files": {"max_bytes": 1}, "future_cap": true},
        "public_callbacks": ["actions"]
    }))?;
    m.validate()?;
    assert_eq!(
        m.enabled_capabilities(),
        vec!["files", "future_cap", "threads"]
    );
    Ok(())
}

#[test]
fn credentials_not_in_debug() -> R {
    let i: Integration = serde_json::from_value(json!({
        "id": Uuid::nil(), "org_id": Uuid::nil(), "tenant_ref": "t", "tenant_label": "T",
        "credentials": {"token": "hunter2"}, "status": "active"
    }))?;
    assert!(!format!("{i:?}").contains("hunter2"));
    Ok(())
}

/// (RFE-024, C-360/C-361) A claimed `presence.deprovision` carries `credentials`; the payload
/// is the self-contained shape; the credentials never show in `Debug`.
#[test]
fn deprovision_operation_carries_credentials_and_hides_them_in_debug() -> R {
    let pid = Uuid::now_v7();
    let op: Operation = serde_json::from_value(json!({
        "op_id": Uuid::now_v7(), "kind": "presence.deprovision", "presence_id": pid,
        "payload": {
            "presence_id": pid, "reason": "org_deleted", "platform_user_ref": "bot1",
            "handle": null, "tenant_ref": "t", "tenant_label": "T",
            "config": {"server_url": "https://mm.example"}
        },
        "credentials": {"admin_token": "hunter2"}
    }))?;
    assert_eq!(op.integration_id, None);
    assert_eq!(op.credentials, Some(json!({"admin_token": "hunter2"})));
    assert!(!format!("{op:?}").contains("hunter2"));
    let OpPayload::PresenceDeprovision(p) = op.parse()? else {
        panic!("not a deprovision payload");
    };
    assert_eq!(p.reason, DeprovisionReason::OrgDeleted);
    assert_eq!(p.handle, None);
    assert_eq!(p.platform_user_ref, "bot1");
    // Every other op omits the field on the wire.
    let plain: Operation = serde_json::from_value(json!({
        "op_id": Uuid::now_v7(), "kind": "message.post", "payload": {}
    }))?;
    assert_eq!(plain.credentials, None);
    assert!(serde_json::to_value(&plain)?.get("credentials").is_none());
    // The payload refuses a reason the contract does not list.
    assert!(
        serde_json::from_value::<PresenceDeprovisionOp>(json!({
            "presence_id": pid, "reason": "bored", "platform_user_ref": "b",
            "tenant_ref": "t", "tenant_label": "T", "config": {}
        }))
        .is_err()
    );
    Ok(())
}
