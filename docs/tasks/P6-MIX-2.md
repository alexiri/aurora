# P6-MIX-2: Model sizes from several keys — the supervisor: the per-conversation model router, the adapters' base URL, conformance (phase 6, P6-MODELMIX, D-468, D-528, C-1212, C-1213, SEC-182)

## Why
P6-MIX-1 makes the API send, with each turn, a route table: the other keys an agent's model levels use, with a prefix
for each (`personal:claude-opus-4-5`). This brief builds the router that reads each request's `model`, sends it to its
key through the conversation's own proxy port, and the adapter changes that point the harness at the router. The gateway
does not change: it still adds the key by host, and the router names which key (`docs/tasks/P6-MODELMIX.md`, D-468).

Read first:
- `P6-MODELMIX.md` Part 1, D-468, **D-528** (d)–(j);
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
- `table.rs`: built from `ModelChoice` (re-checked first, item 3): whole harness id → (route, real id); the default route
  from the choice's own fields and `default_secret_id`. Pure, unit-tested.
- `body.rs`: read the body whole up to `MODEL_ROUTER_BODY_MAX`; find the top-level `model` without re-serialising the rest
  (for example, deserialise the top level into an ordered list of `(key, Box<serde_json::value::RawValue>)`, replace one
  value, write it back); two `model` members → 400. Check `scripts/guards/serde-json-features.sh` before enabling a
  `serde_json` feature (`raw_value`).
- `mod.rs`: the hyper HTTP/1.1 listener on `127.0.0.1:0`, keep-alive, one task per connection; forwarding with a
  `reqwest::Client` built per session with `Proxy::all(<the session proxy URL>)`, the boot CA as its only extra root, no
  redirects, the existing connect timeout, no total timeout, streaming both ways; header rules of C-1212; the dialect-shaped
  refusals; the metric.
- `sse.rs`: the response model rewrite on routed requests only (JSON body and per `data:` line, C-1212), everything else
  untouched, lines over `MODEL_ROUTER_SSE_LINE_MAX` passed as they are. P6-MIX-4 extends this file with translation.
- Lifetime: started in `start_session` when the first turn's choice has routes (or when a later turn's has and none
  runs), kept in `SessionEntry` beside `_proxy`, the table swapped at `turn.deliver` before the session gets the turn.
  When a turn's model inputs change in a way the harness's environment must see (base URL, harness ids), the session is
  restarted with the same `resume_ref` exactly as for a changed default model today; find that path and reuse it.
- Report the capability `model_router` in `supervisor.ready` for each adapter whose harness maps roles.

### 2. The adapters (C-1213)
- One function per adapter, `rendered_base(provider, dialect, base_url, client_env) -> String`, factored out of today's
  code without changing its output (golden tests stay green). The router builds each route's URL with the session's
  adapter's function.
- With a router: `claude-code` `ANTHROPIC_BASE_URL` = the router (also on an `anthropic` default; keep that provider's
  placeholder variable), the alias variables with harness ids, `CLAUDE_CODE_SUBAGENT_MODEL` = `subagent_model` when set;
  `goose` host variable, catalogue and `GOOSE_SUBAGENT_MODEL`; `opencode` `baseURL`, model keys, `small_model`,
  `agent.general.model`. Without a router: byte-identical output to today.
- `codex`, `pi`: unchanged.

### 3. Re-checks (SEC-122)
Before a value enters a table, an environment or a config file: every prefix, harness id, `secret_id`, `base_url` (only
`http`/`https`, host present), `dialect`, and `models` count; a mismatch fails the turn `harness_failed`. Extend the
existing SEC-122 checks; do not write a second validator.

### 4. Gateway test (no gateway code)
`services/aurora-gateway/tests/it/pipeline.rs`: two LLM keys on one endpoint host granted to one agent; the header picks
each; it is not forwarded; an ungranted id is 404 `connection_not_found`; the allow-list still judges the body's model.

### 5. Conformance
The router cases of `12 §Harness interface` for `claude-code`, `goose` and `opencode` (two `HarnessUpstream`s, a test
gateway or the existing upstream wiring the suite uses), and `fake`. The live variant behind `AURORA_LIVE_MODELMIX=1`.

### 6. Things to establish against the pinned binaries, with the answers in your report
- Claude Code 2.1.319: it honours `NO_PROXY` for a loopback `ANTHROPIC_BASE_URL`; with the base URL set on an
  `anthropic` default nothing it needs is turned off (beta headers, prompt caching, `count_tokens`); which model its
  `modelUsage` keys use (requested or returned); that `CLAUDE_CODE_SUBAGENT_MODEL` accepts a full id; that an alias
  variable with `:` in the id works and capability recognition by id still works (else `model_meta` covers it).
- goose 1.59.2 and opencode 1.19.6: loopback dialled directly; an id with `:` accepted (opencode's `provider/model` split
  is on the first `/`); usage model source.
If one of these fails and cannot be worked around inside this brief, stop and report it: the router must not ship for
that harness (its adapter does not report `model_router`).

## Not in this brief
Anything in the API (P6-MIX-1), the web (P6-MIX-3), translation (P6-MIX-4). No gateway code.

## Tests that fail first
Write each test before the code and see it fail. `18 §Model sizes from several keys` › **Router**, **Adapters**,
**Conformance**, **Gateway**. The SEC-182 proofs in particular: a client `x-aurora-connection-id` is replaced; the router
listens on 127.0.0.1 only; a 33 MiB body is 413 without contacting the upstream; a prefix or id with a quote, space,
newline or `$()` fails the turn `harness_failed`; a TRACE log capture of a routed turn holds no body, header value or
model id; the gateway test above.

## Tests move with the change
- Every adapter golden that sees the base URL, `ModelChoice` or the ready capabilities is updated in the same commit; the
  goldens without a router must not change.
- Never skip, loosen or delete a test.

## Security review (before merge)
Security review with an Opus reviewer before merge, against SEC-182 (2), (4). The checklist:
- The router holds and logs no credential; it listens on loopback only and forwards only through the session's proxy.
- It never chooses a key the table does not name; a client header cannot pick one.
- It cannot be made to forward to a host outside the table (the path is joined to a route base, never parsed as a URL;
  `//host`, `..` and absolute-form request targets are refused).
- Body and line bounds hold; a large body never reaches the upstream.
- Every value from `ModelChoice` is re-checked before it enters an environment, a file or the table.
- Without routes, every adapter's output is byte-identical to today's.

## Placement
- **Second**, size **M–L**. One Sonnet lane (`rust-developer`), beside P6-MIX-3 (web; disjoint files).
- **Depends on**: P6-MIX-1 merged (`ModelChoice.routes`).
- **Owns**: `services/aurora-supervisor/src/router/**` (new), `src/supervisor.rs` (session start and turn delivery only),
  `src/adapters/{claude_code,goose,opencode}/config.rs` and the shared `rendered_base` factoring in `codex` and `pi`
  (output unchanged), the ready capabilities; `tests/conformance.rs` router cases; `crates/aurora-testkit` (a second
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
- SEC-182 (2), (4).
- No migration.

## Completion report
(lane: the listener and client stack as built; how the body's `model` is replaced; the session-restart path reused; the
answers to item 6 per harness; the test names proving SEC-182 (2), (4); anything in C-1212 or C-1213 that differs as
built, amended in place under "As built".)
