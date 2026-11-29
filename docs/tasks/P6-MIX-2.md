# P6-MIX-2: Model sizes from several keys — the supervisor: the per-conversation model router, the adapters' base URL, conformance (phase 6, P6-MODELMIX, D-468, D-528, C-1212, C-1213, SEC-182)

## Why
P6-MIX-1 makes the API send, with every turn to a computer that reports `model_router`, the default key
(`default_secret_id`) and, when a size uses another key, a route table with a prefix per key
(`personal:claude-opus-4-5`). This brief builds the router that reads each request's `model`, sends it to its key through
the conversation's own proxy port, and the adapter changes that point the harness at the router. The gateway does not
change: it still adds the key by host, and the router names which key (`docs/tasks/P6-MODELMIX.md`, D-468).

**Every agent goes through the router** (owner, 2026-11-29, D-528(d): one path for everyone), single-key agents
included, on every harness. So this lane carries every hosted agent's model traffic: the single-key case must be proved
as fully as the mixed one, and a router that fails must fail the turn, never fall back. **And nobody sees it** (owner,
D-528(p): "Everything goes through the router, and the user doesn't even realize the router is there."): no message it
produces names it.

Read first:
- `P6-MODELMIX.md` Part 1, D-468, **D-528** (d)–(j), (p);
- `API_CONTRACTS` **C-1208** (what you receive), **C-1212**, **C-1213** (all of them), the section's limits;
- `12 §Loopback proxies`, **`12 §Model router`**, the adapters' *Models* items (`claude-code`, `pi`/`goose`/`opencode`),
  `12 §Harness interface` (the conformance paragraph and its router cases);
- `16` (`ModelChoice`); `06` step 6 (credential selection, `x-aurora-connection-id`);
- `17` SEC-122, **SEC-182** (2), (4); `18 §Model sizes from several keys` › Router, Adapters, Conformance, Gateway.

## What you will find (checked 2026-11-29)
- **The session proxy** is `services/aurora-supervisor/src/proxy.rs` (`spawn_proxy`, `Credential`, `GatewayUpstream`,
  `ProxyMode::Mitm`, `ProxyHandle`): a hand-written HTTP/1.1 forward proxy on `tokio::net` + `tokio-rustls`. CONNECT is
  passed to the gateway with `Proxy-Authorization` and then copied both ways (TLS ends at the gateway, which MITMs with the
  boot CA, `/run/aurora/ca.pem`); absolute-form must be `http://`. Only heads are bounded (`MAX_HEAD` 64 KiB).
- `Supervisor::start_session` (`src/supervisor.rs` ~1194–1264) binds the proxy on `proxy_ip:0`, stores the handle in
  `SessionEntry._proxy`, sets `HTTPS_PROXY`/`HTTP_PROXY` (both cases) to it and **`NO_PROXY=localhost,127.0.0.1`**, so a
  router on loopback is dialled directly. The turn credential is swapped in by `cred.set_context(...)` at turn start
  (~1402) and reverted at turn end (~1456).
- The supervisor has **no hyper or axum**; it has `reqwest` (workspace 0.13, rustls, `stream`) and tokio. The workspace
  already pins `hyper` 1.8, `hyper-util` 0.1 and `http-body-util` 0.1 (the gateway uses them). Use hyper's HTTP/1 server for
  the listener; do not write a second hand-made HTTP parser.
- **Adapters** (`src/adapters/`):
  - `claude_code/config.rs` `model_env` (~181–218): provider `anthropic` sets only `ANTHROPIC_API_KEY=aurora-placeholder`
    and **no base URL**; Bedrock/Vertex take their URL from `client_env`; any other provider sets
    `ANTHROPIC_BASE_URL=m.base_url` and `ANTHROPIC_AUTH_TOKEN`. `ROLE_ALIASES` (~51–84),
    `CLAUDE_CODE_SUBAGENT_MODEL=<alias>` (~207–214), never `_FORCE` (~193). `DIALECTS` (~139).
  - `codex/config.rs` `openai_base_url` (~66–72) and the `[model_providers]` block (~141–145): no roles.
  - `pi/config.rs` `models.json` `providers.aurora.baseUrl` (~91–98; Anthropic form strips `/v1`): no roles.
  - `goose/config.rs`: `ANTHROPIC_HOST` / `LITELLM_HOST` with `/v1` stripped (~65–82, ~234–240), the catalogue of the
    default and role models (~148–171), `GOOSE_SUBAGENT_PROVIDER`/`GOOSE_SUBAGENT_MODEL` (~242–245).
  - `opencode/config.rs`: `provider.aurora.options.baseURL` (~208; Anthropic keeps `/v1`, ~82–91), `model`,
    `small_model`, `agent.general.model` (~190–200).
  Every adapter forces the proxy variables and strips caller-supplied proxy and provider variables.
