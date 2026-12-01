//! The connector conformance scenarios (docs/13 §7, TEST-015).
//!
//! Each test starts its own fake core + connector under test (the in-process
//! fake connector, or the binary in `CONFORMANCE_CONNECTOR_BIN`), plays the
//! core's side by enqueueing operations, plays the platform's side through the
//! [`PlatformDriver`], and asserts on what crossed the wire and what the
//! platform shows. `Harness::finish` fails the test if the fake core saw any
//! protocol violation (bad body, missing header, foreign replica, …).

// Test helpers outside `#[test]` fns assert by panicking.
#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use std::time::Duration;

use aurora_channels::{
    Block, ButtonItem, ButtonStyle, Card, Content, Field, Narration, NarrationStatus,
    NarrationStep, NarrationStepStatus,
};
use aurora_conformance_connector::driver::*;
use aurora_conformance_connector::fake_core::eventually;
use aurora_conformance_connector::gitlab_driver;
use aurora_conformance_connector::jira_driver;
use aurora_conformance_connector::mattermost_driver;
use aurora_conformance_connector::target::{BOT_REF, Harness, StartOptions};
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use uuid::Uuid;

type R = anyhow::Result<()>;

const T: Duration = Duration::from_secs(20);

// ------------------------------------------------------------- helpers

fn posted(ev: &InboundEvent) -> MessagePosted {
    match ev.parse() {
        Ok(EventPayload::MessagePosted(m)) => m,
        other => panic!("expected message.posted, got {other:?}"),
    }
}

fn ok_data(r: &OpResult) -> Value {
    assert_eq!(
        r.outcome,
        Outcome::Ok,
        "op {} failed: {:?}",
        r.op_id,
        r.error
    );
    r.data.clone().unwrap_or(Value::Null)
}

fn err_code(r: &OpResult) -> ErrorCode {
    assert_eq!(r.outcome, Outcome::Error, "op {} succeeded", r.op_id);
    r.error
        .clone()
        .expect("error outcome carries an error")
        .code
}

fn text(t: &str) -> Content {
    // Raw struct literal: tests hand the connector text exactly as given
    // (the constructors would sanitize what a scenario wants to be hostile).
    Content {
        text: Some(t.to_owned()),
        card: None,
        narration: None,
    }
}

fn narration(status: NarrationStatus, steps: Vec<NarrationStep>, collapsed: bool) -> Content {
    Content::narration(Narration {
        turn_id: Uuid::nil().to_string(),
        status,
        earlier: 0,
        collapsed,
        step_count: collapsed.then_some(steps.len() as u32),
        failed_count: collapsed.then_some(0),
        elapsed_ms: collapsed.then_some(3_000),
        steps: if collapsed { Vec::new() } else { steps },
    })
}

fn space_target(space: &str, thread: Option<&str>) -> Value {
    match thread {
        Some(t) => json!({"space_ref": space, "thread_ref": t}),
        None => json!({"space_ref": space}),
    }
}

impl Ctx {
    /// Queues a `message.post` (op_marker = op id) and waits for its result.
    async fn post(&self, target: Value, content: &Content) -> anyhow::Result<(Uuid, OpResult)> {
        self.post_with(target, content, json!({})).await
    }

    async fn post_with(
        &self,
        target: Value,
        content: &Content,
        extra: Value,
    ) -> anyhow::Result<(Uuid, OpResult)> {
        let id = Uuid::now_v7();
        let mut payload = json!({
            "target": target, "sender": "shared",
            "content": serde_json::to_value(content)?, "op_marker": id.to_string(),
        });
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            payload[k] = v;
        }
        self.0
            .core
            .enqueue_with_id(id, "message.post", Some(self.0.integration), payload);
        let r = self
            .0
            .core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result for message.post {id}"))?;
        Ok((id, r))
    }

    /// Queues an op that acts with a person's token (P4-UTOK): the token travels as
    /// `Operation.user_credential`, never in the payload.
    async fn op_as_person(
        &self,
        kind: &str,
        payload: Value,
        token: &str,
    ) -> anyhow::Result<(Uuid, OpResult)> {
        let id = Uuid::now_v7();
        self.0.core.enqueue_with_user_credential(
            id,
            kind,
            Some(self.0.integration),
            payload,
            token,
        );
        let r = self
            .0
            .core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result for {kind} {id}"))?;
        Ok((id, r))
    }

    async fn op(&self, kind: &str, payload: Value) -> anyhow::Result<OpResult> {
        let id = self.0.core.enqueue(kind, Some(self.0.integration), payload);
        self.0
            .core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result for {kind} {id}"))
    }

    async fn event(&self, pred: impl Fn(&InboundEvent) -> bool) -> anyhow::Result<InboundEvent> {
        self.0
            .core
            .wait_event(T, pred)
            .await
            .ok_or_else(|| anyhow::anyhow!("expected event never reached the core inbox"))
    }

    async fn event_of(&self, kind: EventKind) -> anyhow::Result<InboundEvent> {
        self.event(move |e| e.kind == kind).await
    }

    async fn message_event(&self, message_ref: &str) -> anyhow::Result<MessagePosted> {
        let m = message_ref.to_owned();
        let ev = self
            .event(move |e| e.kind == EventKind::MessagePosted && posted(e).message_ref == m)
            .await?;
        assert_eq!(ev.integration_id, self.0.integration);
        Ok(posted(&ev))
    }

    async fn find_post(&self, message_ref: &str) -> anyhow::Result<Post> {
        self.0
            .driver
            .posts(None)
            .await?
            .into_iter()
            .find(|p| p.message_ref == message_ref)
            .ok_or_else(|| anyhow::anyhow!("platform has no post {message_ref}"))
    }
}

/// A started harness plus convenience methods.
struct Ctx(Harness);

async fn ctx(opts: StartOptions) -> anyhow::Result<Ctx> {
    let c = Ctx(Harness::ready(opts).await?);
    c.0.driver
        .add_user(UserSpec::person("U1", Some("alice@example.com"), true))
        .await?;
    c.0.driver
        .add_space(SpaceSpec {
            reference: "C1".into(),
            kind: "channel".into(),
            label: "general".into(),
        })
        .await?;
    Ok(c)
}

fn msg(author: &str, space: Option<&str>, text: &str) -> MessageSpec {
    MessageSpec {
        author: author.into(),
        space: space.map(Into::into),
        text: text.into(),
        ..Default::default()
    }
}

// ------------------------------------------ 25. an instance integration (C-1221)

/// (docs/13 §7) An integration whose `org_id` is the nil UUID and whose `scope` is `instance`
/// is served exactly as an organization's: the same scenario bodies pass against it (sockets,
/// events, operations, dedicated bots, and the tracker's credential write-back).
#[tokio::test]
async fn s25_an_instance_integration_is_served_like_an_organizations() -> R {
    let instance = || StartOptions {
        instance: true,
        ..StartOptions::default()
    };
    dm_round_trip(instance()).await?;
    channel_mention_then_thread_follow_up(instance()).await?;
    file_in_and_out(instance()).await?;
    approval_card_click_and_settle(instance()).await?;
    credential_dies(instance()).await?;
    redelivered_event_is_processed_once(instance()).await?;
    reclaimed_post_is_not_duplicated(instance()).await?;
    dedicated_presence_lifecycle(instance()).await?;
    rotation_report_and_doorbell(On::Fake, true).await
}

// --------------------------------------------------- 1. register/approve

#[tokio::test]
async fn s01_register_then_approve() -> R {
    let h = Harness::start_fake(StartOptions::default()).await?;

    // Registered with a contract-1 manifest; first registration needs approval.
    let regs = h.core.registrations();
    assert_eq!(regs.len(), 1);
    let m = &regs[0].manifest;
    assert_eq!(m.package.contract, 1);
    assert!(!m.package.id.is_empty());
    assert!(!m.enabled_capabilities().is_empty());
    assert_eq!(h.core.status(), ConnectorStatus::PendingApproval);

    // Until approved nothing is served and nothing is claimable.
    assert!(
        h.driver
            .wait_ready(Duration::from_millis(700))
            .await
            .is_err(),
        "integration served before approval"
    );
    let early = h
        .core
        .enqueue("spaces.list", Some(h.integration), json!({"limit": 5}));
    assert!(
        h.core
            .wait_claims(early, 1, Duration::from_millis(700))
            .await
            .is_none(),
        "op claimed before approval"
    );

    // Approved: the integration is served and the queued op is executed.
    h.approve_and_wait().await?;
    let r = h
        .core
        .wait_result(early, T)
        .await
        .expect("op executed after approval");
    ok_data(&r);

    // Clean shutdown retires (releases owned integrations).
    let core = h.finish().await?;
    assert!(core.retired(), "connector did not call /retire on shutdown");
    Ok(())
}

// ------------------------------------------------------- 2. DM round trip

#[tokio::test]
async fn s02_dm_round_trip() -> R {
    dm_round_trip(StartOptions::default()).await
}

