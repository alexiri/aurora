#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! OIDC sign-in against the in-process mock IdP (BE-015).

use crate::common::{Harness, ORIGIN};
use aurora_config::{OidcJit, OidcProvider, Redacted, SignupMode};
use aurora_testkit::oidc::{CLIENT_ID, CLIENT_SECRET, MockIdp};
use http::{Method, StatusCode};
use uuid::Uuid;

pub(crate) const PID: &str = "mock";

pub(crate) fn provider(idp: &MockIdp, f: impl FnOnce(&mut OidcProvider)) -> OidcProvider {
    let mut p = OidcProvider {
        id: PID.into(),
        display_name: Some("Mock SSO".into()),
        issuer: idp.issuer().into(),
        client_id: CLIENT_ID.into(),
        client_secret_env: "MOCK_SECRET".into(),
        ..OidcProvider::default()
    };
    f(&mut p);
    p
}

pub(crate) async fn harness(
    idp: &MockIdp,
    mode: SignupMode,
    tweak: impl FnOnce(&mut OidcProvider),
    admins: &[&str],
) -> Harness {
    harness_cfg(idp, mode, tweak, admins, |_| {}).await
}

/// [`harness`] with more instance configuration applied last.
pub(crate) async fn harness_cfg(
    idp: &MockIdp,
    mode: SignupMode,
    tweak: impl FnOnce(&mut OidcProvider),
    admins: &[&str],
    extra: impl FnOnce(&mut aurora_config::ApiConfig) + 'static,
) -> Harness {
    let p = provider(idp, tweak);
    let admins: Vec<String> = admins.iter().map(|s| (*s).to_owned()).collect();
    Harness::with_config(move |c| {
        c.signup_mode = mode;
        c.auth.oidc_providers = vec![p];
        c.auth.instance_admins = admins;
        c.oidc_client_secrets
            .insert(PID.into(), Redacted::new(CLIENT_SECRET.into()));
        extra(c);
    })
    .await
}

pub(crate) fn header(h: &http::HeaderMap, name: &str) -> Vec<String> {
    h.get_all(name)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect()
}

fn flow_cookie(h: &http::HeaderMap) -> String {
    let c = header(h, "set-cookie")
        .into_iter()
        .find(|c| c.starts_with("__Host-aurora_oidc="))
        .expect("oidc cookie");
    c.split(';').next().unwrap().to_owned()
}

/// Run `start` and the provider's authorize step; returns `(callback path+query, cookie)`.
pub(crate) async fn authorize(h: &Harness, return_to: Option<&str>) -> (String, String) {
    let uri = match return_to {
        Some(r) => format!(
            "/v1/auth/oidc/{PID}/start?return_to={}",
            percent_encoding::utf8_percent_encode(r, percent_encoding::NON_ALPHANUMERIC)
        ),
        None => format!("/v1/auth/oidc/{PID}/start"),
    };
    let (st, hd, _) = h.send(Method::GET, &uri, &[], None).await;
    assert_eq!(st, StatusCode::FOUND);
    let cookie = flow_cookie(&hd);
    let cookies = header(&hd, "set-cookie").join(";");
    assert!(
        cookies.contains("HttpOnly") && cookies.contains("Secure") && cookies.contains("Path=/")
    );
    let loc = header(&hd, "location").remove(0);
    assert!(loc.contains("code_challenge_method=S256") && loc.contains("nonce="));
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let res = http.get(&loc).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 303);
    let back = res.headers()["location"].to_str().unwrap().to_owned();
    let path = back
        .strip_prefix(ORIGIN)
        .expect("redirect_uri on external url");
    (path.to_owned(), cookie)
}

pub(crate) async fn callback(
    h: &Harness,
    path: &str,
    cookie: &str,
) -> (StatusCode, http::HeaderMap) {
    let (st, hd, _) = h.send(Method::GET, path, &[("cookie", cookie)], None).await;
    (st, hd)
}

pub(crate) fn location(h: &http::HeaderMap) -> String {
    header(h, "location").remove(0)
}

pub(crate) fn has_session(h: &http::HeaderMap) -> bool {
    header(h, "set-cookie")
        .iter()
        .any(|c| c.starts_with("aurora_session=aus_"))
}

