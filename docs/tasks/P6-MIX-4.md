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
(lane: the crate version pinned and the signatures as used; how SSE is split and framed per dialect; the error-body
mapping table; which (harness, target) pairs passed live and which only against mocks; Claude Code's behaviour with
`count_tokens` refused; anything in C-1214 that differs as built, amended in place under "As built".)
