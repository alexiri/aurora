# P6-MIX-1: Model sizes from several keys — the API: `model_roles` v2 and its migration, resolution, prefixes and routes, readiness per level, the grouped listing, usage through the routes (phase 6, P6-MODELMIX, D-468, D-528, C-1207..C-1211, SEC-182)

## Why
The owner wants an agent's model sizes to come from different keys, for example Strongest from an Anthropic key and
Everyday and Fastest from LiteLLM (`docs/tasks/P6-MODELMIX.md`, D-468). Each level names a granted key and a model; a
router in the supervisor (P6-MIX-2) sends each request to its key. This brief builds everything the API decides: what
is stored, what the turn uses, what readiness says, what the pickers list, and how usage is attributed. The API is the
only place a key is chosen, so this is where the security of the feature lives.

Read first:
- `P6-MODELMIX.md` (all of it), D-468, **D-528** (all of it), D-303, D-304;
- `API_CONTRACTS` **C-1207..C-1211** (all of them) and the section's words and limits paragraphs; C-876..C-879, C-883,
  C-884, C-1026, C-1100;
- `08 §Model selection`, `§Model readiness`, `§Model roles` (the new v2 paragraph);
- `03 §Planned changes` › *`agents.model_roles` v2 and `turns.model_basis` routes*; `10 §Usage and metering` (*Per key*);
- `12 §Model router` (what the supervisor does with your routes); `16` (`ModelChoice`);
- `17` SEC-122, SEC-123, **SEC-182**; `18 §Model sizes from several keys`.

## What you will find (checked 2026-11-29)
- `ModelRoles` is `{ endpoint_id, large?, medium?, small? }` with `deny_unknown_fields`
  (`services/aurora-api/src/domains/agents/dto.rs` ~108, `to_json`/`from_json`). `Agent.subagent_model` is a string
  limited to `SUBAGENT_MODELS` (`agents/service.rs` ~68). Save-time checks are `check_roles` (`agents/service.rs` ~93,
  called from `patch` ~540): hosted only, `model_id_ok`, the endpoint stamp (`model_role_endpoint_mismatch`),
  `eff.model_allowed` and the static list.
- Selection is `services/aurora-api/src/domains/hosted/model.rs`: `readiness_with` (~1208) loads `granted_llm_secrets`,
  `model_prefs`, `model_role_prefs` and runs `keys_of` (sorted by `provider_preference`, `prefer_workspace_keys` ~906);
  `select` (~1406) builds the choice with `choice` (~1372) from one key; `resolve_roles_with` (~617) applies the stamp
  (line ~639) and the endpoint fallback, `role_not_served` (~669); `Selection::Chosen` carries `stored_roles`, which
  `dispatch.rs` (~345) writes back through `hosted::set_model_roles`. `basis_of` (~1494) builds `turns.model_basis`;
  `fold_usage` (~1527) and `usage_for_turn` (~1612) apply D-304 with one endpoint's allow-list.
- Keys: `crates/aurora-db/src/repo/hosted.rs` `LlmCandidate` (~1223) and `granted_llm_secrets` (~1240, oldest first).
  Endpoints are instance settings, not a table; `endpoint_id` is a slug. `KeyListing` (~447) is cached per (secret,
  value_version) for `litellm` only; `GET /v1/secrets/{id}/models` (`secrets/service.rs` ~1135 `models()`) lists any
  provider's models with the key.
- Routes: `GET /agents/{agent}/model-readiness` (`hosted/routes.rs` ~698, `can_own`), `GET /agents/{agent}/models`
  (~780, `ModelOptions`, one listing per endpoint from its first usable key). DTOs in `hosted/dto.rs`.
- Usage arrives in `hosted/reports.rs` (`idle_events` ~445, `one_event` ~898, `result` ~1008); the ledger is
  `crates/aurora-db/src/repo/usage.rs` `record_turn` (~20), keyed by `(…, provider, endpoint_id, model)` already.
- The ready report's harness capabilities are stored per boot by `hosted::record_harness` (`reports.rs` ~94); that is
  where you read `model_router`.
- `ModelChoice` (`crates/aurora-protocol/src/runner.rs` ~388) has one `endpoint_id` and `base_url`; `ModelRoleIds` (~410);
  `harness_model_roles` (~449): `claude-code`, `goose`, `opencode` map roles, `codex` and `pi` none.
