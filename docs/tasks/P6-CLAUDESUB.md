# P6-CLAUDESUB: A person's Claude Team or Enterprise subscription as an AI key — **proposal — phase 6, later**

> **Status: proposal (2026-11-29), waiting for the owner's word to start.** The owner chose to store the
> subscription token like any other AI key (option A) and confirmed it is allowed for CERN's use: option A is
> allowed under the CERN license agreement for CERN's enterprise license. The owner asked for a detailed brief of how
> to implement it, left for phase 6, to be implemented at a later date (D-529). Q-P6-CSUB-1..9 below are open, each with
> a recommendation. Like the other proposals, this one takes no C, SEC or migration numbers until its spec batch.

## Goal

Today Aurora takes only Anthropic **API keys** (Claude Console). People with a seat on a Claude **Team or
Enterprise** plan sign in to claude.ai instead and have no API key. They should be able to run their own agents on
their seat: the person adds their subscription as an AI key, and their agents use it like any other key. The
gateway still holds the credential, so the agent never sees it.

## The ground rules this rests on

- **Anthropic's published terms forbid this by default.** Claude Code's *Legal and compliance* page (read
  2026-11-29) says: "developers may not collect, store, or intermediate Claude.ai credentials or session tokens —
  sign-in to a Claude account must complete through Anthropic's own flow". It also says products built on the
  Agent SDK "should use API key authentication through Claude Console or a supported cloud provider". The owner
  states that CERN's Enterprise agreement allows it (D-529). Other installations may have no such agreement, so
  the feature is **off unless the operator turns it on** (Q-P6-CSUB-1), and the operator documentation says what
  turning it on requires.
- **The token is the documented headless one.** `claude setup-token`, run by the person on their own computer,
  "generate[s] a one-year OAuth token"; it "requires a Pro, Max, Ultra, Team, or Enterprise plan" and is meant to
  be set as `CLAUDE_CODE_OAUTH_TOKEN` (Claude Code *Authentication* page). Aurora never runs a sign-in flow of its
  own and never touches claude.ai's OAuth client: the person mints the token with Anthropic's own CLI and pastes
  it.
- **A seat belongs to one person.** The token is used only for that person's own agents (Q-P6-CSUB-2, -3).

## Today (what this builds on)

- **Providers and auth modes.** `anthropic` declares one mode, `AuthMode::ApiKey`
  (`crates/aurora-llm/src/anthropic.rs` `auth_modes`, `injection`; `crates/aurora-llm/src/types.rs` `AuthMode`).
  The gateway removes any `Authorization` the agent sent and sets `x-api-key: <key>`
  (`services/aurora-gateway/src/inject.rs`; `08 §Phase 0 providers`). `secrets.llm_auth_mode` is an open
  vocabulary (`03 §secrets`; its note already names `oauth_token` as an example), so a new mode needs no CHECK
  change.
- **Minted and multi-mode precedents.** `bedrock` (`aws_assume_role`, `aws_sigv4`, `api_key`) and
  `azure_openai` (`api_key`, `azure_entra`) already have several modes per provider, each with its own value
  shape, validation and injection (`08 §Phase 4 providers`, *Shared mechanics*). This proposal adds a mode the
  same way.
- **Validation and origin.** Saving an `anthropic` key lists models with it (`GET /v1/models`). The
  `anthropic-organization-id` / `anthropic-workspace-id` response headers give the key's origin, checked against
  the endpoint's rule at save, before first use and on every response (`08 §LLM secrets`, `§11.3`).
- **Inference-only paths.** For `anthropic` the gateway injects only on `POST /v1/messages`,
  `POST /v1/messages/count_tokens` and `GET /v1/models[/{id}]`; anything else gets 403 `llm_path_not_permitted`
  (`08 §Phase 4 providers`, D-260(c)).
- **Claude Code.** The adapter sets `ANTHROPIC_API_KEY=<placeholder>` for an `anthropic` key
  (`services/aurora-supervisor/src/adapters/claude_code/config.rs` `model_env`). Every turn goes through the
  per-conversation model router (P6-MIX-2, D-528(d)). Whenever a key of the turn is `anthropic`'s, the adapter
  sets the CLI's private `_CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL=1`, so Claude Code sends exactly what it sends
  `api.anthropic.com` directly. The router keeps Anthropic-only parts out of requests to other providers
  (`sends_first_party`, `router/first_party.rs`, D-528(r)).
- **What P6-MIX-2's review found about OAuth sign-ins** (`P6-MIX-2.md`, *The Opus security review*): when the
  CLI itself is signed in with OAuth (`CLAUDE_CODE_OAUTH_TOKEN` or a credentials file), it writes the account's id
  into `metadata.user_id` and the account's e-mail address into the prompt text. Under the adapter's placeholders
  neither happens.
