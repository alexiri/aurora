//! (P6-MIX-2, D-528(p)) A harness names the address it was given in its own texts about a failing AI
//! service. That address is the router's, which a person is never to meet: what they read is what
//! they read before, the endpoint's.

use aurora_protocol::runner::ModelChoice;

use crate::harness::HarnessEvent;

#[derive(Debug, Clone)]
pub struct Shown {
    /// `127.0.0.1:<port>`, as the harness knows it.
    given: String,
    /// What it stands for in this turn.
    shown: String,
}

impl Shown {
    pub fn new(router_url: &str, choice: &ModelChoice) -> Self {
        // With more than one key there is no telling whose service a text is about.
        let endpoint = choice
            .routes
            .is_none()
            .then(|| reqwest::Url::parse(&choice.base_url).ok())
            .flatten()
            .and_then(|u| {
                let host = u.host_str()?.to_owned();
                Some(u.port().map_or(host.clone(), |p| format!("{host}:{p}")))
            });
        Self {
            given: router_url.trim_start_matches("http://").to_owned(),
            shown: endpoint.unwrap_or_else(|| "the AI service".to_owned()),
        }
    }

    /// The event as a person is to read it. An error's message is rewritten wherever it names the
    /// address; of the answer's text, which is the model's, only the harness's own sentence about
    /// its gateway.
    pub fn event(&self, event: HarnessEvent) -> HarnessEvent {
        let sentence = |text: String| {
            let said = format!("inference gateway ({})", self.given);
            if text.contains(&said) {
                text.replace(&said, &format!("inference gateway ({})", self.shown))
            } else {
                text
            }
        };
        match event {
            HarnessEvent::Error { code, message } => HarnessEvent::Error {
                code,
                message: message
                    .replace(&format!("http://{}", self.given), &self.shown)
                    .replace(&self.given, &self.shown),
            },
            HarnessEvent::TextDelta {
                message_id,
                delta,
                reply_to,
            } => HarnessEvent::TextDelta {
                message_id,
                delta: sentence(delta),
                reply_to,
            },
            other => other,
        }
    }
}