- The v1 CHECK is in `crates/aurora-db/migrations/20261201000245_agents_model_roles.sql`; the last migration on master
  is `000298`, with `000299` (FIX-306) and `000300`..`000302` (P6-FRICTION) taken on branches.
- The gateway honours `x-aurora-connection-id` for LLM keys already (`services/aurora-gateway/src/apps.rs` `pick`): you
  change nothing there.

## Scope

### 1. Migration and `03`
`crates/aurora-db/migrations/20261201000303_agents_model_roles_v2.sql`, exactly as `03 §Planned changes` says: the
rewrite of v1 rows (the key the gateway would have injected: granted `kind = 'llm'`, same `llm_endpoint_id`, workspace
scope first, then `created_at`, `id`; none → `null`), then the replaced `agents_model_roles_check`, the widened
`agents_subagent_model_check` and the new `agents_subagent_level_check`. Check the next-free line in `docs/PROGRESS.md`
first; if `000303` is taken, take the next free number and update PROGRESS, `03` and C-1207 in the same commit. Move the
rows into `§agents` and `§turns` and regenerate the fixture (`python3 scripts/extract-schema.py`).

### 2. Protocol (`aurora-protocol::runner`)
`ModelChoice.routes` and `default_secret_id` (C-1208), both `Option` with `skip_serializing_if`, so an older supervisor
ignores them. A `ModelRoute` type. Regenerate the JSON schemas the crate exports. P6-MIX-2 consumes
them; you only send them.

### 3. Save (C-1207)
- `ModelRoles` v2 (`large`, `medium`, `small` only) and `ModelLevel` in `agents/dto.rs`. `subagent_model` is
  unchanged: subagents point at a size and so use that size's key (D-528(c)); there is no subagent level. A v1 body or
  a `subagent` member is 422 `model_roles_invalid` (not a serde 400: read the body as a value first if
  `deny_unknown_fields` gets in the way).
- Replace `check_roles` with a level check that calls the **same** usability function readiness uses (one function,
  `key_reason`, never a copy): granted, usable, dialect, pattern, allow-list and static list of that key's endpoint, the
  collision against the default key's known ids. Every 422 of C-1207 with its `field`.