- **Expiring pasted tokens.** P6-PINGS added the same need for app connections: `connections.token_expires_at`,
  `token_expiry_notified_for` and an expiry e-mail (`03`, migration `20261201000297`, D-519(f), C-1187). This
  proposal copies that pattern for AI keys.

## Proposal

### Part 0 — Live probe with a real seat token (gate for everything else)

Nothing about subscription tokens on the API can be checked here without a real token: Anthropic does not
document the OAuth beta header, the token's scope or the limit headers. The first task is a probe, run by the lane
with a CERN seat token **the owner provides for the run only** (an environment variable of one shell, never written
to a file, a log or git; revoked or left to expire afterwards). It answers:

1. **Request shape.** Does `POST /v1/messages` with `Authorization: Bearer <token>` succeed when the rest of the
   request is exactly what Claude Code 2.1.319 (the pinned version, or the one current when the lane starts)
   sends in API-key mode with the first-party switch? Which `anthropic-beta` value is required (third-party code
   uses `oauth-2025-04-20`; a missing beta reportedly answers 401)? Is a Claude Code system prompt required?
2. **The other paths.** `count_tokens` and `GET /v1/models` with the token: do they work, and does the listing
   match the plan's models?
3. **Origin.** Are `anthropic-organization-id` / `anthropic-workspace-id` returned, and is the organization id
   the Enterprise organization's (the same id for two seats of the same organization)?
4. **Errors.** The exact answers for a revoked token, an expired token (if one is at hand), a token used on a
   path outside the inference set, and a request beyond the plan's usage limit (status, `error.type`, any
   `anthropic-ratelimit-unified-*` or `retry-after` headers, and a reset time if one is given). Reaching the limit
   on purpose is not required: record what can be seen without it (the headers on ordinary answers) and leave
   the limit case to a stub built from the observed header names.
5. **Fallback shape (A2).** Only if (1) fails: the request Claude Code sends when it is itself in OAuth mode
   (`CLAUDE_CODE_OAUTH_TOKEN=<placeholder>`), captured against the TLS stand-in that P6-MIX-2's
   `tests/model_router_cases` already use. Record every host and path it calls besides inference (profile,
   settings, usage), and whether the e-mail line appears.

The probe report records the answers in the brief's Completion section, and the spec batch takes its choices from
them. **Shape A1** (expected): the CLI stays in API-key mode and the gateway converts the authentication (Part 1).
**Shape A2** (fallback): the CLI runs in its own OAuth mode with a placeholder, and the gateway also injects on
whatever extra paths the probe found. A2 brings back the account id and e-mail that P6-MIX-2 kept out, and needs
its own security review of those paths. If even A2 fails, the proposal stops here and goes back to the owner.

### Part 1 — The credential (aurora-llm, API, gateway)

**A new auth mode on `anthropic`: `claude_subscription`.**

- **Value:** the token string from `claude setup-token`. Shape check at save: the prefix `sk-ant-oat01-` (the
  probe confirms it), printable ASCII, at most 512 characters. An `api_key` value with that prefix is refused with
  a hint ("This is a Claude subscription token, not an API key: choose Claude subscription"). A
  `claude_subscription` value with the API key prefix `sk-ant-api` gets the reverse hint. Both are
  `422 llm_key_invalid` with `details.reason` `subscription_token_as_api_key` / `api_key_as_subscription_token`.
- **Injection (A1):** remove the agent's `x-api-key` and `Authorization`, set `Authorization: Bearer <token>`,
  and **add** the beta the probe requires to `anthropic-beta`. Add it to whatever list the CLI sent, without
  duplicates, in one header, and touch no other beta. Inference paths are those of `anthropic` today. Nothing
  outside the set ever gets the token (403 `llm_path_not_permitted`, as today).
- **Validation at save:** the cheapest call the probe shows to work, in this order of preference: `GET /v1/models`
  (as for API keys), then `POST /v1/messages/count_tokens` with a one-word body. Never a billed `messages` call.
  A 401/403 is `422 llm_key_invalid`; an unreachable API is saved `pending` like an API key without an origin
  rule.
- **Origin:** the `provider_account` method as for API keys, **if** the probe shows the headers. The operator can
  then pin the `anthropic` endpoint's `allowed_organization_ids` to the Enterprise organization, so only that
  organization's seats work (recommended in the operator documentation). If the headers are absent, a
  subscription key reports `unverifiable`. An endpoint with an origin rule then refuses it (as today), and
  Q-P6-CSUB-6 decides what to do.
