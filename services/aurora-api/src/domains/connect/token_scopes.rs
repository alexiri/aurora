//! (FIX-339, SEC-195; docs/09 §3.4 `apps[].refuse.token_scopes`) A pasted token's own scopes,
//! read from the app with the token before it is accepted, and again when an account is tested.
//! The gateway makes the same read before it first uses a stored one.

use super::env::Env;
use super::probe::{self, ProbeCause, ProbeFail, Vars};
use aurora_registry::manifest::{Probe, ProbeMethod, RefusedScopes};
use aurora_registry::snapshot::{AppEntry, Snapshot};
use aurora_registry::template::Template;

/// The prefix of the `status_reason` of an account whose token is refused; what follows is the
/// package's sentence for a person.
pub const TOKEN_REFUSED: &str = "token_refused: ";
/// The API error code, and the account test's detail code.
pub const CODE: &str = "token_scope_refused";

/// The refused scopes of an app, when it declares any.
pub fn rule(app: &AppEntry) -> Option<&RefusedScopes> {
    app.refuse.as_ref().and_then(|r| r.token_scopes.as_ref())
}

pub enum Verdict {
    Allowed,
    /// The token has a refused scope.
    Refused,
    /// Its scopes could not be read: nothing is known about it, so it is not accepted.
    Unread(ProbeFail),
}

/// Reads the token's record on the host its credential is used on: an instance-bound app's
/// instance, else the app's first host.
pub async fn read(
    env: &Env,
    snap: &Snapshot,
    app: &AppEntry,
    rule: &RefusedScopes,
    v: &Vars<'_>,
) -> Verdict {
    let host = if app.instances.is_some() {
        Some("{instance}".to_owned())
    } else {
        snap.hosts
            .iter()
            .find(|h| h.app_id == app.app_id && !h.host.contains('*'))
            .map(|h| h.host.clone())
    };
    let Some(url) = host.and_then(|h| Template::parse(&format!("https://{h}{}", rule.path)).ok())
    else {
        return Verdict::Unread(ProbeFail::of(None));
    };
    let probe = Probe {
        method: ProbeMethod::Get,
        url,
        expect_status: vec![200],
        label: None,
        metadata: Default::default(),
    };
    match probe::run(env, snap, app, &probe, v).await {
        Ok(out) => match out.record.as_ref().and_then(|r| rule.found_in(r)) {
            Some(false) => Verdict::Allowed,
            Some(true) => Verdict::Refused,
            None => Verdict::Unread(ProbeFail {
                status: Some(200),
                cause: ProbeCause::Unexpected,
                host: None,
            }),
        },
        Err(f) => Verdict::Unread(f),
    }
}
