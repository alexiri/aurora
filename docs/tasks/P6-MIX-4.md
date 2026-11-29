# P6-MIX-4: Model sizes from several keys, Part 2 — translation between Anthropic Messages, OpenAI Chat and OpenAI Responses in the router, with the pinned `switchyard-translation` crate (phase 6, P6-MODELMIX, D-468(g), (h), D-528(m), (n), C-1214, SEC-182 (5))

## Why
Routing (Part 1) mixes keys that speak the harness's format. The owner also wants a key whose endpoint speaks another
format to serve a size, or the whole agent: Claude Code on an OpenAI-only server (Azure OpenAI, plain vLLM), Codex on
Anthropic (`docs/tasks/P6-MODELMIX.md` Part 2; D-468(g), (h)). The router translates the request and the response stream;
the gateway sees an ordinary request in the target format and still never reads a response body.

Read first:
- `P6-MODELMIX.md` Part 2 (all of it), D-468(g), (h), **D-528** (h), (m), (n);
- `API_CONTRACTS` **C-1214** (all of it), C-1212 (the router you extend), C-1208, C-1209, C-1210;
- `08 §Wire formats and harness reach`, `08 §Model roles` (*Translation*), `08` *Error classification and usage*;
- `12 §Model router` (*Translation*), `12 §Harness selection`, the conformance paragraph;
- `17` **SEC-182** (5) and the *Translated models* residual risk; `18 §Model sizes from several keys` › Translation.

## What you will find (checked 2026-11-29; re-check when you start)
- **The crate exists, but not as the proposal described it.** `switchyard-translation` is NVIDIA's
  (`github.com/NVIDIA-NeMo/Switchyard`, Apache-2.0, edition 2024, `rust-version` 1.96.1; the workspace is 1.98). Its
  latest release is **0.4.0 (2026-11-23)**; 0.3.0 (2026-09-22) is the one the proposal named.
  - Dependencies (0.4.0): async-stream, base64, futures, `http` (only `HeaderMap` in `compaction.rs`), serde, serde_json,
    `switchyard-protocol` (itself async-trait, futures, http, serde, serde_json, thiserror), thiserror, tracing. No HTTP
    client or server, no provider SDK. `switchyard-server` is a separate crate we do not use.
  - Buffered API: `TranslationEngine::new(FormatRegistry)` / `Default`; `translate_request(&self, source, target, body:
    &serde_json::Value, policy: &TranslationPolicy) -> Result<TranslationOutput>` and `translate_response(...)` with the
    same shape (`TranslationOutput` has the body and `diagnostics`); `TranslationPolicy.lossy_conversion_policy`
    (`AllowWithDiagnostics` by default, or `Reject`).
  - Formats: `AnthropicMessages`, `OpenAiChat`, `OpenAiResponses` only.
  - Streaming in 0.4.0: `StreamTranslationState::new(source, target)`; `engine.translate_event(&mut state, source,
    target, event: &Value) -> Result<Vec<Value>>` (one source event → zero or more target events, each a parsed JSON
    value); `engine.finish_stream(&mut state, target) -> Result<Vec<Value>>` after the source closes. **0.3.0's
    `StreamTranslationEngine` is gone in 0.4.0**: the API moves between minor versions.
  - **SSE framing is private** (`mod sse`): the router splits `event:`/`data:` lines and writes the target's framing
    itself (Anthropic and Responses name each event; Chat sends `data:` lines and `data: [DONE]`).
  - **No function translates an upstream error body** (`TranslationError::UpstreamFailure` covers a failed generation
    inside a 200, such as Responses `status: "failed"`); Anthropic stream `error` events become an error chunk.
  - `count_tokens` and `cache_control` are not mentioned anywhere; thinking signatures are kept on the Anthropic and
    Responses paths and dropped on a Chat stream.
  These were read from docs.rs and the repository's main branch, not the 0.4.0 tag: verify each signature against the
  version you pin before writing code. If the crate turns out unsuitable (its stream API cannot keep tool calls or
  usage, or `cargo deny` refuses it), stop and report: the fallback is our own translator for the three formats in
  `aurora-llm` (a few thousand lines, mostly streaming), which needs an owner decision.