- **Never for platform calls.** `PlatformLlm` (the eval judge, `08 §Platform-internal LLM calls`) refuses a
  `claude_subscription` key (`422` on the eval settings, `judge_key_unsupported`). These calls are not Claude Code
  and not the person's own use.
- **Instance switch** (Q-P6-CSUB-1): `llm.anthropic.subscription_tokens: false` (Helm and `15`). While it is off,
  the mode is refused at save (`422 llm_auth_mode_disabled`). Turning it off later makes existing subscription
  keys unusable (readiness `auth_mode_disabled`) without deleting them, and the gateway stops injecting them.
- **Where one may be saved** (Q-P6-CSUB-2): only at workspace scope, in the person's **own personal workspace**
  (`workspaces.personal_owner_user_id = caller`), created by that person. Never at org scope, never by an admin
  for someone else, and never as an agent-proposed custom secret. Governance still applies:
  `scope_not_permitted` if the org forbids workspace-scoped keys on the endpoint.
- **Expiry:** new nullable `secrets.token_expires_at` and `secrets.token_expiry_notified_for` (one migration,
  numbered at spec time, under `03 §Planned changes` until then). The form fills in "save date + 365 days" and the
  person may change it (Q-P6-CSUB-5). The expiring-account attention item that connections got (`account_expiring`,
  C-1080 as P6-PINGS extended it, D-519(f)) gains AI keys: open within 14 days of the date, "Replace token" for
  the holder, and one e-mail per expiry date (`token_expiry_notified_for`). Past the date, the key's state is `expired`
  (`last_error = expired`, which the column already allows). A 401 from Anthropic on any use marks it
  `rejected`, as for API keys.
- **Usage limits:** the gateway's error table (`aurora-llm` `classify`) maps the probe's limit answer to
  `llm_quota`. The harness adapter maps it to the turn error `provider_quota`, with the reset time when the answer
  gives one. A new churn column `secrets.limited_until` (same migration) records that reset time; it drives a
  readiness **warning** (`subscription_limit_reached`, "Claude usage limit reached; resets at 15:00"), never a
  refusal. There is no fallback to another key (Q-P6-CSUB-8; D-528(d) keeps key choice explicit).

### Part 2 — Agents and the harness

- **Claude Code only** (Q-P6-CSUB-4): readiness gives a subscription key the new reason
  `subscription_needs_claude_code` when the agent's harness is anything else. That keeps the other harnesses
  away from a request shape Anthropic may refuse for these tokens. The dispatcher's `no_model_key` and the model
  pickers follow from readiness, as for every reason.
- **Which agents** (Q-P6-CSUB-3): a subscription key is granted like any key, but readiness also requires that
  the agent's workspace is still the key holder's personal workspace (`subscription_other_workspace`). This is a
  guard rather than a path anyone takes today: grants are per workspace, but the check keeps the rule true if
  agents can ever change workspace. The holder leaving the organization or being deleted makes the key unusable
  (`subscription_holder_gone`; `personal_owner_user_id` is nulled then).
- **Supervisor (A1): no change.** The key's provider is `anthropic`, so the adapter sets `ANTHROPIC_API_KEY` to
  the placeholder and the first-party switch as today. The router treats its route as Anthropic's, so requests to
  it pass whole and nothing reaches other keys (D-528(r)). The `ModelChoice` sent to the supervisor carries no
  auth mode, because the supervisor does not need it. Under A2 it would gain one, and the adapter would set
  `CLAUDE_CODE_OAUTH_TOKEN=<placeholder>` instead (spec batch).
- **Model mix:** a subscription key may be one of the sizes beside other keys, like any `anthropic` key. The
  pickers list the models the probe's listing returns for it.
- **Web terminal:** the person's own `claude` in their agent's web terminal uses the same placeholder, so the
  gateway injects their token as for the agent. Only the holder can reach that terminal: the agent is in their
  personal workspace, and `can_use` decides access.

### Part 3 — Dashboard

Following `14 §Visual design` (tokens, shared primitives, both themes, 390 px), and D-528(p): no text names the
router.

- **Add an account › Anthropic** in the person's personal workspace, when the instance switch is on, shows two
  choices: **API key** (as today) and **Claude subscription (Team or Enterprise)**. The second shows:
  1. "On your own computer, run `claude setup-token` and sign in with your organization's Claude account."
  2. "Paste the token it prints." (a password field; the shape hints of Part 1 appear inline)
  3. "Expires on": a date, filled with one year from today.
  4. A note: "Your agents use your Claude plan's usage limits. Only agents in your personal workspace can use
     this key."