pub(crate) async fn count(h: &Harness, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(h.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn happy_path_new_user_open_mode() {
    let idp = MockIdp::start().await;
    idp.identity("s1", "New.User@Example.com", true);
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (path, cookie) = authorize(&h, Some("/orgs/x?y=1")).await;
    let (st, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&hd), "/orgs/x?y=1");
    assert!(has_session(&hd));
    assert!(
        header(&hd, "set-cookie")
            .iter()
            .any(|c| c.starts_with("__Host-aurora_oidc=;"))
    );
    assert_eq!(count(&h, "SELECT count(*) FROM users WHERE email = 'new.user@example.com' AND email_verified_at IS NOT NULL").await, 1);
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM user_identities WHERE provider_id = 'mock' AND subject = 's1'"
        )
        .await,
        1
    );
    assert_eq!(count(&h, "SELECT count(*) FROM organizations").await, 1);
    assert_eq!(count(&h, "SELECT count(*) FROM workspaces").await, 1);
}

/// (C-1183) The sign-in name is kept with the identity at every sign-in, from the provider's
/// `username_claim`; a sign-in without it (or with something that is no name) clears it.
#[tokio::test]
async fn the_username_claim_is_kept_at_every_sign_in() {
    use serde_json::json;
    let idp = MockIdp::start().await;
    idp.identity("s1", "jdoe@example.com", true);
    for (claim, first, second) in [
        // The default claim.
        (None, json!({"preferred_username": " jdoe "}), json!({})),
        // A configured dot path.
        (
            Some("cern.login"),
            json!({"cern": {"login": "jdoe"}, "preferred_username": "other"}),
            json!({"cern": {"login": 7}, "preferred_username": "other"}),
        ),
    ] {
        let h = harness(
            &idp,
            SignupMode::Open,
            |p| p.username_claim = claim.map(str::to_owned),
            &[],
        )
        .await;
        for (claims, expected) in [(first, Some("jdoe")), (second, None)] {
            idp.set(|c| c.extra = claims.as_object().unwrap().clone());
            let (path, cookie) = authorize(&h, None).await;
            let (_, hd) = callback(&h, &path, &cookie).await;
            assert!(has_session(&hd));
            let stored: Option<String> =
                sqlx::query_scalar("SELECT username FROM user_identities WHERE subject = 's1'")
                    .fetch_one(h.pool())
                    .await
                    .unwrap();
            assert_eq!(stored.as_deref(), expected, "{claim:?}");
        }
    }
}

#[tokio::test]
async fn default_return_to_and_session_works() {
    let idp = MockIdp::start().await;
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (path, cookie) = authorize(&h, None).await;
    let (st, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&hd), "/");
    let sess = header(&hd, "set-cookie")
        .into_iter()
        .find(|c| c.starts_with("aurora_session="))
        .unwrap();
    let sess = sess.split(';').next().unwrap().to_owned();
    let (st, _) = h.get("/v1/me", &[("cookie", &sess)]).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn existing_identity_signs_in_without_new_user() {
    let idp = MockIdp::start().await;
    idp.identity("s1", "a@example.com", true);
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    for _ in 0..2 {
        let (path, cookie) = authorize(&h, None).await;
        let (_, hd) = callback(&h, &path, &cookie).await;
        assert!(has_session(&hd));
    }
    assert_eq!(count(&h, "SELECT count(*) FROM users").await, 1);
    assert_eq!(count(&h, "SELECT count(*) FROM user_identities").await, 1);
    // Email change at the provider does not matter once linked.
    idp.identity("s1", "other@example.com", true);
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
    assert_eq!(count(&h, "SELECT count(*) FROM users").await, 1);
}

#[tokio::test]
async fn links_existing_user_by_verified_email() {
    let idp = MockIdp::start().await;
    idp.identity("s9", "linked@example.com", true);
    let h = harness(&idp, SignupMode::InviteOnly, |_| {}, &[]).await;
    let uid = h.user("linked@example.com", false).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
    let linked: Uuid =
        sqlx::query_scalar("SELECT user_id FROM user_identities WHERE subject = 's9'")
            .fetch_one(h.pool())
            .await
            .unwrap();
    assert_eq!(linked, uid);
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM users WHERE email_verified_at IS NOT NULL"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn unverified_email_refused_when_required() {
    let idp = MockIdp::start().await;
    idp.identity("s2", "u@example.com", false);
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (path, cookie) = authorize(&h, None).await;
    let (st, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&hd), "/auth/login?error=email_unverified");
    assert!(!has_session(&hd));
    assert_eq!(count(&h, "SELECT count(*) FROM users").await, 0);
}

