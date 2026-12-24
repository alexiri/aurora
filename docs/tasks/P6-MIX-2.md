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
D-528(p): everything goes through the router, and the person does not even realize it is there): no message it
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

**Built (lane `p6-mix-2`, 2026-11-29). The merge gate is decided (D-528(r)); to be merged after the Opus security
review.**

### ⚠ The merge gate: Claude Code on an `anthropic` key
Established by running the pinned 2.1.319 against a mock Messages API twice: today's way (no base URL, its
`api.anthropic.com` traffic taken by a TLS MITM proxy) and with a loopback `ANTHROPIC_BASE_URL`; every request
compared.
- **A loopback base URL alone fails the gate.** On `claude-sonnet-4-5` the CLI drops `scope: "global"` from the
  `cache_control` of its system prompt, the betas `prompt-caching-scope-2026-01-05`,
  `thinking-binding-controls-2026-08-01`, `cache-diagnosis-2026-04-07`, the `diagnostics` body member and the headers
  `x-claude-code-prompt-id`, `x-claude-code-request-class`, `x-claude-code-sandy-plover`, `x-client-request-id`; on
  `fable` four betas. Its 500/529 texts say "check your inference gateway (127.0.0.1:…)".
- **Worked around** with the CLI's own switch `_CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL=1` (found in the binary;
  private, by its underscore): the `/v1/messages` request of `claude-sonnet-4-5` is then **identical** to today's
  (betas, headers, body members, cache markers, tools), and the 500/529 texts are today's.
- **What still differs with the switch:** on `fable` one beta, `mid-conversation-system-clear-at-2026-08-21`; and the
  CLI asks `GET /api/claude_code/policy_limits` of `api.anthropic.com` as today but no longer
  `GET /api/claude_code/settings` (neither is an inference path, so the gateway injects no key on either today).
- Everything else in the gate holds without it: `NO_PROXY` is honoured for the loopback URL (nothing reached the
  proxy), `fable` resolves, an alias with `:` in the id works (subagents included), thinking and effort recognition
  of `personal:claude-opus-4-5` equals the unprefixed id's, prompt-cache markers are present. `count_tokens` was not
  asked for in any probe; the router forwards it like any path (unit test).

**The owner's answer (2026-11-29, D-528(r)):** use that key on every Anthropic route, and let the router benefit from caching
and the like where technically possible. The two leftover differences are accepted, and merging without a live Anthropic
check.

**As built for the answer** (`adapters::claude_code::config::sends_first_party`, `router/first_party.rs`):
- The switch is set whenever the default **or any route** is `anthropic` (Messages dialect, routed turns only).
- On every request to a key that is not `anthropic`'s in such a turn, the router removes what was observed to be
  Anthropic-only. Found by diffing **whole** requests (nested members too), switch off against on, over
  `claude-sonnet-4-5`, `claude-opus-4-5`, `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-4-5`, `claude-fable-5-1`,
  an unknown id, a prefixed alias with capabilities, `[1m]`, efforts low to max, two subagent runs, and a bearer-token
  run. The first, top-level comparison above had missed the last three items:
  - betas: only the ten sent with the switch off are kept, so unknown ones reach Anthropic keys only (observed extra
    with the switch: `prompt-caching-scope-2026-01-05`, `thinking-binding-controls-2026-08-01`,
    `cache-diagnosis-2026-04-07`, and with a bearer token `tool-provenance-2026-10-26`, which only the real-binary
    two-key case showed);
  - headers: `x-client-request-id`, `x-claude-code-prompt-id`, `-request-class`, `-sandy-plover`, `-agent-type`,
    `-prev-tool-durations` (the last two on subagent runs);
  - the `diagnostics` member; `scope` in `cache_control`;
  - **the billing block** (first system block): `cch`, `cc_prompt_id`, `cc_turn_origin`, `cc_prompt_index`,
    `cc_turn_index`, which change with every request and would defeat the other provider's prompt cache.
  - The system prompt's text and the tools are otherwise identical; with the switch the prompt is split into one block
    more, with the cache markers moved accordingly (three markers either way), which is plain Messages API.