- In any other workspace the choice is not shown. If the person reaches it anyway, the API's refusal says
  "Claude subscriptions can only be added in your personal workspace."
- **The key's row** on Accounts: "Claude subscription · expires 29 Nov 2027". The usual Test, Replace token and
  Remove actions, and states `expiring` (≤ 14 days), `expired`, `rejected` and "Usage limit reached until
  15:00". Replace token keeps the key's id, grants and sizes and bumps `value_version`, as for any key value
  change.
- **Readiness lines** (agent Settings › Model and the size pickers), worded about keys and models:
  - "This key works only with Claude Code agents."
  - "This key belongs to <name>'s personal workspace."
  - "<Key> has reached its Claude usage limit; it resets at 15:00."
- **Admin › AI models** shows the instance switch read-only (it is a Helm value), with one line: "People can add
  their Claude Team or Enterprise subscription as an AI key."
- Usage views stay as they are (tokens only; Aurora shows no cost). The key's name and type appear where a key is
  shown.

### Security (one SEC entry at spec time; an Opus security review before merge of the Rust part)

- The token reaches the gateway (to inject) and the API (to validate) only, like every AI key (SEC-64). It never
  reaches a sandbox, a log, a metric, a response or the request log. The probe's own token follows the same rule.
- Injection only on the `anthropic` inference paths of `api.anthropic.com`, and only for turns of agents in the
  holder's personal workspace. Readiness and the gateway's grant check both enforce the second.
- No Anthropic account id or e-mail enters a request under A1 (the adapter's placeholders, P6-MIX-2's finding).
  Under A2 the spec batch must decide this again.
- The token is a seat credential. Anything the agent can make the gateway send with it is limited to model
  calls, as with an API key. The inference-only set must not be widened for this mode (`allowed_paths` adds
  nothing to `claude_subscription`).
- The audit records the key's `secret.create`, `secret.value_replace` and `secret.delete` with the mode in
  `metadata`, as for every AI key.

### Tests (minimal lane gates, D-491; GitHub CI is the full gate)

- `aurora-llm`: shape checks (both prefix hints), the injection recipe (bearer set, beta merged without
  duplicates, agent's `x-api-key`/`Authorization` removed), the inference-path set unchanged for the mode, and
  the error classification of the probe's answers (golden bodies and headers taken from the probe, with the token
  removed).
- API (`TestDb::with_pool()`): save only in the caller's own personal workspace (another person's personal
  workspace, a shared workspace, org scope, an admin for someone else and an agent proposal each refused); the
  instance switch; validation against a stub Anthropic; `PlatformLlm` refusal; readiness reasons
  (`subscription_needs_claude_code`, `subscription_other_workspace`, `subscription_holder_gone`,
  `auth_mode_disabled`) and the `subscription_limit_reached` warning; the expiring-key attention item and its
  one e-mail per expiry date.
- Gateway: injection against a stub that asserts the headers, refusal off the inference paths, `limited_until`
  written from a stubbed limit answer.
- Supervisor: `model_router_cases` gains a case with a subscription key as the default and as one size beside a
  LiteLLM key. The Anthropic route's request equals today's API-key request (A1: the gateway, not the CLI, changes
  the auth).
- Web: the form (both choices, hints, date), the row states and the readiness lines (vitest), plus one mocked
  Playwright journey: add a subscription in the personal workspace, see it offered as a size, see it absent in a
  shared workspace.
- **Live check:** repeat the probe's request through a full stack (throwaway cluster, never aurora-dev) with the
  owner's token, once, before merge. Record the result in the Completion section.

### Operator documentation (`docs/operator/`)

How to turn the switch on, that it needs an agreement with Anthropic that permits storing members' subscription
tokens, and how to pin the `anthropic` endpoint's `allowed_organization_ids` to the organization's Anthropic id.
The documentation also covers what people see: their plan's limits apply, and a token lasts a year.

## Rejected