- The turn dialect is the dialect of the current default selection (readiness's `default`), or of the PATCH's new
  default when the same PATCH changes the model.

### 4. Resolution and routes (C-1208)
- In `model.rs`: per level, the agent's level, else the endpoint role on the default key, else none. The drop rule with
  its reasons; the stored value after the drop through the existing write-back in `dispatch.rs`. `subagent_role`
  resolves as today, whichever key its size is on.
- Prefixes: one pure function `prefixes(keys_in_dispatch_order, default_known_ids) -> Map<secret_id, prefix>`, unit-tested
  against C-1208's rules.
- Routes: one per other key with a used level, `models` = its level models then its allowed listing (reuse the model
  cache; extend it from `litellm` to the providers `secrets::models()` lists, keyed the same way), at most
  `MODEL_ROUTES_MAX` / `MODEL_ROUTE_MODELS_MAX`. `base_url` and `client_env` exactly as `choice()` computes them for that
  key's endpoint (factor `choice()` so both use it).
- **One path (D-528(d))**: `default_secret_id` on **every** turn whose conversation's boot reported `model_router`,
  whatever the harness and however many keys (single-key agents, `codex` and `pi` included): that is what makes the
  supervisor run the router. `routes` only when a level uses another key and the harness maps roles. To a boot without
  `model_router`, neither field; the other-key levels are left out of the turn with the notice of C-1208 and nothing is
  dropped. A Bedrock or Vertex default gets neither.
- `harness.env` (the terminal, C-881/C-1015): default-key levels only; the terminal stays on the direct path.
- `turns.model_basis` gains `routes` and `routed`; `roles` hold harness ids.
- The eval fingerprint (C-883, `evals/fingerprint.rs`) takes `{ model, key }` per size (real id, the key's name for
  another key) because people read it. The Models line (C-884, `hosted/home.rs` ~160–207) uses harness ids because the
  agent reads it: it names ids only, no key, endpoint, document, section or decision id (D-483).

### 5. Readiness (C-1209)
`RoleView` and `DefaultModel` gain the C-1209 fields and `roles_dropped_reasons`. The route and the dispatcher stay one
function.

### 5a. Transparent to people (D-528(p))
The owner's requirement: the person can select different models from different keys for large, medium and small,
transparently; everything goes through the router, and the person does not even realize that the router is there. So:
- no message, notice, audit summary or response text this lane writes names the router; errors and notices speak of
  sizes, keys and models (the 422 messages of C-1207, the drop and restart notices of C-1208: "<Size> (<model> from <key
  name>) …");
- a prefixed id never reaches a person: `turns.usage`, the turn views and every usage route carry real ids
  (`by_model[].secret_id` lets a view name the key); only agent-facing text (the Models line, `ModelChoice`) has
  harness ids;
- a test greps the user-facing strings of `domains/hosted` and `domains/agents` for "router" (case-insensitive).

### 6. The grouped listing (C-1210)
`GET /v1/agents/{agent}/models/by-key` in `hosted/routes.rs`, `can_own`, OpenAPI (`utoipa`). Network reads (listings) run
outside any transaction and concurrently per key with the existing timeout; a failed key is an `error` group.

### 7. Usage (C-1211)
Replace the single-endpoint allowed set in `fold_usage`/`usage_for_turn` with a per-key one built from the basis's
routes; the longest-prefix rule; `by_model[]` `provider?`/`endpoint_id?`; `record_turn` takes each entry's own provider and
endpoint. Idle-run usage through the same function.

### 8. OpenAPI and the web types
Regenerate `web/openapi.json` and `web/src/lib/api/schema.d.ts`. Make the `05` `models/by-key` row a normal catalogue row
once it is in the OpenAPI document. **Keep the web building**: the existing Instructions tab writes v1 `model_roles`.
Change only what the new types require, with no new UI (P6-MIX-3 builds the grouped pickers):
`web/src/components/agents/instructions-tab.tsx` `rolesPatch` writes `{ <level>: { secret_id: <readiness default.secret_id>,
model } }`, reading levels back by `model`; `model-readiness.tsx` and `evals/fingerprint-diff.ts` if their types moved;
the fixtures that carry `model_roles` (`web/e2e/support/mock-api.ts`, `web/e2e/support/evals.ts`, and the vitest
files that `rg -l "model_roles|subagent_model" web/tests` lists).

## Not in this brief
The router and the adapters (P6-MIX-2); the grouped pickers and readiness lines in the web (P6-MIX-3); translation and
`hosted.model_translation` (P6-MIX-4); any gateway change (none is needed).

## Tests that fail first
Write each test before the code and see it fail. `18 §Model sizes from several keys` › **Save**, **Selection**,
**Migration**, **Listing**, **Usage**, in `services/aurora-api/tests/it/model_levels.rs` (beside `model_roles.rs`) and
`crates/aurora-db/tests/` for the migration. In particular, the SEC-182 proofs:
- a level on a key that is not granted, was revoked, is disabled, belongs to another workspace or has an unverified origin
  is refused at save and dropped at selection with its reason;
- a claimed usage entry `other:<id>` for a prefix not in the basis, and one whose model is outside that key's allowed set,
  are folded with `unverified_models`; a key renamed after the turn still maps by the stored prefix;
- the migration takes the workspace key, then the oldest, and nulls a row with no key;
- readiness equals the dispatcher's choice for a mixed agent;
- `default_secret_id` is on every turn to a boot with `model_router`, a single-key agent and `codex`/`pi` included, and
  on no turn to a boot without it; routes absent for `codex`, `pi` and a single-key agent;
- **Transparent**: the "router" grep; no prefixed id in `turns.usage`, the turn views or the usage routes.

## Tests move with the change
- Every test, fixture or snapshot that sees `ModelRoles`, `ModelChoice`, `ModelReadiness`, the eval fingerprint, the
  Models line, the OpenAPI document or `schema.d.ts` is updated in the same commit. The existing `model_roles.rs` tests
  move to the v2 shape and keep proving what they proved (the stamp test becomes the dialect test). Grep the IT JSON pins
  (`rg -n '"model_roles"|"subagent_model"|"roles_dropped"' services/aurora-api/tests`) and the web fixtures above.
- Never skip, loosen or delete a test.

## Security review (before merge)
Security review with an Opus reviewer before merge, against SEC-182 (1), (3), (4). The checklist:
- One usability function serves save, selection, readiness and the listing; no route chooses a key another way.
- A level can name only a granted, usable key; nothing from the request or the sandbox adds a route.
- Usage maps only through the stored basis; provider and endpoint never come from the harness; the allowed set is per key.
- Prefixes and harness ids match their patterns before they leave the API.
- The migration picks the key the gateway would have injected and never one of another agent, workspace or org.
- The listing route is `can_own` and lists only the agent's own granted keys.

## Placement
- **First of the four, and next to place**, size **L**. One Sonnet lane (`rust-developer`), **alongside the P6-FRICTION
  lanes** (owner, 2026-11-29, D-528(q)): it shares no source files with P6-FRIC-1A..4; the regenerated `web/openapi.json`
  and `schema.d.ts` are re-generated at merge as usual.
- **Depends on**: this spec batch merged (done). The owner moved P6-MODELMIX ahead of P6-WARMPOOL (D-528(a)).
- **Owns**: migration `000303` and its `03` rows; `aurora-protocol::runner` (`ModelChoice` additions) and its schemas;
  `services/aurora-api/src/domains/{hosted/model.rs, hosted/dispatch.rs, hosted/reports.rs (usage), hosted/routes.rs,
  hosted/dto.rs, hosted/home.rs (Models line), agents/**, evals/fingerprint.rs}`; `crates/aurora-db/src/repo/{hosted.rs,
  usage.rs}`; `aurora-core::limits` (`MODEL_*` of C-1207..C-1211) and their `02` rows (constants only P6-MIX-2 reads go in
  `scripts/guards/limits-gaps.allow` as `unread`); OpenAPI and `schema.d.ts`; the minimal web type edits of item 8;
  `docs/tests/security-coverage.md` row for SEC-182 (status partial).
- Do not run beside another lane that edits `hosted/model.rs`, `hosted/dispatch.rs` or `aurora-protocol::runner`.
- P6-MIX-2 and P6-MIX-3 start after it merges, side by side.
- **Lane gates** (D-491, owner 2026-11-27): `scripts/dev/test.sh <lane> rust -p aurora-api` filtered to `model_levels`,
  `model_roles`, `usage`, `evals`, `home`, `openapi`; `-p aurora-db` filtered to the migration and schema tests;
  `-p aurora-protocol`; `scripts/dev/test.sh <lane> web vitest` for the files you touched; `cargo fmt --check` and crate
  clippy through `scripts/dev/heavy.sh`; `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`,
  the OpenAPI check. CI is the full gate. Use your own test Postgres through `test.sh`: never `:55432`, never the
  `aurora-dev` stack.

## Numbers
- D-468, D-528; amends D-303, D-304's allowed set.
- C-1207..C-1211 (amends C-876..C-879, C-883, C-884, C-1026).
- SEC-182 (1), (3), (4).
- Migration `20261201000303`.

## Completion report
(lane: the migration number as placed; the usability function every path calls; how the model cache was extended beyond
`litellm`; the prefix function and its tests; the test names proving SEC-182 (1), (3), (4); the web files changed for the
types; anything in C-1207..C-1211 that differs as built, amended in place under "As built".)

**Lane `p6-mix-1`, 2026-11-29. Built; Opus security review before merge is the coordinator's.**

- **Migration** `20261201000303_agents_model_roles_v2.sql` (the number was free). It also adds the triggers
  `secrets_llm_key_home_bump` and `grants_llm_key_home_bump`: an LLM key renamed, changing status, granted or removed
  can change the prefixes, so the instructions' Models line must be rendered again (the grant and status part: pre-merge
  review). The rewrite takes an active key first (pre-merge review). The `subagent_model` CHECK is **not** widened and there is no `agents_subagent_level_check`: scope
  item 1's sentence about them predates D-528(c); `03` ("unchanged") and this brief's item 3 were followed.