- **Tests, per item** (`router::tests`): `only_an_anthropic_key_gets_anthropics_own_betas_and_unknown_ones`,
  `…_own_headers`, `the_cache_diagnostics_member_stays_with_anthropic`,
  `the_cache_scope_becomes_the_standard_cache_marker_for_another_key` (tool inputs and schemas untouched),
  `the_billing_blocks_own_attributes_stay_with_anthropic`,
  `without_the_switch_every_key_gets_the_request_as_it_came`, `a_default_on_another_provider_is_cleaned_too`;
  `adapters::router_config_tests::claude_code_keeps_treating_anthropic_keys_as_anthropics_api`.
- **The pin, with the real CLI** (`tests/model_router_cases`; "today" is the CLI with no base URL, a TLS stand-in
  answering as `api.anthropic.com`): `claude_code_still_honours_the_first_party_switch` (main and subagent requests,
  every header and the whole body, equal today's);
  `an_anthropic_default_stays_as_today_and_another_key_gets_nothing_of_anthropics` (Anthropic default + LiteLLM
  subagent: the main request **equals** today's; the other key's has the same headers, betas, body members, cache
  markers' scope and billing attributes as the CLI's own to LiteLLM without the switch, the credential header aside);
  `another_default_gets_nothing_of_anthropics_and_a_second_anthropic_key_gets_all` (the mirror case).

### As built
- **Listener and client** (`src/router/`): hyper HTTP/1.1 on `127.0.0.1` (the address is not configurable), one task
  per connection in a `JoinSet` owned by the accept task; a drop guard on a `watch` channel says the router is gone
  however the task ends. One `reqwest` client per session: `Proxy::all(<session proxy>)`, `tls_certs_merge(<boot CA>)`,
  HTTP/1.1, no redirects, 30 s connect timeout only, **no connection pool** (a `CONNECT` carries the credential of the
  moment it is made).
- **The body:** parsed only as an ordered list of `(key, &RawValue)`; the bytes of the `model` string are spliced out
  and the new JSON string in. Nothing is serialised again.
- **No fallback, structurally:** `harness::model_base(choice, router_url, direct)` is the only way an adapter gets a
  base URL. With `default_secret_id` it returns the router's address or fails the turn
  `model_connection_unavailable`; `direct` is not called. `build_env`/`model_env`/`base_url`/`host` became fallible for
  it. The supervisor starts the router before the adapter's `start_session` and fails the turn if it cannot.
- **Session restart:** there was no supervisor-side path for a changed default model; the Models line's home sync
  releases idle sessions only when instructions change. The path reused is the new-session-epoch one in `deliver`
  (`release_replaced`, then `start_session` with the delivery's `resume_ref`), taken when `SessionEntry::takes` says
  no. See C-1212 *As built* for the compared fields. It ends the old child's background work, as a new epoch does.
- **Beyond the brief:** `router::Shown` (a harness's error texts name the endpoint, not the router's address,
  D-528(p)); `router::direct_choice`, applied by `HarnessEnv::apply_turn` so the terminal never gets another key's ids;
  `RouterSettings.faults` (fault injection for the failure tests; `None` in the sandbox).

### Item 6, per harness (pinned builds fetched with the Containerfile's checksums / lockfiles; Pi under Node 22.22.0)
- **claude-code 2.1.319:** above. `modelUsage` keys by the **requested** id, also when the answer names another.
- **codex 0.167.0, pi 1.5.2:** a loopback `base_url` is dialled directly (their `HTTPS_PROXY` is a dead or refusing
  proxy, which saw nothing); the same results as direct.
- **goose 1.59.2, opencode 1.19.6:** loopback dialled directly; an id with `:` is accepted (opencode's
  `provider/model` split is on the first `/`).
- **Usage model source:** opencode (and claude-code) report the requested id **with or without** the router's response
  edit (checked by turning the edit off for one run of the two-key cases); goose's two-key case does not finish a turn
  (its subagent wants `final_output`), so goose's source was not established; pi has no sizes, so it is never routed
  to a second key. D-528(g)'s premise does not hold for the two checked; the edit stays, as C-1212 says.

### Single key through the router, per adapter
`tests/conformance.rs` runs every common suite **both ways** (direct and routed; `fake` included) and every
single-session case through the router. `tests/model_router_cases` runs each scenario direct and routed and asserts
the **same** end, error code, usage, answer text and upstream requests (path, model, credential; their number, so the
router added none), every routed one naming the default key:

| Adapter | Dialects | Scenarios | Result |
|---|---|---|---|
| claude-code | Messages | say, tool, 401, 429, 529, 500, mid-stream error | same (retries: 3 requests each way) |
| codex | Responses | say, 401, 429, 529, 500, mid-stream error | same |
| pi | all three | say, tool, quota, 401, 429, 529, 500, mid-stream error | same |
| goose | Messages, Chat | say, tool, 401 | same (429/5xx not run: its own backoff) |
| opencode | all three | say, tool, 401, 402 | same (429/5xx not run: it retries them without end) |
| fake | n/a | common suite both ways | passes; asks no model |

Two keys: claude-code, goose (2 dialects) and opencode (3 dialects), a second mock upstream, subagent on it: each
upstream saw only its own real ids, each request named its key. **Router failure, every installed adapter**, in a real
`Supervisor` (`it/router_turns.rs::every_installed_harness_…`): bind fault, client fault and a death mid-turn each end
`model_connection_unavailable`; nothing left the sandbox by any other way; the next turn works. All five ran.
`byte for byte` streaming, `GET /v1/models` and `count_tokens` forwarding are router unit tests.
The live case (`AURORA_LIVE_MODELMIX=1`, `model_router_cases::model_mix_live_when_enabled`) was **not run** (no keys).
CI installs no harness binaries for these tests unless its job sets `AURORA_*_BIN`: without them the real-binary cases
skip.

### Security notes (for the review)
- **(2)** `router::tests::`: `it_listens_on_loopback_only`,
  `a_request_on_the_default_key_passes_with_its_key_named_and_client_headers_replaced`,
  `a_body_over_the_bound_is_413_and_never_reaches_the_upstream`,
  `a_target_that_is_not_an_origin_form_path_reaches_nothing`, `a_body_with_two_models_is_refused`,
  `a_redirect_is_not_followed`, `a_trace_log_of_routed_turns_holds_no_body_header_value_or_model_id`,
  `an_https_route_tunnels_through_the_proxy_and_trusts_the_boot_ca`; gateway
  `pipeline::two_llm_keys_on_one_host_are_picked_by_the_connection_header` and
  `governance::the_allow_list_judges_the_bodys_model_whichever_llm_key_is_named` (in `governance.rs` because
  `pipeline.rs`'s fixture wires no governance, so no allow-list applies there). No gateway code changed.
- **(4)** `it/router_turns::a_value_that_is_not_inert_fails_the_turn_before_anything_is_started`. The validator is the
  existing `check_model`, extended (`check_routing`).
- **(6)** `it/router_turns::{a_router_that_cannot_start_…, a_router_that_dies_during_a_turn_…,
  every_installed_harness_…}`; `adapters::router_config_tests::no_adapter_can_render_an_endpoint_for_a_turn_that_asks_for_the_router`.
- **D-528(p):** `router::tests::nothing_the_supervisor_could_send_names_the_router` (every string literal of
  `src/`), the refusal bodies, and the failed turn carrying the code only.
- **Worth a look:** the router, like the session proxy's port, serves any process in the sandbox, with the turn's
  credential added by the proxy; the `Shown` rewrite touches the answer's text only in the exact sentence
  `inference gateway (127.0.0.1:<this router's port>)`; the boot CA is added to the platform's roots
  (`tls_certs_merge`); hyper's and reqwest's own TRACE lines were captured with the routed turns and hold no canary.

### The Opus security review (2026-11-29): no blockers; five fixes before merge
Routing, credentials, the listener, streaming and visible text held. What it asked for, and what was done:

1. **No Anthropic account or session id to another provider.** The pin cases had masked `metadata.user_id` and compared
   only member names. Established with the pinned 2.1.319 (a probe with canary account, organization and e-mail ids in
   `~/.claude.json` and `~/.claude/.credentials.json`, an `anthropic-organization-id` on every answer; API key, bearer
   token, `CLAUDE_CODE_OAUTH_TOKEN` and a credentials-file sign-in; switch off and on; main and subagent requests):
   - `metadata.user_id` is a string holding JSON with `device_id`, `account_uuid`, `session_id`. **Its structure (keys
     and kinds of values) is the same with the switch off and on in every case.** The review's condition for a strip (a
     difference) is not met.
   - Under the adapter's placeholders (API key or bearer token) `account_uuid` is **empty**, signed-in home or not.
   - Only under an OAuth sign-in (a token in the environment or the credentials file, no API key) does the CLI write
     the signed-in account's id there, **with the switch off and on alike**; it then also writes the account's e-mail
     address into the prompt text. Aurora's adapter never sets such a token.
   - The organization id never appears, and an answer's `anthropic-organization-id` is not sent back.
   - `session_id` is the CLI's own random id (also in `x-claude-code-session-id`), not Anthropic's: every provider
     gets it with or without the switch. Left as it is.
   - **Done beyond the condition**, so the guarantee does not rest on what the CLI happens to fill in: in a turn with
     the switch, a non-empty `account_uuid` is blanked on non-Anthropic keys, every other byte kept (a no-op in every
     case Aurora produces). The e-mail line in the prompt under OAuth is not touched (residual, `17`).
   - The pin cases now compare the structure (in `whole` and `shape`), and
     `signed_in_to_an_account_no_other_provider_is_told_whose` runs both mixes with a signed-in home and an OAuth token
     placeholder beside the router's: no account or organization id in any request to the other provider, and
     `user_id` built as without the switch. Unit: `router::tests::another_provider_is_told_no_account_id`.
2. **Every request, not the first.** The pin compares all model requests (as a sorted multiset); for a non-Anthropic
   upstream, the set of `(method, path)` equals the switch-off run's, every request is checked for Anthropic's parts and
   ids, and per model the set of shapes equals the switch-off run's; every request to an Anthropic second key matches a
   shape of today's. Shown failing: with the strip temporarily skipped for requests carrying a tool result, both cases
   with a non-Anthropic default failed (`…was sent beta prompt-caching-scope-2026-01-05`), where the first-request
   comparison would have passed. This also exposed a flake in the pin: `x-claude-code-prev-tool-durations` holds
   milliseconds, now masked (the tool names are compared). Three runs of the four cases since: green.
3. **A duplicated edited member** (`{"diagnostics":1,"diagnostics":2,…}`) crossed two removals and **panicked** the
   connection's task (reproduced: "slice index starts at 17 but ends at 16"). Now on a key that gets the clean-up, a
   second copy of any member it reads or edits, at any level it looks at, is 400 `invalid_request`
   (`router::tests::a_member_the_clean_up_edits_written_twice_is_refused_for_another_provider`, 16 bodies); before
   this, a second nested `cache_control` could also pass unedited. `body::apply` returns `None` for overlapping or
   out-of-range spans, never a panic (`overlapping_edits_are_refused_and_never_made`). Anthropic keys' bodies are not
   parsed for this and pass as they came.
4. **Unbounded bodies.** At most 16 request bodies in flight per router (a semaphore taken before the body is read and
   returned when the answer's head arrives, so a long stream holds no place); the next waits, unread, not refused
   (`only_so_many_request_bodies_are_in_flight_and_the_next_one_waits`).
5. **The hand bump.** `model_router_cases` is named in `.github/dependabot.yml`'s `@anthropic-ai/claude-code` comment
   and at `PINNED_VERSION`.

The four new unit tests were seen failing first (4/4: the two panics, 19 requests where 16 were allowed, the account id
passed through).

### Fail-first evidence
- Router unit tests against stubs: 32 run, **29 failed** (the 3 passing assert that nothing changes).
- `it/router_turns` before the wiring: 8 run, **7 failed** (the one passing: a turn without a default key).
- Adapter checks with `model_base` temporarily returning the direct URL: 6 run, **4 failed** (reverted).
- The first-party switch test before the switch: failed (`[]` for `["1"]`). The harness-address test before `Shown`:
  failed (the text held `127.0.0.1:<port>`).
- D-528(r): the strip tests and the widened switch test against stubs: 41 run, **7 failed** ("without the switch"
  passed, being the behaviour as it was). With the switch's name temporarily changed (as a version that stops
  honouring it) the pin failed; with the strip temporarily off both two-key cases failed, naming
  `prompt-caching-scope-2026-01-05` as sent to the other provider. Both reverted.
- The two gateway tests cover existing behaviour and pass on the unchanged gateway.

### Tests run (D-491, minimal gate)
- `-p aurora-supervisor`: `conformance` (all, five real binaries), lib `router::`, `adapters::`, `harness_env::`,
  `supervisor::`, `fake::`, `proxy::`; `it` `router_turns`, `turns`, `inbound`, `background`, `boot_proxy`,
  `wrappers`: 353 run, 352 passed; the one failure was this machine's exported `AURORA_OPENCODE_BIN` tripping
  `wrappers`' no-`AURORA_OPENCODE_*` assertion, and `wrappers` passed 24/24 without it. A last run after the final
  edits (router, adapters, harness_env, router_turns, turns, and the claude-code, codex, goose and fake conformance):
  274/274.
- **After D-528(r):** all of `conformance` (five real binaries, the pin and the two-key cases included), lib `router::`,
  `adapters::`, `harness_env::`, `it` `router_turns`, `turns`: **300/300**; `-p aurora-testkit` `harness_upstream`
  again (it gained the `DELEGATE-NOW` trigger); clippy, fmt, schema and guards again, exit 0.
- `-p aurora-gateway --test it`: the two new tests (and `llm_key_bearer`, `multiple_providers` beside the first).
- `-p aurora-testkit`: `harness_upstream` (it gained the `fail-529` and `fail-midstream` scenarios).
- `cargo clippy -p aurora-supervisor -p aurora-testkit -p aurora-gateway --all-targets -- -D warnings` exit 0;
  `cargo fmt --all --check` exit 0; `extract-schema.py --check` up to date; `guards/run-all.sh` exit 0.
- No route, DTO, protocol or schema change; no web file. The full pipeline is left to CI.

### Files
`services/aurora-supervisor/`: `src/router/{mod,table,body,sse,shown,tests}.rs` (new), `src/{supervisor,harness,
harness_env,proxy,fake,lib}.rs`, `src/adapters/{claude_code,codex,pi,goose,opencode}/{config,mod}.rs`,
`src/adapters/{mod,router_config_tests}.rs`, `tests/{conformance.rs,model_router_cases/,sandbox_path/,it/router_turns.rs}`,
test adapters and constructors, `Cargo.toml`. Also `Cargo.lock` (those dependencies only),
`crates/aurora-testkit/src/harness_upstream.rs`, `services/aurora-gateway/tests/it/{pipeline,governance}.rs`,
`scripts/guards/limits-gaps.allow`, `docs/{API_CONTRACTS.md,12-supervisor-harness.md,operator/upgrades.md,
tests/security-coverage.md}`.