- **Aurora's own claude.ai sign-in** (a PKCE flow in the dashboard). It would act as Anthropic's own client
  (Claude Code's client id), handle refresh-token rotation, and break the moment Anthropic changes the flow.
  `claude setup-token` is Anthropic's documented way to get a token for another machine.
- **Signing in inside the agent's computer** (option B). The owner chose A. B puts a real credential in the
  sandbox, where the agent can read it.
- **One organization-wide subscription token shared by many people's agents.** A seat is one person's
  (Q-P6-CSUB-2).
- **Falling back to another key when the plan's limit is reached.** It would move the key choice away from the
  person without anyone noticing (the reason D-528(d) refused a router fallback).
- **Other harnesses** for now. Anthropic may refuse these tokens for requests that are not Claude Code's, and
  only Claude Code's request shape is pinned (Q-P6-CSUB-4).

## Deliverables of the spec batch (when the owner places it)

- D-numbers for the answers to Q-P6-CSUB-1..9. One SEC entry. Contract numbers for the new mode, the refusal
  codes, the readiness reasons and warning, and the key row's fields. One migration
  (`secrets.token_expires_at`, `token_expiry_notified_for`, `limited_until`).
- Spec text: `08 §Phase 0 providers` (the mode), `§LLM secrets` (where it may be saved), `§Model readiness`,
  `§Platform-internal LLM calls`; `03`; `05` and `API_CONTRACTS`; `06` (injection); `12` (A1, or A2 with its
  paths); `14` (the form, row, lines); `15` (the switch); `17`; `18`; the operator page.

## Proposed briefs

| Brief | Scope | Size | Depends on |
|---|---|---|---|
| **P6-CSUB-0** | The live probe (Part 0); report only, no product code. Needs the owner's token for the run. | S | the owner's token |
| **P6-CSUB-1** | Rust: the mode in `aurora-llm`, validation, origin, injection, error classes, the migration, where it may be saved, readiness, `PlatformLlm` refusal, the expiry job, the instance switch; supervisor test cases. Opus security review before merge. | M–L | P6-CSUB-0; P6-MIX-2 (merged) |
| **P6-CSUB-2** | Next.js: the form, the row states, readiness lines, Admin › AI models line; vitest and the mocked journey. | M | P6-CSUB-1's contract (parallel once the contract is merged) |

## Questions for the owner

| # | Question | Recommendation |
|---|---|---|
| Q-P6-CSUB-1 | Is the feature an instance switch that is off by default? | **Yes, off by default** (`llm.anthropic.subscription_tokens`). Anthropic's terms forbid it unless an agreement allows it, so only an operator who has such an agreement turns it on. CERN's deployment turns it on. |
| Q-P6-CSUB-2 | Where may a subscription key be saved: (a) only in the holder's own personal workspace, (b) in any workspace the person can add keys to, (c) also at org scope? | **(a).** A seat is one person's, and personal-workspace agents are that person's own. (b) lets colleagues' agents run on someone's seat; (c) is one seat shared by everyone. |
| Q-P6-CSUB-3 | Which turns may use it: (a) every turn of an agent in the holder's personal workspace (their schedules, webhooks and channels included), or (b) only turns the holder started themselves? | **(a).** Simple and predictable: the agent is theirs. (b) would make the same agent fail for a channel message or a schedule. If the license requires (b), say so and the spec batch adds the requester check. |
| Q-P6-CSUB-4 | Claude Code agents only, or every harness that speaks the Anthropic format (pi, opencode, goose)? | **Claude Code only** for now. Anthropic may refuse these tokens for requests that are not Claude Code's, and only Claude Code's request is pinned. Widen later if the probe and a conformance run show the others work. |
| Q-P6-CSUB-5 | Expiry date: (a) assume one year from saving, editable, or (b) the person must type it? | **(a).** `setup-token` tokens last one year, so the default is right unless the person saves an older token. The token itself does not say when it expires. |
| Q-P6-CSUB-6 | If the probe shows that subscription tokens report no organization id: allow them on an endpoint with an origin rule (exempting this mode), or refuse them there? | **Refuse** (as for any unverifiable key) and say so in the operator documentation. An exemption would let any claude.ai seat in, from any organization. Decide only if the probe shows the headers missing. |
| Q-P6-CSUB-7 | May a subscription key be one of the model sizes beside other keys (model mix)? | **Yes.** It is an Anthropic key like any other for the router; nothing extra is needed. |
| Q-P6-CSUB-8 | When the plan's usage limit is reached: fail the turn with the reset time, or fall back to another key? | **Fail the turn** with "…reached its Claude usage limit; it resets at 15:00", and show the warning until then. No fallback. |
| Q-P6-CSUB-9 | When in phase 6? | **After P6-MIX-4** and whatever the owner places first. P6-CSUB-0 can run any time the owner can lend a token for an hour. |

## Sources (read 2026-11-29)

- Claude Code, *Legal and compliance*: https://code.claude.com/docs/en/legal-and-compliance
- Claude Code, *Authentication* (`claude setup-token`, `CLAUDE_CODE_OAUTH_TOKEN`):
  https://code.claude.com/docs/en/authentication
- The `oauth-2025-04-20` beta and the `sk-ant-oat01-` prefix are known only from third-party code, not from
  Anthropic's documentation: the probe must confirm them.