- **One usability function.** `key_reason` (unchanged, through `keys_of`) decides each key, and
  `hosted::model::level_check` (private) is the one check of a size: granted, `key_reason`, `serves_turn`,
  `role_usable` on that key's endpoint. Save (`model::check_levels`, which runs `readiness_with` with the values the
  PATCH would store) and selection (`resolve_roles`) call it. The grouped listing (`key_groups`) takes the same
  `KeyState.reason` and `serves_turn`, and filters models with `offerable` (= `role_usable`). `turn_roles` builds the
  dispatcher's, the Models line's and the terminal's view from one resolution (`TurnPath::{Router, Direct, Terminal}`).
- **Model cache.** `key_listing` (per secret, value version and endpoint) now serves any provider: another provider's
  listing without modes is stored with an empty mode map, so it is kept for `MODEL_CACHE_TTL` rather than the failed
  read's 30 s. It is read for the size keys and the default key only when a size uses another key
  (`Readiness.listings`); `KeyState.listing` stays LiteLLM-only, so the default selection and `role_not_served` are
  unchanged. An unread listing falls back to the endpoint's static `models`. The grouped listing uses
  `secrets::service::models`, one read per key, concurrently, with no connection held.
- **Prefixes**: `hosted::model::prefixes(keys_in_dispatch_order, default_known_ids)`; unit tests
  `level_tests::{a_prefix_is_a_lower_case_ascii_slug_of_the_name,
  a_repeat_gets_a_suffix_in_order_and_the_base_is_cut_to_fit, a_prefix_the_default_keys_ids_start_with_takes_the_next_suffix}`;
  usage: `level_tests::{two_keys_on_the_turns_endpoint_share_one_entry_per_model_and_the_default_stays_itself,
  the_allowed_set_is_asked_for_the_entrys_own_endpoint}`.