/// Phase 1 (RFE-004): there is no local credential, so an ID token without
/// `email_verified = true` is refused in every case — also when the provider config still carries
/// the removed `require_email_verified = true` — and never links to an existing user.
#[tokio::test]
async fn unverified_email_is_always_refused_and_never_links() {
    let idp = MockIdp::start().await;
    idp.identity("s3", "victim@example.com", false);
    let h = harness(
        &idp,
        SignupMode::Open,
        |p| p.require_email_verified = Some(true),
        &[],
    )
    .await;
    h.user("victim@example.com", false).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=email_unverified");
    assert_eq!(count(&h, "SELECT count(*) FROM user_identities").await, 0);

    idp.identity("s4", "fresh@example.com", false);
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=email_unverified");
    assert!(!has_session(&hd));
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM users WHERE email = 'fresh@example.com'"
        )
        .await,
        0
    );

    // Missing claim is the same as false.
    idp.set(|c| {
        c.email = Some("fresh@example.com".into());
        c.email_verified = None;
    });
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=email_unverified");
}

/// D-118: `trusted_email_domains` makes an address in an exact listed domain count as verified
/// when the provider sends no (or a false) `email_verified`. Other domains and subdomains are
/// still refused, and nothing links to an existing user on them.
#[tokio::test]
async fn trusted_email_domain_counts_as_verified_only_for_exact_domain() {
    let idp = MockIdp::start().await;
    let h = harness(
        &idp,
        SignupMode::Open,
        |p| p.trusted_email_domains = vec!["Example.com".into()],
        &[],
    )
    .await;

    // Claim missing: signs in, and the user's e-mail is recorded as verified.
    idp.set(|c| {
        c.sub = "t1".into();
        c.email = Some("Marie.Curie@example.COM".into());
        c.email_verified = None;
    });
    let (path, cookie) = authorize(&h, None).await;
    let (st, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(st, StatusCode::FOUND);
    assert!(has_session(&hd), "{:?}", location(&hd));
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM users WHERE email = 'marie.curie@example.com' AND email_verified_at IS NOT NULL"
        )
        .await,
        1
    );

    // Claim explicitly false: the operator declared the provider authoritative for the domain.
    idp.identity("t2", "ada@example.com", false);
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd), "{:?}", location(&hd));

    // Another domain, a subdomain, and a lookalike suffix are still refused and never link.
    h.user("victim@other.org", false).await;
    for (sub, email) in [
        ("t3", "victim@other.org"),
        ("t4", "x@sub.example.com"),
        ("t5", "x@badexample.com"),
    ] {
        idp.set(|c| {
            c.sub = sub.into();
            c.email = Some(email.into());
            c.email_verified = None;
        });
        let (path, cookie) = authorize(&h, None).await;
        let (_, hd) = callback(&h, &path, &cookie).await;
        assert_eq!(
            location(&hd),
            "/auth/login?error=email_unverified",
            "{email}"
        );
        assert!(!has_session(&hd), "{email}");
    }
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM user_identities WHERE subject IN ('t3', 't4', 't5')"
        )
        .await,
        0
    );
}

/// Seed an account created through another provider (`corp`) and sign in with the same
/// address through the mock provider, which sends `email_verified` per `claim_verified`.
async fn link_attempt(
    tweak: impl FnOnce(&mut OidcProvider),
    claim_verified: Option<bool>,
) -> (String, i64) {
    let idp = MockIdp::start().await;
    let h = harness(&idp, SignupMode::Open, tweak, &[]).await;
    let u = h.user("shared@example.com", false).await;
    sqlx::query(
        "INSERT INTO user_identities (id, user_id, provider_id, subject, email_at_link)
         VALUES ($1, $2, 'corp', 'c-1', 'shared@example.com')",
    )
    .bind(Uuid::now_v7())
    .bind(u)
    .execute(h.pool())
    .await
    .unwrap();
    idp.set(|c| {
        c.sub = "m-1".into();
        c.email = Some("shared@example.com".into());
        c.email_verified = claim_verified;
    });
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    let linked = count(
        &h,
        &format!(
            "SELECT count(*) FROM user_identities WHERE user_id = '{u}' AND provider_id = '{PID}'"
        ),
    )
    .await;
    (
        if has_session(&hd) {
            "session".into()
        } else {
            location(&hd)
        },
        linked,
    )
}