- **Gateway**: `services/aurora-gateway/src/apps.rs` `pick` takes the named id first, before precedence, over every
  granted candidate, LLM keys included (`Cand::id()` is the secret id); `hygiene::strip_request_headers` removes every
  `x-aurora-*` header before upstream. The one test (`tests/it/pipeline.rs` ~836 `multiple_providers_and_choice`) uses
  generic secrets; there is none for LLM keys.
- **Conformance** lives in `services/aurora-supervisor/tests/conformance.rs` (not `tests/conformance/harness` as `18`
  names it), against `aurora-testkit::HarnessUpstream` (`crates/aurora-testkit/src/harness_upstream.rs` ~63: mock
  Messages, Responses and Chat SSE). Real-binary cases skip without `AURORA_{CLAUDE,CODEX,PI,GOOSE,OPENCODE}_BIN`; live
  runs are env-gated (`AURORA_LIVE_CLAUDE=1`, `AURORA_TEST_HARNESS_*_LIVE=1`), no cargo features.
- The `pi`, `goose` and `opencode` adapters take each usage entry's model from the message the upstream returned (`12`,
  *Common to all three*, *Usage*); hence C-1212's response model rewrite.

## Scope

### 1. The router (`services/aurora-supervisor/src/router/`, new)
- `table.rs`: built from `ModelChoice` (re-checked first, item 3): the routes by prefix, and the default route from the
  choice's own fields and `default_secret_id`. **Each route's `<prefix>:` is reserved** (C-1212 as amended by P6-MIX-1's
  pre-merge review): a model that starts with one → (that route, what follows it), listed in the route's `models` or not;
  anything else → the default. Do **not** look ids up in `models`. Pure, unit-tested, with cases shared in spirit with
  the API's usage rule (`domains::hosted::model::level_tests`).
- `absent` means absent: `ModelChoice.routes` is omitted, never `[]`, when no size uses another key, and
  `default_secret_id` alone asks for the router.
- `body.rs`: read the body whole up to `MODEL_ROUTER_BODY_MAX`; find the top-level `model` without re-serialising the rest
  (for example, deserialise the top level into an ordered list of `(key, Box<serde_json::value::RawValue>)`, replace one
  value, write it back); two `model` members → 400. Check `scripts/guards/serde-json-features.sh` before enabling a
  `serde_json` feature (`raw_value`).
- `mod.rs`: the hyper HTTP/1.1 listener on `127.0.0.1:0`, keep-alive, one task per connection; forwarding with a
  `reqwest::Client` built per session with `Proxy::all(<the session proxy URL>)`, the boot CA as its only extra root, no
  redirects, the existing connect timeout, no total timeout, streaming both ways; header rules of C-1212; the dialect-shaped
  refusals (413 `request_too_large`, 400 `invalid_request`, 502 `upstream_unreachable`; their messages speak of the
  request and the AI service, never of a router, D-528(p)); the metric.
- `sse.rs`: the response model rewrite on requests routed to another key only (JSON body and per `data:` line, C-1212),
  everything else untouched, lines over `MODEL_ROUTER_SSE_LINE_MAX` passed as they are. P6-MIX-4 extends this file with
  translation.
- **Lifetime: every turn that carries `default_secret_id`** (D-528(d)), whatever the harness and however many keys: started
  in `start_session`, kept in `SessionEntry` beside `_proxy`, the table swapped at `turn.deliver` before the session gets
  the turn (with no routes it holds only the default). When a turn's model inputs change in a way the harness's
  environment must see (harness ids), the session is restarted with the same `resume_ref` exactly as for a changed
  default model today; find that path and reuse it. A turn without `default_secret_id` (only an older API sends one)
  runs as today.