- The router from P6-MIX-2: `services/aurora-supervisor/src/router/` (`table.rs`, `body.rs`, `sse.rs`, `mod.rs`). The
  adapters' `rendered_base` functions.
- Today a key with no shared dialect is `no_shared_dialect` (`hosted/model.rs` `key_reason`, `Reason` ~407) and the turn
  fails `no_model_key`; the dialect choice is "the first of the harness's list the endpoint serves".
- `aurora-llm::classify(provider, status, error_type)` maps error types per provider; the adapters call it with the turn's
  provider and the body's error type.

## Scope

### 1. API (`services/aurora-api`)
- `hosted.model_translation` (default true): config key, Helm `config.hosted.model_translation` (`23`), the instance
  setting in the `agents` section with label and help ("Use keys that speak another API format" / "Lets an agent use a
  key whose AI service speaks another format than its program. Some features, such as prompt caching, are lost."), the
  settings guards (`scripts/guards/settings-chart.sh`, `helm-values-docs.sh`). Like every text of this feature it names
  the key and its models, never the component that translates (D-528(p)).
- Selection (C-1214): translated usability in `key_reason`; translated keys after native ones in the dispatcher's order;
  the upstream dialect order; Bedrock/Vertex excluded; levels on translated keys allowed; a translated default with
  `ModelChoice.upstream_dialect`; route `dialect` the endpoint's.
- Readiness and listing: `KeyReadiness.translated`, `default.translated`, `warnings` `translated`, `RoleView.warning`
  `translated`, C-1210 groups with `translated: true` after the native ones.
- A translated default works for any harness (`codex` and `pi` included), since every turn on a computer that reports
  `model_router` already goes through the router (D-528(d)); a computer without it gets no translated key: such a key
  stays `no_shared_dialect` for that turn, with the restart notice of C-1208.
- OpenAPI and `schema.d.ts` regenerated (P6-MIX-3 already renders the flag).

### 2. The router (`services/aurora-supervisor/src/router/`)
- `translate.rs` (new): the only module that calls the crate. Request: `translate_request` with
  `AllowWithDiagnostics`, `model` set to the real id, `stream_options.include_usage = true` on an OpenAI Chat stream target
  if the crate does not set it; lossy diagnostics counted (`aurora_supervisor_model_translation_lossy_total{from,to}`),
  never logged with content. Buffered response: `translate_response`. Stream: own SSE splitting into JSON events,
  `translate_event` per event, `finish_stream` at the end, own target framing.
- Paths: the harness dialect's inference path to the target's (`/v1/messages`, `/v1/chat/completions`, `/v1/responses`),
  joined to the route's base in the **target** dialect's form (reuse the adapters' base-URL normalisation for that
  dialect; do not invent a third). `count_tokens` on an OpenAI target: 404 `not_found_error` in Anthropic shape;
  `GET /v1/models`: the target's list reshaped; every other path: 404.
- Headers: remove the source dialect's own headers (`anthropic-version`, `anthropic-beta`, `x-api-key`, `authorization`,
  `openai-*`), set the target's non-credential headers (`anthropic-version: 2023-06-01` for an Anthropic target) and its
  placeholder (`x-api-key: aurora-placeholder` or `Authorization: Bearer aurora-placeholder`); the gateway replaces it.
- Errors: status kept; a non-2xx JSON body re-shaped into the harness dialect's error body with the provider's error type,
  code and message kept (own code: the crate has none); a body that is not JSON passes as the message, cut to 1 KiB.
- The response model rewrite of P6-MIX-2 also applies to translated responses.
- `aurora-llm::classify` accepts every provider family's error types whatever the provider argument (a translated
  `insufficient_quota` stays `provider_quota`); extend its table and tests, do not special-case the router.

### 3. The crate
`switchyard-translation = "=0.4.0"` (or the newest release when you start, after re-checking the stream API above and
saying so in the report) in `services/aurora-supervisor/Cargo.toml` only, not in the workspace table, default features
only. `cargo deny check` passes (licenses, sources, advisories). Note the pin beside the harness pins in `12` (*the crate
is upgraded only by a brief*).