async fn dm_round_trip(opts: StartOptions) -> R {
    let c = ctx(opts).await?;
    let d = c.0.driver.post_message(msg("U1", None, "hello")).await?;
    assert_eq!(d.ack, Ack::Accepted);

    let m = c.message_event(&d.message_ref).await?;
    assert_eq!(m.space.kind, SpaceKind::Dm);
    assert_eq!(m.text, "hello");
    assert_eq!(m.author.reference, "U1");
    assert_eq!(m.author.kind, AuthorKind::Person);
    assert_eq!(m.author.email.as_deref(), Some("alice@example.com"));
    // A platform that does not show other users' verification flag reports none
    // (never a guess); the core then only uses the email as a sign-in hint.
    let q = c.0.driver.quirks();
    assert_eq!(
        m.author.email_verified,
        q.email_verified_visible.then_some(true)
    );
    assert_eq!(m.addressed_bot_ref, BOT_REF);
    assert_eq!(m.thread_ref, None);

    // Receipt, then the answer back through the same door.
    let r = c
        .op(
            "reaction.add",
            json!({"space_ref": m.space.reference, "message_ref": d.message_ref,
                   "sender": "shared", "emoji": "eyes"}),
        )
        .await?;
    ok_data(&r);
    let (id, r) = c
        .post(space_target(&m.space.reference, None), &text("hi Alice"))
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let answer = c.find_post(&res.message_ref).await?;
    assert_eq!(answer.space_ref, m.space.reference);
    assert_eq!(answer.text, "hi Alice");
    assert_eq!(answer.op_marker.as_deref(), Some(id.to_string().as_str()));
    let user_msg = c.find_post(&d.message_ref).await?;
    assert!(
        user_msg.reactions.iter().any(|(e, _)| e == "eyes"),
        "receipt reaction missing: {:?}",
        user_msg.reactions
    );
    c.0.finish().await?;
    Ok(())
}

// ------------------------------- 3. channel mention, then thread follow-up

#[tokio::test]
async fn s03_channel_mention_then_thread_follow_up() -> R {
    channel_mention_then_thread_follow_up(StartOptions::default()).await
}

async fn channel_mention_then_thread_follow_up(opts: StartOptions) -> R {
    let c = ctx(opts).await?;
    let d =
        c.0.driver
            .post_message(msg("U1", Some("C1"), "hey <@bot:B1> summarize this"))
            .await?;
    assert_eq!(d.ack, Ack::Accepted);
    let m = c.message_event(&d.message_ref).await?;
    assert_eq!(m.space.kind, SpaceKind::Channel);
    assert!(m.bot_mentioned);
    assert!(
        m.mentions
            .iter()
            .any(|x| x.kind == MentionKind::Bot && x.reference == BOT_REF)
    );
    assert_eq!(m.addressed_bot_ref, BOT_REF);
    // (C-1146) `handle` is optional; a connector that sends one sends a valid one.
    for x in m.mentions.iter().filter_map(|x| x.handle.as_deref()) {
        assert!(
            aurora_channels::content::valid_mention_handle(x),
            "invalid mention handle {x:?}"
        );
    }
    assert_eq!(m.thread_ref, None, "top-level message has no thread yet");

    // The core answers in the thread rooted at the mention.
    let (_, r) = c
        .post(space_target("C1", Some(&d.message_ref)), &text("Summary…"))
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    assert_eq!(res.thread_ref, d.message_ref);
    assert_eq!(
        c.find_post(&res.message_ref).await?.thread_ref,
        d.message_ref
    );

    // Follow-up inside the thread, without a mention.
    let f =
        c.0.driver
            .post_message(MessageSpec {
                thread_ref: Some(d.message_ref.clone()),
                ..msg("U1", Some("C1"), "and the second part?")
            })
            .await?;
    assert_eq!(f.ack, Ack::Accepted);
    let fm = c.message_event(&f.message_ref).await?;
    assert_eq!(fm.thread_ref.as_deref(), Some(d.message_ref.as_str()));
    assert!(!fm.bot_mentioned);
    let (_, r) = c
        .post(
            space_target("C1", fm.thread_ref.as_deref()),
            &text("Second part…"),
        )
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    assert_eq!(res.thread_ref, d.message_ref, "reply stays in the thread");

    // A top-level post in a channel roots a new thread at itself.
    let (_, r) = c.post(space_target("C1", None), &text("proactive")).await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    assert_eq!(res.thread_ref, res.message_ref);
    c.0.finish().await?;
    Ok(())
}

// -------------------------------------------- 4. bot added -> binding card