- **Failure (C-1212)**: a router that cannot start (bind, client build, table check) or whose task ends during a turn
  fails that turn with the terminal error `model_connection_unavailable` (the code only; the dashboard's copy is
  P6-MIX-3's and names no component) and is started again for the next turn. **Never** start the harness with the
  endpoint's own base URL for a turn that asked for the router, and never re-point a running harness there: that path
  would leave the key to the gateway's precedence. Make this structural (the adapter gets the router's address or the
  turn fails; there is no code path that renders the endpoint URL when `default_secret_id` is set).
- **Retries**: none in the router. The harness's own retries come back as new requests and are routed the same way.
- Report the capability `model_router` in `supervisor.ready` for **every** adapter (`fake` included).

### 2. The adapters (C-1213)
- One function per adapter, `rendered_base(provider, dialect, base_url, client_env) -> String`, factored out of today's
  code without changing its output (golden tests stay green). The router builds each route's URL with the session's
  adapter's function.
- With a router (every turn with `default_secret_id`): `claude-code` `ANTHROPIC_BASE_URL` = the router (also on an
  `anthropic` default; keep that provider's placeholder variable), the alias variables with harness ids,
  `CLAUDE_CODE_SUBAGENT_MODEL` still the alias of `subagent_role` (D-528(c)); `goose` host variable, catalogue and
  `GOOSE_SUBAGENT_MODEL` (the harness id of `subagent_role`'s model); `opencode` `baseURL`, model keys, `small_model`,
  `agent.general.model`; `codex` the provider block's `base_url`; `pi` `providers.aurora.baseUrl`. For a turn without
  `default_secret_id`: byte-identical output to today.

### 3. Re-checks (SEC-122)
Before a value enters a table, an environment or a config file: every prefix, harness id, `secret_id`, `base_url` (only
`http`/`https`, host present), `dialect`, and `models` count; a mismatch fails the turn `harness_failed`. Extend the
existing SEC-122 checks; do not write a second validator.

### 4. Gateway test (no gateway code)
`services/aurora-gateway/tests/it/pipeline.rs`: two LLM keys on one endpoint host granted to one agent; the header picks
each; it is not forwarded; an ungranted id is 404 `connection_not_found`; the allow-list still judges the body's model.

### 5. Conformance
- **Single key, every adapter** (`claude-code`, `codex`, `pi`, `goose`, `opencode`, `fake`): every existing conformance
  case now runs through the router with a table holding only the default, and must pass unchanged: real ids, the
  default key's connection header on every request, streaming byte for byte, tool calls, usage equal to the direct
  path's, upstream 401/429/529 and a mid-stream error classified exactly as before, the harness's own retries routed
  again (count the requests: the router added none), `GET /v1/models` and `count_tokens` forwarded.
- **Failure, every adapter**: the router cannot bind, cannot build its client, and dies mid-turn: each turn ends
  `model_connection_unavailable`, a capture proves no request left by any other path, and the next turn works.
- **Mixed**: the two-upstream cases of `12 §Harness interface` for `claude-code`, `goose` and `opencode`.
- The live variant behind `AURORA_LIVE_MODELMIX=1`: a single-key agent and a mixed one.

### 6. Things to establish against the pinned binaries, with the answers in your report
- Claude Code 2.1.319: it honours `NO_PROXY` for a loopback `ANTHROPIC_BASE_URL`; with the base URL set on an
  `anthropic` default nothing it needs is turned off (beta headers, prompt caching, `count_tokens`, the `fable` alias);
  which model its `modelUsage` keys use (requested or returned); that an alias variable with `:` in the id works and
  capability recognition by id still works (else `model_meta` covers it).
- Codex 0.167.0 and Pi 1.5.2: a loopback `base_url` dialled directly, nothing else changes.
- goose 1.59.2 and opencode 1.19.6: loopback dialled directly; an id with `:` accepted (opencode's `provider/model` split
  is on the first `/`); usage model source.
Every agent now depends on these, so the `anthropic`-default check is a gate: if one of them fails and cannot be worked
around inside this brief, stop and report it before merging anything; the owner decides (D-528(d) assumed one path for
every harness).

## Not in this brief
Anything in the API (P6-MIX-1), the web (P6-MIX-3), translation (P6-MIX-4). No gateway code.

## Tests that fail first
Write each test before the code and see it fail. `18 §Model sizes from several keys` › **Router**, **Adapters**,
**Conformance**, **Gateway**. The SEC-182 proofs in particular: a client `x-aurora-connection-id` is replaced; the router
listens on 127.0.0.1 only; a 33 MiB body is 413 without contacting the upstream; a prefix or id with a quote, space,
newline or `$()` fails the turn `harness_failed`; a TRACE log capture of a routed turn holds no body, header value or
model id; the gateway test above; **SEC-182 (6)**: every router-failure case ends the turn `model_connection_unavailable`
with no request by another path, and no adapter can render the endpoint's own URL when `default_secret_id` is set; the
**Single key through the router** and **Router failure** items of `18`; and a grep test that no string the supervisor
can send to a person or an agent (turn error messages, the router's refusal bodies) contains "router".

## Tests move with the change
- Every adapter golden that sees the base URL, `ModelChoice` or the ready capabilities is updated in the same commit: the
  goldens of a turn with `default_secret_id` now show the router's address; keep today's goldens for a turn without it.
- Never skip, loosen or delete a test.

## Security review (before merge)
Security review with an Opus reviewer before merge, against SEC-182 (2), (4), (6). The checklist:
- The router holds and logs no credential; it listens on loopback only and forwards only through the session's proxy.
- It never chooses a key the table does not name; a client header cannot pick one.
- It cannot be made to forward to a host outside the table (the path is joined to a route base, never parsed as a URL;
  `//host`, `..` and absolute-form request targets are refused).
- Body and line bounds hold; a large body never reaches the upstream.
- Every value from `ModelChoice` is re-checked before it enters an environment, a file or the table.
- A single-key turn through the router reaches the same key the readiness view shows, with the same usage, errors and
  streaming as the direct path.
- No path renders the endpoint's own base URL for a turn with `default_secret_id`; a router failure fails the turn.
- A turn without `default_secret_id` (an older API) renders exactly today's output.
- No message the supervisor produces for a person or an agent names the router (D-528(p)).

## Placement
- **Second**, size **L** (every adapter now, and the single-key proofs). One Sonnet lane (`rust-developer`), beside
  P6-MIX-3 (web; disjoint files).
- **Depends on**: P6-MIX-1 merged (`ModelChoice.routes`, `default_secret_id`).
- **Owns**: `services/aurora-supervisor/src/router/**` (new), `src/supervisor.rs` (session start and turn delivery only),
  `src/adapters/{claude_code,codex,pi,goose,opencode,fake}/config.rs` (the router address; the shared `rendered_base`
  factoring), the ready capabilities; `tests/conformance.rs` router cases; `crates/aurora-testkit` (a second
  upstream, if needed); `services/aurora-gateway/tests/it/pipeline.rs` (the test only); `services/aurora-supervisor/Cargo.toml`
  (hyper, hyper-util, http-body-util from the workspace); `aurora-core::limits` reads of the `MODEL_ROUTER_*` constants
  (remove them from `limits-gaps.allow`) and their `02` rows; the SEC-182 row of `docs/tests/security-coverage.md`.
- Do not run beside another lane that edits `aurora-supervisor/src/supervisor.rs` or the adapters.
- P6-MIX-4 starts after it and P6-MIX-3 merge.
- **Lane gates** (D-491): `scripts/dev/test.sh <lane> rust -p aurora-supervisor` filtered to `router`, the adapters'
  config goldens and `conformance`; `-p aurora-gateway` filtered to `pipeline`; `-p aurora-testkit` if touched;
  `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`; `bash scripts/guards/run-all.sh`. CI is the full
  gate. Never `:55432`, never the `aurora-dev` stack.

## Numbers
- D-468, D-528.
- C-1212, C-1213 (reads C-1208).
- SEC-182 (2), (4), (6).
- No migration.

## Completion report
(lane: the listener and client stack as built; how the body's `model` is replaced; the session-restart path reused; how
"no fallback" is made structural; the answers to item 6 per harness; the single-key conformance results per adapter;
the test names proving SEC-182 (2), (4), (6); anything in C-1212 or C-1213 that differs as
built, amended in place under "As built".)
