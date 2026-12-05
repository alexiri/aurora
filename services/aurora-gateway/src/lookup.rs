//! (P6-CARD-1) The network half of an approval card's lookups (`docs/06 §Approval holds`): one
//! guarded `GET` with the connection's credential already injected into the request by the
//! caller, and a bounded read of the answer. What to ask and how to read the answer are the
//! package's declaration (`aurora_summary::template::plan_lookups`, `read_takes`); the
//! credential is opened by the caller (`decide/card_lookups.rs`) and never reaches this module
//! except inside the request it sends.
//!
//! Every way a read can go wrong ends as a [`NotVerified`] reason of the closed list; nothing
//! the upstream says reaches a card except the values the declared pointers lead to.

use crate::pipeline::PreparedRequest;
use crate::upstream::Upstream;
use aurora_core::limits::CARD_LOOKUP_CONCURRENCY;
use aurora_summary::template::NotVerified;
use http::{StatusCode, header};
use http_body_util::BodyExt;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Sends the reads of cards. It has its own guarded [`Upstream`] (the same destination guard,
/// egress proxy and extra CAs as agent traffic) so that a stuck upstream of a lookup never
/// shares a connection pool with, or waits behind, an agent's request.
pub struct Runner {
    upstream: Arc<Upstream>,
    /// Lookups in flight in this gateway; one more waits for a place (inside its own wall time).
    permits: Semaphore,
}

impl Runner {
    #[must_use]
    pub fn new(upstream: Arc<Upstream>) -> Self {
        Self {
            upstream,
            permits: Semaphore::new(CARD_LOOKUP_CONCURRENCY),
        }
    }

    /// Takes one of the places for lookups in flight; held until dropped.
    pub async fn place(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.permits.acquire().await.ok()
    }

    /// Sends `p` and reads its answer, which must be a `200` of at most `max` bytes
    /// (`CARD_LOOKUP_RESPONSE_MAX`, or `CARD_FIND_RESPONSE_MAX` for a page of a list) that is
    /// not compressed and carries none of `needles` (forms of a credential placed in the
    /// address). Redirects are never followed: the answer to the one request is all there is.
    ///
    /// # Errors
    /// The reason the answer cannot back a card.
    pub async fn fetch(
        &self,
        p: PreparedRequest,
        needles: &[Vec<u8>],
        max: usize,
    ) -> Result<Vec<u8>, NotVerified> {
        match self.answer(p, needles, max).await? {
            (StatusCode::OK, body) => Ok(body),
            _ => Err(NotVerified::Error),
        }
    }

    /// [`Runner::fetch`] with the status the upstream answered: the body of anything but a
    /// `200` is never read (it comes back empty).
    ///
    /// # Errors
    /// As [`Runner::fetch`], for a request that got no answer or a `200` that cannot be read.
    pub async fn answer(
        &self,
        p: PreparedRequest,
        needles: &[Vec<u8>],
        max: usize,
    ) -> Result<(StatusCode, Vec<u8>), NotVerified> {
        let resp = match self.upstream.send(p).await {
            Ok(r) => r,
            Err(e) if e.status() == StatusCode::GATEWAY_TIMEOUT => {
                return Err(NotVerified::TimedOut);
            }
            Err(_) => return Err(NotVerified::Unreadable),
        };
        let status = resp.status();
        if status != StatusCode::OK {
            return Ok((status, Vec::new()));
        }
        // The answer must arrive as bytes this module can read as they are.
        if resp
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
        {
            return Err(NotVerified::Unreadable);
        }
        let declared = resp
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok());
        if declared.is_some_and(|n| n > max) {
            return Err(NotVerified::TooLarge);
        }
        if echoes(needles, resp.headers().values().map(|v| v.as_bytes())) {
            return Err(NotVerified::Unreadable);
        }
        let mut body = resp.into_body();
        let mut out: Vec<u8> = Vec::new();
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                return Err(NotVerified::Unreadable);
            };
            if let Ok(data) = frame.into_data() {
                if out.len() + data.len() > max {
                    // Never cut and read: a cut document could show a value the whole denies.
                    return Err(NotVerified::TooLarge);
                }
                out.extend_from_slice(&data);
            }
        }
        if echoes(needles, std::iter::once(out.as_slice())) {
            return Err(NotVerified::Unreadable);
        }
        Ok((status, out))
    }
}

/// Whether any of `haystacks` holds any of `needles`.
fn echoes<'a>(needles: &[Vec<u8>], haystacks: impl Iterator<Item = &'a [u8]>) -> bool {
    haystacks.into_iter().any(|h| {
        needles
            .iter()
            .any(|n| !n.is_empty() && h.windows(n.len()).any(|w| w == n.as_slice()))
    })
}

#[cfg(test)]
mod tests {
    use super::echoes;

    #[test]
    fn a_needle_anywhere_in_the_answer_is_an_echo() {
        let needles = vec![b"s3cret-token".to_vec()];
        assert!(echoes(
            &needles,
            std::iter::once(&b"{\"x\":\"..s3cret-token..\"}"[..])
        ));
        assert!(!echoes(&needles, std::iter::once(&b"{\"x\":\"fine\"}"[..])));
        assert!(!echoes(&[], std::iter::once(&b"anything"[..])));
        assert!(!echoes(&[Vec::new()], std::iter::once(&b"anything"[..])));
    }
}