/// (FIX-108, D-178 Q-R5-12) `link_existing_users`: off by default for a provider relying on
/// `trusted_email_domains` (it must not take over an account of another provider), on for a
/// provider with a verified-email claim; either default can be overridden per provider.
#[tokio::test]
async fn link_existing_users_switch() {
    let trusted = |p: &mut OidcProvider| p.trusted_email_domains = vec!["example.com".into()];
    // Trusted-domain provider, default: refused, nothing linked.
    let (out, linked) = link_attempt(trusted, None).await;
    assert_eq!(out, "/auth/login?error=email_linked_elsewhere");
    assert_eq!(linked, 0);
    // Explicitly on: links.
    let (out, linked) = link_attempt(
        |p| {
            trusted(p);
            p.link_existing_users = Some(true);
        },
        None,
    )
    .await;
    assert_eq!((out.as_str(), linked), ("session", 1));
    // Provider with the claim, default: links (unchanged behaviour).
    let (out, linked) = link_attempt(|_| {}, Some(true)).await;
    assert_eq!((out.as_str(), linked), ("session", 1));
    // Explicitly off for a claim provider: refused.
    let (out, linked) = link_attempt(|p| p.link_existing_users = Some(false), Some(true)).await;
    assert_eq!(out, "/auth/login?error=email_linked_elsewhere");
    assert_eq!(linked, 0);
}

#[tokio::test]
async fn wrong_audience_rejected() {
    let idp = MockIdp::start().await;
    idp.set(|c| c.aud = Some("someone-else".into()));
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=oidc_failed");
    assert!(!has_session(&hd));
}

#[tokio::test]
async fn domain_allow_list() {
    let idp = MockIdp::start().await;
    let h = harness(
        &idp,
        SignupMode::Open,
        |p| p.allowed_email_domains = vec!["corp.example".into()],
        &[],
    )
    .await;
    idp.identity("d1", "x@other.example", true);
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=email_domain_not_allowed");
    idp.identity("d2", "x@Corp.Example", true);
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
}

#[tokio::test]
async fn state_cookie_mismatch_and_missing() {
    let idp = MockIdp::start().await;
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (path, _c1) = authorize(&h, None).await;
    let (_, c2) = authorize(&h, None).await;
    let (st, hd) = callback(&h, &path, &c2).await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&hd), "/auth/login?error=oidc_state_invalid");
    assert!(!has_session(&hd));
    // No cookie at all.
    let (st, hd, _) = h.send(Method::GET, &path, &[], None).await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&hd), "/auth/login?error=oidc_state_invalid");
    // Tampered state with a matching cookie.
    let tampered = path.replacen("state=", "state=A", 1);
    let state_val = tampered
        .split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let (_, hd) = callback(&h, &tampered, &format!("__Host-aurora_oidc={state_val}")).await;
    assert_eq!(location(&hd), "/auth/login?error=oidc_state_invalid");
    assert_eq!(count(&h, "SELECT count(*) FROM users").await, 0);
}

#[tokio::test]
async fn expired_state() {
    let idp = MockIdp::start().await;
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (st, hd, _) = h
        .send(
            Method::GET,
            &format!("/v1/auth/oidc/{PID}/start"),
            &[],
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FOUND);
    let cookie = flow_cookie(&hd);
    // Forge an already-expired state with the real derived key.
    let flow = serde_json::json!({"p": PID, "n": "n", "v": "v", "r": "/", "e": 1});
    let sealed = h
        .state
        .derived
        .seal(
            aurora_crypto::Purpose::OidcState,
            format!("oidc:{PID}").as_bytes(),
            flow.to_string().as_bytes(),
        )
        .unwrap();
    assert_ne!(cookie, format!("__Host-aurora_oidc={sealed}"));
    let (_, hd) = callback(
        &h,
        &format!("/v1/auth/oidc/{PID}/callback?code=x&state={sealed}"),
        &format!("__Host-aurora_oidc={sealed}"),
    )
    .await;
    assert_eq!(location(&hd), "/auth/login?error=oidc_state_invalid");
}

#[tokio::test]
async fn wrong_nonce_rejected() {
    let idp = MockIdp::start().await;
    idp.set(|c| c.nonce = Some("not-the-nonce".into()));
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=oidc_failed");
    assert!(!has_session(&hd));
    assert_eq!(count(&h, "SELECT count(*) FROM users").await, 0);
}

#[tokio::test]
async fn expired_id_token_rejected() {
    let idp = MockIdp::start().await;
    idp.set(|c| c.exp_in = -3600);
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=oidc_failed");
}

