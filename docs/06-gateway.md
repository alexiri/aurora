# 06 — The Gateway

Phase: **0** (database lane: phase 2). Binary: `aurora-gateway`.

The gateway turns "an agent with no secrets" into "an agent that can use
exactly what it was granted". It is a tokio/hyper/rustls service, PID 1 in its
container, horizontally scalable.

## Listeners

| Port | Name | Reachable from | Serves |
|------|------|----------------|--------|
| 4102 | **proxy** | sandboxes, BYO agents | Phase 0: plain TCP. **From phase 1 (RFE-002): TLS only** (see *Proxy listener TLS* below): inside the TLS session, `CONNECT host:port`; absolute-form `http://` requests; (phase 2) database wire protocols (the database lane's transport is specified with that lane and MUST also be TLS-only). **Nothing else**: origin-form requests get 400 `not_a_proxy_request`. |
| 4103 | **internal** | API replicas and monitoring only | `GET /healthz`, `GET /readyz` (phase 0–2: snapshot loaded + DB reachable; **from phase 3 (RFE-014)** three states — `ready` 200, `degraded` 200 (serving from cache), `down` 503; `?strict=true` makes `degraded` 503; see *Operation during a Postgres outage*), `GET /metrics`, `GET /internal/v1/status` (instance id, snapshot hash, cache sizes, pending holds). Auth: `Authorization: Bearer <internal secret>` except health/metrics (phase 2, RFE-007: any key of the internal-secret ring, `X-Aurora-Key-Id` naming it; the status response lists the ring's key **ids**, `08 §4`). |

The proxy port is raw TCP and cannot sit behind an HTTP path router. External
BYO agents reach it directly (LoadBalancer/NodePort). The advertised address is
configured separately (`gateway.advertised_proxy_url`). Phase 0 said "VPN
recommended" because the listener was plaintext; from phase 1 the listener is
TLS-only and that caveat no longer applies (restricting source networks remains
good practice).

### Library fetch (removed; P5-SKLIB-1, D-448)

The gateway had an internal route `POST /internal/v1/library-fetch` (phase 4, P4-GSL, D-149, SEC-84) through
which the API read skill-library files with an app connection's credential. **It no longer exists.** A skill
library is an https git URL read by the API itself with the git smart-HTTP protocol over `http_instance`
(the same destination guard and `gateway.allowed_private` rule as any API-side fetch of an operator-trusted
address), with an optional sealed read-only token that is not an app credential (`10 §Git skill library`,
C-1125, SEC-148). An API replica of the previous release that still calls the route gets 404 and records a
transient refresh error that the next pass of the new release clears (`docs/operator/upgrades.md`). The
`library` block of a manifest is still parsed and ignored (`09 §3.4 library`).

### Account test (internal; phase 5, P5-UX-14, D-335, C-943, SEC-129)

The internal listener serves `POST /internal/v1/account-test` for the checks of Test that only the gateway
can make, because an account's credential is used only here. Same internal-secret auth and reachability as
the other internal routes (API replicas only, never a sandbox); a per-organization token-bucket limiter
(20/s per gateway, 5/s per organization; `aurora_gateway::limiter`, formerly the library fetch's).

`{ org_id, connection_id, check: "database"|"mint"|"fresh" }` → `{ result: "ok"|"rejected"|"unreachable"|"unexpected"|"not_testable", detail?: { host?, code? } }`.

* `database`: a login to the connection's database through the gateway's own guarded dialler (private-address
  refusal, `gateway.allowed_private`, the egress proxy, the connection's TLS settings) up to `ReadyForQuery`,
  then the socket is closed. **No statement is ever sent.** A server `ErrorResponse` is `rejected`; a dial
  failure or timeout `unreachable` (with the host); TLS or protocol failures `unexpected` (code `tls` or
  `protocol`). The server's own text is never returned.
* `mint`: one `token.mint` of a hook-minted token through the token manager (the same call a request would
  make; the refreshed credentials are stored as for any refresh). `fresh`: refresh a token that is expiring so
  the API's probe does not judge a stale one. A mint or refresh that asks for re-authorization is `rejected`
  (and marks the connection, as it always does). (FIX-295) A refresh whose token endpoint the destination guard
  refuses is `unreachable` with that host.

The route writes no health itself: the API stores the result (`last_test_*`, C-1033). It answers 404
`connection_not_found` for a connection outside the named organization and 400 for a malformed request.

### Proxy listener TLS (phase 1, RFE-002)

Owner decision (D-44): **one TLS proxy listener, used by in-cluster and external
clients alike; no plaintext listener exists.** `Proxy-Authorization` (the `aug_`,
`aub_`, `auc_` token) and the `CONNECT` preamble therefore never cross a network
unencrypted.

- **Protocol**: TLS 1.2+ (rustls, aws-lc-rs provider; TLS 1.3 preferred, no
  legacy suites) terminated *before* any HTTP parsing. ALPN offers only
  `http/1.1` (proxy requests are HTTP/1.1; `h2` is not offered on this
  listener). Inside the session the semantics are exactly those of this
  document (authentication, lanes, errors). The client's `CONNECT` tunnel then
  carries the *inner* TLS (or the open-lane byte pipe) over the outer TLS session.
- **A plaintext connection** (first bytes are not a TLS ClientHello) is closed
  immediately without a response (nothing parseable to answer, and no credential
  is read); the gateway counts it in `gateway_proxy_plaintext_refused_total`.
- **Server certificate source** (default, recommended): a **leaf issued by the
  gateway CA** (`ca.pem`), `serverAuth` EKU, ECDSA P-256, validity
  `PROXY_TLS_LEAF_VALIDITY` (30 days), regenerated in memory and hot-swapped
  when < 10 days remain (no restart, no stored key). Rationale: every hosted
  sandbox and every BYO container config already trusts this CA, so no new trust
  distribution is needed. The SAN set is the union of: the host of
  `gateway.advertised_proxy_url`; the host of `gateway.sandbox_proxy_url`, the
  sandbox-facing proxy address in the boot document (`11`, FIX-010); the in-cluster service names (`aurora-gateway`,
  `aurora-gateway.<ns>`, `aurora-gateway.<ns>.svc`,
  `aurora-gateway.<ns>.svc.cluster.local`) and the gateway's fixed address on
  the podman `aurora-sandbox` network (`10.89.250.2`, `docs/operator/runners.md`;
  introduced by the phase-0 compose stack) when it is local; and `gateway.proxy_tls.names` (extra DNS
  names/IPs, e.g. a LoadBalancer hostname). A client connecting by a name not in
  the SAN set fails verification — operators add the name, they do not disable
  verification. Because `aurora-gateway generate-ca` mints the CA with
  `pathlen 0` the proxy leaf is a leaf of that CA (no intermediate).
- **Optional operator-supplied certificate**: `gateway.proxy_tls.cert_file` +
  `key_file` (PEM chain + key, reloaded on change) replace the CA-issued leaf —
  for example a publicly trusted certificate on the external name so BYO hosts
  need no CA for the outer leg. The certificate must cover every name clients
  use; startup refuses a missing/unreadable pair or an expired certificate,
  naming the key. Clients that use this mode still need `ca.pem` for the *inner*
  MITM leaves (unchanged).
- **Client side**: every Aurora-controlled client verifies the server
  certificate against the gateway CA bundle (plus the system roots when an
  operator certificate is in use) and the name it dialled: the supervisor's
  loopback forwarder (`12`), `aurora run`, and the container config (`08 §10`).
  Verification is never optional.
- **Client caveats for BYO tooling** (documented in the dashboard Connect tab
  and the operator guide): the proxy URL is `https://…` and the HTTPS proxy leg
  must be trusted *separately* from the origin leg by clients that distinguish
  them (curl and git need `--proxy-cacert` / `http.proxySSLCAInfo`; the
  container config sets the equivalent env where one exists and
  `proxy_ca_path` otherwise); Node's global `fetch`/`https` need an HTTPS-capable
  proxy agent (`undici` `ProxyAgent`, `https-proxy-agent`); Python needs
  `urllib3` ≥ 2 (TLS-in-TLS) on Python ≥ 3.10; Go's `net/http` and Chromium
  support `https://` proxies natively; stock Java (`HttpsURLConnection`) does
  **not** speak TLS to a proxy and needs a client library that does. A tool that
  cannot talk to an HTTPS proxy cannot use the gateway directly; the supported
  workaround is a local forwarder (`aurora run --forward`, which listens on
  loopback and speaks TLS upstream — the same pattern as the sandbox
  supervisor) rather than a plaintext listener. The conformance matrix in `18`
  pins which clients are verified.

### Subcommands

- `aurora-gateway serve` — normal operation.
- `aurora-gateway generate-ca --out <dir>` — mints the CA (ECDSA P-256,
  10-year validity, `CN=Aurora Gateway CA <instance>`, key usage certSign,
  pathlen 0) and writes `ca.pem` + `ca.key` (0600). Refuses to overwrite.
  The CA MUST be minted by this command (consistent key-identifier scheme); an
  operator-supplied CA is accepted if it is a CA cert with an ECDSA P-256 or
  RSA-2048+ key.
- `aurora-gateway check-snapshot --snapshot <file> --fixtures <dir>` — offline
  mode used by `aurora plugin test`: loads a snapshot, runs fixture requests
  through the real matcher, injection and summary code against recorded
  upstreams; prints results as JSON. (FIX-385) It decides a request that matches no tool as the
  live gateway does: for an app with `grants.block_untooled: true` (every method) or `writes`
  (all but `GET`, `HEAD`, `OPTIONS`) the result is `refused: app_untooled_blocked`, not "no tool";
  the order is the live one (`app_path_refused`, the app's `refuse` rules, the ambiguous-tool
  refusal, then this). A case for such a request expects `refused: app_untooled_blocked`.

## Credential authentication

- Every `CONNECT` and absolute-form request MUST carry
  `Proxy-Authorization: Basic base64(<user>:<token>)`. Missing or invalid →
  `407` with `Proxy-Authenticate: Basic realm="aurora"` and error
  `proxy_auth_required`.
- `<user>`: any value selects the **MITM lane**, except `open` which selects the
  **open lane**.
- `<token>`: an `aug_`, `aub_` or `auc_` credential. Lookup by SHA-256 hash in
  `gateway_credentials` (cached `GATEWAY_RESOLVE_CACHE_TTL`, invalidated by
  `aurora_gateway_invalidate` scope `credential`/`agent`). (phase 3, RFE-013: an `agent` credential with a maximum age carries `expires_at`; once past it the answer is 407 `proxy_auth_required` with `details.reason = "agent_token_expired"`; the gateway writes `last_used_at` at most once a minute per credential.) Rejected when revoked,
  expired, the agent's workspace/org is gone, or the org has no active owner
  (org suspended; FIX-050: an ownerless org silently breaks every credential
  of the org — the claim sync's owner-integrity floor, `04 §OIDC role claims`,
  prevents creating one, and `GET /v1/admin/overview` reports any that exist).
  Context credentials are accepted until
  `expires_at` (turn end + `CONTEXT_CREDENTIAL_GRACE`). (FIX-050) Every
  CONNECT-auth refusal is logged (`connect_auth_refused`, warn) with a reason
  class — `unknown | revoked | expired | no_active_owner | frozen |
  store_unavailable` — the credential kind when known and the source address,
  never token material or its hash, and counted in
  `aurora_gateway_connect_refused_total{reason}`; the answers themselves are
  unchanged (no request-log row exists at this stage, so the log line and the
  metric are the only observability).
- (phase 2, RFE-006) Also rejected when the agent is **effectively frozen**
  (agent, workspace or org, `04 §Freeze`): 403 `frozen` (`details.level`), not
  407 — the credential is fine, the principal is paused. The frozen flags are part
  of the cached identity (invalidated by scopes `agent`, `workspace`, `org`); on
  such an invalidation the gateway **closes the live tunnels and WebSockets** of
  the affected credentials and answers requests held for approval with 403
  `frozen`.
- Resolution yields the **request identity**: `{ credential_id, kind,
  agent_id, workspace_id, org_id, conversation_id?, turn_id?, context_label?,
  principals }` where, in phase 0, `principals = {agent_id} ∪ {user ids with
  can_use on the workspace}` (resolved once per connect, cached with the
  credential).
  **From phase 2 (RFE-005, D-49)** the roster is gone: `principals = {agent_id}`
  and the identity carries `speaker_user_id?` — the person who authored the turn
  the credential is bound to. It is set only for **hosted `context` credentials**
  (minted by the API at `turn.deliver` from `turns.speaker_user_id` when the turn's
  `speaker_kind = person`; stored in `gateway_credentials.speaker_user_id`) and
  only while that user still has `can_use` on the workspace (checked at connect
  resolution; invalidated with the `workspace`/`org` scopes). Every other
  credential — `boot`, `agent` (BYO), BYO `context` (the agent mints those itself,
  so a conversation id it names proves nothing), and context credentials of
  turns with no person speaker (schedule, webhook, watch, peer, system, bot or
  agent speakers) — has **no speaker**.
  **(phase 4, P4-GRP-1, D-131, SEC-71) Group principals.** When the identity has a
  speaker, `principals = {agent_id} ∪ speaker_group_ids`: the ids of the groups **of the
  agent's own org** that contain the speaker (`03 §Planned changes`, `group_members`;
  read once per resolution with the `can_use` check, one indexed query, never per
  request). A speaker without `can_use` has no speaker and therefore no group ids
  ((phase 5, P5-APIGAP-4, SEC-138) the gateway's `can_use` is the API view's law restated
  for the gateway role: a person suspended in the workspace fails it, through a direct or
  a group binding, and the suspension's `user` invalidation drops their cached identities at
  once); a
  request without a speaker carries none, so `group` identities never match
  speakerless traffic (`07 §Rule anatomy`). The set is capped by `GROUPS_PER_USER`
  (100). It is part of the cached identity and is dropped and re-resolved by the
  scopes `agent`, `workspace`, `org` **and the new scope `user`** (`id` = the user:
  every cached identity whose `speaker_user_id` is that user, the cheap
  invalidation for a membership change, `05 §Gateway cache invalidation`); the
  identity cache keeps a secondary index by speaker for it. A request already in the
  pipeline finishes with the identity it started with; the next one re-resolves. The
  policy crate stays pure: it receives the set, it never loads groups.

### BYO admission (phase 2, RFE-025)

For `aug_` credentials and BYO `auc_` credentials (kinds `agent` and BYO
`context`) the gateway applies three more checks, in this order, **after** the
credential has authenticated (so an unauthenticated prober learns nothing) and
the freeze check, and before the lane is chosen. They run for every `CONNECT` and
absolute-form request (the identity cache carries the inputs; no DB on the hot path).

1. **BYO posture** (`08 §11.9`). Effective posture `disabled` — instance
   `byo.enabled = false`, instance floor, org or workspace — → **403
   `byo_disabled`** (`details.level`), not 407. The posture is part of the cached
   identity (invalidated by scopes `agent`, `workspace`, `org`); on such an
   invalidation the gateway closes the live tunnels and WebSockets of the affected
   BYO credentials and answers requests held for approval with 403 `byo_disabled`
   (approvals `abandoned`), exactly as for `frozen`. The order is: the 403 is
   answered, the approval is abandoned (never released upstream), then the tunnel
   closes (D-97).
2. **Source address.** If the agent has an **effective source list**
   (`08 §11.9`), the client address must lie inside one of its CIDRs, else **403
   `source_not_permitted`** (`details.source` = the address the gateway saw,
   `details.manage_url`). The client address is **only** the transport peer of
   the TLS connection, with one exception: when the peer lies inside
   `gateway.trusted_proxies` (CIDRs, default empty; the gateway's own key — the
   API's `server.trusted_proxies` does not apply), the connection **must begin
   with a PROXY protocol v1/v2 header** and the address in it is used (a layer-4
   load balancer or NodePort SNAT hides the real address otherwise; configure the
   balancer to send PROXY or to preserve the source address). A connection from a
   trusted proxy without that header, or a PROXY header from any other peer, is
   closed before the TLS handshake. HTTP headers (`X-Forwarded-For`, `Forwarded`)
   are **never** consulted: the client controls everything inside the tunnel.
   IPv4-mapped IPv6 peers are normalised to IPv4 before matching. Behind a NAT
   the list must contain the NAT's egress address; if the gateway only ever sees
   a load balancer's address (no PROXY header, balancer not preserving source),
   every request fails closed.
   A refusal is counted (`aurora_gateway_byo_refused_total{reason}`,
   `reason ∈ posture|source|context_required`), logged at most once per
   credential per minute, and recorded as one `request_log` row per credential
   per minute (`outcome = blocked`, `reason = source_not_permitted`) so owners can
   see attempted use of a leaked token.
3. **Context credential required.** Applies later, in the MITM pipeline, once
   injection selection has run: if the agent's effective `byo_require_context`
   is true, the credential is an `aug_` (not `auc_`), and at least one candidate
   is selected (`07 §Injection selection`) → **403 `context_credential_required`**
   before any approval is created or any value fetched (`details.mint`). Open-lane
   tunnels are not affected (BYO credentials never get the lane anyway).

## Lanes

| Lane | Selected by | Gateway sees | Injection | Approvals |
|------|-------------|--------------|-----------|-----------|
| **MITM** (default) | any username except `open` | method, path, headers, bounded body prefix | yes | held per request |
| **Open** (tunnel) | username `open` **and** a credential holding the `browser` capability (phase 1, RFE-003) | host and port only | **never** | a decision that would need approval refuses the CONNECT |
| **Database** (phase 2) | DB wire protocol on the proxy port | each statement | gateway logs in with stored credentials | statement-level, same machinery (`21`) |

The open lane exists for browsers (TLS interception breaks bot defences and
browsers cannot install the CA). It keeps credential auth, host-level policy
(block / approval → refuse with 403 / rate limit → 429), the destination guard,
and writes one request-log row per tunnel with byte counts. It never applies
the credentialed Default Rule and never injects (the Default Rule also never applies to governed LLM hosts, `07 §Why the Default Rule skips LLM hosts`, RFE-023); it **does** apply the
uncredentialed default (`07 §Evaluation`), so under the `credentialed_only`
egress posture browsers reach only allow-listed hosts, and it applies the LLM
posture (governed LLM hosts are refused under `sanctioned_only`, since nothing
can be injected in a tunnel).

### Open-lane admission and posture (phase 1, RFE-003)

Phase 0 gave every credential the open lane unconditionally (any client that set
the username `open` got an uncredentialed tunnel under the default `open` egress
posture). From phase 1 the open lane is admitted in this order, **before** any
policy evaluation, with the first failure refusing the `CONNECT`:

1. **Capability** (RFE-003 c). The authenticated credential must hold the
   **`browser` capability** (`gateway_credentials.capabilities`, `08 §7`). Only
   `aub_` boot credentials can hold it, and only when the sandbox's boot was
   started with it (`11 §The boot document`: the sandbox image declares it and
   the effective posture is not `disabled`). `aug_` BYO agent tokens and `auc_`
   context credentials never hold it → 403 `open_lane_not_permitted`. A client
   that merely sets the username `open` therefore gains nothing.
2. **Posture** (RFE-003 a). The **effective open-lane posture** is the strictest
   of instance, org and workspace (`08 §11.1`), ordered `enabled` <
   `allowlist_only` < `disabled`:
   - `disabled` → 403 `open_lane_disabled` (details `manage_url`);
   - `allowlist_only` → the target host:port must be covered by the allow-list
     of **every level that sets `allowlist_only`**: instance → the instance
     baseline allow-list; org → org egress allow-list ∪ baseline; workspace → the
     workspace's `uncredentialed_allowlist`. Matching uses the CONNECT-time
     semantics of `07 §CONNECT-time evaluation` (an allow-list entry that carries
     a `path` does **not** admit a tunnel). An explicit allow rule that is fully
     knowable at CONNECT time also admits (as for `credentialed_only`). Otherwise
     403 `blocked_by_egress_policy` with `details.open_lane = true`;
   - `enabled` → no extra restriction.
3. Then: destination guard, LLM posture, **CONNECT-time policy evaluation**
   (`07 §CONNECT-time evaluation`), tunnel, one request-log row.

The posture is read from the cached effective governance and the workspace's
published policy generation (no DB on the hot path; invalidation scopes `org`
and `workspace`), so changing it takes effect for the next `CONNECT`; open
tunnels end at the idle limit or when the client closes them.

### Tunnel limits (FIX-106, REVIEW-5 GWT-1/GWT-2)

Everything inside a `CONNECT` is attacker-paced, so every phase has a bound (all in
`aurora_core::limits`, `02 §Limits`):

| Bound | Value | Applies to |
|-------|-------|------------|
| `TUNNEL_HANDSHAKE_TIMEOUT` | 10 s | the inner TLS handshake of a MITM tunnel (from the `200` to a completed handshake) and the dial of an open-lane tunnel (a slow dial answers 504 `upstream_timeout`) |
| `TUNNEL_HEADER_TIMEOUT` | 30 s | the head of each request inside a MITM tunnel (hyper's header-read bound, which needs a timer: the inner HTTP builder has one). It also bounds the wait for the next request on a keep-alive HTTP/1 tunnel |
| `GATEWAY_BODY_IDLE_TIMEOUT` | 60 s (FIX-180, D-395, C-1040) | the body of every proxied request (absolute-form `http://` and inside a MITM tunnel): no body byte for the limit answers `408 request_body_timeout`, closes the HTTP/1 connection and writes the request-log row. An idle limit, not a total one: a slow body that keeps moving continues. Not a setting |
| `TUNNEL_IDLE_TIMEOUT` | 600 s (the WebSocket idle value) | **every** tunnel kind: open-lane tunnels, MITM tunnels (no bytes in either direction and no request in flight; a request held for approval is in flight, not idle) and upgraded WebSockets |
| `TUNNEL_PER_CREDENTIAL_MAX` | 64 | concurrent tunnels of one credential (a plain `http://` WebSocket counts as one); the next `CONNECT` or plain WebSocket is answered 429 `rate_limited` (`details.limit = "concurrent_tunnels"`, `retry-after: 5`) |
| `TUNNEL_TOTAL_MAX` | 4096 | concurrent tunnels of the gateway (same answer, `details.scope = "total"`) |

A refusal by a cap increments `aurora_gateway_tunnel_refused_total{scope="credential"|"total"}`.
The slot is held for the tunnel's whole life, an upgraded WebSocket included, and released when it ends, for any reason. The tunnel's place in the live-tunnel registry lasts as long, so a freeze, a revoked credential, a BYO tightening or the end of an agent token closes it.

A plain `http://` upload and streamed answer are dropped whether or not the other side is reading, and the client sees a connection that breaks off, never a message that looks whole. A request in either kind of connection (plain `http://` or a TLS tunnel) whose answer has not started is refused at once, grace or not; answers already going out keep the grace, which starts when the credential has been read again, and a TLS tunnel is closed as a whole. It is refused while it waits for its decision (held for approval, among others; its approval is abandoned and nothing is sent upstream), and after the decision, while the upstream is dialled, its answer is awaited or the answer is read in full for a check. A request that was not yet sent is not sent; one already sent may have been applied upstream. A request dropped this way after the pipeline has handed over its decision has exactly one request-log row (no `byo_refused` row besides it), with its `approval_id` where it has one; the approval stays as it was decided, and the refusal says `x-should-retry: false` with no `retry-after`, since the request may have been applied. The refusal is the one a new request would get: the freeze's, the BYO rule's (403, a source address or a required context credential included), the token's end, the 503 of `§Outage` when the credential cannot be read, otherwise (revoked, expired or gone) 407 `proxy_auth_required`. A held push that has already started its answer says the refusal on the sideband, or breaks off where there is none. A request closed while it was being admitted is refused before its handler starts, so it opens no approval and uses up no grant. A database login closed during admission answers 57P03 when the credential cannot be read, otherwise 28000.

The expiry of an agent token comes with the identity the connection was admitted with. An invalidation that arrives between resolving the credential and registering the tunnel is noticed at registration and the credential is read again before anything is done with it; without one, registration reads nothing.

Each open connection's credential is read again on its own task, and at registration, within 5 s (the wait for a database connection included). A read that takes longer counts as a database that cannot be read: the connection closes at once with that 503.

A held push refused this way after its decision gets the line `The push may have been applied; check the branch.` on the sideband, before the refusal. A request body that stops arriving after the decision was returned is logged once, by that decision's row.

## Database lane (phase 2, P2-DBL-1, D-80)

Spec: `21 §Phase 2 — Database lane`; invariant SEC-60. Code: `services/aurora-gateway/src/db/`
(engine-agnostic core: synthetic request, stored endpoint, authorizer) and `db/pg/` (PostgreSQL
wire adapter: `wire`, `server`, `relay`); classification is the `aurora-sqlclass` crate (links
libpg_query, used by the gateway only).

**Sniffing.** After the PROXY header (when present) and before the TLS check, the first 8 bytes
decide: a PostgreSQL `SSLRequest`, `GSSENCRequest`, `CancelRequest` or protocol-3 `StartupMessage`
(length and code consistent) enters the lane; a TLS record or HTTP goes where it went before. A
`StartupMessage` without TLS is answered with a FATAL error (28000) and closed **before** any
password is requested. `SSLRequest` → `S` and a TLS handshake whose certificate is chosen by SNI:
`<connection_id>.db.aurora.internal` gets a leaf from the gateway CA, anything else the listener's
own certificate. (Direct-TLS ALPN `postgresql` is not supported; clients use `SSLRequest`.)

**Login.** User = connection id (a UUID), password = the agent's gateway credential, requested as
cleartext password inside TLS; `database` and other startup parameters are ignored. Order: resolve
the credential (unknown → 28P01; frozen → 28000 `frozen`; store down → 57P03), BYO posture and
source address (`byo_gate`, as HTTP), then admission of the connection by id: it must belong to the
credential's organization and workspace (or the org), be `active`, belong to an app with a
`database: { engine: postgres }` section that the org's app posture allows, and be **selected for
the agent by an allow rule** (grant). Unknown id and missing grant give the same answer (42501).
Only then are the stored credentials opened (`host`, `port`, `dbname`, `user`, `password`,
optional `sslmode` (default `require`), `ca_pem`) and the gateway opens **its own** server
session through the guarded dial (the platform database is refused by address and port, SEC-06):
`sslmode` `disable`, `allow`/`prefer` (TLS first, plaintext only if the server answers `N`),
`require` (TLS, **verified** (FIX-106, D-178 Q-R5-7): against the stored `ca_pem` when there is one
(chain, as libpq's `verify-ca`), otherwise chain **and host name** against the system roots, so the
stored password is never sent to a server that cannot prove who it is), `verify-ca`, `verify-full`
(both against `ca_pem`, or the system roots without one). `allow`/`prefer` are opportunistic by
definition and never verify. A private CA is handled by storing its certificate as `ca_pem`; where
that is impossible the connection carries the **explicit opt-out** `tls_verification = off` (the
`postgresql` package's "Server certificate check" field, only offered under `require`, stored in the
connection's non-secret metadata): it is named, it is recorded in the `connection.create` /
`connection.reconnect` audit row (`metadata.tls_verification = "off"`), the dashboard shows a warning on
the connection, and every session that uses it is logged and counted
(`aurora_gateway_db_tls_unverified_total`). A stored `ca_pem` always wins over the opt-out;
`verify-ca` and `verify-full` ignore it;
authentication with cleartext, MD5 or SCRAM-SHA-256. A login the server refuses is relayed to the
agent as a FATAL error with a **fixed text per class** (28P01 "the database rejected the stored
credentials; ask a workspace admin to check this connection", 08006 for a TLS/verification or protocol
failure, 08001 for an unreachable or refused destination): the upstream server's own error text and
the connection's details (host, role, TLS error) go to the gateway log only (FIX-106, DB-3); the
exchange itself is never relayed. The client then gets
`AuthenticationOk`, the server's `ParameterStatus` messages, a **gateway-generated**
`BackendKeyData` and `ReadyForQuery`. Live sessions are registered with the tunnel registry, so a
freeze, a revoked credential or a tightened BYO posture ends them (FATAL 57P01).

**Classification** (`aurora-sqlclass::classify`, off the async runtime through a bounded pool,
1 MiB cap, parse tree walked completely). Classes, strictest wins for multi-statement strings:
`transaction` (BEGIN/COMMIT/ROLLBACK/SAVEPOINT, `SET TRANSACTION`, `DEALLOCATE`, `CLOSE`, `FETCH`,
`PREPARE` follows its body, safe session settings `extra_float_digits`, `application_name`,
`timezone`, `datestyle`, `intervalstyle`, `bytea_output`, `client_min_messages`; never policy
checked), `read` (SELECT without locking clause, data-modifying CTE or INTO; SHOW; `EXPLAIN`
without `ANALYZE`; `COPY … TO STDOUT`), `write` (INSERT/UPDATE/DELETE/MERGE, `COPY FROM STDIN`,
`SELECT … FOR UPDATE/SHARE`), `ddl` (CREATE/ALTER/DROP/TRUNCATE/COMMENT/GRANT/REVOKE/RENAME,
CREATE TABLE AS, SELECT INTO, REFRESH MATERIALIZED VIEW), `admin` (everything else: VACUUM,
ANALYZE, other `SET`/`RESET`, LISTEN/NOTIFY, DO, CALL, EXECUTE, `EXPLAIN ANALYZE`, any function
not in the pure-function allow-list (unqualified or `pg_catalog`)). **Always refused** (SQLSTATE
42501, never sent): `ALTER SYSTEM`, `SET ROLE`/`RESET ROLE`/`SET SESSION AUTHORIZATION`, `COPY …
PROGRAM` and `COPY` to or from a server-side file, `LOAD`, `lo_import`/`lo_export`/`lo_from_bytea`/
`lo_put`, `dblink*`, `postgres_fdw*`, `pg_read_*`, `pg_ls_*`, `pg_stat_file`, `pg_file_*`,
`pg_reload_conf`, `pg_rotate_logfile`, `pg_promote`, `set_config`, `SET` of
`standard_conforming_strings`/`backslash_quote`/`escape_string_warning`/`client_encoding` (they
would make the server read the text differently from the classifier), foreign-data-wrapper, server
and user-mapping DDL, `CREATE EXTENSION` of `dblink`/`postgres_fdw`/`file_fdw`/`adminpack`,
fast-path function calls (`F`), anything unparsable (including statements the parser rejects
because of nesting depth) and anything over 1 MiB. The gateway always starts its server session
with `client_encoding=UTF8`.

**Policy.** A statement of class *c* (not `transaction`, not an empty query) is the synthetic
request `POST https://<connection_id>.db.aurora.internal/<c>` evaluated by the same policy engine
(`decide.rs`): the connection is the winning credential, the app's tool whose host/path match
(`*.db.aurora.internal`, `/read`, `/write`, `/ddl`, `/admin`) is the tool, the statement text is the
body for rule conditions. Verdict handling is the HTTP one: allowed, needs approval (the card shows
the statement redacted lexically of literals and comments and clamped to 2,000 characters; the
agent's connection simply waits), blocked or rate limited. A refusal is an `ErrorResponse`
(severity ERROR, SQLSTATE `42501`, the guidance message and `manage_url` text); policy or approval
stores unavailable give `57P03`. Every decided statement writes a `request_log` row with
`lane = db`, `method = POST`, the synthetic host and path, `connection_id`, `tool_id` and rule.

**Protocol state.** Simple `Query`: classified and judged before it is forwarded. Extended
protocol: `Parse` classifies (an always-refused or unparsable text is refused at once; a text that
is merely not allowed by policy parses fine) and records the statement; `Bind` records the portal
with the statement it was bound to; **`Execute` is where policy is applied**, once per portal (a
suspended portal's repeated `Execute` is not re-judged), so each execution is one decided request.
Name reuse the server would reject (`Parse` of an existing named statement, `Bind` to an existing
named portal) is rejected by the gateway with the server's SQLSTATEs (42P05, 42P03), so the table
the gateway judges by cannot diverge from what the server will run; `Bind`/`Execute` of unknown
names are rejected (26000, 34000); portals are forgotten when the server is idle after a `Sync`.
A refusal inside a pipeline follows PostgreSQL's error protocol: the gateway first has the server
finish what was already sent (a synthetic `Sync`, whose `ReadyForQuery` it holds back), writes its
`ErrorResponse` in order, discards messages up to the client's `Sync` and answers that with the
status; if the server was inside a transaction it is aborted with a failing statement whose
response is swallowed, so the server really is in the aborted state (`25P02`, `COMMIT` rolls back).
Client messages above 16 MiB end the session; `Terminate` ends it; `COPY` data messages are
relayed without inspection (the statement that started the copy was judged).

**Cancel.** `BackendKeyData` carries a random gateway `(pid, key)`; the server's pair is kept in a
registry (removed with the session). A `CancelRequest` (plain, or inside TLS) for a live gateway
pair makes the gateway send the real `CancelRequest` over a fresh guarded connection; unknown pairs
get no answer.

## LDAP lane (phase 5, P5-CERN-ADDONS, D-251)

Spec: `90 D-251`; manifest `09 §3 ldap`; invariant SEC-110. Code: `services/aurora-gateway/src/ldap/`
(`ber` the codec, `filter` the RFC 4515 grammar, `client` the LDAPS client, `mod` the request
translation) and the hook in `decide.rs` (`PreparedRequest.ldap`) and `proxy/mod.rs`
(`ldap_answer`).

**Not a new listener.** An agent reaches an LDAP app as it reaches any HTTPS app: CONNECT to
`<app id>.ldap.aurora.internal:443` through the proxy, the gateway's MITM leaf for that name, then
`POST /search` with a JSON body. The pipeline is unchanged up to step 12: the host entry identifies
the app, the tool (`POST /search`) is matched, the grant, rules, approval holds and rate limits
decide, and nothing is injected (an LDAP app declares no credentials). What differs is step 13:

**The lane answers instead of forwarding.** `decide` marks the prepared request with the app's
approved `ldap` block **only** when the request won a *granted connection* of that app (the
transport rule of `§MITM lane` applies: TLS to the claimed port). A request on an LDAP host without
that mark is answered without reaching a directory, and the refusal says what to do (FIX-153,
D-306, C-892): plain HTTP → `400 ldap_https_required` (with the HTTPS URL); otherwise
`403 ldap_no_connection` with `details.reason` — `not_connected` (no connection of the app in scope;
`connect_url`, `access_url`), `not_granted` (a connection exists, none granted to this agent;
`access_url`) or `no_app` (no installed LDAP app has this host). For a credential-free app (C-895)
the message leads with `access_url`, where one **Give access** creates the connection (FIX-154,
C-896). The proxy then reads the body (≤ 16 KiB,
else 413 `ldap_request_invalid`), builds the query and runs it; the request-log hook sees the
answer's status like an upstream answer.

**Request** `POST /search`: `{ "filter": "(uid=jdoe)", "attributes": ["mail"], "scope": "sub",
"base": "OU=Users,DC=cern,DC=ch", "limit": 10 }`. Only `filter` is required; unknown keys and any
other path or method are refused. Rules (each failure is `400 ldap_request_invalid`, before any
connection): the filter is RFC 4515, ≤ 1 KiB, depth ≤ 8, ≤ 64 terms, extensible match refused, every
attribute it names on the app's list; `attributes` ⊆ the list (default: the whole list); `scope` is
`sub` (default), `one` or `base`; `base` is the manifest's `base_dn` or below it (case-insensitive,
an escaped comma is not a separator); `limit` is clamped to `max_entries`.

**Directory conversation** (`client.rs`): guarded dial (or the egress proxy) to `server:port`, TLS
with the certificate verified for `server` (system roots plus the gateway's extra CA bundle; `xldap.cern.ch`'s
certificate is issued by CERN Root Certification Authority 2, which is in no public store, so a deployment that
uses `cern-phonebook` adds that root to `tls.extra_ca_bundle`, D-252), an
anonymous simple bind (LDAPv3), one `SearchRequest` (derefAliases never, sizeLimit `max_entries+1`,
timeLimit 10 s, attributes = the request's), an unbind. Only those three PDUs can be encoded — the
client has no code for add, modify, delete, modifyDN, compare, extended operations or controls.
Referrals (`SearchResultReference`) are skipped. Messages over 4 MiB, malformed BER, a wrong message
id or an unexpected operation end the exchange as `502 ldap_unavailable`; a refused bind or search
is `502 ldap_refused` with the gateway's own text (the server's diagnostic is logged at warn level
only, never sent to the agent); a stalled directory is `504 ldap_timeout` after 10 s (or
`gateway.upstream_header_timeout` when longer); a destination the guard refuses is the usual
`destination_refused` guidance.

**Response** `200`: `{ "entries": [{ "dn": "...", "attributes": { "mail": ["..."] } }], "truncated":
false }`. Only requested attributes on the app's list are returned, spelled as the manifest spells
them; values that are not UTF-8 or longer than 4 KiB are dropped, ≤ 100 values per attribute;
more than `max_entries` entries are cut and `truncated` is true.

## Person-pinned servers (phase 5, P5-CALDAV, D-275)

Spec: `90 D-275`; manifest `09 §3.4 own_server`; contract `C-845`; invariant SEC-109. Code:
`services/aurora-gateway/src/resolve.rs` (the resolver), `decide.rs` (the TLS rule),
`crates/aurora-registry/src/identify.rs` (`identify_own_server_app`, `origin_of`) and, for connect,
`services/aurora-api/src/domains/connect/service/own_server.rs`.

**Resolution.** A request's origin (`host:port`) is looked up as before: a static package claim, a
registered instance, a governed LLM endpoint or a reserved host that covers it wins, and then no
person-pinned connection is considered. Otherwise the resolver takes the connections, in scope, of
the snapshot's `own_server` apps whose stored `hosts` metadata contains exactly that origin
(case-insensitive). Those are the candidates: grants, read-only, `x-aurora-connection-id` and 409
`multiple_connections` apply as for any app. Two different apps pinning one origin fail closed (no
credential, a warning). A connection that did not pin the origin (another host, another port, the
same host over `http`) is never a candidate, so the request is uncredentialed.

**Injection.** The snapshot's synthetic `own_server_hosts` entry supplies the `inject` stages and the
tools' `{connection}` host matches any origin of the app. The credential leaves **only over TLS to the
pinned port** (SEC-04/FIX-104's rule, with the request's own port as the claimed one; the loopback
exemption exists only under the test flag). A host that a static claim covers *after* connect (a
package update) is no longer injectable: the static claim wins at once.

**Connect** never sends the credential to an origin before checking it: the entered URL and every
redirect, principal and calendar-home origin must be `https`, pass the destination guard (private
ranges only under `gateway.allowed_private`) and be held by no static claim, registered instance,
governed LLM endpoint or Aurora address (`server_host_claimed`); Google (`caldav_needs_oauth`) and
Microsoft (`caldav_unsupported`) hosts are refused first. At most four origins are stored.

## Secret-link lane (phase 5, P5-ICS, D-273)

Spec: `90 D-273`; manifest `09 §3.4 secret_link`; contract `C-843`; invariant SEC-107. Code:
`services/aurora-gateway/src/decide/link.rs` (admission), `src/seclink.rs` (fetch, cache) and the
hook in `proxy/mod.rs` (`PreparedRequest.link`). The pattern is the database lane's (`§Database lane`,
D-80) for one HTTP `GET`: the **URL is both the credential and the destination**, and the agent never
sees it.

**Not an app host.** A secret-link app has no `hosts[]` entry. An agent requests
`https://<connection_id>.link.aurora.internal/` (CONNECT through the proxy, the gateway's MITM leaf
for that name, as for `*.db`), and `handle_with` takes the request off the normal path: the
connection id comes from the host label, the connection is resolved by id, and the same engine,
approvals, rate limits, Read only (FIX-133) and request log as any tool request decide the
synthetic `GET /` (the tool is the manifest's `read_calendar`; a `HEAD` is decided as the `GET` it
stands for). Order: no connection, not a secret-link connection or not granted to this agent → 403
`access_restricted` (one answer, no enumeration); disabled or needing reconnect → 403; method other
than `GET`/`HEAD` → 405 `method_not_allowed`; then policy, approval hold (the summary names the
connection and the real **host**, never the URL) and the rate limit. Only after admission is the
stored credential decrypted. Any request on a `*.link.aurora.internal` host that does not leave the
decision path with the lane's own mark is refused 403 `link_no_connection`: nothing on that host is
ever forwarded as received.

**Fetch.** The agent controls no part of the request: its path and query are ignored (and not
logged), and of its headers only `Accept` goes upstream (never `Cookie`, `Authorization`, `Range`,
conditional or proxy headers). The gateway sends `GET` to the stored URL exactly (`https` only) through
`Upstream::send`, so the **destination guard** applies to every dial (private ranges only under
`gateway.allowed_private`; cloud metadata, link-local and Aurora's own addresses never), and the
**org and workspace egress policy** is evaluated on the real host of every hop as for an
uncredentialed request (`seclink::Hops`; a verdict other than allow refuses the hop: a hold is
impossible mid-fetch, and the open-lane posture is not consulted). At most `SECRET_LINK_REDIRECTS_MAX`
(3) redirects are followed, `https` only; a `3xx` and its `Location` never reach the agent.

**Answer.** The body is read up to `SECRET_LINK_RESPONSE_MAX` (20 MiB; larger → 502
`link_response_too_large`, nothing cached) within 30 s. Only `Content-Type` is passed on, with a gateway
`ETag` (a hash of the body) and `Age`; `Set-Cookie`, `Location` and the upstream's cache headers are
dropped. Upstream 404/410 → 404 `link_not_found`; a guard or policy refusal, or a redirect to `http`
or a private address → 403 `link_destination_refused`; another status → 502 `link_upstream_error`;
a timeout → 504; no answer → 502 `link_unreachable`; more than three redirects → 502
`link_too_many_redirects`. The FIX-104 echo check uses the stored URL and its path-with-query (raw and
percent-encoded; never single segments, a calendar id legitimately fills a body) over the headers and
the whole body: a match is 502 `upstream_echoed_credential`.

**Cache** (D-273(g)). A complete `200` body is kept in the serving replica's memory for
`SECRET_LINK_CACHE_TTL` (300 s), keyed by `(connection id, credential version)` (a reconnect bumps
`credentials_version`, so the old body is never served; older versions of a connection are replaced),
bounded by `SECRET_LINK_CACHE_MAX_BYTES` (64 MiB, least recently used evicted; a body over the bound is
not cached). **Admission runs first, every time**: the lookup comes after grant, policy, approval and
Read only, so a body cached for one caller never reaches one that could not fetch it. The upstream's
`no-store` is overridden (the cache is private to the connection's admitted callers). A hit is an
ordinary 200 request-log row with no `upstream_status` (no upstream call; `error_code` stays null,
because every reader treats a non-null `error_code` as a failure); an `If-None-Match` equal to the gateway's `ETag` gets
`304` with no upstream call. The cache is registered with the invalidation hub and dropped on a
change of the connection (reconnect, disable, delete), of its workspace or organization, and on a
full resync. Never on disk, never shared between replicas (each fetches once).

**Logs and traces.** The request-log row, the approval summary, the span and every error carry the
synthetic host, the connection id, the app and tool, and at most the real host: the real path and
query appear nowhere.

### Send mode: outgoing webhooks (phase 5, P5-WEBHOOK-2, D-320, C-909, C-910, SEC-127)

A `secret_link` app with `mode: send` makes the same host a **send** lane: the agent posts the **slot
values** (a JSON object) and the gateway posts the message the person's template renders to the stored
URL. Code: `src/decide/link/webhook.rs` (admission), `src/webhook_send.rs` (the post), the pure model in
`crates/aurora-webhook`. The order is fixed:

1. admission as above (grant, status, Read only, the policy verdict for `<method> /`), then the org
   switch (403 `outgoing_webhooks_disabled`);
2. the configured method only (405), `Content-Type: application/json` (415 `webhook_content_type`), a
   body ≤ `WEBHOOK_VALUES_MAX` (413 `values_too_large`);
3. the values against the slots (422 `invalid_slot { slot, rule }`), **before any approval exists**;
4. `X-Aurora-Dry-Run: 1`: the masked body (200, `dry_run: true`), nothing sent, not rate-counted, never
   held by an `ask` verdict (a deny still refuses; the header is remembered by the hygiene step like the
   other `x-aurora-*` ones and never forwarded);
5. the approval hold (the summary lists the slot values by name: `aurora_summary::slots`), re-reading the
   grant and policy on release;
6. the rate take: both fixed windows (`gw:wh:<connection>:minute|day`) in one all-or-nothing consume on the
   shared counters (D-119), at the lowest of the instance (live `outgoing_webhooks.*` settings), the org's
   `settings.outgoing_webhooks` and the connection's `config.rate`; 429 `webhook_rate_limited`;
7. the render, the only point where the sealed URL, secret values and signing secret are opened (413
   `rendered_too_large`);
8. the post: `Content-Type`, `User-Agent: Aurora-Webhook/1`, `X-Aurora-Delivery`, the configured headers
   (only to the stored origin, never to a host a redirect names) and `X-Aurora-Signature` when signing is
   on. Nothing from the agent's request. `307`/`308` resend the method, body and a fresh signature;
   `301`/`302`/`303` continue as a body-less `GET`; ≤ 3 `https` hops, destination guard and egress policy
   on each. `WEBHOOK_TIMEOUT` (15 s), **no retry, no cache**.

The answer: the receiver's status (404/410 become 404 `link_not_found`), `Content-Type` and `Retry-After`,
`X-Aurora-Delivery`, the body cut at `WEBHOOK_RESPONSE_MAX` with `X-Aurora-Truncated: 1`, the echo check
(the URL, its path-with-query raw and percent-encoded, every secret value and the signing secret of at
least 6 characters; a hit is 502 `upstream_echoed_credential`). A gateway refusal carries the `Errors` body
and `X-Aurora-Error: <code>`: 403 `link_destination_refused`, 502 `link_unreachable
{ may_have_been_delivered: false }` (nothing was sent: the guard, the lookup or the connect failed),
504 `webhook_timeout { may_have_been_delivered: true }`. The **request-log row** has no column for a send's
facts, so its `path` is the synthetic `/?delivery_id=<uuid>&slots=a,b&bytes=<n>&dry_run=0|1`: slot
**names**, the rendered size and the delivery id, never a value, a header, the path or the URL.

## MITM lane: connect-time resolution

On `CONNECT host:port` the gateway builds a **ResolvedHost** for
(credential, host) and caches it for `GATEWAY_RESOLVE_CACHE_TTL` under keys
prefixed by org and workspace (so invalidation can drop whole scopes):

1. **Policy view**: published org and workspace generations + derived rules +
   default actions (`07`), filtered to rules whose targets can match this host
   (network patterns, app hosts of the snapshot, connection/secret hosts).
2. **App candidates**: snapshot host index lookup by host (exact first, then
   suffix patterns, longest suffix wins), giving `(package, app, host entry)`
   tuples whose claim is not lost to another package. For each app, the
   workspace's and org's `active` connections of that app (with `tenant_host`
   equal to the request host when the host entry is tenant-bound).
   (Phase 2, D-74) The host is also looked up in the **registered app
   instances** visible to the org (instance-wide and the org's own, `09 §3.4
   Instance-bound hosts`), exact host match only: a hit yields the app's
   `{instance}` host entries with `{instance}` = the request host, and only
   connections whose `instance_id` is that instance are candidates. The
   instance list is cached per org and dropped by the `org` invalidation scope
   (instance-wide changes invalidate every org).
   (Phase 5, D-231, FIX-145) A host may carry several registrations with
   disjoint **base paths** (`its.cern.ch` + `/jira` for jira-dc, + `/confluence`
   for confluence-dc), so at connect time the host lookup yields every
   registration on the host with its `base_path`; the choice among them is made
   per request (the path is not known at `CONNECT`), in step 5 of the pipeline:
   - the request belongs to a registration when the path normalized by step 3
     (the same path tool matching uses) is the base path itself or starts with
     base path + `/` (segment boundary: `/jira` does not cover `/jira2` or
     `/JIRA`); a registration without a base path covers every path; among
     several matches the longest base path wins;
   - that registration's app, host entries and connections are the only
     instance candidates for the request; a request on the host outside every
     registered base path matches no instance, so no instance connection is a
     candidate and nothing is injected (fail closed, as for an unknown host);
   - app and tool identification (step 5: host-entry `path_prefix`, tool
     `path`, `params`), `{path.N}` in approval summaries and every other manifest
     decision use the **app path**, the normalized path with the base path
     removed (`/jira/rest/api/2/myself` → `/rest/api/2/myself`; the base path
     itself → `/`);
   - the upstream request, the audit `path` and the approval display keep the
     **full** path.
   Static claims, LLM hosts and secrets stay host-level and are unaffected.
   `default_host` connections have no base path.
3. **Secret candidates**: workspace and org secrets whose `host_pattern`
   matches (path patterns are evaluated per request).
4. **LLM candidates**: if the host is an LLM provider host (`08 §LLM
   providers`), the LLM secrets for that provider/endpoint.
5. **Injection selection** (`07 §Injection selection`): from the candidates,
   only those selected by allow-rules whose identities match the request
   identity. Ungranted candidates are kept separately for guidance.
6. **App availability**: if the org posture is `restricted`, apps not available
   to the workspace are removed and remembered for `app_unavailable`.

Credential ciphertext/refs may be cached; **plaintext is fetched lazily** at
injection time and cached in a separate, zeroizing, 60 s in-memory cache keyed
by `(SecretRef, version)`.

TLS is then terminated with a leaf certificate for the requested host
(SAN = host or IP; validity 7 days; signed by the gateway CA; cached in an LRU
of 10 000 entries; regenerated when <1 day remains). ALPN offers `h2` and
`http/1.1`; the upstream connection negotiates independently.

## Per-request pipeline (MITM lane)

Order is normative. Policy is decided before any credential is decrypted or
minted.

1. **Header hygiene.** Strip and remember Aurora request headers:
   `x-aurora-connection-id`, `x-aurora-batch-id`, `x-aurora-batch-label`,
   `x-aurora-batch-total` (each ≤ `BATCH_HEADER_MAX`; invalid → ignored), and
   (P6-CARD-3) `x-aurora-context` (`§Context hints and lists`: only when given once and
   reading one way). **Every** `x-aurora-*` header is removed, also spelled with `_`.
   Drop hop-by-hop headers and `Proxy-*`.
2. **Destination guard.** IP-literal hosts are judged immediately; names are
   resolved through the guarded resolver at dial time. Refuse (403
   `destination_refused`) every address in this table unless covered by
   `gateway.allowed_private` (CIDRs, IPs, hostnames, `*.suffix`); the table is one
   function (`aurora_core::ranges`) shared by the gateway and the API's connect/probe
   guard (FIX-106):

   | Family | Refused |
   |--------|---------|
   | IPv4 | `0.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10` (CGNAT), `127.0.0.0/8`, `169.254.0.0/16`, `172.16.0.0/12`, `192.0.0.0/24`, `192.0.2.0/24`, `192.168.0.0/16`, `198.18.0.0/15` (benchmarking), `198.51.100.0/24`, `203.0.113.0/24`, `224.0.0.0/4` (multicast), `240.0.0.0/4` (reserved, includes broadcast) |
   | IPv6 | `::`, `::1`, `::/96` (IPv4-compatible), `fc00::/7` (ULA), `fe80::/10`, `fec0::/10` (site-local), `ff00::/8`, `2001::/32` (Teredo), `2001:db8::/32`, `64:ff9b:1::/48`, `100::/64` (discard) |
   | Translated | an address that **embeds** an IPv4 address is judged by the embedded address: IPv4-mapped `::ffff:0:0/96`, NAT64 `64:ff9b::/96`, 6to4 `2002::/16` (so `64:ff9b::a00:1` is `10.0.0.1`; one embedding a public IPv4 address is public). An IPv4 CIDR in `allowed_private` does not open the translated forms of its range |

   Cloud-metadata addresses (169.254.169.254, fd00:ec2::254, and their translated
   forms) only by exact-IP entry.

   (FIX-290, D-511, SEC-170) **A self-hosted app's own host** needs no entry. The
   allowance travels with one request, never with a host name, and a request
   carries it only when all of this holds: it is `https`; it goes to the exact
   host of a registration an instance administrator made (`app_instances` with
   `org_id` null, not a package preset, `active`), on the port the app's
   `{instance}` entry declares (443: a manifest cannot declare another); that
   registration matched the app (its base path covers the request path); and the
   request won a **granted connection bound to that registration**. Everything else
   is judged as before: the open lane, a request without such a connection,
   another app or registration on the same host, an organization's registration,
   a preset, a generic secret, webhooks, secret links, LDAP, databases and token
   minting. (FIX-295, SEC-172) The one other request that gets it is the OAuth
   refresh of a connection bound to such a registration (step 10): the
   registration is read at refresh time, and the token URL must be `https` on its
   host on 443. With the allowance an address the table refuses passes only if it is
   private unicast (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`,
   `100.64.0.0/10`, `fc00::/7`; never a metadata service inside them:
   `100.100.100.200`, `fd00:ec2::/32`, `fd20:ce::254`); every other row, the
   translated forms included, stays refused. The name must be a lower-case name of
   at least two labels, not an address, and not under `.svc`, `.cluster.local`,
   `.localhost` or `aurora.internal`. Aurora's own addresses stay refused: the
   gateway's listeners and database (as above), every address of the gateway's own
   interfaces on any port, and every address of the other services the process
   knows: from its configuration the database, hook host, counters Redis and
   configured secret stores, plus, for the gateway, the egress proxy and, for the
   API, the gateway; and the Kubernetes API (`KUBERNETES_SERVICE_HOST`). If one of
   those does not resolve, nothing is opened (logged once a minute per name). That
   list is **defence in depth and not complete** (it has no pod addresses, and of the
   Kubernetes API only the Service address): what really bounds the allowance is
   port 443, TLS verification of the registered name, and the NetworkPolicies. The
   operator closes whole networks with `gateway.self_hosted_refused_ranges` (CIDRs,
   gateway and API; the cluster's pod and Service ranges): an address in one is never
   opened. (FIX-296, D-515) The chart's NetworkPolicies still refuse private addresses unless
   the operator opens them, for example with `networkPolicy.selfHostedPrivateEgress`
   (off by default; `15 §Production: Helm`). The fully qualified name (`host.`)
   must resolve to the same address, so a short cluster name completed by a DNS
   search domain gets nothing. These requests use their own upstream connection
   pool, so no other request can reuse such a connection. Removing, disabling or
   re-scoping the registration applies with the next resolve (the same
   invalidation as every registration change); a request held for approval is
   judged again on release.

   (phase 5, P4-LLM spec batch, D-262) The implicit
   allowance for LLM endpoint hosts (`08 §LLM hosts`) is added only for endpoints
   defined in the deployment configuration, never covers a metadata or link-local
   address, and is rebuilt with the endpoint table on every `llm` or `limits`
   reload; a dashboard endpoint is judged by `gateway.allowed_private` like any
   other destination. The gateway's own listeners and database are
   refused by address+port regardless of the allow-list: a listener bound to the
   wildcard address covers loopback, the unspecified address **and every address of
   the host's own interfaces** (read at start-up, `/proc/net` on Linux), so the pod
   address on 4103 (`/metrics`, `/healthz`) is refused even when
   `allowed_private` covers the pod network. When `gateway.egress_proxy` is set,
   the **local name check** is: resolve the name here with the system resolver
   (decimal and hex IP spellings included) and refuse (403) if **any** resolved
   address is refused, before the egress proxy is contacted; a name this host cannot
   resolve at all (split-horizon DNS that only the proxy knows) is left to the
   egress proxy, since nothing was resolved here to judge. The egress proxy then resolves the
   name itself, so a DNS-rebinding window between the two lookups remains; it is
   accepted, and the proxy's own policy is the second line. (FIX-217, SEC-04) The API's own
   outbound clients that dial through a destination guard (app-instance probes and connect
   requests, push delivery, HashiCorp Vault) ignore `HTTPS_PROXY`, `HTTP_PROXY` and `ALL_PROXY`:
   a proxy would resolve the name itself and the guard would never see it. Outbound proxying for
   apps is the gateway's `egress_proxy`, nothing else.
3. **Method-override and path hygiene.** Requests carrying
   `X-HTTP-Method-Override`, `X-HTTP-Method`, `X-Method-Override` or a
   `_method` query parameter are refused (400 `method_override_refused`):
   policy judges the request line. The path is normalized (collapse `//`,
   decode percent-encoded unreserved characters); a path containing `.` or `..`
   segments, an encoded `/` (`%2F`), an encoded `\` or a NUL is refused (400
   `ambiguous_path`) so that matcher and upstream can never disagree.
4. **Body prefix.** Buffer up to `CONDITION_BODY_BUFFER` (and at least
   `APPROVAL_BODY_PEEK`) of the request body *only if* some candidate rule has
   body conditions, a GraphQL- or git-tagged tool may match, a hold could
   occur, or a model allow-list applies to the host (`08 §11.5`); the rest
   stays in the pipe. Record `truncated`. (FIX-331 review) When a hold could occur and the
   identified tool's card shows a body value `whole`, its card reads up to
   `APPROVAL_WHOLE_BODY_PEEK` (rules keep their own prefix; `§Card lookups`).
   (phase 6, P6-GITLAB2, D-572, D-573, SEC-199, C-1268) **A push's update list.** For a request that may
   match a route with `git: push` and `push_updates` (`09 §3.4`), the step also buffers the **body prefix of the
   push**: the receive-pack **command list** (one pkt-line per branch or tag: old id, new id, name, and on the
   first line the capabilities; then a flush; the pack follows), at most `PUSH_UPDATES_PREFIX_MAX` (64 KiB
   **after decoding**; only an identity or `gzip` `Content-Encoding` is decoded, anything else is "cannot be read
   for certain"). The gateway reads the list and **stops at the flush**: it never reads the pack. A signed push's
   certificate (`push-cert`), push options and a line it cannot parse count as unreadable. The buffered bytes
   are forwarded first and the rest streams; a list read for certain is the same list upstream will read, because
   nothing is rewritten. **Classification reads the whole list** within `PUSH_UPDATES_PREFIX_MAX`: a list that does
   not end inside it is unreadable (so the stricter route), however many commands it has. The number of commands
   decides nothing here; it matters only when the push is **held** (`§Approval holds`, `push_too_many_refs`).
   **The probe.** Git first sends a 4-byte body `0000` (a flush alone) to ask whether a large push will be
   accepted: it is an **empty list read for certain**, so `plain`, and its card line reads "No branch or tag is
   changed". The discovery `GET …/info/refs?service=git-receive-pack` also belongs to the `plain` route (it
   has no body and changes nothing). A push on a connection with no `push_updates` route buffers nothing extra.
5. **App and tool identification.** (Phase 5, D-231) On a registered instance
   host, first select the registration whose base path covers the path (longest
   wins; none → no instance candidate) and use the app path from here on
   (`§MITM lane: connect-time resolution`). Look up the app serving (host, path) in the
   snapshot host index (longest path prefix wins among non-lost claims; (phase 5, FIX-215) a
   `path_prefix` matches whole path segments: `/rest` matches `/rest` and `/rest/api/2`, not
   `/restricted`, and a prefix ending in `/` matches the paths below it, `09 §3.4`); find
   the matching tool in that app's catalogue (host, path, methods, GraphQL kind
   via the fail-closed classifier, git operation; (phase 4, P4-GRANTS, Q8) a tool's
   `params` conditions evaluated on the query, the urlencoded body prefix of step 4 or
   `x-amz-target`, fail closed: an absent, repeated, conflicting, undecodable or truncated
   parameter means the tool does not match, `09 §3.4 tools`). Unmatched requests to an app
   host have `tool = None`.
   (phase 6, P6-GITLAB2, D-572, D-573, SEC-198..SEC-200, C-1268) **Routes, refused paths, near misses and
   fallbacks.** A tool has routes (`09 §3.4`); identification yields a **tool and a route** (`route_id`), in
   this order, with the same normalised path and the same hardening everywhere:
   1. **The app's refusals first.** The refused inputs (FIX-339) and then **`refuse.paths`** (`{ methods, path }`
      entries of the app's `refuse` block): a request whose method and path match one is answered 403
      `blocked_by_policy` with `details.reason = "app_path_refused"` and a message in plain words (below),
      whatever the credential, whatever the grant, before any route is tried; no credential is selected and
      nothing is injected. The match uses the path rules of `07 §Matching primitives` with the same hardening
      as a route (a format suffix on the last segment, a number segment with a leading zero or a non-digit,
      a trailing slash and the encodings step 3 refuses do not let a request escape it).
   2. **Named routes** in declaration order (non-fallback tools): the **first** route that matches is the
      request's route and its tool the request's tool. A route with `graphql_fields` matches a GraphQL
      document only when the document was **read for certain** and holds exactly one operation whose
      top-level selection is exactly one field, named in the list; several fields, several operations,
      top-level fragments, or a document that cannot be read for certain match **no** named route. A route
      with `push_updates` matches by the push's update list (`plain` a list read for certain with no
      destructive command; `destructive_or_unreadable` a list with any destructive command **or one that
      cannot be read for certain**; destructive is a deletion, an all-zero new id, or an update of a name
      under `refs/tags/`, D-575, `09 §3.4`): the same push never matches the milder route when it deletes a
      ref, moves a tag or cannot be read, whatever order the routes are declared in. The count of commands does not choose the
      route: `push_too_many_refs` applies only when the push is held (`§Approval holds`).
   3. **Near miss.** A request that no named route matched, but that one **would** match if its hardening
      were ignored (a format suffix, a number segment that is not plain digits or has a leading zero, a
      `when_body` that picks no route; **not** a different host, method or path shape, a `params` condition that
      does not hold, an `except_path` hit or a `graphql_fields` list that does not name the field), is **refused
      and never passes to a fallback**: it gets `tool = None` with
      `near_route` set, and is blocked as an untooled request (403 `blocked_by_policy`, `reason =
      "app_untooled_blocked"`) whether or not the app sets `block_untooled`. A route that **matched** and then
      refused the query or the body is no near miss: first match decides, and the refusal keeps its own code
      (`tool_query_refused`, `tool_body_refused`, `request_input_refused`).
   4. **Fallback tools** (`fallback: true`), tried **last**, in declaration order, only for what no named route
      could be: the first fallback route that matches (a family path such as `/api/v4/**`, a method) is the
      request's tool and route. A GraphQL document that matched no named route goes to the app's fallback
      write tool ("Other changes", which always asks) when the app has one: the fail-closed classifier already
      counts what it cannot read as a mutation (`07 §Matching primitives`), so it is never read as a query.
   The snapshot loader and the linter reject a fallback declared before a named tool of its group, so the order
   here is the order of the manifest. A request that is none of these has `tool = None`. (phase 4, P4-GRANTS) The step-4 body prefix is also buffered when a
   `form`-`params` tool may match, and the app's `grants` flags (`custom_only`,
   `block_untooled`) are read from the snapshot for step 7 (`07 §Grants and their compilation`).
6. **Credential selection (ids only, nothing decrypted).** Among the
   *selected* candidates (`07 §Injection selection`) that serve this request:
   - prefer the one named by `x-aurora-connection-id` (unknown/ungranted id →
     404 `connection_not_found`);
   - else exactly one candidate → it wins;
   - else several → 409 `multiple_connections` (same app) or
     `multiple_providers` (different apps/secrets), body lists ≤
     `CONNECTION_CHOICE_MAX` choices `{ id, app_id, label, scope }`.
   Precedence applied before ambiguity is declared: app connection over generic
   secret on the same host; workspace scope over org scope; path-limited secret
   over whole-host secret. Successful responses include
   `x-aurora-connections` (JSON array of choices) when more than one candidate
   existed. The result is the **winning credential** (possibly none).
   Generic secrets and app connections are never candidates on a governed LLM
   host (`08 §6`).
6a. **LLM governance** (`08 §11`; cached effective governance, no DB, nothing
   decrypted). Only for governed LLM hosts:
   - known LLM host (no configured endpoint) and the effective LLM posture is
     `sanctioned_only` → 403 `llm_provider_not_permitted`;
   - endpoint not permitted for the org → 403 `llm_provider_not_permitted`;
   - the winning credential is an LLM secret whose scope is not permitted for
     the endpoint → 403 `llm_key_not_permitted`, or whose stored origin does
     not comply → 403 `llm_key_wrong_organization` / `llm_key_unverifiable`
     (never forwarded without the key instead);
   - no winning credential and the effective LLM posture is `sanctioned_only`
     → 403 `llm_key_required`;
   - a winning LLM secret and a non-empty effective model allow-list →
     `model_from_request` must yield an allowed model or `None`; otherwise 403
     `llm_model_not_allowed`.
   - (phase 5 (D-138, moved from phase 4), P4-LLM, SEC-65) a winning LLM secret of a provider with an
     `inference_paths` set (`08 §Phase 4 providers`): the method and path (and, for
     `vertex`, the project and location in it) must be in the set, else 403
     `llm_path_not_permitted`; for `bedrock` with `aws_sigv4` (phase 5, D-261: or
     `aws_assume_role`) a request body above
     `LLM_SIGN_BODY_MAX` (8 MiB) → 413 `llm_request_too_large`. The path refusal is decided
     before policy; the body bound once policy has allowed the request (the winner is not
     known earlier, D-313(d)); neither opens a credential (SEC-03). The body is buffered
     whole for signing (`x-amz-content-sha256` is the hash of those bytes) and forwarded
     from the buffer; the response is never read. (phase 5, P4-LLM spec batch,
     D-260(b)/(c)) `anthropic` has a set too (`/v1/messages`, `/v1/messages/count_tokens`,
     `GET /v1/models[/{id}]`), and the endpoint's `allowed_paths` only ever **adds** to a
     set (never for `bedrock`/`vertex`, whose entries cannot carry it). (phase 5, D-367) The
     `litellm` set also holds `GET <base path>/model/info`, forwarded like an inference path;
     no other kind's set does.
7. **Policy decision** (`07 §Evaluation`) with the winning credential known →
   `block` (403 `blocked_by_policy`), `default_denied` (403
   `blocked_by_default_policy`), `egress_denied` (403
   `blocked_by_egress_policy`), `rate_limited` (429 with `retry-after`),
   `needs_approval`, or `allow`.
8. **Approval hold** (if `needs_approval`): see *Approval holds* below.
9. **Token interception.** If the host entry declares `intercept:
   oauth_token_endpoint` and the request targets that token path, answer locally
   with a synthetic token response carrying the winning connection's current
   access token (after step 10) — never forward a stub refresh upstream.
10. **Credential freshness.** For connections with `token: oauth2_refresh`,
    refresh when `credentials_expires_at < now + REFRESH_MARGIN` (`08 §OAuth
    refresh`). For `token: hook`, call `token.mint` through the hook host under
    the same lock discipline (`09`). `reauth_required` connections → 403
    `connection_reauth_required` (with the dashboard URL). (FIX-295, SEC-172) The
    refresh call to the token endpoint is an upstream request like an agent's: the
    destination guard (step 2) judges every resolved address and only those are
    dialled, with `gateway.egress_proxy` (never the proxy environment variables)
    and `tls.extra_ca_bundle`; no redirect is followed and at most 1 MiB of the
    answer is read. A refused endpoint answers 403 `destination_refused` (with the
    endpoint's host), leaves the connection active and records `unreachable` as the
    account's health (an agent's call only, never a Test); the gateway logs the
    connection and host, at most once a minute per host, and nothing the provider
    said.
11. **Injection.** Apply the host entry's mechanisms (`09 §Mechanisms`) or the
    secret's injection recipe (`08`). Agent-supplied values for injected
    headers/params are overwritten, never merged. (phase 5 (D-138, moved from phase 4), P4-LLM) LLM recipes add
    `header` (Azure `api-key`), `aws_sigv4` (all agent `Authorization` and `X-Amz-*`
    headers removed, then the final request signed; Bedrock) and
    `gcp_service_account_token` (a gateway-minted access token from the in-memory
    token cache, single-flight per secret version, no database lock; Vertex); the
    mint or the signing key is never sent anywhere but the provider's token endpoint
    and signing happens in the gateway only (`08 §Phase 4 providers`, SEC-64).
    (phase 5, P4-LLM spec batch, D-261) Two more recipes use the same **LLM mint
    service** (`08 §Phase 4 providers`, *Minted credentials*, C-807): `entra_token`
    (Azure `azure_entra`: an Entra client-credentials token, `Authorization: Bearer`,
    agent `api-key` removed) and `aws_assume_role` (Bedrock: STS `AssumeRole` session
    credentials, then the `aws_sigv4` finalizer with `X-Amz-Security-Token`). The mint
    runs here, after policy and approval, single-flight per secret version; a failed or
    held mint answers 502 `credential_unavailable` (`details: { kind: "llm_mint",
    reason: "mint_rejected" | "mint_unavailable" }`) and nothing is forwarded.
    **LLM key origin preflight** (`08 §11.3`): before an LLM key value is
    injected for the first time (per `LLM_ORIGIN_RECHECK`), verify its origin
    with the provider; non-compliant → 403 `llm_key_wrong_organization` /
    `llm_key_unverifiable`; provider unreachable → 503
    `llm_origin_check_unavailable`.
12. **Body transform** (rare, named mechanism) and **finalizer** (signing, e.g.
    `aws_sigv4`) run last, over the final request.
13. **Forward.** Pooled hyper client per (scheme, host, port, TLS config);
    upstream TLS verifies against system roots plus `tls.extra_ca_bundle`
    (organization-internal CAs) (+ per-connection CA when a manifest allows
    it, phase 2). Bodies stream both ways (SSE-safe). (FIX-166, D-368) A request body
    the gateway read to its end (for a rule condition, a hold or park, an LLM check) keeps its framing: empty
    stays empty (h2 `END_STREAM` on HEADERS, no h1 `Transfer-Encoding`), a whole body goes with an exact size
    (`Content-Length`); only a body that did not end is a stream of unknown length. (An ArcGIS server answers
    500 to a GET whose empty body is chunked or an open h2 stream.) Wait for
    response headers at most `UPSTREAM_HEADER_TIMEOUT` → 504
    `upstream_timeout` (never retried). Gateway-internal headers are never
    sent upstream. (FIX-052, D-166, C-633) The relayed request never carries a
    `Host` header: HTTP/2 hops send `:authority` only (RFC 9113 §8.3.1 — a
    strict front door such as nginx answers the forbidden pair `:authority` +
    `host` with a bare 400 before the application sees it), HTTP/1.1 hops get
    their `Host` synthesized from the request URI by the client stack
    (default ports dropped). An injection header targeting `host` is refused
    at snapshot/app load (it cannot work on h2 upstreams). (TEST-021) The
    gateway adds **no transport headers of its own** to a relayed request
    beyond the declared injections and mechanism outputs — this exact shape is
    pinned per protocol version by strict (non-hyper) oracles in
    `services/aurora-gateway/tests/it/proxy_wire.rs`, and reviewers point
    there for any future header the gateway must add.
14. **Post-response.** (FIX-104, SEC-01) When an injected value was placed in the request
    URL (`path_template`, `path_regex`, `query` recipes, app templates), the response headers and
    the first 64 KiB of its body are searched for it (raw and percent-encoded); a match replaces
    the response with 502 `upstream_echoed_credential`. Bytes beyond 64 KiB of a streamed body are
    not searched.
    - (phase 6, P6-GITLAB2, D-572, D-573, SEC-204) **A route's answer reduction.** After the checks above, a
      successful answer of a route that declares `answer_shape` is reduced to the shape (`09 §3.4`), and then, for a
      route that declares `answer_drop`, every member whose name is listed is removed **at every depth**, top-level
      arrays included, for every caller. An answer that cannot be reduced for certain (over 1 MiB, not one JSON
      value, a repeated name) is withheld: `502 tool_response_unprojectable` (as for `project`); the request went out
      without `Accept-Encoding`, and the response headers are cut to `Content-Type`, `Cache-Control`, `Date` and
      `X-Request-Id`. A lane that cannot apply it refuses the route's tool (`403 tool_projection_unsupported`).
    - Upstream 401 and the app opted into stale-token detection (manifest
      `token.stale_codes`) on a body-less request → refresh once and resend
      with only the credential replaced.
    - Upstream 401/403 where **nothing was injected** → replace with guidance
      (below), preserving the status.
    - Upstream 401 with a recorded tenant/host mismatch → 421 `host_mismatch`.
    - (phase 5, P5-UX-14, D-350, C-985, SEC-129; P5-POLISH-3, D-383, C-1033) **Account health from real
      use.** The response is passed through unchanged; when a credential was injected, an upstream 2xx or
      3xx writes `last_ok_at` and an upstream 401 or 403 writes `last_error_at` with `last_error =
      'rejected'` on the account (connection or secret); any other status records nothing. Only agent calls
      reach this path; a Test is recorded apart by the API (`last_test_*`). The write is spawned off the
      request path, at most once a minute per account **and outcome** per replica (a failure is written
      even inside the minute after a success, so it is never hidden), and never touches `status`,
      `updated_at` or anything an agent's access reads. The gateway role may update only `last_ok_at`,
      `last_error_at` and `last_error` among these columns.
    - **LLM origin backstop** (`08 §11.3`): for an injected LLM key whose
      endpoint has a key-origin rule, the account the provider reports in the
      response headers must comply; otherwise the response is replaced with
      403 `llm_key_wrong_organization` and the secret is marked.
15. **Telemetry.** Append a request-log row (with its decision, *Telemetry*) to the in-memory batch; update
    metrics; update `last_used_at` churn columns at most once per minute per
    credential.

**WebSocket upgrades**: steps 1–11 run on the upgrade request; then the
connection becomes a byte pipe with `WEBSOCKET_IDLE_TIMEOUT` idle limit across
both directions. (FIX-086) Only `Upgrade: websocket` (one token, ASCII case-insensitive) is
honoured: any other token (`h2c`, a list, …) is stripped and the request is forwarded as a plain
one, and a `101` from an upstream to a request that asked for no honoured upgrade is a protocol
error — 502 to the agent, never a byte pipe — so nothing can bypass the per-request pipeline.

**Plain HTTP (absolute-form)**: same pipeline without TLS termination. (FIX-104, D-180)
**No credential is injected into a plain-HTTP request**, nor into one to a port other
than the claimed one: a package's host claim, or a generic secret's host pattern, injects only
into a request that leaves **over TLS to the claimed port** (443 when the claim names none);
anything else is an uncredentialed request to that destination, decided by policy as such
(`09 §7`). A governed LLM key and every other **operator-configured endpoint** (an LLM
endpoint's `base_url`, `litellm_base`, an instance-configured upstream) is injected only to
the **exact scheme, host and port the operator configured** — plain `http://` in-cluster is
legitimate there because the operator chose it — and any other scheme or port of that host
is uncredentialed. Tests only: `gateway.insecure_loopback_injection` (default `false`,
never rendered by the Helm chart, `15`, `23`) relaxes the rule for package claims when the
destination is a loopback address (`127.0.0.0/8`, `::1`, `localhost`), so that plain-HTTP mock
upstreams on random ports keep working.

## Approval holds

1. Build the **approval summary** (`09 §Approval summaries`): manifest template
   for the tool → `approval.summarize` hook (only if declared; bounded call to
   the hook host with the body prefix ≤ `APPROVAL_BODY_PEEK`, no egress) →
   generic redacting summarizer. Raw bodies are never stored. (FIX-284,
   `07 §One reading of a JSON body`) When what a template field reads has two
   readings, the card shows no value from the body and has a `Warning` field
   saying so (the generic summary does the same for a repeated name anywhere,
   naming it). A template field that reads JSON or GraphQL, directly or after
   other decoders, adds a `Warning` when the body, or the part it decodes, cannot
   be read or the body is longer than what was read; its values never just
   vanish. A value that is only not there adds none. The hook gets JSON only when it has one reading,
   whatever the content type says: a body the core reads as JSON must repeat no
   name anywhere, also in another case; one it cannot read, a cut-off one
   included, stays with the template when its content type says JSON or it
   starts with `{` or `[` (behind white space or a byte order mark too; an empty
   body has nothing to read). So does a request with two content types, with a
   `content-encoding` other than `identity`, or whose multipart first part names
   a transfer encoding other than `7bit`, `8bit` or `binary`: the core checks
   bytes as they are. **A
   hook sees only the first part of a multipart body** (a `multipart/` type, or
   any mention of a boundary): the body is cut after that part and closed
   again. It gets that only when the body starts at the delimiter, the part is
   declared JSON and has one reading (in a cut-off body, only a part that a
   delimiter in what was read closes), and every reader reads the same boundary:
   one `;boundary=` parameter (no `boundary*=`, no space around `=`), a closed
   quote, RFC 2046's characters and no backslash.
   (phase 6, P6-CARD-1, C-1242..C-1245; `09 §3.4 approvals`) **Lookups.** When the tool's template
   declares `lookups`, the card's lookup fields are filled by reads the gateway makes first (below,
   *Card lookups*). The template itself stays pure and synchronous: it is given the results, never the
   network.
2. `INSERT INTO approvals (…, status='pending', deadline=now()+<effective timeout>,
   gateway_instance_id)`; `NOTIFY aurora_approval created`. (phase 2, RFE-011a) The
   effective timeout comes from the matching rules (`07 §Approval deadlines`,
   default `APPROVAL_TIMEOUT`) and is part of the cached rule data, so the hold
   needs no extra lookup. Failure to insert →
   503 `approval_store_unavailable` (fail closed).
3. Wait on the instance's LISTEN connection for `decided` of that id, with a
   2 s poll fallback reading the row. Keep the client connection open; do not
   read further body bytes. (FIX-384, C-1284) **A git push talks on the sideband while it
   waits.** A `POST …/git-receive-pack` is decided on its own task. When it is about to be held
   and the update list (read as in `09 §3.4`) shows `side-band-64k` or `side-band` among the first
   command's capabilities, the proxy answers `200` at once (`application/x-git-receive-pack-result`,
   `cache-control: no-cache`) with a band-2 line ("this push is waiting for a person to approve it (up
   to N minutes). Nothing has been sent to <App> yet."), a band-2 line every 30 s while the hold lasts
   ("still waiting for approval, M minutes left"), and then the end of the hold as one band-3 line
   followed by a flush: the sentence of the refusal's JSON envelope for denied, expired, parked and
   restarting, or "<App> refused the push (HTTP n)." when approved and upstream answered anything but
   2xx (the gateway's own sentence when the gateway made that answer, never upstream's body).
   When approved and upstream answers 2xx, its body follows the gateway's packets unchanged (the
   client reads the report-status from band 1); the response headers of upstream other than what the
   gateway sets (`content-type`, `cache-control`) are not sent, since the status line has gone out; no
   header the gateway adds to a response (`x-aurora-connections`) is sent either. A client that went
   away ends the task and the hold as before (the request is dropped, its approval abandoned). The same
   `200` + one band-3 line answers a refusal decided before any hold (policy block, cooldown, `push_too_many_refs`,
   `approval_parked`) to such a client, because git prints only `HTTP 403` for a 403 whatever its body
   or `content-type`. A `200` never says the push was applied. A client without a sideband, an unreadable
   list, and every other request are answered exactly as before. The request log and audit hold the real decision
   (approved, denied, expired, the upstream status), never the `200`.
4. `approved` → **re-resolve and re-evaluate, then continue at step 9** (FIX-084,
   `07 §Lifecycle`): candidate selection and policy run again against the current
   snapshot and rules with the same request facts (the buffered body is the one
   held; rate counts are neither checked nor charged again, the hold consumed them).
   A request that would now be blocked is refused as on arrival (its ordinary
   `blocked_by_*` or `app_unavailable` answer), one with no usable credential gets
   `credential_unavailable`, and one that would still need approval is released
   (the approval stands; no second hold). The same holds for a database statement.
   `approvals.connection_id` records the connection the request would use, so the
   API can abandon the hold when that access is removed. `denied` → 403 `manual_approval_denied`
   (`details.approval_id`). Deadline reached → the gateway sets
   `status='expired'` (`WHERE status='pending'`; phase 2: and `resolved_at`) and answers 403
   `manual_approval_expired`. Client disconnect → `status='abandoned'`.
5. On SIGTERM, every held request is answered 503 `gateway_restarting`
   (`retry-after: 1`) and its approval marked `abandoned`.

Decisions are written by the API (`07 §Approvals`); first decision wins.

### The raw card, `always` holds and the push card (phase 6, P6-GITLAB2, D-572, D-573, SEC-199, SEC-201, C-1264, C-1268)

- **The hold records both.** `INSERT INTO approvals` fills `tool_id` and `route_id` (`03 §approvals`); the card is
  the **route's** (`approvals.<route id>`), and the request-log row of the hold carries the same pair.
- **`approval: always` holds.** For a tool with the default `always` (`07 §A tool that is off by default, and one
  that always asks`) every request the policy allows becomes `needs_approval`, **including** one a rule names;
  the hold's `rule_name` is "This app asks before this action" and `rule_logical_id` is null; the approval is
  created with `asked_by.always = true`, so Always allow is never offered for it. Parking applies unchanged
  (each resume consumes one specific approval; a grant of an `always` tool never exists). On `approved` the
  step-4 re-evaluation above holds the same: the request is released, not asked again, but a request that would
  now be refused still is.
- **The raw card** (`approvals.<route id>: { title, raw: true }`, `09 §3.4`): for a request no route describes
  (a fallback route). The card shows, **each whole**, the method, the decoded path, the query string (names and
  values: the person must see what is sent; a parameter that carries a token or names another user is refused
  earlier, `09 §3.4 apps[].refuse`), and the body. The title is the route's, "send a request Aurora has no description for" (a verb phrase, so the sentence reads "Daneel wants to send a request Aurora has no description for in GitLab"). The body must be **none or
  JSON read for certain** (one reading: no repeated member name anywhere, a content type that says JSON or
  none, `identity` encoding, read in full within `APPROVAL_WHOLE_BODY_PEEK`); a form, multipart, binary or
  compressed body, a body that does not fit the card's budget, or a body read in part is **refused instead of
  held**: 403 `card_text_not_whole` (the text of a row that does not fit) or 403 `tool_body_refused` (a body
  of a kind a raw card does not show), with a sentence for the agent (below); no approval is created, so
  **uploads never go through "Other changes"**. Nothing is cut and nothing is summarised. Parking is
  never offered: its digest would not cover what a person did not see; a raw hold is always held live.
- **The push card** (`source: push_updates` on a `git: push` route, SEC-199). When the request reached the hold
  through a push, the card lists **each branch and tag** the update list names, one row per ref: "created
  <name>", "updated <name>", "deleted <name>" or, for a tag that is updated, "moved <name> to another commit"
  (D-575), then the repository and the account whole, and the fixed line "A
  forced update looks like any update; no file is shown." A push whose list could not be read for certain is
  the stricter route (`07`) and its card says "The branches and tags this push changes could not be read." (the same row,
  no refs; `09 §3.4`). A push that is **held** and whose card would list more than `CARD_PUSH_REFS_MAX` (50) refs is
  **refused instead of held** (`push_too_many_refs`, as `CARD_COMMIT_ACTIONS_MAX` does for a commit's actions):
  no approval is created, and nothing is cut. A push that is allowed without a hold goes through whatever its
  size. The card shows ref names as the push sends them, as untrusted plain text, each
  whole (a name too long for a row is refused with `card_text_not_whole`).

### Card lookups (phase 6, P6-CARD-1, D-546, D-547, C-1242..C-1245, SEC-188)

**The problem.** The hold builds its card at step 8, before any credential is opened (step 11), and a
read of the app needs the connection's credential. **The decision (for review): the credential is
opened inside the lookup executor, and only there**, for a request that has already been decided
`needs_approval`. The alternatives were (a) show the card without the lookups and read them only at
release (the approver never sees a name: the feature is gone), (b) open the credential for every
decision (every request would pay, and a denied request would touch a credential), (c) let the
card builder hold a credential (the plaintext would then travel with the summary code). Chosen:
a narrow door.

**What the executor (`decide/card_lookups.rs`, `lookup.rs`) does, per lookup, together for all of a
card's lookups:**
1. Plan (`aurora_summary::template::plan_lookups`): each variable is read from the request with the
   card's own doubt rules, matched against its pattern, and rendered into the `get` template; a
   value that fails any of that sends nothing ("could not be read"). The app path is the unredacted
   one (a uuid is not `[redacted]`), read only by variables and never shown.
2. Only when `tool_approval` has lookups, the verdict is `needs_approval`, no grant was consumed and a
   hold store exists: a denied request never gets here. Only for the tool whose package declared it,
   with the connection the request would use (`winner`, granted to the agent), never another.
3. The read must be a `GET` that a **read** tool of the same app serves, covered by the connection's
   scopes (`identify_tool`, `scope_missing`), and that the tool's `refuse_query` and `body_check` accept:
   a lookup reads nothing the connection could not read as a tool. (SEC-188 review) **Its own path is
   identified exactly as a request's** (`identify_request`: host entry by longest prefix, registration by
   base path, person-pinned server) and must be served by the **same host entry under the same
   registration** as the held request, with the lookup path as its app path (`served_alike`); otherwise a
   request to that path would carry another credential or none, and nothing is sent. A path the gateway
   intercepts (a token endpoint it answers itself) is never sent. A lookup variable never reads a header
   given more than once.
4. The connection's rate window (`gw:lk:<connection>`, 60/min, 5 000/day, the webhook counters) and a
   gateway-wide place (16 in flight) are taken; either missing is "not verified", never "go on".
5. The same code as a request: the instance and tenant guards (`instance_guard`, `tenant_guard`),
   `ensure_fresh` (a refresh that fails is "not verified"), `get_connection`, `Exec`, `inject_and_route`,
   `finalize_request`, `self_hosted_allowance` (D-511), the guarded `Upstream` (SSRF and private-address
   checks, the egress proxy and extra CAs) of a pool of its own. The path is the registration's base path
   (D-467) in front of the lookup path. It starts from an **empty header map** with only `Accept` and
   `Accept-Encoding: identity`: nothing of the agent's request is forwarded.
6. The plaintext lives for the length of the call. It is never put in a card, a log row, an error or a
   span; a credential placed in the address (FIX-104), and (SEC-188 review) any secret value of the
   connection in any form (raw, percent-encoded, base64, base64 of `user:secret`, as for a person-pinned
   server's answers), that comes back in the answer's headers or body makes it "could not be read": the card
   is shown to approvers, not to the connection's own agent. No redirect is followed (any 3xx is "the app answered with an error"). Not `200`, a compressed
   answer, a body over 64 KiB (never cut and read), invalid JSON, depth the parser refuses, a name given
   twice, a missing pointer or a non-scalar are each "not verified" with their reason.
7. One request-log row per read: a `GET` on the request's host with `tool_id = lookup:<name>` (a package's
   tool ids hold no colon, so no agent request can carry it), the connection, the app, the approval at
   release; `error_code` `lookup_*` when it did not verify; `injected` 1 only when the request may have
   left with the credential (a lookup stopped before sending injected nothing). It is a read the gateway made, not an
   agent request, and it consumes the connection's lookup window, not a policy rule's quota.
8. Time: 3 s for one lookup, 4 s for the card; the hold is the slow path of a request that waits for a
   person, a stuck app must not stretch it.

**Tool conditions (phase 6, FIX-380, D-600, C-1281, SEC-208; `09 §3.4 Tool conditions`).** A tool's `conditions`
entry is read by the same code as a card's lookups (`decide/card_lookups.rs`: the plan, the read tool of the same app on
the same host entry, the connection's credential opened per read, no redirect, 64 KiB, the secret scan, the
per-connection window, 3 s a read and 4 s in all), with these differences. It runs in `handle_with` right after
`refuse_query` and the rule decision's blocks (a blocked or rate-limited verdict reads nothing), before the counter's charge, the grant lookup, parking and any card, so no grant, rule or approval
decides whether it runs and a refusal asks nobody; the second pass of a released hold runs it again, and so does the
repeat of a parked approval (a refusal does not consume its grant). The request-log row of a read is `condition:<name>`.
Values are read with their JSON type kept (`string:`, `number:`, `boolean:` in front, never shown), so an equality
needs the same type and the same text; a missing or blank value is not a value. With no winning connection, no
registry or no runner, the reads are "not verified". A request of a tool with a condition is never resent with a renewed credential (the stale-credential retry and the re-read of a replaced pasted token): the condition was judged for the account that was used. The refusal is `403 tool_condition_failed` (decision `blocked`).

**Release.** The second pass (`handle_with` with `released`) runs the same plan and reads once the
policy is re-evaluated and still says `needs_approval`, before any injection of the request itself. What
the approved card showed is carried in memory (`Released.card`: the value of each looked-up field, or none
for "not verified"). If it differs, the request is **not executed**: the request log gets a row
`approval_card_changed` (decision `blocked`, status 409, the approval it belonged to), and the request is
held again with the new card (`NoCount`: no second charge). If `lookup_required` and a lookup does not
verify, the request is refused `card_lookup_unverified` (`details.stage`: `hold` | `release`). A policy
that now allows the request without asking does not need the card. A card without lookups behaves exactly
as before.

**Parking and grants (phase 6, P6-CARD-4, D-551, C-1252, SEC-192).** A tool whose card has lookups is
parked and let through on a grant under the rules of every other tool (*Parking and grants* below).
- **Looked up once, at receipt.** The card, looked-up values included, is built when the request is first
  received and stored with the parked approval (`approvals.summary`); it is what the approver reads. A
  `lookup_required` tool whose lookups do not verify then is refused and nothing is parked.
- **Nothing is read after parking.** An identical repeat of a waiting request (or of one denied within the
  cooldown) is answered before anything is looked up; the consumed grant reads nothing and compares no
  card. What binds the repeat is what binds every park: the exact request (agent, conversation, method,
  host:port, path, query, body digest, connection, requiring rule, tool) and policy evaluated again.
  Request headers are not part of it, so what a card takes from a header (or a context hint, which is
  never forwarded) is as of receipt.
- **One check on the stored card.** The row keeps a digest of the entry's lookup declaration
  (`approvals.card_lookups`: the lookups, the card fields that show them, `lookup_required`). Where the
  tool says `lookup_required`, a grant is consumed only when the digest equals the current declaration's:
  an approval given before a package update made a lookup required (or changed it) lets nothing through,
  and the repeat is looked up and asked again.
- **A live hold keeps the re-read** (*Release* above). Whether a request parks is decided when it is
  received; a held request is never turned into a parked one, so the one rule or the other applies to it
  from start to end.
- **Allowed requests are unchanged** (D-547): one let through by a grant, or allowed without asking (the
  Act level, Always allow), reads nothing and shows no card.

#### A proposed text is shown whole (phase 6, P6-CARD-4, D-551, C-1253)

A quoted looked-up value of several lines or longer than one card line, and the text a comment's
`suggestion` fence proposes, is a **block**: the whole text, with its line breaks and indentation, as
untrusted plain text (`09 §3.4 approvals`). All blocks of one card hold at most 200 lines and 16 KiB.
What does not fit is **not shown at all** and its row reads `not verified: too large`, with a Warning row;
a `lookup_required` tool is then refused (`card_lookup_unverified`, with a sentence telling the agent to
post smaller suggestions or apply fewer at once; the read itself verified, so its request-log row
carries no error). Nothing is ever cut.

**A value the request itself must show whole (phase 6, FIX-331, D-555, C-1256).** A card field with
`whole: true` (`09 §3.4 approvals`; commit messages) is shown as a line, or as a block when it has line
breaks or is longer than a card value, in what is left of the same budget after the looked-up texts. A
request about to be asked about (held or parked) is **refused** instead, `403 card_text_not_whole`
(`details: {app_id, tool_id}`; the message names the field), when such a value does not fit or would be
past the card's 33 rows, and when it cannot be read for certain: on every entry (FIX-331 review) a body
read only in part or with two readings (or an address or form naming it twice), and a body that none of
the entry's `whole` values' decoders reads (not JSON for a JSON value, not sent as a form for a form one;
a body one of them reads and that has no such value has none); for a `lookup_required` entry also a body
any of its values cannot be read from. A card with a `whole` body value reads `APPROVAL_WHOLE_BODY_PEEK`
(256 KiB) of the body instead of `APPROVAL_BODY_PEEK` (16 KiB), so a commit message next to a file's
content is shown; a longer body is refused (rules still read their own buffer). Where the person's
settings let the request through without asking, or a grant does, nothing is checked. The park digest of a `lookup_required` tool
covers its `whole` fields, so a park made on a card without them is asked again.

#### Context hints and lists (phase 6, P6-CARD-3, D-546, D-547, C-1247, SEC-189)

Some requests name a thing no read can fetch by itself (a code suggestion known only by a number the
app has no read for). Two additions, both declared by the package (`09 §3.4 approvals`):

**The context header.** `X-Aurora-Context: project=123; merge_request=45`. It is read at step 1 and, like
every `x-aurora-*` header, **removed there, before anything else sees the request**: in any case, every
value of a repeated one, and also spelled with `_` (a receiver that reads `_` as `-` would fold the two).
It is read only when the header is given **exactly once** under its own spelling and reads one way:
at most 512 bytes; `name=value` pairs separated by `;` (blanks and one trailing `;` allowed); at most
4 pairs; a name is a lookup name, case included, given once; a value is 1 to 128 letters, digits, `_`
or `-`. Anything else, a comma-joined list included, is no hint at all. A value reaches nothing but the
`{hint.<name>}` placeholder of the matched tool's lookups, and only when it matches that hint's declared
pattern; it is never shown on a card, never forwarded and never trusted: it says where to look.

**A list lookup (`find`).** The gateway reads the `get` page by page (`<size_param>=<size>&<param>=<n>`,
from 1), every page as one read of its own (the connection's rate window, one request-log row, the same
credential path and checks as above), until every value the request names is found, a page is empty, or
`CARD_LOOKUP_PAGES_MAX` (10). The card then has the lookup's rows once for **each value the request
names**, in the request's order, found or not. A value is `not verified` as "it was not found there"
(the list ended), "the app says it is no longer open" (a `require_true` is not `true`), "the list was too
long to search" (the cap), "the answer did not contain the value", or, when two different elements answer
to it, "could not be read"; a page that fails (status, size, not a list, two readings, time) makes the
whole lookup not verified. The values looked for come from the held request with the card's own doubt
rules: between 1 and 4, each matching the declared pattern, or nothing is read. A page is read up to
2 MiB, each within 3 s, all pages within 10 s, and a card with a list stops at 11 s.

**Refusal.** With `lookup_required`, the 403 `card_lookup_unverified` of an entry with hints says what to
send, in the package's words. It tells a missing or unusable hint (nothing was read) apart from
"could not be confirmed there"; **what the app answered is not said** (the request log has it), so the
refusal is no way to question the app.

**Release** compares every looked-up value **as the app gave it**, not as the card cut it: a change
past the cut asks again.

**Where no one is asked** (a policy that allows the request) there is no card and so no lookup: the hint
is stripped and the request goes on as the person's settings say.

**Compatibility.** `lookups`, `lookup_required` and `source: lookup` are additive in contract 1, absent
= unchanged snapshot hash. An older gateway refuses a snapshot that names them (`deny_unknown_fields`, as
for an unknown mechanism: the previous snapshot is kept), so a package that uses lookups declares a
`min_core` that has this. An older package behaves exactly as today on a newer gateway.

### Parking and grants (phase 5 (D-138, moved from phase 4), RFE-011b, D-133, SEC-74)

With `approvals.park.enabled` (default off) step 8 gains two branches **before** step 1 of the
list above; with it off the hold is exactly as written. (P4-011B spec batch, D-264(b)) The switch
is a live instance setting and governs only the **Park** branch: the **Grant lookup** runs on every
`needs_approval` verdict whatever it says (one indexed read on this slow path; no rows → nothing to
do), so grants approved before the switch was turned off stay usable.

- **Grant lookup.** When the verdict is `needs_approval` (one database read, only on this slow
  path), the gateway looks for an open approval of the same agent and conversation with
  `resume_state = 'ready'` and an unexpired window; it recomputes the fingerprint with the row's
  salt over the request (agent, conversation, method, host:port, normalized path and query, SHA-256
  of the complete body, requiring rule `logical_id`, winning credential id, tool id — `07 §Park and
  resume`) and on a match **consumes** it in one compare-and-set `UPDATE … RETURNING`; a consumed
  grant continues the pipeline at step 9 as an approved hold would, the request-log row carries
  `approval_id` and `resumed = true`. No match → the next branch. The grant never bypasses step 7:
  it only replaces the *outcome* `needs_approval`, and only for the same rule and credential.
- **Park.** If the approval is parkable (`07`: parking enabled, effective timeout above
  `approvals.park.threshold_secs`, hosted context credential with conversation and turn, body
  complete within `approvals.park.max_body_bytes` and `PARK_BODY_READ_TIMEOUT`, verdict independent
  of the speaker, agent under its parked-approval limits, and — D-264(c) — not a request to a
  governed LLM endpoint of step 6a), the gateway reads and hashes the body (C-821's canonical form)
  (bounded), inserts the `approvals` row with `parked = true`, the salt and fingerprint, **no
  holder is waiting** (`gateway_instance_id` is set for the NOT NULL but ignored by the holder
  sweeps), `NOTIFY aurora_approval created`, and answers **at once** 403 `approval_parked`
  (`x-should-retry: false`). An identical pending parked request gets the same answer with the
  same `approval_id` and creates nothing. A request that is not parkable is held as before, with
  its timeout clamped to `approvals.max_timeout_secs`.
- **Not touched by parking:** SIGTERM and client disconnect never abandon a parked approval (nobody
  is holding it); the stale-holder sweep (`gateway_instances` unseen for 60 s → `abandoned`,
  `05 §Background jobs`) skips `parked` rows; a freeze or org suspension still abandons them (they
  are `pending`, `07`). A store failure while inserting is 503 `approval_store_unavailable` as for
  a hold (fail closed); during a database outage (`§Operation during a Postgres outage`) nothing
  is parked or consumed.
- **Request log** (D-265(a), C-827): a parked refusal and its identical repeats are logged with
  decision `approval_parked`; a consumed grant `approved` with `resumed = true`; the deny-cooldown
  answer `approval_denied`; the caps `rate_limited` with `error_code` `approval_limit_reached`.
  Every hold, park and consumption fills `request_log.approval_id`.

## Guidance responses (agent-facing vocabulary)

All refusals use the error envelope; definite verdicts carry
`x-should-retry: false`; transient ones carry `retry-after` when meaningful.
Messages are written to be acted on by an LLM agent and include the exact
dashboard URL to fix the problem when one exists.

| Code | Status | When | `details` |
|------|--------|------|-----------|
| `proxy_auth_required` | 407 | missing/invalid/expired credential | — |
| `frozen` | 403 | (phase 2, RFE-006) the agent, its workspace or its org is frozen | `level` |
| `not_a_proxy_request` | 400 | origin-form request on 4102 | — |
| `open_lane_not_permitted` | 403 | (phase 1, RFE-003) open lane requested by a credential without the `browser` capability | — |
| `open_lane_disabled` | 403 | (phase 1, RFE-003) effective open-lane posture is `disabled` | `manage_url` |
| `destination_refused` | 403 | destination guard | `host` |
| `method_override_refused` | 400 | step 3 | — |
| `ambiguous_path` | 400 | step 3 | — |
| `blocked_by_policy` | 403 | rule block (open lane, phase 1: `connect_time: true`; an approval-requiring rule matched at CONNECT time adds `reason: "approval_required"`) | `rule_name`, `method`, `path`, `manage_url` for a **workspace** rule; for an **organization** rule the answer is generic (D-178, Q-R5-14): `scope: "organization"`, `method`, `path`, no rule name and no policy URL |
| `blocked_by_default_policy` | 403 | default-deny | `manage_url` |
| `blocked_by_egress_policy` | 403 | uncredentialed default (`credentialed_only`) | `host`, `manage_url` (org egress allow-list) |
| `llm_provider_not_permitted` | 403 | governed LLM host not permitted for the org | `host` |
| `llm_key_required` | 403 | `sanctioned_only` and no Aurora-held key for the endpoint | `endpoint_id`, `manage_url` |
| `llm_key_not_permitted` | 403 | key scope not permitted for the endpoint | `secret_id` |
| `llm_key_wrong_organization` | 403 | key belongs to an account the rules do not allow | `secret_id`, `manage_url` |
| `llm_key_unverifiable` | 403 | the key's account cannot be determined | `secret_id` |
| `llm_model_not_allowed` | 403 | model not on the allow-list (or body unreadable) | `model`, `allowed_models` |
| `llm_origin_check_unavailable` | 503 | provider unreachable during origin preflight | `endpoint_id` |
| `llm_path_not_permitted` | 403 | (phase 5 (D-138, moved from phase 4), P4-LLM) path outside the provider's inference set, or another Vertex project/location | `provider`, `endpoint_id` |
| `llm_request_too_large` | 413 | (phase 5 (D-138, moved from phase 4), P4-LLM) Bedrock request body above `LLM_SIGN_BODY_MAX` that must be buffered to be signed | `limit_bytes` |
| `rate_limited` | 429 | rate-limit modifier | `limit`, `per` |
| `manual_approval_denied` / `manual_approval_expired` | 403 | holds; (phase 5 (D-138, moved from phase 4), RFE-011b) also an identical retry within the deny cooldown of a denied parked approval | `approval_id`; for the cooldown also `cooldown_until` (C-820) |
| `approval_parked` | 403 | (phase 5 (D-138, moved from phase 4), RFE-011b) the request needs an approval whose deadline is long: it was **not sent**, the agent should end its turn and will be messaged; carries `x-should-retry: false` | `approval_id`, `expires_at`, `resume_window_secs`, `manage_url` |
| `approval_limit_reached` | 403 | (phase 5 (D-138, moved from phase 4), RFE-011b) the agent has too many parked approvals pending or created too many this hour (`x-should-retry: false`) | `limit`, `per` (`pending` \| `hour`, C-820) |
| `push_too_many_refs` | 403 | (phase 6, P6-GITLAB2, D-572, D-573, SEC-199, C-1268) a **held** `git push` whose card would list more than `CARD_PUSH_REFS_MAX` (50) branches or tags: refused instead of held, never cut; an allowed push that is not held is not affected (`x-should-retry: false`) | `count`, `limit` |
| `gateway_restarting` | 503 | shutdown during hold | — |
| `approval_store_unavailable` | 503 | cannot persist hold | — |
| `gateway_degraded` | 503 | (phase 3, RFE-014) database unreachable and the identity, host or credential value is not in cache (fail closed for new state); not for an invalid token | `reason` (`database_unavailable` \| `credential_store_unavailable`), `retry-after: 5` |
| `multiple_connections` / `multiple_providers` | 409 | step 9 | `choices`, `header: "x-aurora-connection-id"` |
| `connection_not_found` | 404 | stale/ungranted id | — |
| `connection_reauth_required` | 403 | refresh refused earlier | `connection_id`, `reconnect_url` (FIX-153: every dashboard URL is built per C-891) |
| `credential_unavailable` | 502 | granted secret/connection could not be produced (store error, mint failure); (phase 5, P4-LLM, D-261) also a failed or held LLM mint (Vertex, Entra, STS) | `kind`; for an LLM mint `kind: "llm_mint"` and `reason` (`mint_rejected` \| `mint_unavailable`) |
| `secret_store_unavailable` | 503 | external store unreachable | `store_id` |
| `app_unavailable` | 403 | org posture restricts the app | `app_id` |
| `access_restricted` | (upstream status) | upstream 401/403, nothing injected, workspace holds an ungranted candidate | `kind`, `provider`, `manage_url`; (FIX-153, C-893) `access_url` |
| `app_not_connected` | (upstream status) | known app host, no connection in scope | `app_id`, `connect_url`; (FIX-154, C-897) for a credential-free app the message leads with `access_url` |
| `ldap_https_required` | 400 | (FIX-153, C-892) plain HTTP to an LDAP app host | `app_id?`, `url` |
| `ldap_no_connection` | 403 | (D-251, FIX-153, C-892) LDAP host without a granted connection of the app | `reason` (`not_connected` \| `not_granted` \| `no_app`), `app_id`, `app_name`, `connect_url`, `access_url` (per reason) |
| `app_path_unserved` | (upstream status) | known app host, path no app serves | `host` |
| `credential_not_found` | (upstream status) | unknown host, nothing stored | `create_secret_url` |
| `host_mismatch` | 421 | tenant-bound (or, phase 2 D-74, instance-bound) credential on wrong host; (FIX-145, D-231) an instance-bound credential on its host but outside its base path | `expected_host`; `expected_base_url` when the instance has a base path |
| `upstream_timeout` | 504 | step 13 | — |
| `bad_gateway` / `resolution_failed` | 502 | upstream connect/DNS failure | — |
| `upstream_echoed_credential` | 502 | step 14: the response carries a credential injected into the request URL (FIX-104, SEC-01) | — |

The guidance decision list for upstream 401/403 without injection, in order:
(1) a granted tenant-bound connection on the wrong host → `host_mismatch`;
(2) a granted secret whose value couldn't be produced → `credential_unavailable`;
(3) an ungranted candidate exists → `access_restricted`;
(4) an account of this app exists but is `disabled` → `access_restricted` with
`details.reason = "disabled"`; (5) known app host → `app_not_connected`;
(6) known host but unserved path → `app_path_unserved`;
(7) unknown host → `credential_not_found`.

Upstream responses are passed through unchanged when a credential *was*
injected (the agent should see the real upstream error).

**Texts for the routes and fallbacks of an app (phase 6, P6-GITLAB2, D-572, D-573, SEC-198..SEC-201, C-1268).**
Written for the agent, in plain words, with no internal id, section or decision number (D-483); `<app>` is the
app's name ("GitLab"), `<method> <path>` the request as sent. They are the `message` of the refusal; the
`details` are those of the code they belong to.

- **`blocked_by_policy`, `details.reason = "app_path_refused"`** (the app refuses this address by name;
  `details`: `reason`, `method`, `path`, `app_id`): "<app> does not allow agents to use <method> <path>. That
  address deals with access tokens and keys, secrets and settings, who may do what in a project or group, or
  another API Aurora keeps closed. It stays a person's job: tell the person what you need done and let them do
  it in <app>. Trying another spelling of the same address will not work."
- **A near miss** (`app_untooled_blocked`, with `details.near_route` set to the route's name in words, never its
  id): "<method> <path> looks like an operation <app> has, but it is written in a way Aurora does not pass on (an
  extra ending such as `.json`, a number that is not plain digits, or a part that is not allowed). Write the
  address exactly as the operation lists it (`aurora-agent search`) and try again."
- **`blocked_by_policy`, `details.reason = "tool_default_off"`** (a tool such as **Other reads** that no rule
  names; `details`: `reason`, `app_id`, `tool_id`): "<app> has this read, but it is switched off for you: a person
  can turn it on in <Agent>'s access. If a named operation does what you need, use it (`aurora-agent search
  <words>`)." (The same sentence as `24 §3.6`.)
- **A hold on a request that has no description** (the **Other changes** tool): the agent is not told anything
  while it waits; the answers are the usual ones, and for this tool each carries one more sentence.
  `manual_approval_denied` / `manual_approval_expired` (such a hold is never parked): "This request has no description in
  Aurora, so a person has to read the raw request to decide, every time. If what you want has a named
  operation, use it instead (`aurora-agent search <words>`): those are shown in plain words and a person can
  allow them ahead of time."
- **`tool_body_refused`, `card_text_not_whole`, and `request_input_refused` on such a request**: "A person has to
  be able to read everything this request sends before it goes. This one has a part that cannot be shown whole
  (a file or form upload, a compressed or very long body, or a body read two ways). Send it as a short JSON body
  or use a named operation." (The existing field-level sentences stay where a card names the field.)
- **`push_too_many_refs`**: "This push changes <count> branches or tags, and a person can be shown at most
  <limit> before approving, so none of it was sent. Push fewer at once (one branch per push is the safest) and
  try again." It is given only when the push would have been held. A push whose list could not be read for
  certain is **not refused**: it is held as **Delete or overwrite**, with a card that says so, and the agent is told only what any hold says.
- **A held push** says what the card shows (`manual_approval_denied` and the others keep their text): a refusal
  of a push that deletes a branch or tag adds "This push deletes a branch or tag, which a person has to approve
  each time."

## Caches and invalidation

| Cache | Key | TTL | Invalidated by |
|-------|-----|-----|----------------|
| Credential → identity | token hash | 60 s | `credential`, `agent`, `workspace`, `org`, `all`; (phase 4, P4-GRP-1) `user` (by speaker); `aurora_auth_revoked` (phase 2, RFE-025: the identity carries the effective BYO posture, source list and require-context flag; the instance switch comes from configuration — (phase 5, SET-2) from the `governance` settings snapshot; phase 4: and the speaker's group ids) |
| ResolvedHost | `org/ws/credential/host` | 60 s | `org`, `workspace`, `agent`, `connection`, `all` |
| Plaintext values | `(SecretRef, version)` | 60 s | `connection`, `workspace`, `org`, `all` (zeroized on eviction) |
| Effective governance (`08 §11`) | org | 60 s | `org`, `all` |
| LLM key origin verifications | `(secret_id, sha256(plaintext))` | `LLM_ORIGIN_RECHECK` | `org`, `workspace`, `all` |
| (phase 5, P4-LLM, D-261, C-807) LLM mint (Vertex/Entra tokens, STS sessions) | `(secret_id, value_version, mode, region)` | until `LLM_TOKEN_SKEW` before expiry (≤ 55 min); failures `LLM_TOKEN_MINT_FAILURE_HOLD`; ≤ `LLM_MINT_CACHE_MAX` entries | `connection`, `workspace`, `org`, `all`, an `llm` settings reload (endpoint region or removal); zeroized on eviction; **not** kept through a Postgres outage beyond its own expiry |
| Leaf certificates | host | until near expiry | never |
| Registry snapshot | content hash | until replaced | `aurora_registry` (+ 30 s poll of the active hash) |
| (phase 5, SET-1, D-236) Instance settings (`governance`, `llm`, `approvals`, `limits`, `secrets` sections merged with the gateway's own configuration; `15 §Instance settings`) | section | until replaced | `aurora_settings` (+ `SETTINGS_RELOAD_POLL` poll of the generations; all sections on LISTEN reconnect). A reload validates the merged view and swaps it atomically; a failing one keeps the previous snapshot. After a swap of `governance`, `llm`, `limits` or `secrets` the gateway flushes as for `all`, so the instance governance (until then built at start), BYO switch, endpoint table, destination guard list and store registry are never served stale beyond the reload. During a database outage the last snapshot stays in force |

Phase 0–2: on LISTEN connection loss the gateway flushes all caches except
leaf certificates, then reconnects. **From phase 3 (RFE-014) the order is
reversed — reconnect first, flush after** (see *Operation during a Postgres
outage*): the flush no longer destroys the only state that could carry the data
plane through a database blip.

## Operation during a Postgres outage (phase 3, RFE-014, D-61)

Phase 0–2 left this unspecified, and flushing every cache on LISTEN loss turned a
database blip into a full data-plane outage. The decision (fail closed for *new*
state, no cliff for *existing* state) is now explicit, with its availability
consequence stated: **an outage of Postgres degrades the gateway to what its
caches already know, for at most `GATEWAY_RESOLVE_CACHE_TTL`, and refuses
everything else.**

**States.** The gateway tracks one of three states, exposed by `/readyz`,
`/internal/v1/status` and the `aurora_gateway_state` gauge:

| State | Condition | Behaviour |
|---|---|---|
| `ready` | database reachable, LISTEN connection established, snapshot loaded | normal |
| `degraded` | snapshot loaded, but the database is unreachable **or** the LISTEN connection is down | serve from cache, refuse new state (below) |
| `down` | no snapshot loaded (e.g. started while the database was unreachable), or draining (SIGTERM) | refuses new `CONNECT`s: 503 `gateway_degraded` / `gateway_restarting` |

*Unreachable* = a readiness probe (`SELECT 1`, every `GATEWAY_DB_PROBE_INTERVAL` = 5 s,
timeout 2 s) failed twice in a row, **or** a hot-path query failed with a
connection-class error (pool acquire timeout 2 s, connection reset, `57P01`/`08xxx`
SQLSTATE) — whichever comes first. Recovery needs one successful probe **and** an
established LISTEN subscription. A statement-level error (constraint, permission,
query bug) is not an outage and does not change the state.

**(a) Serving during an outage.** Nothing is extended: no cache entry is served
past its TTL, and nothing is refreshed.
- **Served** while their cache entry is within TTL: the credential → identity entry
  and the ResolvedHost entry for `(credential, host)` (so existing agents keep
  working for the rest of their TTL), the plaintext cache (60 s), the effective
  governance and posture, the registry snapshot (kept in memory indefinitely),
  all open tunnels, WebSockets and in-flight requests (they need no database),
  and in-memory rate limits.
- **Refused** (fail closed, 503 `gateway_degraded`, `retry-after: 5`,
  `details.reason = "database_unavailable"`, `x-should-retry: true`):
  a credential not in the identity cache (it is **not** answered 407 — the gateway
  cannot tell an invalid token from an unreadable store, and a client must not
  conclude that its token is bad); a host with no ResolvedHost entry; a request
  that needs a **new approval hold** (cannot persist it) →
  `approval_store_unavailable`; a credential that needs refresh or a plaintext
  not in the plaintext cache (inline-store values and OAuth refresh need Postgres)
  → 503 `gateway_degraded` (`details.reason = "credential_store_unavailable"`);
  context credentials minted by the API after the outage began (not yet cached).
- Uncredentialed traffic whose identity and host entries are cached is served by
  policy as usual; traffic that would have required a lookup is refused, so
  **default-deny is never weakened** by degradation.
- **Existing holds** keep waiting in memory until their deadline; a decision
  cannot arrive while the database is down, so a hold whose deadline passes is
  answered `manual_approval_expired`, and its `approvals` row is updated on
  recovery (idempotent `UPDATE … WHERE status = 'pending'`, retried until it
  succeeds). The hold's fallback poll failing is **never** read as a denial or an
  approval.
- **Request log.** Rows are buffered in memory during the outage, up to
  `REQUEST_LOG_OUTAGE_BUFFER` (10 000 rows); the oldest are dropped beyond that
  (`aurora_gateway_request_log_dropped_total`) and the buffer is flushed on
  recovery. (`last_used_at` writes are skipped.) Never blocks requests.
- **Revocation lag.** NOTIFY cannot arrive while the database or the LISTEN
  connection is down, so a revocation, freeze, posture change or policy publish
  takes effect at the latest when the affected entries' TTL runs out. This is the
  same bound as phase 0's listener-loss window and is the price of availability;
  operators who prefer less exposure lower `gateway.resolve_cache_ttl_secs`
  (shorter outage tolerance), those who prefer more raise it (longer revocation
  lag). Raising it above 300 s makes the gateway log a warning at start.

**(b) LISTEN loss: reconnect first, flush after.** On loss of the LISTEN
connection the gateway (1) sets `listener_connected = false` (state `degraded`
only if the database is also unreachable or the listener has been down more than
`GATEWAY_LISTEN_GRACE` = 30 s; a brief reconnect does not flap readiness),
(2) **keeps all caches** and keeps serving under the rules above, (3) reconnects
with jittered exponential backoff (0.5 s → 10 s), (4) after the new connection
has re-issued `LISTEN` on every channel — so any invalidation from then on is
received — **flushes** every cache except leaf certificates (invalidations sent
during the gap were missed; the flush covers them) and re-polls the active
registry hash, then (5) returns to `ready`. Entries are repopulated on demand
(each miss is a database lookup, so a flush right after recovery is bounded by
the pool; misses are coalesced per key). If the reconnect itself keeps failing the
state stays `degraded` and entries age out at their TTL: at no time is anything
served beyond TTL. A LISTEN connection that stops delivering without closing is
detected by a heartbeat (phase 3, RFE-014, D-108): every `GATEWAY_DB_PROBE_INTERVAL`
the gateway NOTIFYs an instance-specific heartbeat through the pool and expects it back
on the LISTEN connection; two in a row missed make the listener down (`degraded` at
once) and trigger the same reconnect-then-flush, so a freeze or BYO tightening can
never stay unseen behind a dead listener. Detection of a *closed* LISTEN connection is
cancel-safe because the hub owns reconnection (the driver's eager reconnect is off, so a
loss is reported synchronously and a heartbeat tick can never swallow it): every loss goes
through reconnect, resubscribe and flush.

**(c) Observability.**
- `/readyz` (internal listener, unauthenticated like the other health routes):
  `ready` → 200 `{ "state": "ready" }`; **`degraded` → 200**
  `{ "state": "degraded", "reason": "database_unavailable" | "listener_down",
  "since": ts, "cache_entries": n, "cache_oldest_age_secs": n }` — still 200 so
  orchestrators keep it in rotation (pulling every gateway out because the
  database is down would turn "degraded" into "down"); `down` → 503
  `{ "state": "down", "reason": "snapshot_not_loaded" | "draining" }`. Monitors
  that must alert on degraded call `GET /readyz?strict=true`, which answers 503
  for `degraded` as well.
- `/internal/v1/status` adds `state`, `db_unreachable_since`, `listener_connected`,
  `cache` sizes and `request_log_buffered`.
- Metrics: `aurora_gateway_state{state}` (1 for the current state),
  `aurora_gateway_db_unreachable_seconds` (0 when reachable),
  `aurora_gateway_degraded_requests_total{outcome="served_from_cache"|"refused", reason}`,
  `aurora_gateway_listener_reconnects_total`,
  `aurora_gateway_cache_flush_total{reason="listener_reconnect"|"invalidate_all"}`,
  `aurora_gateway_request_log_buffered`, `aurora_gateway_request_log_dropped_total`,
  (FIX-308) `aurora_gateway_request_log_rejected_total{decision}` (rows the database
  refuses, *Telemetry*; any increase is lost audit).
  A transition logs one structured line (`gateway.state_change`, from, to,
  reason). Alert guidance: `15 §Observability`.

## Registry snapshot loading

At boot the gateway loads the active snapshot for the highest contract it
supports (`09 §Registry snapshot`), validates that every mechanism, decoder and
finalizer (phase 4, Q8: and tool classifier, `params`) it names is known, builds the host index and tool matchers, and swaps
the structures atomically (`ArcSwap`). A snapshot naming an unknown mechanism is
refused (logged, metric `gateway_snapshot_rejected_total`) and the previous one
kept. `readyz` is false until a snapshot is loaded (an empty snapshot is valid).

## Rate limiting

Counters keyed by `(rule logical_id, agent_id, window start)` in memory per
replica (fixed windows: minute/hour/day aligned to UTC). With N gateway
replicas the effective limit can reach N× the configured value; this is
documented in the dashboard next to rate-limit modifiers.

**Shared counters (phase 4, P4-CNT, D-119, SEC-62).** Everything above is the
**`memory` backend**, which stays the default (`ratelimit.counters.backend =
"memory"`, no new infrastructure, exact with one gateway replica). From phase 4
the counters sit behind the `CounterStore` trait of `15 §Shared rate-limit
counters` with two more backends, `postgres` and `redis`; with either, N replicas
share one count and the N× approximation is gone for the limiters that use it.
Phase 0–3 text above remains the description of the default; the rules below
apply only to what the trait changes:

- **What uses it.** Only the `rate_limit` modifier of policy rules (the sole
  counter the gateway keeps). A request that matches no rate-limited rule never
  touches the store, so the hot path of every other request is unchanged and the
  P3 performance budgets (`18 §Performance budgets`) still describe it.
- **Two steps per request, both through the store.** The evaluator
  (`aurora-policy`) stays pure and synchronous (`07 §Evaluation`): before it runs,
  the gateway reads the current counts of the rate-limited rules that match the
  request (one batched `fixed_window_peek`, only when the cached ResolvedHost has
  such a rule for this host), and passes them in. After the **final verdict is
  `allow` or `needs_approval`** (unchanged rule: a blocked request consumes
  nothing) it consumes one unit of each matched rule with one all-or-nothing
  `fixed_window_consume`. The peek is advisory; **the consume is the authority**:
  if another replica spent the last unit in between, the consume refuses and the
  request is answered `rate_limited` exactly as if the evaluator had said so (the
  request log row records it). So a shared limit is never exceeded, only
  (rarely) refused slightly earlier than a peek suggested. A held (approval)
  request consumes when the hold is created, as today, and is not charged again
  on approval.
- **Window clock.** With a shared backend, window starts and `retry_after_secs` are
  computed by the **store's** clock (Postgres `clock_timestamp()`, Redis `TIME`),
  not each replica's, so skewed replica clocks cannot split one window in two. The
  `memory` backend uses the local UTC clock as before.
- **Budget and breaker.** Each store call has a timeout (`COUNTER_TIMEOUT`, 50 ms
  default, `ratelimit.counters.timeout_ms`). `COUNTER_BREAKER_FAILURES` (3)
  consecutive failures or timeouts open a circuit breaker for
  `COUNTER_BREAKER_COOLDOWN` (5 s), then one probe call decides; an open breaker
  answers without calling the store.
- **When the backend is unreachable** (timeout, connection error, breaker open;
  also during a Postgres outage with the `postgres` backend, `§Operation during a
  Postgres outage`): the gateway applies the policy configured for the class
  `gateway` (`ratelimit.counters.on_unavailable.gateway`):
  - `local` (**default**): count in the replica's own in-memory fixed windows
    (today's behaviour, N× approximation) until the store answers again; the
    local state is separate, so counts spent in the store are not lost and local
    counts are not folded back (the extra over-allowance is bounded by the
    outage). Never unlimited.
  - `closed`: a request whose matched rules need a count the store cannot give is
    refused **503 `counter_unavailable`** (`retry-after: 5`, `details.limiter =
    "gateway_rule"`); requests that match no rate-limited rule are unaffected.
  There is **no fail-open value**: configuration naming one refuses startup. The
  rate-limit modifier is a quota on an *allowed* access, so degrading to the
  per-replica quota keeps the limit and keeps agents working through a cache
  outage; operators for whom a quota is a hard contractual cap choose `closed`.
  Neither value ever allows a request that a loaded policy refuses; a store
  failure is never read as "under the limit" and never as an approval or denial.
- **Failure is visible**: the gateway logs once per state change, the request log
  row of a request decided on the local fallback carries `reason =
  counter_fallback`, and the metrics of `15 §Shared rate-limit counters` show the
  state. `readyz` is unaffected (a counter fallback is not `degraded`: no
  authority is widened, `SEC-62`).
- **Keys** are `gw:rl:<rule logical_id>:<agent_id>:<period>` plus the window
  start the store derives. They contain only ids; no secret, URL or token is ever
  part of a key.

## Telemetry

- Request log: in-memory batch flushed every `REQUEST_LOG_FLUSH` (or at
  `REQUEST_LOG_FLUSH_ROWS` rows) in multi-row inserts of up to 1,000 rows (never
  blocks requests). Rows wait in a buffer of up to `REQUEST_LOG_OUTAGE_BUFFER`
  (phase 3, RFE-014: also through a database outage; beyond it the oldest are
  dropped and counted). Never records secret values, bodies or raw query strings.
  - (FIX-308) **A failed insert.** SQLSTATE class `23` (integrity constraint) or
    `22` (data exception) means the database refuses the rows themselves, and no
    retry changes that: the gateway halves the batch until each refused row stands
    alone, saves every other row, and drops only the refused ones. Each is counted
    in `aurora_gateway_request_log_rejected_total{decision}`; each flush that
    drops any logs one `error!` with the decisions, their counts and the
    violation kind or SQLSTATE and constraint, never a value of a row (nor the
    server's message, which can quote one). Any other error (connection, pool,
    permission, schema, server) puts the rows not yet written back, in order, for
    the next flush. A NUL, which Postgres stores in no `text`, is replaced by
    U+FFFD when a row is recorded: some values are the agent's.
  - (FIX-308) **Bounds.** When a row is recorded, the values a request chooses are
    cut between two characters and the rest of their memory is released: `path` to
    2048 bytes, `host` to 255, `method` to 16, `llm_model` to 200. The model is the
    body's `model`, which can be as long as the body the gateway buffers: unbounded,
    buffered rows can hold gigabytes, and an insert past Postgres's message limit
    loses the connection, which is retried for ever. The cuts apply to the log only,
    never to the decision.
  - (phase 6, P6-GITLAB2, D-572, D-573, C-1265) **Tool and route.** Every row of a request that identified a tool
    also records `route_id` (null with no tool; equal to `tool_id` for an old-style tool), so the log, the trace
    and the approval say both ("Merge" / `merge_merge_request`); a request refused by `refuse.paths` has neither.
    The decisions `app_path_refused`, `tool_default_off` and `push_too_many_refs` join the list below (`03
    §request_log`); the metrics' `decision` label gains them, and `route_id` is **not** a metric label (the count
    of routes is unbounded by design). The P6-FRICTION count of holds and refusals on a fallback tool, per
    path, is read from `route_id` and `path`.
  - (FIX-308) **Decisions.** `request_log.decision` takes only the values of the
    one list, `RequestDecision` in `aurora-db`; the gateway cannot record another.
    A new one needs a variant there and a migration that adds it to the CHECK
    (`03 §request_log`); a test compares the two.
- Metrics (Prometheus; phase 3, RFE-014 adds the state and degraded-mode series listed under *Operation during a Postgres outage*): requests by lane/decision/status, upstream latency
  histogram, holds pending, cache hit ratios, refresh/mint outcomes, snapshot
  hash info gauge.
- **Wire log** (FIX-166, D-368). The tracing target `aurora_gateway::wire`, at `debug`, is silent at the
  default `info`; `telemetry.log_level: "info,aurora_gateway::wire=debug"` turns it on (the value is an
  `EnvFilter` directive; `RUST_LOG` overrides). Per forwarded request it logs three events, each with the
  `request_id`: `received` (lane, HTTP version, method, authority, path, query parameter **names** with value
  lengths, header names, the body's framing: `is_end_stream`, `size_hint` lower/upper, `Content-Length`,
  `Transfer-Encoding`), `forwarded` (the same after injection, rewrite and any body re-wrap, plus the upstream
  authority, the app, tool and connection ids and the decision; what the gateway added or changed is marked
  `<injected>`) and `response` (upstream status, negotiated protocol, response header names, framing, latency,
  and whether the gateway replaced the answer: guidance, FIX-104 echo check, stale retry, upstream error). It
  never logs a credential or injected value, a body byte, a raw query value or a header value, except a fixed
  allow-list of framing and identification headers (`content-length`, `transfer-encoding`, `content-type`,
  `content-encoding`, `accept`, `accept-encoding`, `user-agent`, `te`, `connection`, `expect`, `upgrade`,
  `host`, `server`, `via`); every other header is `name: <N bytes>`, a rewritten path `<injected, N bytes>`.
  No key, metric or route is added.
- `gateway_instances` heartbeat every 15 s (used to abandon orphaned holds).

## Graceful shutdown

SIGTERM: stop accepting connections; answer held requests with
`gateway_restarting`; let in-flight requests finish for up to 25 s; close
tunnels; flush the request-log batch; set `gateway_instances.stopped_at`.

## Statefulness and replicas

Gateways hold only caches. Approvals and refreshed credentials are in Postgres;
refresh is serialized by advisory locks; so any number of replicas may run.
The only per-replica approximation is rate limiting (above). (phase 4, P4-CNT)
With `ratelimit.counters.backend = postgres` or `redis` it disappears; the
gateway then holds one more piece of external state (the counters), which is not a
system of record: losing it resets windows and never changes any decision other
than a quota count.