### 4. Conformance
One case per (harness, target dialect) pair the harnesses declare against `HarnessUpstream` mocks: streamed text, a tool
call round trip, an upstream error classified as before, usage counted; `claude-code` with `count_tokens` refused goes
on. Live, env-gated, where a key of the target format exists (Azure OpenAI or vLLM for `claude-code`; Anthropic for
`codex`), recorded in the report.

## Not in this brief
Routing itself (P6-MIX-2), the pickers (P6-MIX-3; they already show `translated`), Bedrock or Vertex translation, any
gateway change.

## Tests that fail first
Write each test before the code and see it fail. `18 §Model sizes from several keys` › **Translation**: goldens of request,
buffered response and stream for each of the six (source, target) pairs, under
`services/aurora-supervisor/tests/fixtures/translation/`; the 429 `insufficient_quota` case; `count_tokens`; `GET
/v1/models`; the setting off (`no_shared_dialect` again, levels dropped); translated keys after native ones; readiness and
listing `translated`; and the SEC-182 (5) proofs: the translated request reaches a test gateway as an ordinary request
of the target dialect and the allow-list judges its real model; no request or response content in a TRACE capture; a
lossy conversion is counted and logged without content.

## Tests move with the change
- Every golden, fixture or IT pin that sees readiness, the listing, `ModelChoice`, the settings registry or the Helm values
  is updated in the same commit (`rg -n '"no_shared_dialect"|"translated"' services/aurora-api/tests web/tests`).
- Never skip, loosen or delete a test.

## Security review (before merge)
Security review with an Opus reviewer before merge, against SEC-182 (5) and (2). The checklist:
- Translation runs only in the router; nothing in the gateway changes; no response body is read outside the sandbox.
- The translated request carries no credential and no header that could name another key; the router's connection
  header is still the route's.
- The crate is pinned exactly, used from one module, and `cargo deny` passes; nothing of it runs outside the router.
- Lossy conversions are counted, never logged with content; error bodies are bounded.
- A path or header from the harness cannot make the router reach anything but the route's inference paths.

## Placement
- **Fourth**, size **M–L**. One Sonnet lane (`rust-developer`).
- **Depends on**: P6-MIX-1, P6-MIX-2 and P6-MIX-3 merged (Part 2 after Part 1, D-468(g)).
- **Owns**: `services/aurora-supervisor/src/router/translate.rs` (new), `router/sse.rs`;
  `services/aurora-supervisor/Cargo.toml` and `Cargo.lock` (the crate); `crates/aurora-llm` (`classify` table);
  `services/aurora-api/src/domains/hosted/{model.rs, dto.rs}` (translated usability, readiness, listing); the
  `hosted.model_translation` setting (config, settings registry, Helm values and `23`); OpenAPI and `schema.d.ts`;
  conformance cases and fixtures; the SEC-182 row of `docs/tests/security-coverage.md` (status done when all proofs pass).
- Do not run beside another lane that edits `hosted/model.rs`, the router or `Cargo.lock`.
- **Lane gates** (D-491): `scripts/dev/test.sh <lane> rust -p aurora-supervisor` filtered to `router` and `conformance`;
  `-p aurora-llm` filtered to `classify`; `-p aurora-api` filtered to `model_levels`, `model_roles`, `settings`;
  `scripts/dev/heavy.sh <lane> cargo deny check`; `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`;
  `bash scripts/guards/run-all.sh`, the OpenAPI check. CI is the full gate. Never `:55432`, never the `aurora-dev`
  stack.

## Numbers
- D-468(g), (h), D-528.
- C-1214 (amends C-1208..C-1210, C-1212).
- SEC-182 (5).
- No migration.

## Completion report

**Built (lane `p6-mix-4`, 2026-11-29). To be merged after the Opus security review.** Numbers: **D-530** (reserved for
this lane on master). No migration, no new C or SEC numbers: C-1214 amended in place (*As built*), SEC-182's coverage
row is now *done*.

Two things were decided while building (the coordinator's, then the owner's):
- **A `model_translation` capability** beside `model_router`: a computer on a P6-MIX-2 image routes but cannot
  translate (C-1214 *As built*).
- **`preserve_order` for the whole workspace (D-530), no vendoring.** See below: it is the larger half of the review.