#[tokio::test]
async fn bad_return_to_and_unknown_provider() {
    let idp = MockIdp::start().await;
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    for bad in [
        "https://evil.example/",
        "//evil.example",
        "/\\evil.example",
        "relative",
    ] {
        let uri = format!(
            "/v1/auth/oidc/{PID}/start?return_to={}",
            percent_encoding::utf8_percent_encode(bad, percent_encoding::NON_ALPHANUMERIC)
        );
        let (st, _, body) = h.send(Method::GET, &uri, &[], None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(body["error"]["details"]["fields"][0]["path"], "/return_to");
    }
    let (st, _, _) = h
        .send(Method::GET, "/v1/auth/oidc/nope/start", &[], None)
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = h
        .send(
            Method::GET,
            "/v1/auth/oidc/nope/callback?code=x&state=y",
            &[],
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

async fn jit_seed(h: &Harness) -> (Uuid, Uuid, Uuid) {
    let org = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, external_id) VALUES ($1,'acme','Acme','acme')",
    )
    .bind(org)
    .execute(h.pool())
    .await
    .unwrap();
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    for (id, slug) in [(a, "eng"), (b, "ops")] {
        sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1,$2,$3,$3)")
            .bind(id)
            .bind(org)
            .bind(slug)
            .execute(h.pool())
            .await
            .unwrap();
    }
    (org, a, b)
}

fn jit(p: &mut OidcProvider) {
    p.jit = Some(OidcJit {
        org_slug: "acme".into(),
        role: "member".into(),
        workspace_slugs: vec!["eng".into(), "missing".into()],
        workspace_role: String::new(),
    });
}

fn jit_approver(p: &mut OidcProvider) {
    p.jit = Some(OidcJit {
        org_slug: "acme".into(),
        role: "member".into(),
        workspace_slugs: vec!["eng".into()],
        workspace_role: "approver".into(),
    });
}

#[tokio::test]
async fn sso_jit_binds_as_approver_when_configured() {
    // RFE-012: `jit.workspace_role = approver` binds the JIT user as approver (never owner).
    let idp = MockIdp::start().await;
    idp.identity("j2", "jita@example.com", true);
    let h = harness(&idp, SignupMode::SsoJit, jit_approver, &[]).await;
    let (_org, eng, _ops) = jit_seed(&h).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
    assert_eq!(
        count(
            &h,
            &format!("SELECT count(*) FROM workspace_access WHERE workspace_id = '{eng}' AND role = 'approver'")
        )
        .await,
        1
    );
}

#[tokio::test]
async fn sso_jit_adds_membership_and_bindings() {
    let idp = MockIdp::start().await;
    idp.identity("j1", "jit@example.com", true);
    let h = harness(&idp, SignupMode::SsoJit, jit, &[]).await;
    let (org, eng, ops) = jit_seed(&h).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
    let role: String = sqlx::query_scalar(
        "SELECT m.role FROM org_members m JOIN users u ON u.id = m.user_id WHERE m.org_id = $1 AND u.email = 'jit@example.com'",
    )
    .bind(org)
    .fetch_one(h.pool())
    .await
    .unwrap();
    assert_eq!(role, "member");
    assert_eq!(
        count(
            &h,
            &format!("SELECT count(*) FROM workspace_access WHERE workspace_id = '{eng}'")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &h,
            &format!("SELECT count(*) FROM workspace_access WHERE workspace_id = '{ops}'")
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM users WHERE default_org_id IS NOT NULL"
        )
        .await,
        1
    );
    // Second sign-in is idempotent.
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
    assert_eq!(count(&h, "SELECT count(*) FROM org_members").await, 1);
}

