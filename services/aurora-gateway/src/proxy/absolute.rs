//! Absolute-form `http://` requests.

use super::{Proxy, Target};
use crate::guard::normalize_host;
use crate::pipeline::Scheme;
use crate::{Body, guidance, hygiene};
use http::{Request, Response};
use hyper::body::Incoming;

impl Proxy {
    pub(super) async fn handle_absolute(
        self: &std::sync::Arc<Self>,
        req: Request<Incoming>,
        client: std::net::IpAddr,
    ) -> Response<Body> {
        let uri = req.uri();
        let (Some(auth), Some("http")) = (uri.authority(), uri.scheme_str()) else {
            return guidance::response(&guidance::not_a_proxy_request());
        };
        let host = normalize_host(auth.host());
        let port = auth.port_u16().unwrap_or(80);
        let (identity, lane, stamp) = match self.authenticate(req.headers(), client).await {
            Ok(x) => x,
            Err(e) => return guidance::response(&e),
        };
        // (RFE-025) BYO admission applies to absolute-form requests too.
        if let Err(e) = self.byo_gate(&identity, client, req.method().as_str(), &host) {
            return guidance::response(&e);
        }
        // A WebSocket is a tunnel: it takes a slot like a CONNECT. Other requests take none.
        let upgrading = hygiene::requested_upgrade(req.headers()).is_some();
        let slot = match upgrading
            .then(|| self.take_slot(identity.credential_id))
            .transpose()
        {
            Ok(s) => s,
            Err(e) => return guidance::response(&e),
        };
        // (P2-FU-2) Registered for as long as the request, its answer or its WebSocket lasts, so
        // that a freeze or BYO tightening refuses or closes it.
        let t = Target {
            held: self.hold(&identity, client, stamp, slot).await,
            identity,
            lane,
            scheme: Scheme::Http,
            host,
            port,
        };
        // Closed while the connection was being admitted: the handler is not asked, so no
        // approval is opened and no grant used up.
        if t.held.is_killed() {
            let http1 = req.version() <= http::Version::HTTP_11;
            return self.answer_killed(&t, req.method().as_str(), http1, false);
        }
        self.process(&t, req).await
    }
}