- **As built** (amended under C-1211 in `API_CONTRACTS`): no default selection means no dialect or collision check at
  save; a prefix also moves when any default-known id starts with `<prefix>:`; a left-out size falls back to the
  endpoint's role for that turn; one notice per dropped size; the default model's id is matched before any prefix.
  (Pre-merge review: every route entry of `by_model` names its key, and two keys of one endpoint stay apart; C-1211
  is amended.)
- **Files.** `aurora-protocol::runner` (`ModelRoute`, `routes`, `default_secret_id`, `MODEL_ROUTER_CAPABILITY`) and
  three JSON schemas; `aurora-core::limits` (six `MODEL_*`; the two router ones `unread` in `limits-gaps.allow`) with
  their `02` rows; `repo/{hosted,usage}.rs`; `domains/hosted/{model,dispatch,routes,dto,home}.rs` (`reports.rs` needed
  no change: it already calls `usage_for_turn`); `domains/agents/{dto,service}.rs`; `domains/evals/{fingerprint,service}.rs`;
  outside the listed ownership: `domains/terminal/service.rs` (the terminal path) and `domains/conversations/dto.rs`
  (`ModelUsage` returns the new fields, C-1211); the supervisor's `ModelChoice` literals (two `None` fields each, for
  P6-MIX-2); `web/openapi.json`, `schema.d.ts`; `03`, `05`, `API_CONTRACTS`, `docs/tests/security-coverage.md`.