/// (FIX-108, AUTH-1) A membership an admin removed is not restored by the next JIT sign-in;
/// an invitation afterwards works and clears the removal marker.
#[tokio::test]
async fn sso_jit_does_not_readmit_a_removed_member() {
    let idp = MockIdp::start().await;
    idp.identity("jr1", "jr@example.com", true);
    let h = harness(&idp, SignupMode::SsoJit, jit, &[]).await;
    let (org, eng, _ops) = jit_seed(&h).await;
    let owner = h.user("own@example.com", false).await;
    h.member(org, owner, "owner", "active").await;
    let (_, key) = h.api_key(owner, org, None, false).await;
    let auth = format!("Bearer {key}");

    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
    let jr: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'jr@example.com'")
        .fetch_one(h.pool())
        .await
        .unwrap();
    let members = format!("SELECT count(*) FROM org_members WHERE user_id = '{jr}'");
    let bindings = format!("SELECT count(*) FROM workspace_access WHERE user_id = '{jr}'");
    assert_eq!(count(&h, &members).await, 1);

    // An admin removes the member.
    let (st, _, v) = h
        .send(
            Method::DELETE,
            &format!("/v1/orgs/{org}/members/{jr}"),
            &[("authorization", &auth), ("origin", ORIGIN)],
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{v}");
    assert_eq!(count(&h, &members).await, 0);
    assert_eq!(count(&h, &bindings).await, 0);

    // Signing in again does not bring the membership or the bindings back.
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd), "the sign-in itself still works");
    assert_eq!(count(&h, &members).await, 0, "JIT must not re-admit");
    assert_eq!(count(&h, &bindings).await, 0);
    let session = header(&hd, "set-cookie")
        .into_iter()
        .find(|c| c.starts_with("aurora_session=aus_"))
        .map(|c| c.split(';').next().unwrap().to_owned())
        .unwrap();

    // An invitation afterwards works ...
    let (st, _, v) = h
        .send(
            Method::POST,
            &format!("/v1/orgs/{org}/invitations"),
            &[("authorization", &auth), ("origin", ORIGIN)],
            Some(serde_json::json!({"email": "jr@example.com", "role": "member", "workspace_ids": [eng]})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let mut tok = None;
    for _ in 0..200 {
        if let Some(m) = h
            .mail
            .sent()
            .into_iter()
            .rev()
            .find(|m| m.to == "jr@example.com")
        {
            tok = Some(m.link.split("token=").nth(1).unwrap().to_owned());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let tok = tok.expect("invitation mail");
    let (st, _, v) = h
        .send(
            Method::POST,
            "/v1/invitations/accept",
            &[("cookie", &session), ("origin", ORIGIN)],
            Some(serde_json::json!({"token": tok})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(count(&h, &members).await, 1);
    // ... and cleared the marker.
    assert_eq!(
        count(
            &h,
            &format!("SELECT count(*) FROM org_member_removals WHERE user_id = '{jr}'")
        )
        .await,
        0
    );
}

#[tokio::test]
async fn sso_jit_without_rule_is_signup_closed() {
    let idp = MockIdp::start().await;
    idp.identity("j2", "nojit@example.com", true);
    let h = harness(&idp, SignupMode::SsoJit, |_| {}, &[]).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=signup_closed");
    assert!(!has_session(&hd));
    assert_eq!(count(&h, "SELECT count(*) FROM users").await, 0);
}

#[tokio::test]
async fn invite_only_closed_unless_listed_admin() {
    let idp = MockIdp::start().await;
    idp.identity("i1", "stranger@example.com", true);
    let h = harness(&idp, SignupMode::InviteOnly, |_| {}, &["boss@example.com"]).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=signup_closed");
    idp.identity("i2", "Boss@example.com", true);
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM users WHERE email = 'boss@example.com' AND is_instance_admin"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn listed_verified_email_gets_instance_admin_on_signin() {
    let idp = MockIdp::start().await;
    idp.identity("a1", "root@example.com", true);
    let h = harness(&idp, SignupMode::Open, |_| {}, &["root@example.com"]).await;
    let (path, cookie) = authorize(&h, None).await;
    let (_, hd) = callback(&h, &path, &cookie).await;
    assert!(has_session(&hd));
    assert_eq!(
        count(&h, "SELECT count(*) FROM users WHERE is_instance_admin").await,
        1
    );
}

#[tokio::test]
async fn instance_lists_providers() {
    let idp = MockIdp::start().await;
    let h = harness(&idp, SignupMode::Open, |_| {}, &[]).await;
    let (st, v) = h.get("/v1/instance", &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["oidc_providers"][0]["id"], PID);
    assert_eq!(v["oidc_providers"][0]["display_name"], "Mock SSO");
}

#[tokio::test]
async fn dev_provider_is_listed_and_start_forwards_login_hint() {
    let h = Harness::with_config(|c| c.signup_mode = SignupMode::Open).await;
    let (st, v) = h.get("/v1/instance", &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["oidc_providers"][0]["id"], "dev");
    assert_eq!(
        v["oidc_providers"][0]["display_name"],
        "Development sign-in"
    );
    let _ = h.sign_in("hint@example.com").await;
    assert_eq!(h.idp.last_authorize()["login_hint"], "hint@example.com");
    assert!(
        !h.idp.last_authorize().contains_key("prompt"),
        "plain sign-in has no prompt"
    );
}

fn reauth_stamp_query() -> &'static str {
    "SELECT reauth_at IS NOT NULL FROM sessions ORDER BY created_at DESC LIMIT 1"
}

/// Run a `reauth=1` flow for the session `cookie`; returns `(callback status, location, set-cookie)`.
async fn reauth(h: &Harness, cookie: &str, hint: Option<&str>) -> (String, Vec<String>) {
    let (path, flow) = h
        .oidc_authorize_with(
            "dev",
            "&reauth=1&return_to=%2Faccount",
            hint,
            &[("cookie", cookie)],
        )
        .await;
    let ck = format!("{flow}; {cookie}");
    let (st, hd, _) = h.send(Method::GET, &path, &[("cookie", &ck)], None).await;
    assert_eq!(st, StatusCode::FOUND);
    (location(&hd), header(&hd, "set-cookie"))
}

/// docs/04 §OIDC "Re-authentication": `prompt=login&max_age=0`, same user, fresh `auth_time`,
/// then `sessions.reauth_at` is stamped on the existing session (no new session).
#[tokio::test]
async fn reauth_stamps_the_session() {
    let h = Harness::with_config(|c| c.signup_mode = SignupMode::Open).await;
    let s = h.sign_in("ann@example.com").await;
    assert!(!count_bool(&h, reauth_stamp_query()).await);
    let sessions_before = count(&h, "SELECT count(*) FROM sessions").await;

    let (loc, cookies) = reauth(&h, &s.cookie, Some("ann@example.com")).await;
    let q = h.idp.last_authorize();
    assert_eq!(
        (q["prompt"].as_str(), q["max_age"].as_str()),
        ("login", "0")
    );
    assert_eq!(loc, "/account");
    assert!(
        !cookies.iter().any(|c| c.starts_with("aurora_session=aus_")),
        "re-authentication issues no new session"
    );
    assert_eq!(
        count(&h, "SELECT count(*) FROM sessions").await,
        sessions_before
    );
    assert!(count_bool(&h, reauth_stamp_query()).await);

    // The stamp is what account deletion checks: it is accepted now.
    let (st, _, v) = h
        .send(
            Method::DELETE,
            "/v1/me",
            &[("cookie", &s.cookie), ("origin", ORIGIN)],
            None,
        )
        .await;
    // (sole owner of the auto-created org: the reauth gate passed, the last-owner rule answers)
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("last_owner"))
    );
}

async fn count_bool(h: &Harness, sql: &str) -> bool {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(h.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn reauth_refusals() {
    let h = Harness::with_config(|c| c.signup_mode = SignupMode::Open).await;
    let a = h.sign_in("ann@example.com").await;
    let _b = h.sign_in("bob@example.com").await;

    // Needs a live session.
    let (st, _, v) = h
        .send(Method::GET, "/v1/auth/oidc/dev/start?reauth=1", &[], None)
        .await;
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("unauthenticated"))
    );

    // A different user authenticating at the provider is refused; nothing is stamped.
    let (loc, _) = reauth(&h, &a.cookie, Some("bob@example.com")).await;
    // (FIX-152) A failed re-authentication returns to the page that started it.
    assert_eq!(loc, "/account?reauth_error=reauth_user_mismatch");
    // A stale `auth_time` (older than 60 s) is refused.
    h.idp.set(|c| c.auth_time_ago = Some(120));
    let (loc, _) = reauth(&h, &a.cookie, Some("ann@example.com")).await;
    assert_eq!(loc, "/account?reauth_error=reauth_stale");
    h.idp.set(|c| c.auth_time_ago = None);
    // (FIX-108) An IdP that ignores `max_age` and omits `auth_time` does not re-authenticate.
    h.idp.set(|c| c.omit_auth_time = true);
    let (loc, _) = reauth(&h, &a.cookie, Some("ann@example.com")).await;
    assert_eq!(loc, "/account?reauth_error=reauth_stale");
    // An `auth_time` in the future beyond the clock skew is refused too.
    h.idp.set(|c| {
        c.omit_auth_time = false;
        c.auth_time_ago = Some(-3600);
    });
    let (loc, _) = reauth(&h, &a.cookie, Some("ann@example.com")).await;
    assert_eq!(loc, "/account?reauth_error=reauth_stale");
    h.idp.set(|c| {
        c.omit_auth_time = false;
        c.auth_time_ago = None;
    });
    // An unverified e-mail never re-authenticates.
    h.idp
        .identity("dev-ann@example.com", "ann@example.com", false);
    let (path, flow) = h
        .oidc_authorize_with("dev", "&reauth=1", None, &[("cookie", &a.cookie)])
        .await;
    let ck = format!("{flow}; {}", a.cookie);
    let (_, hd, _) = h.send(Method::GET, &path, &[("cookie", &ck)], None).await;
    assert_eq!(location(&hd), "/?reauth_error=email_unverified");
    let stamped: i64 = count(
        &h,
        "SELECT count(*) FROM sessions WHERE reauth_at IS NOT NULL",
    )
    .await;
    assert_eq!(stamped, 0);
    let (st, _, v) = h
        .send(
            Method::DELETE,
            "/v1/me",
            &[("cookie", &a.cookie), ("origin", ORIGIN)],
            None,
        )
        .await;
    // FIX-157 (D-317): no operation asks for a re-authentication any more; account deletion is
    // answered by its own rules (ann is the sole owner of her auto-created org).
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("last_owner"))
    );
}