### The crate
`switchyard-translation = "=0.4.0"` (still the newest release) from crates.io, in
`services/aurora-supervisor/Cargo.toml` only; it brings `switchyard-protocol` 0.4.0, `async-stream`, `strum_macros`.
`cargo deny check`: advisories, bans, licenses, sources ok. Dependabot ignores both crates
(`docs/ops/dependencies.md`). Signatures as used, checked against the 0.4.0 source:
- `TranslationEngine::default()`; `translate_request` / `translate_response(&self, source, target, &Value,
  &TranslationPolicy) -> Result<TranslationOutput { body, diagnostics }>`.
- `StreamTranslationState::new(source, target)`; `translate_event(&self, &mut state, source, target, &Value) ->
  Result<Vec<Value>>`; `finish_stream(&self, &mut state, target) -> Result<Vec<Value>>`; `state.errored`,
  `state.message_id`.
- `TranslationPolicy { preservation: Disabled, ..default() }` (lossy: `AllowWithDiagnostics`).

What the crate does that the brief did not know, and what was done:
- **`preserve_order`** (both crates' `serde_json`). D-530.
- **It logs raw Responses stream events at TRACE** (`codecs/responses/stream.rs:133`), and its error texts can quote
  content. Every call runs under `tracing::dispatcher::with_default(Dispatch::none())` and `catch_unwind`; no error of
  it is logged or forwarded.
- **Its `finish_stream` completes a stream that stopped short.** The router calls it only after the endpoint's own end
  (`message_stop`; a Chat `finish_reason`; `response.completed` / `.incomplete`); otherwise the harness's stream breaks.
- **It keeps only the message of a stream error**, so error events are written by the router, with type and code.
- It copies `metadata` (the harness's account, device and session ids) into OpenAI targets: removed before it is
  called. It adds `name` to a Responses `function_call_output` (not in that API): removed.
- Asking upstream to make `preserve_order` optional would let this be revisited; not done (not ours to contact).

### SSE per format
Split (`router/sse.rs::Events`): the `data:` lines of one event joined with `\n`, ending at a blank line; event names
and comments dropped; one line and one event each bounded by `MODEL_ROUTER_BODY_MAX`; past it the stream breaks.
`[DONE]` is a Chat end. Framed (`translate.rs`): Messages and Responses `event: <type>` + `data:`; Chat `data:` only,
then `data: [DONE]` after a complete stream. P6-MIX-2's id restore runs over the translated frames and bodies.

### Errors
| Upstream | To the harness |
|---|---|
| The gateway's refusal (only `error.{code,message,details?}`, a code of its own) | unchanged |
| `error: {type, code, message}` (OpenAI, Azure, LiteLLM, Anthropic) | same three, in the harness's shape; no type → the status's |
| top-level `message` / `type` / `code` (vLLM), `detail` (FastAPI), `error: "text"` | the same words; type from the status |
| not JSON, or past 64 KiB | the text as the message; type from the status |

Messages are cut to 1 KiB, type and code to 128 bytes. Shapes: Messages `{"type":"error","error":{…}}`, OpenAI
`{"error":{…}}`. Status and other headers (`retry-after`) kept. In a stream: Messages `error`, Chat `data:
{"error":…}`, Responses `response.failed`; no normal end follows. A 200 `status: "failed"` is a 502 with the error.

`classify` already ignored the provider. It gained `server_error`, `server_is_overloaded`,
`billing_hard_limit_reached`, `budget_exceeded` (a native in-stream error of these names is now classified too).
**Through the real Claude Code, a quota is `provider_quota` only by the service's words:** the CLI's final text keeps
the message, not the type (the native Messages mock behaves the same). OpenAI's own quota message is `provider_quota`
through both OpenAI formats; a message that names neither quota nor billing is `provider_rate_limited`.

### Conformance (pinned binaries against `HarnessUpstream` mocks; `tests/translation_cases`)
The binaries: codex, goose and opencode from the P6-MIX-2 lane's tarballs, **checked again against the Containerfile's
SHA-256**; claude-code by `npm ci` from the repo's lockfile.

| Harness → endpoint | Cases | Result |
|---|---|---|
| claude-code → Chat, → Responses | say, tool, 401, quota, 429, 500, 529, mid-stream | each ends as against its own format; usage counted |
| claude-code, size on a Chat key | subagent | both keys, real ids at each; reported as `other:sub-model` |
| codex → Messages, → Chat | say, tool, 401, quota, 429, 500, 529, mid-stream | each ends as against its own format; usage counted |
| goose → Responses | say, tool, 401 (its backoff outlasts a test otherwise) | same |
| goose Chat turn, size on a Messages key | subagent's first request (as P6-MIX-2) | translated request, right key |
| opencode, size on a Chat key | subagent | translated, right key |
| pi | none: it speaks all three and has no sizes | — |

**`count_tokens`:** the CLI does ask (a `Read` of a large file; one request against the Messages mock). With a Chat
endpoint the router answers 404, nothing is asked upstream, and the run ends `done` with the file read.

**Live: none run** (no keys here). `AURORA_LIVE_TRANSLATE=1` with `AURORA_LIVE_TRANSLATE_{HARNESS,URL,KEY,MODEL,FORMAT}`
(`translation_cases::translation_live_when_enabled`) is the run to make for Azure or vLLM (claude-code) and Anthropic
(codex).

### D-530: key order
**The question asked: yes.** With `preserve_order` off, translation reorders both. Probed on the crate itself with the
feature removed: a schema written `zeta, alpha` went out `alpha, zeta` (`required` kept its order), and a tool call's
arguments `{"zeta":"1","alpha":"2"}` went out `{"alpha":"2","zeta":"1"}`. With it on they are kept, request and
answer (`a_translated_tool_keeps_the_order_of_its_properties_and_arguments`).

**Audit.** How: every hashing and signing site by search; every serialiser call by search; and every
`Value::to_string()` **by the compiler** (a probe build of `serde_json` with a deprecated inherent `Value::to_string`,
about 120 sites outside tests, never committed). Six places depended on sorted maps; each now writes through
`aurora_core::canonical_json` (moved from the registry's `canonical_bytes`, same bytes as a sorted `to_vec`), with a
two-order test seen failing first:

| Place | What insertion order would have done |
|---|---|
| **`aurora-policy` `rule.rs`: a `body_json` condition on an object or array** | **a security bypass: moving a member in the request body slipped past a block rule (or met an allow rule)** |
| `connectors/manifest.rs` widening (field compared as text, one side from `jsonb`) | an unchanged connector registering again waited for approval (an existing test failed) |
| `aurora-config` `Loosening::List` | a reordered stored entry counted as a new one |
| `aurora-template` content and part hashes (stored) | every stored template hash changed; the pinned goldens failed, and pass unchanged now |
| `runner_plane/boot.rs` app boot hash (stored per sandbox) | every running computer marked restart-to-update |
| supervisor `catalogue_digest` | idle sessions released for a reordering |

Already sorted by their own writer: registry snapshot and claim fingerprints, connector manifest digest, the connector
config `ETag`, the eval fingerprint, the stored-snapshot check. Not affected: hashes of raw bytes (files, request
bodies, tokens, webhook signatures, the approval fingerprint), length-prefixed encodings, signatures verified over the
bytes sent, sealed blobs. Order now visible but harmless: the agent's response preview (the service's order), `api.json`
members that are nested objects, the gateway's git-trailer rewrite (keeps the agent's order), settings exports.

**Golden files changed by key order only** (checked by comparing the parsed JSON with `HEAD`):
`aurora-registry/tests/it/snapshots/it__agent_api_json__api_json_{catalogue_only,two_accounts,webhook}.snap`; the
supervisor's `aurora_supervisor__agent_cli__preview__tests__preview_object.snap` (three lines moved);
`web/openapi.json` and `schema.d.ts` (three example defaults, beside the new fields). `agent_files.rs` now sorts the
keys it lists. The built-in packages' agent-file hashes did not move.

**Also from the flip:** a `Value` is larger, and clippy's `result_large_err` failed the workspace (2,236 errors, all
from `ApiError`'s inline `details`). `details` is now boxed.

**The guard** `serde-json-features.sh`: `preserve_order` on in the no-dev tree of each of the 11 packages with a binary
(read from `cargo metadata`) and in the tests' tree; `arbitrary_precision` off in both. Seen failing with the feature
taken off the workspace line. shellcheck clean.

### Files
- Supervisor: `router/{translate.rs (new), table.rs, mod.rs, sse.rs}`, `supervisor.rs` (capability, the harness's
  choice), `harness_env.rs` (no terminal model for a translated default), `adapters/claude_code/config.rs` (SEC-122
  re-check of `upstream_dialect`), `home.rs`; tests `router/tests/translate_tests.rs`, `translation_cases/`,
  `fixtures/translation/`, `it/router_turns.rs`, `sandbox_path/`.
- API: `hosted/{model.rs, dto.rs, routes.rs, dispatch.rs, home.rs}`, `connectors/manifest.rs`,
  `runner_plane/boot.rs`; ITs `model_levels`, `model_roles`, `model_readiness`, `harness_selection`.
- Crates: `aurora-protocol` (`upstream_dialect`, `MODEL_TRANSLATION_CAPABILITY`; schemas), `aurora-config` (the
  setting; `Loosening::List`), `aurora-core` (`canonical_json`, `classify`, `ApiError`), `aurora-policy`,
  `aurora-template`, `aurora-registry`, `aurora-testkit` (`read` and `fail-openai-quota` scenarios).
- `Cargo.toml`, `Cargo.lock`, the guard, `movable-keys.txt`, `dependabot.yml`, the web settings group and two web
  tests, `openapi.json`, `schema.d.ts`, docs (`API_CONTRACTS`, `12`, `15`, `16`, `17`, `23`, `90`, `operator/harnesses`,
  `ops/dependencies`, `tests/security-coverage`).

**Existing tests that changed meaning.** Translation is on by default, so three tests of the format rule now run with it
off, assertions unchanged (`model_readiness::every_reason_and_usable`,
`harness_selection::model_readiness_follows_the_harness_dialects_…`,
`model_roles::an_agent_role_beats_the_endpoint_role_…`), as do two in `model_levels`
(`a_level_can_name_only_a_granted_usable_key`, `the_dialect_the_model_and_the_id_collision_are_checked`). The listing
case now expects the chat-only key as a fourth, `translated` group.

### Fail-first evidence
- Router translation tests against a stub: 18 run, **16 failed** (the two passing assert pass-through). Wiring: **4 of
  4 new failed**. `function_call_output.name`: failed before the removal. API: **7 of 8 new failed** (the terminal one
  passes: such a key was never offered). `classify` rows: failed.
- D-530: template (3), boot hash, catalogue digest (checked again with the old line put back, because its first red run
  could have been the test's own cleanup), policy, widening and loosening tests each failed before their fix.
- Written after the code, so with no red run: the conformance cases, the live case, the key-order translation test (its
  "off" half is the probe above), `canonical_json`'s own two tests.

### Tests run (targeted; the full pipeline is left to CI)
- Whole crates, because the flip reaches them: `aurora-core` 107, `aurora-config` 117, `aurora-policy` 35,
  `aurora-template` 69, `aurora-registry` 280, `aurora-channels` 15, `aurora-protocol` 45 (after the schema update),
  `aurora-summary` 28, `aurora-sqlclass` 5, `aurora-llm` 114, `aurora-webhook` 34, `aurora-supervisor` 729 (1 order-only
  golden, updated), `aurora-cli` 68 (2 needed a built `aurora-gateway`; pass with it).
- Final, after the last edits: supervisor `conformance` (all, four real binaries; Pi's cases skip) plus router, turns,
  adapters, harness_env, home, agent_cli: **486/486**.
- `aurora-api`, filtered to what hashes, snapshots, renders or selects keys: 734 run, 1 failed (the widening bug above,
  fixed); then the selection, settings, connectors, openapi and boot modules again after the last edits: **249/249**
  (`aurora-testkit` `harness_upstream` 1/1). `bash scripts/guards/run-all.sh` all passed. Not run: the rest of the
  API suite. Three `connect::` tests fail here for want of the built
  fixture package (`plugins/fixtures/dist`), nothing of this change.
- `aurora-gateway`, filtered to policy, approval, snapshot, transform and governance: 136 run, 135 passed.
  `llm_bedrock_large_body_from_a_full_client_socket_is_answered` fails here ("no attempt found the client socket
  full") **with and without** the feature: its precondition, this machine's sockets.
- Web: `admin-settings-operational`, the five drift guards, `model-levels`, `onboarding-guide`; `pnpm typecheck`.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` (CI's line, for the flip) exit 0; `cargo fmt
  --all --check` exit 0; `extract-schema.py --check` up to date; `cargo deny check` ok.

### Security notes (for the review)
- **SEC-182 (5).** Translation runs only in the supervisor's router; no gateway code changed. Headers of a translated
  request are written anew (only `user-agent` passes), so no harness header can carry a credential or name a key.
  Messages sources lose `metadata`, `diagnostics`, the billing block and the other Anthropic-only members whether or
  not the first-party switch is on, after C-1212's clean-up, so a duplicated member is still 400. The target path is a
  constant per (format, ask), never the harness's; anything else is 404 with nothing sent. Proofs: the coverage row.
- **Bounds and panics** (as after the review, below). The 16-bodies semaphore still holds a translated request until
  the answer's head; the body is now also parsed to a `Value` (several times its size). Successful translated answers
  have 16 places of their own. What is and is not bounded is in `17`, *Translated models*. Deep nesting is refused by
  `serde_json`'s recursion limit; crafted bodies, answers and streams in all six pairs leave the router serving. A
  panic inside the crate is caught and its message printed nowhere.
- A stream unreadable from its first byte ends as a dropped connection (no response head): the harness retries it.
- **The `preserve_order` audit is the part to check hardest**, the policy condition first. Anything that compares JSON
  as text through `format!("{value}")` would not show in the compiler probe (it is `Display`, not `to_string`); a search
  of the policy, SQL-class, gateway, hook-host and registry crates found only messages.
- Residuals in `17`: a request without a limit gets `max_tokens: 64000` on a Messages endpoint (a model with a lower
  limit refuses it; Codex sends none).

### The Opus security review (2026-11-29): merge-ready, no blockers; three small things, done
The reviewer checked the `preserve_order` audit independently: `canonical_json` writes the old bytes, so nothing
stored changes; the `body_json` bypass was made by the flip and its fix is complete.

1. **Answer-side memory (should-fix).** The place of a request was given back at the answer's head, and translated
   answers were then read, parsed and kept (a stream's buffers too) with no limit on how many at once. Now a router
   has **16 places for successful translated answers**, apart from the 16 for request bodies, taken after the
   request's place is given back (so nothing waits holding one, and long translated streams hold back no other key)
   and before a byte of the answer is read. The place lives in the answer's body: a whole answer's is given back once
   the connection has taken it, a stream's when it ends or the harness goes away. Errors (64 KiB) take none.
   `only_so_many_translated_answers_are_read_at_once_and_the_next_one_waits`, whole and streamed: the 17th waits, a
   native route answers meanwhile, and the 17th goes on when one holder leaves. `17` now says what is bounded and what
   is not; the one thing with no byte bound is what the crate keeps of a stream, which grows with the answer.
2. **The module comment** said the crate was vendored in `third_party/`: corrected.
3. **A panic's message (note).** A panic hook, installed once in front of the process's own, says nothing for a panic
   on a thread inside a translation call and hands every other panic on; only "a translation stopped unexpectedly" is
   logged. `translate::tests::a_panic_inside_a_call_is_told_to_nobody_and_any_other_still_is`.

Both tests were seen failing first (the 17th did not wait; the hook heard `CANARY-content`). Tests: supervisor
`router::` and `it` `router_turns` 77/77; `translation_cases` with the four pinned binaries and the final checks as
listed in the commit; clippy for the supervisor, `cargo fmt --all --check` and `guards/run-all.sh` exit 0.

### Left
- **Administration › LLM and the AI-key form still say "No enabled harness speaks this API. Put a LiteLLM endpoint in
  front to translate."** for an endpoint that translation now serves (`extra.endpoint_harnesses` and
  `LlmEndpointInfo.harnesses` stay native-only). Not in this brief; a small follow-up fix.
- The live runs.