- **Web** (types only): `instructions-tab.tsx` (a changed size is written on the default key; an unchanged one keeps its
  key; the size selects wait while an unsaved default model on another endpoint is chosen, since its key is not known;
  the three new 422s show on their size), `model-roles-fields.tsx` (`sizesDisabled`), `evals/fingerprint-diff.ts` (a size
  is one line, with the key's name), fixtures `e2e/support/mock-api.ts` and tests `model-roles-instructions`,
  `evals-page`, `onboarding-guide`. `model-readiness.tsx` and `e2e/support/evals.ts` needed no change.

**Fail-first evidence** (before the implementation):
- `aurora-db` `agents_model_roles_v2_migration`: 2/2 failed ("the migration exists"; the v1 CHECK refused a v2 value).
- `aurora-api` `model_levels`: 15/16 failed (400 on a v2 body, no `by-key` route, no `secret_id`/routes, old
  fingerprint). The one that passed is the "router" string guard, which holds before the change too; during the build
  it caught a doc comment of this lane.
- web `model-roles-instructions.test.tsx`: 4 of 9 failed.
- The unit tests of `prefixes` and `fold_usage` and the protocol round-trip came with their new signatures.

**Results** (targeted only; the full pipeline is left to CI):
- `test.sh … rust -p aurora-api` filtered to `model_levels|model_roles|usage|evals|home|openapi|model_readiness|key_listing|terminal|harness_selection|^hosted::|permission_matrix|fingerprint` and the `hosted` unit
  tests: 244/244; after the last edit and `cargo fmt`, `model_levels|model_roles|level_tests`: 30/30.
- `-p aurora-db` (`agents_model_roles_v2|schema|migration|usage`): 27/27. `-p aurora-protocol`: 45/45.
  `-p aurora-core` (`limits`): 1/1.
- web vitest (13 files: the touched ones, those that read the changed types, and the four drift guards): 150/150,
  `onboarding-guide` again after its fixture: 18/18; `tsc --noEmit` and ESLint on the touched paths: clean. Playwright
  not run (no new UI).
- `cargo clippy -p aurora-api -p aurora-db -p aurora-protocol -p aurora-core -p aurora-supervisor --all-targets -- -D
  warnings`: clean. `cargo fmt --all --check`, `extract-schema.py --check`, `scripts/guards/run-all.sh`: exit 0.
  Supervisor tests were not run (only `None` fields added; clippy compiled them).

### Security notes (SEC-182 (1), (3), (4); for the review)
- **(1)** `a_level_can_name_only_a_granted_usable_key` (not granted, another workspace's, revoked, unknown, not active,
  unverified origin, no shared format; at save), `unusable_sizes_are_dropped_with_their_reason_and_never_repointed` (at
  selection), `the_dialect_the_model_and_the_id_collision_are_checked`,
  `a_path_model_default_keeps_the_direct_path_and_refuses_other_keys`. Candidates come only from
  `granted_llm_secrets`; nothing in a request or a report adds a route (`SupervisorReady` only decides whether the API's
  own routes are sent). The notice's key name is looked up only within the agent's organization and workspace scope.
- **(3)** `usage_is_mapped_through_the_turns_stored_routes` (claimed provider/endpoint ignored, per-key allow-list,
  unknown prefix folded, rename after dispatch, ledger rows, no prefixed id in the views),
  `idle_usage_is_mapped_through_the_same_routes`.
- **(4)** the API's half: prefixes are `[a-z0-9-]{1,32}` by construction (unit tests) and every harness id is checked
  with `validate_model_id` before it is sent (route table ids too). The supervisor's re-check is P6-MIX-2's.
- **Migration**: `v1_rows_take_the_key_the_gateway_would_inject`.
- **Listing**: `the_listing_is_for_the_agents_owners_only`, `the_listing_groups_each_usable_keys_models_default_first`.
- **The residual the lane reported is closed by contract** (pre-merge review, 2026-11-29): C-1212 now reserves each
  route's `<prefix>:`, so the router (P6-MIX-2) sends any such id to that key, and C-1211, unchanged, counts it there:
  `level_tests::any_id_of_a_reserved_prefix_counts_on_that_route_and_no_other_colon_does`. What stays: an id the API
  does not know the default key serves, and that starts with a route's prefix, goes to the route's key (refused there if
  it may not or cannot serve it) rather than the default's. Both keys are the agent's.
- **Pre-merge review fixes** (2026-11-29, no MUST found; one commit each): the rewrite takes an active key first
  (`agents_model_roles_v2_migration`); every route entry of `by_model` names its key and two keys of one endpoint stay
  apart (`two_keys_on_one_endpoint_are_counted_apart_and_summed_in_the_ledger`, a `level_tests` case); C-1212's
  reserved namespace (a contract change, so its API test pins what the usage count already did and could not fail
  first); the home re-render on an LLM key's grant and status
  (`an_llm_key_granted_removed_or_changing_status_renders_the_home_again`); the grouped listing's 60 s cache of a
  failed read (`the_listing_does_not_ask_a_provider_again_at_once_working_or_not`; a read that worked was already
  cached for `MODEL_CACHE_TTL` by `secrets::service::models`). The other four were seen failing first. Gate on the
  result: `aurora-api` targeted set with `grants` and `secrets` added, 344/345, the one failure the string guard
  catching a test's doc comment, fixed, then `model_levels|level_tests` 25/25; `aurora-db` 29/29; `aurora-protocol`
  45/45; web vitest 80/80 and `tsc`; clippy, fmt, schema and guards clean.
- **For P6-MIX-2**: `routes` is absent (never `[]`) when no size uses another key; `default_secret_id` alone asks for
  the router. A route's `base_url` and `client_env` are what `choice()` gives for that key's endpoint.