/// Fetch the `user.login` denied audit metadata with `reason`; the audit write is asynchronous.
async fn denied_meta(h: &Harness, reason: &str) -> serde_json::Value {
    for _ in 0..50 {
        let row: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT metadata FROM audit_log WHERE action = 'user.login' AND outcome = 'denied' \
             AND metadata->>'reason' = $1 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(reason)
        .fetch_optional(h.pool())
        .await
        .unwrap();
        if let Some(m) = row {
            return m;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("no denied audit row with reason {reason}");
}

/// (FIX-152) A stale `auth_time` returns to the page with `reauth_error`, and the audit row
/// carries the age so an administrator can see how far off the provider is.
#[tokio::test]
async fn reauth_stale_returns_to_page_and_records_age() {
    let h = Harness::with_config(|c| c.signup_mode = SignupMode::Open).await;
    let a = h.sign_in("ann@example.com").await;
    h.idp.set(|c| c.auth_time_ago = Some(600));
    let (loc, _) = reauth(&h, &a.cookie, Some("ann@example.com")).await;
    assert_eq!(loc, "/account?reauth_error=reauth_stale");
    let m = denied_meta(&h, "reauth_stale").await;
    let age = m["auth_time_age_s"].as_i64().expect("auth_time_age_s");
    assert!((600..=605).contains(&age), "age {age}");
    assert!(m.get("auth_time_missing").is_none());
}

#[tokio::test]
async fn reauth_missing_auth_time_is_recorded() {
    let h = Harness::with_config(|c| c.signup_mode = SignupMode::Open).await;
    let a = h.sign_in("ann@example.com").await;
    h.idp.set(|c| c.omit_auth_time = true);
    let (loc, _) = reauth(&h, &a.cookie, Some("ann@example.com")).await;
    assert_eq!(loc, "/account?reauth_error=reauth_stale");
    let m = denied_meta(&h, "reauth_stale").await;
    assert_eq!(m["auth_time_missing"], true);
    assert!(m.get("auth_time_age_s").is_none());
}

/// (FIX-152) A provider `error` in a re-authentication flow returns to the page; a bad state, or a
/// failure of a normal sign-in, still goes to the login page.
#[tokio::test]
async fn reauth_provider_error_and_unchanged_login_failures() {
    let h = Harness::with_config(|c| c.signup_mode = SignupMode::Open).await;
    let a = h.sign_in("ann@example.com").await;

    let (path, flow) = h
        .oidc_authorize_with(
            "dev",
            "&reauth=1&return_to=%2Fadmin%2Forgs%3Fa%3D1",
            Some("ann@example.com"),
            &[("cookie", &a.cookie)],
        )
        .await;
    let state = path
        .split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let denied = format!("/v1/auth/oidc/dev/callback?error=access_denied&state={state}");
    let ck = format!("{flow}; {}", a.cookie);
    let (_, hd) = callback(&h, &denied, &ck).await;
    assert_eq!(location(&hd), "/admin/orgs?a=1&reauth_error=oidc_failed");

    // Invalid state with a valid cookie, and no cookie at all: the login page.
    let bad = "/v1/auth/oidc/dev/callback?code=x&state=garbage";
    let (_, hd) = callback(&h, bad, &ck).await;
    assert_eq!(location(&hd), "/auth/login?error=oidc_state_invalid");
    let (_, hd) = callback(&h, &path, &a.cookie).await;
    assert_eq!(location(&hd), "/auth/login?error=oidc_state_invalid");

    // A normal sign-in with an unverified e-mail.
    h.idp
        .identity("dev-new@example.com", "new@example.com", false);
    let (path, flow) = h.oidc_authorize_with("dev", "", None, &[]).await;
    let (_, hd) = callback(&h, &path, &flow).await;
    assert_eq!(location(&hd), "/auth/login?error=email_unverified");
}