#[tokio::test]
async fn s04_bot_added_emits_event_and_renders_binding_card() -> R {
    let c = ctx(StartOptions::default()).await?;
    assert_eq!(
        c.0.driver.bot_added("C1", BOT_REF, "U1").await?,
        Ack::Accepted
    );
    // The event of *this* add: a platform may also report the bot's earlier membership
    // (it was put in the channel when the scenario created it).
    let ev = c
        .event(|e| {
            matches!(e.parse(), Ok(EventPayload::BotAdded(b)) if b.actor_ref.as_deref() == Some("U1"))
        })
        .await?;
    let EventPayload::BotAdded(b) = ev.parse()? else {
        panic!("not bot.added")
    };
    assert_eq!(b.space.reference, "C1");
    assert_eq!(b.space.kind, SpaceKind::Channel);
    assert_eq!(b.bot_ref, BOT_REF);
    assert_eq!(b.actor_ref.as_deref(), Some("U1"));

    // The core DMs the adder a binding.choose select (opaque token).
    let token = "v1.eyJqdGkiOiJiLTEifQ==.c2ln_-+/AAAA==";
    let card = Card::new(vec![
        Block::header("Choose an agent for #general"),
        Block::select(
            "Pick an agent",
            [
                ("Research".to_owned(), "agent-1".to_owned()),
                ("Ops".to_owned(), "agent-2".to_owned()),
            ],
            token.into(),
        )?,
    ])?;
    let (_, r) = c
        .post(json!({"user_ref": "U1"}), &Content::card(card))
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    let sel = c.0.driver.select(&post).expect("select menu rendered");
    assert_eq!(sel.token, token, "token must reach the platform unchanged");
    assert_eq!(
        sel.options,
        vec![
            ("Research".to_owned(), "agent-1".to_owned()),
            ("Ops".to_owned(), "agent-2".to_owned())
        ]
    );

    // The pick comes back as action.invoked with the same token and the value.
    let ack =
        c.0.driver
            .click(Click {
                clicker: "U1".into(),
                token: sel.token.clone(),
                value: Some("agent-1".into()),
                space_ref: Some(post.space_ref.clone()),
                message_ref: Some(post.message_ref.clone()),
            })
            .await?;
    assert_eq!(ack, Ack::Accepted);
    let ev = c.event_of(EventKind::ActionInvoked).await?;
    let EventPayload::ActionInvoked(a) = ev.parse()? else {
        panic!("not action.invoked")
    };
    assert_eq!(a.token, token);
    assert_eq!(a.value.as_deref(), Some("agent-1"));
    assert_eq!(a.clicker_ref, "U1");

    // The binding is made by the core; the bot then announces itself.
    let (_, r) = c
        .post(space_target("C1", None), &text("Research is now here."))
        .await?;
    ok_data(&r);
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------------------ 5. unlinked user -> link

#[tokio::test]
async fn s05_unlinked_user_gets_a_link_privately() -> R {
    let c = ctx(StartOptions::default()).await?;
    // No email at all: the core cannot auto-link, it must send a sign-in link.
    c.0.driver
        .add_user(UserSpec::person("U2", None, false))
        .await?;
    let d = c.0.driver.post_message(msg("U2", None, "hi")).await?;
    assert_eq!(d.ack, Ack::Accepted);
    let m = c.message_event(&d.message_ref).await?;
    assert_eq!(m.author.reference, "U2");
    let q = c.0.driver.quirks();
    if q.users_without_email {
        assert_eq!(m.author.email, None);
    }
    assert_eq!(m.author.email_verified, None);

    // The connector asks the core for a sign-in link for that person (on platforms
    // with a person-initiated "link my account" action).
    let url = if q.link_start_action {
        let url = c.0.driver.request_link("U2").await?;
        let calls = c.0.core.link_starts();
        assert_eq!(calls.len(), 1, "link-start must be called once");
        assert_eq!(calls[0].integration_id, c.0.integration);
        assert_eq!(calls[0].platform_user_ref, "U2");
        assert!(url.contains("aui_"), "{url}");
        url
    } else {
        "https://aurora.example/link/channel?token=aui_0123456789abcdef".to_owned()
    };

    // The core delivers it privately: ephemeral where possible.
    let caps = c.0.driver.capabilities().await?;
    assert!(caps.iter().any(|x| x == "ephemeral"));
    let (_, r) = c
        .post_with(
            space_target(&m.space.reference, None),
            &text(&format!("Sign in to link your account: {url}")),
            json!({"ephemeral_to": "U2"}),
        )
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert_eq!(post.ephemeral_to.as_deref(), Some("U2"));
    assert!(post.text.contains(&url));
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------------------------- 6. files in/out

#[tokio::test]
async fn s06_file_in_and_out() -> R {
    file_in_and_out(StartOptions::default()).await
}

async fn file_in_and_out(opts: StartOptions) -> R {
    let c = ctx(opts).await?;

    // ---- in: message with a file -> file.fetch -> PUT /files/{op_id}
    c.0.driver
        .host_file(FileSpec {
            reference: "F1".into(),
            name: "notes.txt".into(),
            content_type: "text/plain".into(),
            content: "hello file".into(),
        })
        .await?;
    let d =
        c.0.driver
            .post_message(MessageSpec {
                files: vec![("F1".into(), "notes.txt".into(), 10, "text/plain".into())],
                ..msg("U1", None, "see attached")
            })
            .await?;
    assert_eq!(d.ack, Ack::Accepted);
    let m = c.message_event(&d.message_ref).await?;
    assert_eq!(m.files.len(), 1);
    assert_eq!(m.files[0].reference, "F1");
    assert_eq!(m.files[0].name, "notes.txt");

    let op = c.0.core.enqueue(
        "file.fetch",
        Some(c.0.integration),
        json!({"file_ref": "F1", "max_bytes": 1024}),
    );
    let r =
        c.0.core
            .wait_result(op, T)
            .await
            .expect("file.fetch result");
    let res: FileFetchResult = serde_json::from_value(ok_data(&r))?;
    assert!(res.upload_url_used);
    let ups = c.0.core.uploads();
    assert_eq!(ups.len(), 1);
    assert_eq!(ups[0].op_id, Some(op));
    assert_eq!(ups[0].attachment_id, res.attachment_id);
    assert_eq!(ups[0].filename, "notes.txt");
    assert!(ups[0].content_type.starts_with("text/plain"));
    assert_eq!(ups[0].bytes, b"hello file");

    // Over max_bytes: refused, nothing uploaded. Unknown file: not_found.
    c.0.driver
        .host_file(FileSpec {
            reference: "F2".into(),
            name: "big.txt".into(),
            content_type: "text/plain".into(),
            content: "x".repeat(2000),
        })
        .await?;
    let r = c
        .op("file.fetch", json!({"file_ref": "F2", "max_bytes": 100}))
        .await?;
    assert_eq!(err_code(&r), ErrorCode::TooLarge);
    let r = c
        .op("file.fetch", json!({"file_ref": "nope", "max_bytes": 100}))
        .await?;
    assert_eq!(err_code(&r), ErrorCode::NotFound);
    assert_eq!(c.0.core.uploads().len(), 1, "no upload for refused fetches");

    // ---- out: message.post with files -> GET /files/{attachment_id}
    let att =
        c.0.core
            .add_attachment("report.txt", "text/plain", b"outbound bytes");
    let (_, r) = c
        .post_with(
            space_target("C1", None),
            &text("report attached"),
            json!({"files": [{
                "attachment_id": att, "name": "report.txt",
                "download_url": format!("{}/v1/connector/files/{att}", c.0.core.url()),
            }]}),
        )
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert_eq!(post.files, vec!["report.txt".to_owned()]);
    assert_eq!(
        c.0.driver
            .attachment(&res.message_ref, "report.txt")
            .await?
            .as_deref(),
        Some(&b"outbound bytes"[..])
    );

    // An attachment the core does not know: the download 404s -> not_found.
    let ghost = Uuid::now_v7();
    let (_, r) = c
        .post_with(
            space_target("C1", None),
            &text("ghost"),
            json!({"files": [{
                "attachment_id": ghost, "name": "ghost.txt",
                "download_url": format!("{}/v1/connector/files/{ghost}", c.0.core.url()),
            }]}),
        )
        .await?;
    assert_eq!(err_code(&r), ErrorCode::NotFound);
    c.0.finish().await?;
    Ok(())
}

// ---------------------------------- 7. approval card -> click -> settle

#[tokio::test]
async fn s07_approval_card_click_and_settle() -> R {
    approval_card_click_and_settle(StartOptions::default()).await
}

async fn approval_card_click_and_settle(opts: StartOptions) -> R {
    let c = ctx(opts).await?;
    let dm =
        c.0.driver
            .post_message(msg("U1", None, "run the report"))
            .await?;
    let m = c.message_event(&dm.message_ref).await?;
    let space = m.space.reference;

    let approve = "v1.eyJraW5kIjoiYXBwcm92YWwuZGVjaWRlIn0.QVBQUk9WRS_-==";
    let deny = "v1.eyJraW5kIjoiYXBwcm92YWwuZGVjaWRlIn0.REVOWQ==";
    let card = Card::new(vec![
        Block::header("Approval needed"),
        Block::fields([("Agent", "Research"), ("Action", "send email")])?,
        Block::buttons(vec![
            ButtonItem::new("Approve", ButtonStyle::Primary, approve.into()),
            ButtonItem::new("Deny", ButtonStyle::Danger, deny.into()),
        ])?,
    ])?;
    let (_, r) = c
        .post(space_target(&space, None), &Content::card(card))
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    let buttons = c.0.driver.buttons(&post);
    assert_eq!(
        buttons.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
        ["Approve", "Deny"]
    );
    assert_eq!(buttons[0].token, approve);
    assert_eq!(buttons[1].token, deny);

    // Click Approve: action.invoked carries the opaque token unchanged.
    let ack =
        c.0.driver
            .click(Click {
                clicker: "U1".into(),
                token: buttons[0].token.clone(),
                value: None,
                space_ref: Some(space.clone()),
                message_ref: Some(res.message_ref.clone()),
            })
            .await?;
    assert_eq!(ack, Ack::Accepted);
    let ev = c.event_of(EventKind::ActionInvoked).await?;
    let EventPayload::ActionInvoked(a) = ev.parse()? else {
        panic!("not action.invoked")
    };
    assert_eq!(a.token, approve);
    assert_eq!(a.clicker_ref, "U1");
    assert_eq!(a.message_ref.as_deref(), Some(res.message_ref.as_str()));
    assert_eq!(a.space_ref.as_deref(), Some(space.as_str()));

    // Settle the card in place: no buttons left, outcome visible.
    let settled = Card::new(vec![
        Block::header("Approved"),
        Block::context("Approved by U1"),
    ])?;
    let r = c
        .op(
            "message.update",
            json!({"space_ref": space, "message_ref": res.message_ref,
                   "sender": "shared", "content": Content::card(settled)}),
        )
        .await?;
    ok_data(&r);
    let post = c.find_post(&res.message_ref).await?;
    assert!(
        c.0.driver.buttons(&post).is_empty(),
        "settled card kept its buttons"
    );
    assert!(
        serde_json::to_string(&post.card)?.contains("Approved by U1"),
        "{:?}",
        post.card
    );
    c.0.finish().await?;
    Ok(())
}

// --------------------------------------------- 8. credential dies

#[tokio::test]
async fn s08_credential_dies() -> R {
    credential_dies(StartOptions::default()).await
}

async fn credential_dies(opts: StartOptions) -> R {
    let c = ctx(opts).await?;

    if c.0.driver.quirks().dedicated_presences {
        // (a) the platform tells the connector a bot is gone -> presence.removed.
        let pid = Uuid::now_v7();
        let ack =
            c.0.driver
                .presence_removed("B2", Some(pid), "token_revoked")
                .await?;
        assert_eq!(ack, Ack::Accepted);
        let ev = c.event_of(EventKind::PresenceRemoved).await?;
        let EventPayload::PresenceRemoved(p) = ev.parse()? else {
            panic!("not presence.removed")
        };
        assert_eq!(p.presence_id, Some(pid));
        assert_eq!(p.bot_ref, "B2");
        assert_eq!(p.reason, PresenceRemovedReason::TokenRevoked);
    }

    // (b) the platform rejects the credentials -> ops answer credential_dead
    // (a definitive error, reported once; never a silent drop or a hang).
    c.0.driver.inject(Failure::DeadCredentials).await?;
    let (id, r) = c
        .post(space_target("C1", None), &text("never delivered"))
        .await?;
    assert_eq!(err_code(&r), ErrorCode::CredentialDead);
    assert!(
        c.0.driver
            .posts(Some("C1"))
            .await?
            .iter()
            .all(|p| p.op_marker.as_deref() != Some(id.to_string().as_str())),
        "post must not take effect with dead credentials"
    );
    let r = c.op("user.lookup", json!({"user_ref": "U1"})).await?;
    assert_eq!(err_code(&r), ErrorCode::CredentialDead);
    assert_eq!(
        c.0.core.results().iter().filter(|r| r.op_id == id).count(),
        1
    );
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------ 9. a redelivered event is processed once

#[tokio::test]
async fn s09_redelivered_event_is_processed_once() -> R {
    redelivered_event_is_processed_once(StartOptions::default()).await
}

async fn redelivered_event_is_processed_once(opts: StartOptions) -> R {
    let c = ctx(opts).await?;

    // Same platform event id twice (and the same message): the core reports a
    // duplicate the second time; the inbox holds it once.
    let spec = MessageSpec {
        event_id: Some("platform-evt-1".into()),
        message_ref: Some("pm-1".into()),
        ..msg("U1", None, "once please")
    };
    let first = c.0.driver.post_message(spec.clone()).await?;
    let second = c.0.driver.post_message(spec).await?;
    assert_eq!(first.ack, Ack::Accepted);
    assert_eq!(second.ack, Ack::Duplicate);
    assert_eq!(
        c.0.core
            .events()
            .iter()
            .filter(|e| e.event_id == "platform-evt-1")
            .count(),
        1
    );
    assert_eq!(c.0.core.duplicates(), vec!["platform-evt-1".to_owned()]);

    // The platform is acked only after the core accepted: while the core holds
    // its answer, the platform-side delivery stays pending.
    c.0.core.hold_events(true);
    let driver = c.0.driver.clone();
    let pending = tokio::spawn(async move {
        driver
            .post_message(MessageSpec {
                event_id: Some("platform-evt-2".into()),
                ..msg("U1", None, "held")
            })
            .await
    });
    let arrived = eventually(T, || (c.0.core.event_posts() >= 3).then_some(())).await;
    assert!(arrived.is_some(), "event never reached the core");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !pending.is_finished(),
        "platform acked before the core accepted"
    );
    assert!(
        c.0.core
            .events()
            .iter()
            .all(|e| e.event_id != "platform-evt-2")
    );
    c.0.core.hold_events(false);
    let d = tokio::time::timeout(T, pending).await???;
    assert_eq!(d.ack, Ack::Accepted);

    // A core outage: the same event id is retried until accepted, never lost
    // and never doubled.
    c.0.core.fail_next_event_posts(1);
    let before = c.0.core.event_posts();
    let d =
        c.0.driver
            .post_message(MessageSpec {
                event_id: Some("platform-evt-3".into()),
                ..msg("U1", None, "after outage")
            })
            .await?;
    assert_eq!(d.ack, Ack::Accepted);
    assert!(c.0.core.event_posts() >= before + 2, "no retry after 503");
    assert_eq!(
        c.0.core
            .events()
            .iter()
            .filter(|e| e.event_id == "platform-evt-3")
            .count(),
        1
    );
    assert_eq!(c.0.core.duplicates().len(), 1, "no spurious duplicates");
    c.0.finish().await?;
    Ok(())
}

// --------------------------------------- 10. a re-claimed post is not duplicated

#[tokio::test]
async fn s10_reclaimed_post_is_not_duplicated() -> R {
    reclaimed_post_is_not_duplicated(StartOptions::default()).await
}

async fn reclaimed_post_is_not_duplicated(opts: StartOptions) -> R {
    let c = ctx(opts).await?;
    // The post takes effect on the platform but its result never leaves.
    c.0.driver.inject(Failure::LoseResults(1)).await?;
    let id = Uuid::now_v7();
    c.0.core.enqueue_with_id(
        id,
        "message.post",
        Some(c.0.integration),
        json!({"target": {"space_ref": "C1"}, "sender": "shared",
               "content": text("exactly once"), "op_marker": id.to_string()}),
    );
    let claims = c.0.core.wait_claims(id, 1, T).await.expect("first claim");
    assert!(!claims[0].maybe_sent);
    let marker = id.to_string();
    // Wait until the effect is visible on the platform.
    let mut landed = None;
    for _ in 0..200 {
        landed =
            c.0.driver
                .posts(Some("C1"))
                .await?
                .into_iter()
                .find(|p| p.op_marker.as_deref() == Some(marker.as_str()));
        if landed.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let landed = landed.expect("the lost-result post must still take effect");
    assert!(
        c.0.core.results().iter().all(|r| r.op_id != id),
        "result was supposed to be lost"
    );

    // The lease lapses: the core hands the op out again with maybe_sent.
    assert!(c.0.core.expire_lease(id));
    let claims = c.0.core.wait_claims(id, 2, T).await.expect("re-claim");
    assert!(claims[1].maybe_sent, "re-claim must carry maybe_sent");
    assert_eq!(claims[1].attempt, 2);
    let r =
        c.0.core
            .wait_result(id, T)
            .await
            .expect("result after re-claim");
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    assert_eq!(
        res.message_ref, landed.message_ref,
        "must report the first post"
    );

    let with_marker: Vec<Post> =
        c.0.driver
            .posts(Some("C1"))
            .await?
            .into_iter()
            .filter(|p| p.op_marker.as_deref() == Some(marker.as_str()))
            .collect();
    assert_eq!(with_marker.len(), 1, "post duplicated: {with_marker:?}");
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------------- 11. broadcast mention defused

#[tokio::test]
async fn s11_broadcast_mentions_are_defused() -> R {
    let c = ctx(StartOptions::default()).await?;
    let hostile = "ping @channel, @all and @here now, thanks <@user:U1>";

    // In message text.
    let (_, r) = c.post(space_target("C1", None), &text(hostile)).await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert_eq!(
        c.0.driver.live_broadcasts(&post),
        Vec::<String>::new(),
        "text reached the platform with live broadcasts: {:?}",
        post.text
    );
    assert!(
        post.text.contains("channel"),
        "defusing must keep the words"
    );

    // In card text, fields and button labels.
    let card = Card {
        blocks: vec![
            Block::Header {
                text: "@channel header".into(),
            },
            Block::Text {
                text: hostile.into(),
            },
            Block::Fields {
                pairs: vec![Field {
                    label: "@all".into(),
                    value: "@here".into(),
                }],
            },
            Block::Context {
                text: "@everyone? @channel".into(),
            },
            Block::Buttons {
                items: vec![ButtonItem {
                    label: "@here".into(),
                    style: ButtonStyle::Default,
                    token: "t-1".into(),
                }],
            },
        ],
    };
    let (_, r) = c
        .post(space_target("C1", None), &Content::card(card))
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert_eq!(
        c.0.driver.live_broadcasts(&post),
        Vec::<String>::new(),
        "card reached the platform with live broadcasts: {:?}",
        post.card
    );

    // Positive control: the core's own `<@here>` token is the only way to a
    // live broadcast (it only emits it when explicitly intended).
    let (_, r) = c
        .post(space_target("C1", None), &text("deploy done <@here>"))
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert_eq!(c.0.driver.live_broadcasts(&post), vec!["@here".to_owned()]);
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------------------ 12. capability fallbacks

#[tokio::test]
async fn s12_capabilities_declared_are_honoured() -> R {
    // A deliberately poor platform: no threads, buttons, menus, edits,
    // reactions, ephemeral, history, files or native status.
    let declared = vec!["commands".to_owned()];
    let c = ctx(StartOptions {
        capabilities: Some(declared.clone()),
        ..StartOptions::default()
    })
    .await?;

    // The manifest sent at register is exactly what the connector can do.
    let regs = c.0.core.registrations();
    let mut caps: Vec<String> = regs[0]
        .manifest
        .enabled_capabilities()
        .into_iter()
        .map(str::to_owned)
        .collect();
    caps.sort();
    assert_eq!(caps, declared);
    assert_eq!(c.0.driver.capabilities().await?, declared);

    // Ops needing an undeclared capability answer `unsupported` and have no effect.
    let (_, r) = c
        .post(space_target("C1", None), &text("plain post"))
        .await?;
    let plain: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    assert_eq!(
        plain.thread_ref, "",
        "without `threads` a space is one thread"
    );
    let posts_before = c.0.driver.posts(None).await?.len();
    let cases: Vec<(&str, Value)> = vec![
        (
            "message.update",
            json!({"space_ref": "C1", "message_ref": plain.message_ref,
                   "sender": "shared", "content": text("edited")}),
        ),
        (
            "reaction.add",
            json!({"space_ref": "C1", "message_ref": plain.message_ref,
                   "sender": "shared", "emoji": "eyes"}),
        ),
        (
            "status.set",
            json!({"space_ref": "C1", "sender": "shared", "text": "working"}),
        ),
        ("history.read", json!({"space_ref": "C1", "limit": 5})),
        ("file.fetch", json!({"file_ref": "F1", "max_bytes": 100})),
    ];
    for (kind, payload) in cases {
        let r = c.op(kind, payload).await?;
        assert_eq!(err_code(&r), ErrorCode::Unsupported, "{kind}");
    }
    let (_, r) = c
        .post_with(
            space_target("C1", None),
            &text("private"),
            json!({"ephemeral_to": "U1"}),
        )
        .await?;
    assert_eq!(err_code(&r), ErrorCode::Unsupported, "ephemeral post");
    let att = c.0.core.add_attachment("a.txt", "text/plain", b"a");
    let (_, r) = c
        .post_with(
            space_target("C1", None),
            &text("with file"),
            json!({"files": [{"attachment_id": att, "name": "a.txt",
                   "download_url": format!("{}/v1/connector/files/{att}", c.0.core.url())}]}),
        )
        .await?;
    assert_eq!(err_code(&r), ErrorCode::Unsupported, "post with files");
    // An operation kind the connector has never heard of.
    let r = c.op("frobnicate.widget", json!({})).await?;
    assert_eq!(err_code(&r), ErrorCode::Unsupported, "unknown kind");
    assert_eq!(
        c.0.driver.posts(None).await?.len(),
        posts_before,
        "unsupported ops must not take effect"
    );
    let unchanged = c.find_post(&plain.message_ref).await?;
    assert_eq!(unchanged.text, "plain post");
    assert!(unchanged.reactions.is_empty());

    // Interactive blocks the platform cannot render are not rendered as such.
    let card = Card::new(vec![
        Block::header("Approval needed"),
        Block::buttons(vec![ButtonItem::new(
            "Approve",
            ButtonStyle::Primary,
            "tok-a".into(),
        )])?,
        Block::select("Pick", [("One".to_owned(), "1".to_owned())], "tok-s".into())?,
    ])?;
    let (_, r) = c
        .post(space_target("C1", None), &Content::card(card))
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert!(
        c.0.driver.buttons(&post).is_empty(),
        "buttons rendered without `buttons`"
    );
    assert!(
        c.0.driver.select(&post).is_none(),
        "select rendered without `menus`"
    );
    c.0.finish().await?;
    Ok(())
}

// ------------------------------- 13. a dedicated presence's life (MM-002)

#[tokio::test]
async fn s13_dedicated_presence_lifecycle() -> R {
    dedicated_presence_lifecycle(StartOptions::default()).await
}

async fn dedicated_presence_lifecycle(opts: StartOptions) -> R {
    let c = ctx(opts).await?;
    if !c.0.driver.quirks().dedicated_presences {
        return c.0.finish().await.map(|_| ());
    }
    let handle = format!("scout{}", &Uuid::now_v7().simple().to_string()[20..28]);

    // Provision: a bot of its own for the agent.
    let r = c
        .op(
            "presence.provision",
            json!({"agent": {"handle": handle, "name": "Scout"}}),
        )
        .await?;
    let data = ok_data(&r);
    let res: PresenceProvisionResult = serde_json::from_value(data)?;
    assert!(!res.platform_user_ref.is_empty());
    assert!(res.handle.starts_with(&handle[..3]), "{}", res.handle);
    assert!(res.credentials.is_object());
    let profile = c.0.driver.bot_profile(&res.platform_user_ref).await?;
    if let Some(p) = &profile {
        assert_eq!(p.display_name, "Scout");
        assert_eq!(p.username, res.handle);
        assert!(p.active);
        assert!(!p.has_icon);
    }

    // The core stores the result and serves the presence at the next config poll.
    let pid = Uuid::now_v7();
    c.0.core.add_presence(Presence {
        id: pid,
        integration_id: c.0.integration,
        mode: PresenceMode::Dedicated,
        agent: AgentRef {
            id: Uuid::now_v7(),
            handle: handle.clone(),
            name: "Scout".into(),
            avatar_url: None,
        },
        platform_user_ref: Some(res.platform_user_ref.clone()),
        handle: Some(res.handle.clone()),
        credentials: Some(res.credentials.clone()),
        credentials_version: Some(1),
        status: "active".into(),
        status_reason: None,
        connection_id: None,
        setup: None,
        attached_at: None,
        origin: None,
    });
    let pop = |kind: &'static str, payload: Value| {
        let c = &c;
        async move {
            let id =
                c.0.core
                    .enqueue_for_presence(kind, Some(c.0.integration), pid, payload);
            c.0.core
                .wait_result(id, T)
                .await
                .ok_or_else(|| anyhow::anyhow!("no result for {kind}"))
        }
    };

    // Rename follows the agent.
    let r = pop(
        "presence.rename",
        json!({"presence_id": pid, "name": "Scout Prime"}),
    )
    .await?;
    ok_data(&r);
    if let Some(p) = c.0.driver.bot_profile(&res.platform_user_ref).await? {
        assert_eq!(p.display_name, "Scout Prime");
    }

    // Icon: set from the Aurora API's origin, refused from anywhere else, then reset.
    let url = format!("{}/test-assets/avatar.png", c.0.core.url());
    let r = pop(
        "presence.set_icon",
        json!({"presence_id": pid, "avatar_url": url}),
    )
    .await?;
    ok_data(&r);
    if let Some(p) = c.0.driver.bot_profile(&res.platform_user_ref).await? {
        assert!(p.has_icon, "icon was not set");
    }
    let r = pop(
        "presence.set_icon",
        json!({"presence_id": pid, "avatar_url": "http://evil.invalid/a.png"}),
    )
    .await?;
    if profile.is_some() {
        // The fake connector has no origin policy; a real connector must refuse.
        assert_eq!(err_code(&r), ErrorCode::Invalid);
    }

    // A person adds the bot to the channel (the dedicated bot's own socket sees it too).
    let ack =
        c.0.driver
            .bot_added("C1", &res.platform_user_ref, "U1")
            .await?;
    assert_eq!(ack, Ack::Accepted);

    // The bot speaks as itself.
    let id = Uuid::now_v7();
    c.0.core.enqueue_with_id(
        id,
        "message.post",
        Some(c.0.integration),
        json!({
            "target": space_target("C1", None), "sender": {"presence_id": pid},
            "content": serde_json::to_value(text("hello from scout"))?, "op_marker": id.to_string(),
        }),
    );
    let r =
        c.0.core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result for message.post"))?;
    let posted = ok_data(&r);
    let message_ref = posted["message_ref"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let post = c.find_post(&message_ref).await?;
    if profile.is_some() {
        assert_eq!(post.author_ref, res.platform_user_ref, "posted as the bot");
    }

    // Deprovision (RFE-024, self-contained): the bot is gone for good, and the connector acts
    // from the payload and `credentials` alone. The core serves neither the integration nor
    // the presence any more (their rows were deleted), and the op names no integration.
    let id = c.0.core.enqueue_deprovision(
        c.0.integration,
        pid,
        "agent_deleted",
        &res.platform_user_ref,
        Some(&res.handle),
    );
    c.0.core.remove_integration(c.0.integration);
    let r =
        c.0.core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result for presence.deprovision"))?;
    ok_data(&r);
    if let Some(p) = c.0.driver.bot_profile(&res.platform_user_ref).await? {
        assert!(!p.active, "bot still active after deprovision");
    }
    c.0.finish().await?;
    Ok(())
}

// ------------------------------- 14. self-contained deprovision errors (RFE-024)

#[tokio::test]
async fn s14_deprovision_error_codes_and_missing_credentials() -> R {
    let c = ctx(StartOptions::default()).await?;
    if !c.0.driver.quirks().dedicated_presences {
        return c.0.finish().await.map(|_| ());
    }
    let handle = format!("scout{}", &Uuid::now_v7().simple().to_string()[20..28]);
    let r = c
        .op(
            "presence.provision",
            json!({"agent": {"handle": handle, "name": "Scout"}}),
        )
        .await?;
    let res: PresenceProvisionResult = serde_json::from_value(ok_data(&r))?;
    let pid = Uuid::now_v7();

    // An op that arrives without credentials is refused, never executed without them.
    let id = c.0.core.enqueue_deprovision_without_credentials(
        c.0.integration,
        pid,
        "agent_deleted",
        &res.platform_user_ref,
    );
    let r =
        c.0.core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result without credentials"))?;
    assert_eq!(err_code(&r), ErrorCode::Forbidden);
    if let Some(p) = c.0.driver.bot_profile(&res.platform_user_ref).await? {
        assert!(p.active, "a deprovision without credentials acted anyway");
    }

    // A bot that does not exist (already removed by hand) is `not_found`: the core drops the op.
    let unknown = "a".repeat(26);
    let id =
        c.0.core
            .enqueue_deprovision(c.0.integration, pid, "detached", &unknown, None);
    let r =
        c.0.core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result for an unknown bot"))?;
    assert_eq!(err_code(&r), ErrorCode::NotFound);

    // The real one is still removable afterwards: nothing above had an effect on it.
    let id = c.0.core.enqueue_deprovision(
        c.0.integration,
        pid,
        "detached",
        &res.platform_user_ref,
        Some(&res.handle),
    );
    ok_data(
        &c.0.core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result for the deprovision"))?,
    );
    if let Some(p) = c.0.driver.bot_profile(&res.platform_user_ref).await? {
        assert!(!p.active, "bot still active after deprovision");
    }
    c.0.finish().await?;
    Ok(())
}

// ------------------------------- 15. validate probe mode (FIX-127, C-710)

#[tokio::test]
async fn s15_validate_probe_returns_choices_and_changes_nothing() -> R {
    let c = ctx(StartOptions::default()).await?;
    let before = c.0.driver.posts(None).await?.len();
    // The team is the field whose choices come from the probe: probe without it set.
    let mut payload =
        c.0.core
            .validate_payload(c.0.integration, true)
            .expect("the integration is served");
    let secrets: Vec<String> = payload["credentials"]
        .as_object()
        .map(|o| {
            o.values()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if let Some(cfg) = payload["config"].as_object_mut() {
        cfg.remove("team");
    }
    let r = c.op("credentials.validate", payload).await?;
    let data = ok_data(&r);
    let res: CredentialsValidateResult = serde_json::from_value(data.clone())?;
    let teams = res.choices.get("team").expect("probe returns team choices");
    assert!(!teams.is_empty(), "no choices: {data}");
    assert!(
        teams
            .iter()
            .all(|t| !t.value.is_empty() && !t.label.is_empty())
    );
    assert!(teams.len() <= 100 && res.warnings.len() <= 5);
    // Nothing of the credentials comes back.
    let text = data.to_string();
    for s in secrets.iter().filter(|s| !s.is_empty()) {
        assert!(
            !text.contains(s.as_str()),
            "the probe result echoes a credential"
        );
    }
    // A probe has no effect on the platform.
    assert_eq!(c.0.driver.posts(None).await?.len(), before);
    c.0.finish().await?;
    Ok(())
}

// ------------- 16/17. public callbacks refuse strangers (FIX-139, FIX-113)

/// Posts a card with one button in U1's DM with the bot; returns `(message_ref, token)`.
async fn button_card(c: &Ctx) -> anyhow::Result<(String, String)> {
    let dm =
        c.0.driver
            .post_message(msg("U1", None, "run the report"))
            .await?;
    let space = c.message_event(&dm.message_ref).await?.space.reference;
    let token = "v1.eyJraW5kIjoiYXBwcm92YWwuZGVjaWRlIn0.Rk9SR0VELVRFU1Q=";
    let card = Card::new(vec![
        Block::header("Approval needed"),
        Block::buttons(vec![ButtonItem::new(
            "Approve",
            ButtonStyle::Primary,
            token.into(),
        )])?,
    ])?;
    let (_, r) = c
        .post(space_target(&space, None), &Content::card(card))
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    Ok((res.message_ref, token.to_owned()))
}

/// Every forged call to a public callback is refused with 403 and nothing of it reaches the core:
/// a bad signature, an unknown integration, no clicker, no context; a slash command with a wrong
/// token, an unknown team or no token. A genuine click still works afterwards.
#[tokio::test]
async fn s16_forged_callbacks_are_refused_and_never_reach_the_core() -> R {
    let c = ctx(StartOptions::default()).await?;
    if !c.0.driver.quirks().public_callbacks {
        c.0.finish().await?;
        return Ok(());
    }
    let (message_ref, token) = button_card(&c).await?;
    let events_before = c.0.core.events().len();
    for f in [
        Forgery::ActionBadSignature,
        Forgery::ActionUnknownIntegration,
        Forgery::ActionNoClicker,
        Forgery::ActionNoContext,
        Forgery::CommandWrongToken,
        Forgery::CommandUnknownTeam,
        Forgery::CommandNoToken,
    ] {
        let status = c.0.driver.forge_callback(f, &message_ref, &token).await?;
        assert_eq!(status, 403, "{f:?} was not refused");
    }
    // The refusals are synchronous (the callback answers before it would emit), so by now any
    // leak would be in the core's inbox or on its way: a genuine click proves the path is alive
    // and, being the next event after it, shows nothing else slipped in before it.
    let ack =
        c.0.driver
            .click(Click {
                clicker: "U1".into(),
                token: token.clone(),
                value: None,
                space_ref: None,
                message_ref: Some(message_ref.clone()),
            })
            .await?;
    assert_eq!(ack, Ack::Accepted);
    c.event_of(EventKind::ActionInvoked).await?;
    let new: Vec<_> = c.0.core.events().into_iter().skip(events_before).collect();
    assert_eq!(
        new.iter()
            .filter(|e| matches!(e.kind, EventKind::ActionInvoked | EventKind::CommandInvoked))
            .count(),
        1,
        "a forged callback reached the core: {new:?}"
    );
    c.0.finish().await?;
    Ok(())
}

/// The clicker's identity rests on the platform server making the callback itself and never
/// delivering the action context (token and signature) to clients (docs/20 §Public callbacks):
/// a non-admin member fetching the post through the ordinary client API must not see it.
#[tokio::test]
async fn s17_members_never_see_the_action_context() -> R {
    let c = ctx(StartOptions::default()).await?;
    let (message_ref, token) = button_card(&c).await?;
    // `None`: the driver cannot tell (the fake platform has no client API).
    let seen =
        c.0.driver
            .member_sees_action_context(&message_ref, "U1", &token)
            .await?;
    assert_ne!(
        seen,
        Some(true),
        "a non-admin member's fetch carries the action context"
    );
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------- 18. formatted agent answers (FIX-142, D-227(c))

/// An agent's formatted answer reaches the platform with every construct the platform renders
/// natively **unchanged** (docs/13 §4.6): the connector converts only what the platform lacks.
/// The sample is what the core posts after `markdown_safe` (neutral text, no broadcast words; a URL
/// is a labelled link `[url](url)`, D-270: the platform's preview never fetches a bare URL).
#[tokio::test]
async fn s18_native_markdown_constructs_reach_the_platform_unchanged() -> R {
    let c = ctx(StartOptions::default()).await?;
    let md = "# Heading\n\n**Your meetings today:** `insufficient_scope` is _not_ ~~fixed~~ [docs](https://x.example/a)\n\n\
> quote\n>\n> - nested\n>   - deeper\n\n1. one\n2. two\n\n---\n\n\
| name | n |\n|:--|--:|\n| **a** | `1` |\n\n\
```rust\nfn main() {}\n```\n\n\
line one  \nline two [https://y.example](https://y.example) :tada:";
    let (_, r) = c.post(space_target("C1", None), &text(md)).await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert_eq!(
        post.text, md,
        "a native construct was altered on its way to the platform"
    );
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------- 19. the working status (FIX-158, D-319)

/// A turn that runs shows the working status ("is typing…") in its thread until `status.clear`;
/// the receipt reaction stays until the answer posts. Both ops are accepted by a platform that
/// declares `native_status`; one that can observe the status shows it set and then gone.
#[tokio::test]
async fn s19_working_status_shows_while_the_turn_runs_and_ends_with_the_answer() -> R {
    let c = ctx(StartOptions::default()).await?;
    let d = c.0.driver.post_message(msg("U1", None, "hello")).await?;
    let m = c.message_event(&d.message_ref).await?;
    let space = m.space.reference.clone();
    let r = c
        .op(
            "reaction.add",
            json!({"space_ref": space, "message_ref": d.message_ref,
                   "sender": "shared", "emoji": "eyes"}),
        )
        .await?;
    ok_data(&r);
    let status = json!({"space_ref": space, "sender": "shared", "text": "Working…"});
    ok_data(&c.op("status.set", status.clone()).await?);
    // Two sets are one indicator.
    ok_data(&c.op("status.set", status.clone()).await?);
    if let Some(shown) = c.0.driver.working(&space, "").await? {
        assert!(shown, "the working status is not shown after status.set");
    }
    // Still working: the receipt is there.
    let user_msg = c.find_post(&d.message_ref).await?;
    assert!(user_msg.reactions.iter().any(|(e, _)| e == "eyes"));
    ok_data(&c.op("status.clear", status).await?);
    let (_, r) = c
        .post(space_target(&space, None), &text("done working"))
        .await?;
    ok_data(&r);
    if let Some(shown) = c.0.driver.working(&space, "").await? {
        assert!(
            !shown,
            "the working status is still shown after status.clear"
        );
    }
    c.0.finish().await?;
    Ok(())
}

/// (P4-NARR, C-847..C-851) A narration card is created, updated in place and collapsed (never
/// deleted); a hostile step label pings nobody.
#[tokio::test]
async fn s20_narration_card_is_created_updated_and_collapsed() -> R {
    let c = ctx(StartOptions::default()).await?;
    let hostile = |status| NarrationStep {
        name: "@here @all <@user:U1> https://evil.example/x".into(),
        detail: None,
        status,
    };
    let (_, r) = c
        .post(
            space_target("C1", None),
            &narration(
                NarrationStatus::Running,
                vec![hostile(NarrationStepStatus::Running)],
                false,
            ),
        )
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert!(post.text.contains("Working on it"), "{:?}", post.text);
    assert_eq!(
        c.0.driver.live_broadcasts(&post),
        Vec::<String>::new(),
        "the card pinged: {:?}",
        post.text
    );
    for content in [
        narration(
            NarrationStatus::Running,
            vec![
                hostile(NarrationStepStatus::Ok),
                hostile(NarrationStepStatus::Running),
            ],
            false,
        ),
        narration(
            NarrationStatus::Done,
            vec![hostile(NarrationStepStatus::Ok)],
            true,
        ),
    ] {
        let r = c
            .op(
                "message.update",
                json!({"space_ref": "C1", "message_ref": res.message_ref,
                       "sender": "shared", "content": content}),
            )
            .await?;
        ok_data(&r);
    }
    let after = c.find_post(&res.message_ref).await?;
    // A Markdown platform emphasises the outcome (Mattermost: `**Done** · 1 step · 3 s`).
    assert!(
        after
            .text
            .trim_start_matches(['*', '_'])
            .starts_with("Done"),
        "collapsed in place: {:?}",
        after.text
    );
    assert!(
        !after.text.contains("evil.example"),
        "no step list after the collapse"
    );
    assert_eq!(c.0.driver.live_broadcasts(&after), Vec::<String>::new());
    c.0.finish().await?;
    Ok(())
}

/// (P4-UTOK, C-854, C-857, SEC-112, SEC-113) A person's token verifies to its own platform user,
/// posts as that person with the footer as the post's last line, carries no ephemeral part or
/// file, and once the platform kills it every use answers `credential_dead`. Skipped on a driver
/// that cannot mint a personal token.
#[tokio::test]
async fn s21_a_persons_token_verifies_and_posts_as_that_person() -> R {
    let c = ctx(StartOptions::default()).await?;
    let Some(token) = c.0.driver.person_token("U1").await? else {
        c.0.finish().await?;
        return Ok(());
    };
    if !c
        .0
        .driver
        .capabilities()
        .await?
        .iter()
        .any(|n| n == "user_tokens")
    {
        c.0.finish().await?;
        return Ok(());
    }
    // Verify: the account the token belongs to.
    let (_, r) = c
        .op_as_person("user_token.verify", json!({"config": {}}), &token)
        .await?;
    assert_eq!(ok_data(&r)["platform_user_ref"], "U1");
    // A post as that person.
    let post_payload = |extra: Value| {
        let id = Uuid::now_v7();
        let mut p = json!({
            "target": space_target("C1", None),
            "sender": {"user_token": Uuid::now_v7()},
            "content": text("Quarterly numbers are ready"),
            "op_marker": id.to_string(),
            "user_footer": {"agent_name": "Report Bot", "owner_label": "Alice"},
        });
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            p[k] = v;
        }
        p
    };
    let (_, r) = c
        .op_as_person("message.post", post_payload(json!({})), &token)
        .await?;
    let res: MessagePostResult = serde_json::from_value(ok_data(&r))?;
    let post = c.find_post(&res.message_ref).await?;
    assert_eq!(post.author_ref, "U1", "posted under the person's account");
    assert!(
        post.text.starts_with("Quarterly numbers are ready"),
        "{:?}",
        post.text
    );
    assert_eq!(
        post.text.lines().last(),
        Some("_Sent by Report Bot for Alice_"),
        "the footer is the last line: {:?}",
        post.text
    );
    assert!(post.files.is_empty() && post.ephemeral_to.is_none());
    // No ephemeral part, no file: refused, and nothing is posted.
    let before = c.0.driver.posts(Some("C1")).await?.len();
    let (_, r) = c
        .op_as_person(
            "message.post",
            post_payload(json!({"ephemeral_to": "U1"})),
            &token,
        )
        .await?;
    assert_eq!(err_code(&r), ErrorCode::Invalid);
    assert_eq!(c.0.driver.posts(Some("C1")).await?.len(), before);
    // A dead token: `credential_dead` for a verify and for a post, and no post appears.
    c.0.driver.revoke_person_token(&token).await?;
    let (_, r) = c
        .op_as_person("user_token.verify", json!({"config": {}}), &token)
        .await?;
    assert_eq!(err_code(&r), ErrorCode::CredentialDead);
    let (_, r) = c
        .op_as_person("message.post", post_payload(json!({})), &token)
        .await?;
    assert_eq!(err_code(&r), ErrorCode::CredentialDead);
    assert_eq!(c.0.driver.posts(Some("C1")).await?.len(), before);
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------------------ 26. member counts (phase 6, C-1226)

/// A chat connector says how many members a space has: on the events that carry a space (never
/// for a direct message), on `spaces.list` items and in `space.info`, which knows only spaces
/// the bot can see.
#[tokio::test]
async fn s26_spaces_report_their_member_count() -> R {
    let c = ctx(StartOptions::default()).await?;
    let d =
        c.0.driver
            .post_message(msg("U1", Some("C1"), "hey <@bot:B1> how many are we"))
            .await?;
    assert_eq!(d.ack, Ack::Accepted);
    let space = c.message_event(&d.message_ref).await?.space;
    let counted = space.member_count.expect("an event's space has a count");
    assert!(counted >= 1, "{counted}");

    let dm = c.0.driver.post_message(msg("U1", None, "and here")).await?;
    let dm = c.message_event(&dm.message_ref).await?.space;
    assert_eq!((dm.kind, dm.member_count), (SpaceKind::Dm, None));

    let r = c.op("spaces.list", json!({"limit": 50})).await?;
    let listed: SpacesResult = serde_json::from_value(ok_data(&r))?;
    let item = listed
        .spaces
        .iter()
        .find(|s| s.reference == space.reference)
        .expect("the channel is listed");
    assert!(item.member_count.is_some_and(|n| n >= 1), "{item:?}");

    let r = c
        .op("space.info", json!({"space_ref": space.reference}))
        .await?;
    let info: SpaceInfoResult = serde_json::from_value(ok_data(&r))?;
    assert_eq!(info.space.reference, space.reference);
    assert_eq!(info.space.kind, SpaceKind::Channel);
    assert!(info.space.member_count.is_some_and(|n| n >= 1), "{info:?}");

    let r = c
        .op(
            "space.info",
            json!({"space_ref": "nosuchchannel0000000000000"}),
        )
        .await?;
    assert_eq!(err_code(&r), ErrorCode::NotFound);
    c.0.finish().await?;
    Ok(())
}

// ------------------------------------------------ open_spaces (phase 6)
//
// An issue tracker. The platform's side (items, assignments, the doorbell, rotation) is the
// fake connector's control API, so these run against the fake only.

const SERVER: &str = "https://tracker.test";
const ITEM: &str = "p1#1";

struct Tracker {
    h: Harness,
    control: String,
    integration: Uuid,
    presence: Uuid,
    connection: Uuid,
    token: String,
    http: reqwest::Client,
}

impl Tracker {
    async fn control(&self, path: &str, body: Value) -> anyhow::Result<(u16, Value)> {
        let r = self
            .http
            .post(format!("{}{path}", self.control))
            .json(&body)
            .send()
            .await?;
        Ok((r.status().as_u16(), r.json().await.unwrap_or(Value::Null)))
    }

    async fn done(&self, path: &str, body: Value) -> anyhow::Result<Value> {
        let (status, v) = self.control(path, body).await?;
        anyhow::ensure!(status == 200, "{path}: {status} {v}");
        Ok(v)
    }

    async fn read(&self, path: &str) -> anyhow::Result<Value> {
        Ok(self
            .http
            .get(format!("{}{path}", self.control))
            .send()
            .await?
            .json()
            .await?)
    }

    async fn messages(&self) -> anyhow::Result<Vec<Value>> {
        Ok(self.read("/fake/posted?space_ref=p1").await?["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    fn sender(&self) -> Value {
        json!({"presence_id": self.presence})
    }

    async fn op(&self, kind: &str, payload: Value) -> anyhow::Result<OpResult> {
        let id = Uuid::now_v7();
        let mut payload = payload;
        let id = if kind == "message.post" {
            payload["op_marker"] = json!(id);
            self.h
                .core
                .enqueue_with_id(id, kind, Some(self.integration), payload);
            id
        } else {
            // As the core does for reads: the operation names the presence.
            self.h
                .core
                .enqueue_for_presence(kind, Some(self.integration), self.presence, payload)
        };
        self.h
            .core
            .wait_result(id, T)
            .await
            .ok_or_else(|| anyhow::anyhow!("no result for {kind}"))
    }
}

/// The trackers the `open_spaces` scenarios run against.
#[derive(Clone, Copy, PartialEq)]
enum On {
    /// The fake connector (in-process, or the binary under test).
    Fake,
    /// The GitLab connector against a wiremock GitLab.
    Gitlab,
    /// The Jira Data Center connector against a wiremock Jira: flat comments, no reactions,
    /// assignments the only tag besides a mention.
    Jira,
}

/// A served tracker with one presence backed by an app connection, a project `p1` and one
/// issue. `None` when the suite targets another platform.
async fn tracker(on: On) -> anyhow::Result<Option<Tracker>> {
    tracker_served(on, false).await
}

/// [`tracker`], optionally served as an instance integration (C-1221).
async fn tracker_served(on: On, instance: bool) -> anyhow::Result<Option<Tracker>> {
    if std::env::var(mattermost_driver::PLATFORM_ENV).as_deref() == Ok("mattermost") {
        return Ok(None);
    }
    let mut h = match on {
        On::Fake => {
            Harness::start_fake(StartOptions {
                open_spaces: true,
                ..StartOptions::default()
            })
            .await?
        }
        On::Gitlab => gitlab_driver::start().await?,
        On::Jira => jira_driver::start().await?,
    };
    // A tracker has no shared bot: the integration the harness made is replaced.
    let integration = match on {
        On::Fake => Uuid::now_v7(),
        On::Gitlab | On::Jira => h.integration,
    };
    h.core.remove_integration(h.integration);
    h.core.add_integration_with(Integration {
        id: integration,
        org_id: Uuid::now_v7(),
        scope: None,
        tenant_ref: SERVER.into(),
        tenant_label: "tracker.test".into(),
        config: json!({"server_url": SERVER}),
        credentials: match on {
            On::Fake => json!({}),
            On::Gitlab => json!({"doorbell_secret": gitlab_driver::SECRET}),
            On::Jira => json!({"doorbell_secret": jira_driver::SECRET}),
        },
        credentials_version: 1,
        shared_bot: None,
        status: "active".into(),
    });
    h.integration = integration;
    if instance {
        h.core.serve_as_instance(integration)?;
    }
    h.approve_and_wait().await?;
    let control = h
        .control
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no control API"))?;
    let mut t = Tracker {
        h,
        control,
        integration,
        presence: Uuid::now_v7(),
        connection: Uuid::now_v7(),
        token: String::new(),
        http: reqwest::Client::new(),
    };
    t.h.driver.add_user(UserSpec::bot("NM")).await?;
    t.h.driver
        .add_user(UserSpec::person("U1", Some("alice@example.com"), true))
        .await?;
    t.h.driver
        .add_space(SpaceSpec {
            reference: "p1".into(),
            kind: "channel".into(),
            label: "group/project".into(),
        })
        .await?;
    let minted = t
        .done("/fake/account-tokens", json!({"user_ref": "NM"}))
        .await?;
    t.token = minted["token"].as_str().unwrap_or_default().to_owned();
    t.h.core
        .add_connection(t.connection, 1, json!({"token": t.token}));
    t.h.core.add_presence(Presence {
        id: t.presence,
        integration_id: integration,
        mode: PresenceMode::Dedicated,
        agent: AgentRef {
            id: Uuid::now_v7(),
            handle: "rex".into(),
            name: "Rex".into(),
            avatar_url: None,
        },
        platform_user_ref: Some(match on {
            On::Fake => "NM".into(),
            On::Gitlab => gitlab_driver::AGENT.to_string(),
            On::Jira => jira_driver::AGENT.to_owned(),
        }),
        handle: Some("@nm".into()),
        credentials: Some(json!({"token": t.token})),
        credentials_version: Some(1),
        status: "active".into(),
        status_reason: None,
        connection_id: Some(t.connection),
        // Jira finds mentions in the presence's projects only.
        setup: (on == On::Jira).then(|| json!({"projects": [jira_driver::PROJECT_KEY]})),
        attached_at: None,
        origin: None,
    });
    for (item, title) in [(ITEM, "The build fails"), ("p1#2", "Another one")] {
        t.done(
            "/fake/items",
            json!({"ref": item, "space_ref": "p1", "kind": "issue", "title": title,
                   "url": format!("{SERVER}/group/project/-/issues/1"),
                   "reporter_ref": "U1", "description": format!("about {title}")}),
        )
        .await?;
    }
    let presence = json!(t.presence);
    let deadline = std::time::Instant::now() + T;
    while !t.read("/fake/presences").await?["presences"]
        .as_array()
        .is_some_and(|a| a.iter().any(|p| p["id"] == presence))
    {
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "the presence was never served"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(Some(t))
}

/// A mention in a comment and every declared `item.addressed` reason reach the core exactly
/// once: the platform keeps a tag until the core took it, and the account's own actions are
/// never events.
#[tokio::test]
async fn s22_open_spaces_tags_reach_the_core_once() -> R {
    tags_reach_the_core_once(On::Fake).await
}

#[tokio::test]
async fn s22_gitlab_tags_reach_the_core_once() -> R {
    tags_reach_the_core_once(On::Gitlab).await
}

#[tokio::test]
async fn s22_jira_tags_reach_the_core_once() -> R {
    tags_reach_the_core_once(On::Jira).await
}

async fn tags_reach_the_core_once(on: On) -> R {
    let Some(t) = tracker(on).await? else {
        return Ok(());
    };
    let said = t
        .done(
            "/fake/messages",
            json!({"space_ref": "p1", "thread_ref": ITEM, "author_ref": "U1",
                   "text": "<@bot:NM> can you look?", "message_ref": "n1"}),
        )
        .await?;
    assert_eq!(said["ack"], "accepted", "{said}");
    let mention =
        t.h.core
            .wait_event(T, |e| e.kind == EventKind::MessagePosted)
            .await
            .ok_or_else(|| anyhow::anyhow!("no mention"))?;
    let mention = posted(&mention);
    assert_eq!(
        (
            mention.thread_ref.as_deref(),
            mention.addressed_bot_ref.as_str()
        ),
        (Some(ITEM), "NM")
    );
    let own = t
        .done(
            "/fake/messages",
            json!({"space_ref": "p1", "thread_ref": ITEM, "author_ref": "NM",
                   "text": "<@bot:NM> note to self", "message_ref": "n2"}),
        )
        .await?;
    assert_eq!(own["ack"], "ignored", "{own}");
    let own = t
        .done(
            "/fake/assign",
            json!({"item_ref": ITEM, "actor_ref": "NM", "assignee_ref": "NM"}),
        )
        .await?;
    assert_eq!(own["ack"], "ignored", "{own}");
    assert_eq!(t.h.core.events().len(), 1);

    // Jira declares assignments only.
    let reasons: &[&str] = match on {
        On::Jira => &["assigned"],
        On::Fake | On::Gitlab => aurora_connector_fake::tracker::ADDRESSED,
    };
    for (n, reason) in reasons.iter().enumerate() {
        t.done(
            "/fake/assign",
            json!({"item_ref": ITEM, "actor_ref": "U1", "assignee_ref": "NM", "reason": reason,
                   "quiet": true}),
        )
        .await?;
        // The core has not taken the event yet: the platform keeps the tag, through a failed
        // post too.
        t.h.core.fail_next_event_posts(1);
        t.h.core.hold_events(true);
        let posts = t.h.core.event_posts();
        let (rung, kept) = tokio::join!(t.done("/fake/doorbell", json!({})), async {
            let sent = eventually(T, || (t.h.core.event_posts() > posts).then_some(())).await;
            let kept = t.read("/fake/polls").await;
            t.h.core.hold_events(false);
            sent.ok_or_else(|| anyhow::anyhow!("nothing was sent"))
                .and(kept)
        });
        rung?;
        assert_eq!(kept?["pending"], 1, "{reason}");
        assert_eq!(t.read("/fake/polls").await?["pending"], 0, "{reason}");
        let events = t.h.core.events();
        assert_eq!(events.len(), n + 2, "{reason}");
        let Ok(EventPayload::ItemAddressed(tag)) = events[n + 1].parse() else {
            anyhow::bail!("not item.addressed: {:?}", events[n + 1]);
        };
        assert_eq!(tag.reason.as_str(), *reason);
        assert_eq!(
            (tag.thread_ref.as_str(), tag.item.reference.as_str()),
            (ITEM, ITEM)
        );
        assert_eq!(tag.actor.handle.as_deref(), Some("@u1"));
    }
    // Nothing is left to send: another poll adds nothing.
    let before = t.h.core.events().len();
    t.done("/fake/doorbell", json!({})).await?;
    assert_eq!(t.h.core.events().len(), before);
    assert!(t.h.core.duplicates().is_empty());
    t.h.finish().await?;
    Ok(())
}

/// The answer lands as a reply to the tagging message and nowhere else, `history.read` works
/// with and without `after`, and a refusal is one reaction.
#[tokio::test]
async fn s23_open_spaces_replies_history_and_the_refusal_reaction() -> R {
    replies_history_and_the_refusal_reaction(On::Fake).await
}

#[tokio::test]
async fn s23_gitlab_replies_history_and_the_refusal_reaction() -> R {
    replies_history_and_the_refusal_reaction(On::Gitlab).await
}

async fn replies_history_and_the_refusal_reaction(on: On) -> R {
    let Some(t) = tracker(on).await? else {
        return Ok(());
    };
    for (r, text) in [("n1", "<@bot:NM> first"), ("n2", "second"), ("n3", "third")] {
        t.done(
            "/fake/messages",
            json!({"space_ref": "p1", "thread_ref": ITEM, "author_ref": "U1",
                   "text": text, "message_ref": r}),
        )
        .await?;
    }
    let post = |reply_to: &str| {
        json!({"target": {"space_ref": "p1", "thread_ref": ITEM}, "sender": t.sender(),
               "content": {"text": "the answer"}, "reply_to": reply_to,
               "mention_speaker": {"handle": "@u1"}})
    };
    let sent = t.op("message.post", post("n1")).await?;
    let reference = ok_data(&sent)["message_ref"].clone();
    let landed = t.messages().await?;
    let answer = landed
        .iter()
        .find(|m| m["message_ref"] == reference)
        .ok_or_else(|| anyhow::anyhow!("no answer"))?;
    if on == On::Jira {
        // Jira's comments are flat: the answer is a new comment naming whom it is for.
        assert_eq!(
            (&answer["text"], &answer["thread_ref"]),
            (&json!("[~u1]\n\nthe answer"), &json!(ITEM))
        );
    } else {
        assert_eq!(
            (&answer["reply_to"], &answer["thread_ref"]),
            (&json!("n1"), &json!(ITEM))
        );
    }
    // A message of another item is no place for this answer.
    let refused = t.op("message.post", post("p1#2")).await?;
    assert_eq!(err_code(&refused), ErrorCode::Invalid);
    assert_eq!(t.messages().await?.len(), landed.len());

    // A comment that is gone takes no reply: nothing can say who may see one, so nothing is
    // posted. (The account's own comment here, which every platform lets it delete.)
    let own = ok_data(&t.op("message.post", post("n1")).await?)["message_ref"].clone();
    let own = own
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("no message_ref"))?
        .to_owned();
    ok_data(
        &t.op(
            "message.delete",
            json!({"space_ref": "p1", "message_ref": own, "sender": t.sender()}),
        )
        .await?,
    );
    let shown = t.messages().await?;
    let refused = t.op("message.post", post(&own)).await?;
    assert_eq!(err_code(&refused), ErrorCode::Invalid);
    assert_eq!(t.messages().await?, shown, "nothing was posted");

    let history = |after: Option<&str>| {
        let mut p = json!({"space_ref": "p1", "thread_ref": ITEM, "limit": 20});
        if let Some(a) = after {
            p["after"] = json!(a);
        }
        p
    };
    let refs = |r: &OpResult| -> Vec<String> {
        ok_data(r)["messages"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m["message_ref"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let all = refs(&t.op("history.read", history(None)).await?);
    assert_eq!(all.first().map(String::as_str), Some(ITEM), "{all:?}");
    assert!(all.contains(&"n2".to_owned()), "{all:?}");
    let later = refs(&t.op("history.read", history(Some("n1"))).await?);
    assert_eq!(later.first().map(String::as_str), Some("n2"), "{later:?}");
    assert!(!later.contains(&"n1".to_owned()) && !later.contains(&ITEM.to_owned()));
    // With both, what is between them: what the core asks for up to a tag.
    let mut both = history(Some("n1"));
    both["before"] = json!("n3");
    let between = refs(&t.op("history.read", both).await?);
    assert_eq!(between, vec!["n2".to_owned()]);

    let before = t.messages().await?;
    let reaction = t
        .op(
            "reaction.add",
            json!({"space_ref": "p1", "message_ref": "n1", "sender": t.sender(),
                   "emoji": "speak_no_evil"}),
        )
        .await?;
    if on == On::Jira {
        // No reactions on Data Center: the refusal is silence.
        assert_eq!(err_code(&reaction), ErrorCode::Unsupported);
        assert_eq!(t.messages().await?, before, "nothing was posted");
        // The seen-receipt is a "Working…" comment, edited into the answer.
        let mut working = post("n1");
        working["content"] = json!({"text": "Working…"});
        let placeholder = ok_data(&t.op("message.post", working).await?)["message_ref"].clone();
        ok_data(
            &t.op(
                "message.update",
                json!({"space_ref": "p1", "message_ref": placeholder, "sender": t.sender(),
                       "content": {"text": "done: the build is green"}}),
            )
            .await?,
        );
        let after = t.messages().await?;
        assert_eq!(
            after.len(),
            before.len() + 1,
            "the answer is the placeholder"
        );
        let answer = after
            .iter()
            .find(|m| m["message_ref"] == placeholder)
            .ok_or_else(|| anyhow::anyhow!("no placeholder"))?;
        assert_eq!(answer["text"], "[~u1]\n\ndone: the build is green");
    } else {
        ok_data(&reaction);
        let reacted = t.messages().await?;
        assert!(
            reacted
                .iter()
                .any(|m| m["message_ref"] == "n1" && m["reactions"][0][0] == "speak_no_evil")
        );
    }
    t.h.finish().await?;
    Ok(())
}

#[tokio::test]
async fn s23_jira_replies_history_and_the_placeholder() -> R {
    replies_history_and_the_refusal_reaction(On::Jira).await
}

/// A rotation is a compare-and-set on the stored version: a conflict changes nothing. The
/// presence report reaches the core, and a doorbell only causes a poll.
#[tokio::test]
async fn s24_open_spaces_rotation_report_and_doorbell() -> R {
    rotation_report_and_doorbell(On::Fake, false).await
}

#[tokio::test]
async fn s24_gitlab_rotation_report_and_doorbell() -> R {
    rotation_report_and_doorbell(On::Gitlab, false).await
}

#[tokio::test]
async fn s24_jira_rotation_report_and_doorbell() -> R {
    rotation_report_and_doorbell(On::Jira, false).await
}

async fn rotation_report_and_doorbell(on: On, instance: bool) -> R {
    let Some(t) = tracker_served(on, instance).await? else {
        return Ok(());
    };
    let rotate = json!({"presence_id": t.presence, "expires_at": "2027-11-28T00:00:00Z"});
    let stored = t.done("/fake/rotate", rotate).await?;
    assert_eq!(stored["version"], 2);
    let (version, credentials) =
        t.h.core
            .connection_credentials(t.connection)
            .ok_or_else(|| anyhow::anyhow!("no stored token"))?;
    assert_eq!(version, 2);
    assert_ne!(credentials["token"], json!(t.token));
    let write =
        t.h.core
            .credential_writes()
            .pop()
            .ok_or_else(|| anyhow::anyhow!("no write-back"))?;
    assert_eq!(write.target.connection_id, Some(t.connection));
    assert_eq!(write.expires_at.as_deref(), Some("2027-11-28T00:00:00Z"));
    // Another writer was first: the stored token stays.
    let (status, v) = t
        .control(
            "/fake/rotate",
            json!({"presence_id": t.presence, "expected_version": 1}),
        )
        .await?;
    assert_eq!(status, 409, "{v}");
    assert_eq!(
        t.h.core.connection_credentials(t.connection),
        Some((2, credentials))
    );

    t.done(
        "/fake/presence-report",
        json!({"presence_id": t.presence, "automatic": true, "slowed": true}),
    )
    .await?;
    let reports = t.h.core.presence_reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].presence_id, t.presence);

    let polls = t.read("/fake/polls").await?["polls"].as_u64().unwrap_or(0);
    t.done("/fake/doorbell", json!({"anything": "is ignored"}))
        .await?;
    assert_eq!(t.read("/fake/polls").await?["polls"], polls + 1);
    assert!(t.h.core.events().is_empty());
    t.h.finish().await?;
    Ok(())
}
