//! An app's `refuse` block: request headers and parameters the gateway never forwards (a way to
//! act as another user), and pasted tokens whose scopes allow it. Refused, never stripped.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const MESSAGE: &str = "This token can act as other users (sudo scope). Create one without it.";

/// How often the fake service was asked for a token's scopes.
pub(super) static SCOPE_READS: AtomicUsize = AtomicUsize::new(0);

/// The fake service's answer to a read of the token's own scopes.
pub(super) fn token_self(headers: &http::HeaderMap) -> Response<Full<Bytes>> {
    SCOPE_READS.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (status, body): (u16, &'static str) = match auth {
        "Bearer SUDOTOK" => (200, r#"{"scopes":["api","sudo"]}"#),
        "Bearer OKTOK" => (200, r#"{"scopes":["api","read_user"]}"#),
        "Bearer ODDTOK" => (200, r#"{"scopes":"api"}"#),
        _ => (401, r#"{"message":"401 Unauthorized"}"#),
    };
    let mut r = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
    *r.status_mut() = http::StatusCode::from_u16(status).unwrap();
    r
}

fn snap(refuse: Value) -> Value {
    let mut app = app_json("demo", json!(null), false);
    app["refuse"] = refuse;
    snapshot(
        vec![app],
        vec![host_json(
            "demo",
            None,
            json!({"inject": [{"bearer": "{credentials.tok}"}]}),
        )],
    )
}

fn inputs() -> Value {
    json!({"request_headers": ["Sudo"], "request_params": ["sudo"],
           "message": "It would act as another user."})
}

async fn env_with(refuse: Value) -> Env {
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    let c = conn(&w, "demo", "c1", None);
    start_in(
        w,
        snap(refuse),
        &[("c1", r#"{"tok":"OKTOK"}"#)],
        granted(c),
        None,
        None,
        None,
        false,
    )
    .await
    .0
}

/// The request was refused by the gateway: nothing of it reached the service.
fn assert_refused(r: &Reply, what: &str) {
    assert_eq!(r.status, 403, "{what}: {}", r.body);
    assert_eq!(r.code(), "request_input_refused", "{what}: {}", r.body);
    assert!(!r.body.contains("path="), "{what}: {}", r.body);
    assert!(r.body.contains("another user"), "{what}: {}", r.body);
}

fn assert_forwarded(r: &Reply, what: &str) {
    assert_eq!(r.status, 200, "{what}: {}", r.body);
    assert!(r.body.contains("path=/x"), "{what}: {}", r.body);
}

#[tokio::test]
async fn a_refused_request_header_is_refused_in_any_spelling() {
    let env = env_with(inputs()).await;
    for h in [
        "Sudo: root\r\n",
        "SUDO: 1\r\n",
        "sUdO: root\r\n",
        "Sudo:\r\n",
    ] {
        assert_refused(&get(&env, "/x", h).await, h);
    }
    for h in ["X-Note: sudo\r\n", "Sudo-Note: root\r\n"] {
        assert_forwarded(&get(&env, "/x", h).await, h);
    }
}

#[tokio::test]
async fn a_refused_query_parameter_is_refused_however_it_is_written() {
    let env = env_with(inputs()).await;
    for q in [
        "sudo=root",
        "SUDO=root",
        "%73udo=1",
        "s%75d%6F=1",
        "per_page=1&sudo=2",
        "per_page=1;sudo=2",
        "sudo",
        "sudo[]=1",
        "sudo[x]=1",
        "[sudo]=1",
        "+sudo=1",
        "%20sudo=1",
        "%C5%BFudo=1",
    ] {
        assert_refused(&get(&env, &format!("/x?{q}"), "").await, q);
    }
    for q in ["search=sudo", "sudoers=1", "a[sudo]=1", "q=a%26sudo%3D1"] {
        assert_forwarded(&get(&env, &format!("/x?{q}"), "").await, q);
    }
}

#[tokio::test]
async fn a_refused_body_member_is_refused_in_every_form_a_service_reads() {
    let env = env_with(inputs()).await;
    let json_ct = "Content-Type: application/json\r\n";
    let form = "Content-Type: application/x-www-form-urlencoded\r\n";
    let multi = "Content-Type: multipart/form-data; boundary=b\r\n";
    let part = |head: &str| format!("--b\r\n{head}\r\n\r\nroot\r\n--b--\r\n");
    let refused: Vec<(&str, String)> = vec![
        (json_ct, r#"{"title":"t","sudo":"root"}"#.into()),
        (json_ct, r#"{"SUDO":1}"#.into()),
        (json_ct, r#"{"sudo":null}"#.into()),
        (json_ct, r#"{"sudo":"a","sudo":"b"}"#.into()),
        // A body the gateway cannot read as the JSON it says it is.
        (json_ct, r#"{"title":"t",/*x*/"sudo":1}"#.into()),
        (
            "Content-Type: application/vnd.api+json\r\n",
            r#"{"sudo":1}"#.into(),
        ),
        ("Content-Type: text/x-json\r\n", r#"{"sudo":1}"#.into()),
        (form, "title=t&sudo=root".into()),
        (form, "%73udo=root".into()),
        (form, "sudo%5B%5D=1".into()),
        // No content type: read as JSON or as a form.
        ("", r#"{"sudo":"root"}"#.into()),
        ("", "sudo=root".into()),
        (multi, part("Content-Disposition: form-data; name=\"sudo\"")),
        (multi, part("content-disposition: form-data; name=sudo")),
        (
            multi,
            part("Content-Disposition: form-data; name*=utf-8''%73udo"),
        ),
        (
            multi,
            part("Content-Disposition: form-data;\r\n name=\"sudo\""),
        ),
        (
            multi,
            part("Content-Disposition: form-data; filename=\"sudo\""),
        ),
        (multi, part("Content-ID: sudo")),
        (
            "Content-Type: application/xml\r\n",
            "<hash><sudo>root</sudo></hash>".into(),
        ),
        // Two content types: which one is followed is the service's choice.
        (
            "Content-Type: text/plain\r\nContent-Type: application/json\r\n",
            r#"{"sudo":1}"#.into(),
        ),
        // A body the gateway cannot read at all.
        (
            "Content-Type: application/json\r\nContent-Encoding: gzip\r\n",
            "xxxx".into(),
        ),
    ];
    for (headers, body) in &refused {
        let r = send(&env, "POST", "/x", headers, body).await;
        assert_refused(&r, &format!("{headers:?} {body}"));
    }
    let passes: Vec<(&str, String)> =
        vec![
        (json_ct, r#"{"title":"sudo","labels":["sudo"]}"#.into()),
        (json_ct, r#"{"options":{"sudo":true}}"#.into()),
        (json_ct, r#"[{"sudo":1}]"#.into()),
        (form, "title=sudo&a%5Bsudo%5D=1".into()),
        ("", "plain text that mentions sudo".into()),
        (
            multi,
            "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"sudoers\"\r\n\r\n\
             sudo=1\r\n--b--\r\n"
                .into(),
        ),
        ("Content-Type: application/octet-stream\r\n", "sudo=1".into()),
        (
            "Content-Type: application/x-git-upload-pack-request\r\nContent-Encoding: gzip\r\n",
            "sudo".into(),
        ),
    ];
    for (headers, body) in &passes {
        let r = send(&env, "POST", "/x", headers, body).await;
        assert_forwarded(&r, &format!("{headers:?} {body}"));
        assert!(
            r.body.contains(body.as_str()),
            "sent as written: {}",
            r.body
        );
    }
}

#[tokio::test]
async fn a_body_too_large_to_check_is_refused_and_a_large_checked_one_is_forwarded_whole() {
    let env = env_with(inputs()).await;
    let json_ct = "Content-Type: application/json\r\n";
    // Past the rules' own buffer, with the member at the end.
    let big = format!(r#"{{"content":"{}","sudo":1}}"#, "a".repeat(600 * 1024));
    assert_refused(
        &send(&env, "POST", "/x", json_ct, &big).await,
        "deep member",
    );
    let big = format!(r#"{{"content":"{}"}}"#, "a".repeat(600 * 1024));
    let r = send(&env, "POST", "/x", json_ct, &big).await;
    assert_eq!(r.status, 200, "{}", &r.body[..200.min(r.body.len())]);
    assert!(r.body.contains(&big), "the whole body arrived");
    let over = format!(
        r#"{{"content":"{}"}}"#,
        "a".repeat(aurora_core::limits::REFUSED_PARAMS_BODY_MAX)
    );
    let r = send(&env, "POST", "/x", json_ct, &over).await;
    assert_eq!(r.status, 403, "{}", &r.body[..200.min(r.body.len())]);
    assert_eq!(r.code(), "request_input_refused");
}

#[tokio::test]
async fn an_app_without_a_refuse_block_forwards_the_same_requests() {
    let env = env_with(json!(null)).await;
    assert_forwarded(&get(&env, "/x?sudo=root", "Sudo: root\r\n").await, "get");
    let r = send(
        &env,
        "POST",
        "/x",
        "Content-Type: application/json\r\n",
        r#"{"sudo":1}"#,
    )
    .await;
    assert_forwarded(&r, "post");
}

// ------------------------------------------------------------------ the shipped GitLab list

/// What the shipped GitLab package refuses of a request, as its snapshot carries it.
fn gitlab_refuses() -> Value {
    let yaml = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../plugins/builtin/gitlab/plugin.yaml"
    ))
    .unwrap();
    let manifest = aurora_registry::Manifest::parse(&yaml, "9.9.9").unwrap();
    let mut refuse = serde_json::to_value(manifest.apps[0].refuse.as_ref().unwrap()).unwrap();
    refuse.as_object_mut().unwrap().remove("token_scopes");
    refuse
}

/// GitLab takes another user from `sudo`, and another token than the injected one from these
/// headers and parameters: none of them leaves, however it is written and wherever it is put.
#[tokio::test]
async fn gitlab_takes_no_other_user_and_no_other_token_from_a_request() {
    let env = env_with(gitlab_refuses()).await;
    let assert_refused = |r: &Reply, what: &str| {
        assert_eq!(r.status, 403, "{what}: {}", r.body);
        assert_eq!(r.code(), "request_input_refused", "{what}: {}", r.body);
        assert!(!r.body.contains("path="), "{what}: {}", r.body);
    };
    for name in ["Sudo", "PRIVATE-TOKEN", "Job-Token", "Deploy-Token"] {
        for spelled in [
            name.to_owned(),
            name.to_ascii_lowercase(),
            name.to_ascii_uppercase(),
            name.replace('-', "_"),
        ] {
            let header = format!("{spelled}: glpat-other\r\n");
            assert_refused(&get(&env, "/x", &header).await, &header);
        }
    }
    let multi = "Content-Type: multipart/form-data; boundary=b\r\n";
    for name in [
        "sudo",
        "private_token",
        "access_token",
        "job_token",
        "feed_token",
    ] {
        let upper = name.to_ascii_uppercase();
        let escaped = format!("%{:02X}{}", name.as_bytes()[0], &name[1..]);
        for q in [
            format!("{name}=v"),
            format!("{upper}=v"),
            format!("{escaped}=v"),
            format!("per_page=1&{name}=v"),
            format!("per_page=1;{name}=v"),
            format!("{name}[]=v"),
            format!("[{name}]=v"),
            format!("+{name}=v"),
        ] {
            assert_refused(&get(&env, &format!("/x?{q}"), "").await, &q);
        }
        for (headers, body) in [
            (
                "Content-Type: application/json\r\n",
                format!(r#"{{"title":"t","{name}":"v"}}"#),
            ),
            (
                "Content-Type: application/json\r\n",
                format!(r#"{{"{upper}":"v"}}"#),
            ),
            (
                "Content-Type: application/x-www-form-urlencoded\r\n",
                format!("title=t&{escaped}=v"),
            ),
            ("", format!(r#"{{"{name}":"v"}}"#)),
            ("", format!("{name}=v")),
            (
                multi,
                format!(
                    "--b\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\nv\r\n--b--\r\n"
                ),
            ),
            (
                "Content-Type: application/xml\r\n",
                format!("<hash><{name}>v</{name}></hash>"),
            ),
        ] {
            let r = send(&env, "POST", "/x", headers, &body).await;
            assert_refused(&r, &format!("{headers:?} {body}"));
        }
    }
    for q in ["search=private_token", "token=v", "runners_token=v"] {
        assert_forwarded(&get(&env, &format!("/x?{q}"), "").await, q);
    }
    assert_forwarded(
        &get(&env, "/x", "X-Private-Token-Note: v\r\n").await,
        "note",
    );
    let r = send(
        &env,
        "POST",
        "/x",
        "Content-Type: application/json\r\n",
        r#"{"token":"trigger","description":"rotate the private_token"}"#,
    )
    .await;
    assert_forwarded(&r, "other members");
}

// ------------------------------------------------------------------ a token's scopes

struct Fx {
    env: Env,
    db: aurora_testkit::TestDb,
    conn: Uuid,
}

/// A connection with a real row, whose pasted token is `token`.
async fn stored(token: &str) -> Fx {
    let mut db = aurora_testkit::TestDb::new().await;
    let role_url = db.gateway_role_url().await.unwrap();
    let pool = aurora_db::PgPool::connect(&role_url).await.unwrap();
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, external_id) VALUES ($1,'o','O','ext')",
    )
    .bind(w.org)
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1,$2,'w','W')")
        .bind(w.ws)
        .bind(w.org)
        .execute(db.pool())
        .await
        .unwrap();
    let c = conn(&w, "demo", "c1", None);
    sqlx::query(
        "INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref) \
         VALUES ($1,$2,$3,'demo','pkg','1','L','active',$4)",
    )
    .bind(c.id)
    .bind(w.org)
    .bind(w.ws)
    .bind(&c.credentials_ref)
    .execute(db.pool())
    .await
    .unwrap();
    let id = c.id;
    let creds = json!({ "tok": token }).to_string();
    let refuse = json!({"token_scopes": {"scopes": ["sudo"], "path": "/pat/self",
                        "at": "/scopes", "message": MESSAGE}});
    let (env, ..) = start_in(
        w,
        snap(refuse),
        &[("c1", creds.as_str())],
        granted(c),
        None,
        Some(pool),
        None,
        false,
    )
    .await;
    Fx { env, db, conn: id }
}

impl Fx {
    async fn state(&self) -> (String, Option<String>) {
        sqlx::query_as("SELECT status, status_reason FROM app_connections WHERE id = $1")
            .bind(self.conn)
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_stored_token_with_a_refused_scope_is_not_used_and_the_account_says_why() {
    let fx = stored("SUDOTOK").await;
    for _ in 0..2 {
        let r = get(&fx.env, "/x", "").await;
        assert_eq!(r.status, 403, "{}", r.body);
        assert_eq!(r.code(), "token_scope_refused", "{}", r.body);
        assert!(r.body.contains(MESSAGE), "{}", r.body);
        assert!(!r.body.contains("path=") && !r.body.contains("SUDOTOK"));
    }
    assert_eq!(
        fx.state().await,
        (
            "reauth_required".to_owned(),
            Some(format!("token_refused: {MESSAGE}"))
        )
    );
}

#[tokio::test]
async fn a_token_without_the_scope_is_used_and_its_scopes_are_read_once() {
    let fx = stored("OKTOK").await;
    let before = SCOPE_READS.load(Ordering::SeqCst);
    for _ in 0..3 {
        let r = get(&fx.env, "/x", "").await;
        assert_forwarded(&r, "ok token");
        assert!(has_token(&r, "OKTOK"), "{}", r.body);
    }
    assert_eq!(SCOPE_READS.load(Ordering::SeqCst), before + 1);
    assert_eq!(fx.state().await, ("active".to_owned(), None));
}

#[tokio::test]
async fn a_token_whose_scopes_cannot_be_read_is_not_used() {
    for token in ["DEADTOK", "ODDTOK"] {
        let fx = stored(token).await;
        let r = get(&fx.env, "/x", "").await;
        assert_eq!(r.status, 503, "{token}: {}", r.body);
        assert_eq!(r.code(), "token_unverified", "{token}: {}", r.body);
        assert!(!r.body.contains("path=") && !r.body.contains(token));
        // Nothing is concluded from an unreadable answer.
        assert_eq!(fx.state().await, ("active".to_owned(), None));
    }
}
