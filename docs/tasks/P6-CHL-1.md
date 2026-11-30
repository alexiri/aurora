# P6-CHL-1: Channel lists — the data, `space_open`, the rule and limit routes, the picker and the effective rule (phase 6, P6-CHANLIST, D-534, C-1223..C-1225, SEC-184)

## Why
The shared bot is a member of every default channel of its team, so anyone can mention it in a channel of the whole
team. Today nothing limits where an agent answers. The owner decided (D-534):
- allow and deny lists at the instance, organization and workspace levels;
- a member limit of 100 by default, which each level below can only tighten;
- closed spaces stay silent.

This brief builds the foundation: the data, the one decision function, and the routes that edit and show the
rules. P6-CHL-2 applies the function to the traffic.

Read first:
- `docs/tasks/P6-CHANLIST.md`;
- `13 §5.15` (all of it), `§5.14` (`served`), `§5.3`;
- `API_CONTRACTS` C-1223, C-1224, C-1225;
- D-534, D-473 (own-right `can_own`);
- `17` SEC-184.

**Amended 2026-11-30 (D-536): a fourth level, the agent.** Everything below that names the three levels also covers
`level = agent`:
- `channel_space_rules.agent_id`, FK cascade, set only for `agent`; `org_id` and `workspace_id` are set too;
- `agents.channel_max_members`;
- `PATCH /v1/agents/{agent}` `channel_max_members`, with `effective_channel_max_members` on the agent's GET;
- `/v1/agents/{agent}/channel-space-rules` (`can_own` in the agent's workspace, in its own right);
- `Levels.agent`;
- the effective rule includes the agent's entries.

The agent level's ceiling is its workspace's effective value. Read `13 §5.15` and C-1223..C-1225 as amended.

## What you will find (checked 2026-11-30, master 73842009)
- `crates/aurora-db/migrations/`: the latest is `20261201000306_instance_integrations.sql`; yours is `…000307`.
  `channel_integrations` and `space_bindings` are in `20261105000010_channels.sql`.
- Precedents to copy:
  - BYO posture, tighten-only at three levels: `workspaces.byo_posture` column, `PATCH /v1/workspaces/{ws}`, and
    `effective_byo_posture` with its `level` (`services/aurora-api/src/domains/tenancy/{service,dto,routes}.rs`).
  - Org settings JSON: `organizations.settings.outgoing_webhooks` / `calendar_invitations`, patched through
    `PATCH /v1/orgs/{org}` in the same files.
  - Instance settings sections: `services/aurora-api/src/domains/settings/service.rs` (the registry; `15 §Instance
    settings` table).
- `served(integration, org)`: `crates/aurora-db/src/repo/channel_integrations.rs` (P6-ICH-1).
- The bot's spaces: `services/aurora-api/src/domains/channels/bindings.rs`.
  - `bot_spaces` (~258) and `my_spaces` (~292) answer `GET /v1/integrations/{id}/spaces?mine=true`.
  - The route is `channels/routes.rs:536`; without `mine=true` it answers 400 today.
  - `linked_account` (~229) and `visible_integration` (~197) are the access helpers.
- Audit actions and their labels: see how `space_binding.create` is registered (`rg -n "space_binding.create"
  services web/src`). Permission rows: `services/aurora-api/tests/it/permission_matrix.rs`.

## Scope

### 1. Migration and `03` (C-1223)
`20261201000307_channel_space_rules.sql`:
- table `channel_space_rules`, as C-1223 describes, with CHECKs tying `level` to `org_id`/`workspace_id`;
- a unique index over (level, coalesce(org_id, nil), coalesce(workspace_id, nil), integration_id, space_ref);
- an index on (integration_id, space_ref);
- `workspaces.channel_max_members int null CHECK (channel_max_members >= 2)`.

Every FK cascades (integration, org, workspace). `created_by` is set null when the user goes.
- Add the live sections to `03` (`§channel_space_rules`, the `workspaces` row) and the org `settings` key.
- `crates/aurora-db/tests/it/deletion.rs` gains the table where the cascade lists need it.
- `python3 scripts/extract-schema.py --check` passes.

### 2. Instance setting (C-1225)
Section `channels` in the settings registry: `channels.max_members`, integer 2..1 000 000, default 100. Add the row
to `15 §Instance settings` and the configuration key to `15`'s key table (no Helm value needed unless the registry
requires one; follow the other sections). Raising it is a loosening, so flag it the way the other sections flag
theirs.

### 3. `space_open` — one module (SEC-184 (1))
`services/aurora-api/src/domains/channels/space_rules.rs`:
- `pub struct Levels { org: Option<Uuid>, workspace: Option<Uuid> }` (the instance always applies), with
  constructors:
  - `for_agent(&AgentRow)`;
  - `before_agent(&IntegrationRow)`: the integration's org for an org integration, none for an instance one.
- `pub async fn space_open(pool, levels, integ: &IntegrationRow, space: &SpaceFacts) -> Result<Option<Closed>,
  DbError>`, where:
  - `SpaceFacts { space_ref, kind, member_count: Option<u32>, open_spaces: bool }`;
  - `Closed` is C-1225's shape (serde, for the API);
  - the result is `None` when open.
- Follow `13 §5.15`'s four steps exactly:
  - group DMs are exempt from step 3;
  - the reported level in step 4 is the level whose limit is the minimum, the highest such level on a tie;
  - the effective limit is min(instance setting, org setting if set, workspace column if set).
- One query for the entries (all applying levels), plus the two limit reads.
- Unit tests for every branch, including:
  - a tie;
  - an allow list at org level with no entry for this integration (doesn't restrict);
  - a group DM under an allow list;
  - an unknown count;
  - an `open_spaces` platform;
  - a DM under a deny entry (still open: entries can't name DMs, but prove step 1 wins).
- `pub fn effective_limit(...)`, so the routes can report `{ value, level }`.

### 4. Limit fields (C-1225)
- `PATCH /v1/orgs/{org}` `settings.channel_max_members` (org owner/admin).
- `PATCH /v1/workspaces/{ws}` `channel_max_members` (own-right `can_own`).
- Both GETs show the stored value and `effective_channel_max_members: { value, level }`.
- 422 `channel_limit_above_ceiling` `{ ceiling, level }` when the value is above the effective value of the levels
  above.
- `null` clears.
- Audit `channel_limits.update` with level, before and after.

### 5. Rule routes (C-1224)
The three route families (instance, org, workspace), with their authorization as C-1224 states. On create:
- check the space is choosable by the caller (the picker rule below);
- read its label and kind with a correlated `spaces.list` (query by ref) or `space.info`. `space.info` is P6-CHL-2's
  op. Until it exists, use `spaces.list` filtered by ref; leave a `TODO(P6-CHL-2)` only if you must, and say so in
  the report;
- refuse a DM or group DM (`space_not_listable`);
- for org and workspace entries, require `served` for the organization;
- 409 `already_listed` with the existing id;
- 422 `too_many_entries` past 200 per (level scope, integration);
- audit `channel_space_rule.create` / `.delete`.

List pages filter `space_label` to `null` for private channels the reader may not see (below).

### 6. The picker (C-1225)
`GET /v1/integrations/{id}/spaces?for=rules&query=&limit=`:
- **Everyone** who may edit rules at some level for this integration, instance and organization admins included:
  the `channel` spaces, plus the `private` ones their linked account is a member of (`space.members`, as
  `my_spaces` does). (FIX-316, D-539: this brief first gave instance admins and the integration's own
  organization's admins every space; that exception is withdrawn.)

Items carry `member_count` where the connector sent it. `mine=true` keeps its behaviour and gains `member_count?`.
Its `agent_id=` / `closed` part is P6-CHL-2's.

### 7. The effective rule (C-1225)
`GET /v1/agents/{agent}/channel-rules?integration_id=` (`can_own`), with the labels filtered as above.

### 8. Docs, OpenAPI, matrix
- Add the `05` rows for every route (copy C-1224/C-1225's wording).
- `04 §Permissions` and `§Audit` rows for the new actions, with their dashboard labels wherever audit labels live
  (the web drift guard `tests/audit-actions.test.ts` fails otherwise).
- `permission_matrix` rows.
- Regenerate OpenAPI and `web/src/lib/api/schema.d.ts` (`gen:api`).
- `18 §Channel lists`: a short section naming the tests below.

## Tests (each must fail first)
- `crates/aurora-db` repo tests for the unique and cascade rules.
- `services/aurora-api/tests/it/channels_space_rules.rs` (new):
  - each route's authorization (instance admin; org owner and org member; own-right `can_own`; an org admin
    without own access to the workspace is refused);
  - `already_listed`, `space_not_listable`, `integration_not_served` (an instance integration not serving the
    org), `too_many_entries`;
  - `channel_limit_above_ceiling` at org and workspace;
  - instance → org → workspace clamping and the `{ value, level }` report;
  - the picker for:
    - an instance admin (public, plus private only as a member; FIX-316);
    - an org admin of an instance integration (public, plus private only as a member);
    - a workspace owner (same);
  - a private label hidden (`null`) in another organization admin's list;
  - org B cannot read org A's entries;
  - the effective rule for an agent.
- `space_open` unit tests (Scope 3).

## Tests move with the change
- `channels_mgmt.rs` / `tenancy.rs` JSON pins of the org and workspace GETs gain the new fields.
- The `GET /v1/integrations/{id}/spaces` test that pins 400 without `mine=true` now pins 400 without `mine` or
  `for`.
- `permission_matrix.rs`; `openapi` snapshot.

Never skip, loosen or delete a test.

## Security review (before merge)
Opus review against SEC-184 (3) and (5):
- tighten-only at every write;
- no route leaks another organization's entries or a private label;
- the picker (no role sees a private channel it is not in; FIX-316);
- `space_open`'s fail-closed branch.

## Placement
- One Sonnet lane (`rust-developer`), size **M**, worktree `p6-chl-1`, branch `alexiri/p6-chl-1`, over
  `alexiri/p6-chanlist` (the spec). It runs **beside FIX-313** (disjoint files).
- **Owns:**
  - the migration;
  - `crates/aurora-db/src/repo/channel_space_rules.rs` (new) and its registration;
  - `services/aurora-api/src/domains/channels/space_rules.rs` (new);
  - the new route handlers (a new `channels/space_rule_routes.rs` or a section of `channels/routes.rs`);
  - `bindings.rs` (the picker only);
  - `tenancy/{service,dto,routes}.rs` (the two limit fields);
  - `settings/service.rs` (the section);
  - the docs rows above;
  - OpenAPI and `schema.d.ts`.
- **Doesn't touch** `inbox/**`, `commands.rs`, `messaging.rs` or connectors (P6-CHL-2).
- **Minimal lane gate:**
  - the new tests, seen failing first;
  - `scripts/dev/test.sh p6-chl-1 rust -p aurora-api channels_space_rules channels_mgmt tenancy permission_matrix
    openapi` and `-p aurora-db` with the repo test's filter;
  - `cargo fmt --all --check`;
  - `cargo clippy -p aurora-api -p aurora-db --all-targets -- -D warnings` through `scripts/dev/heavy.sh`;
  - `bash scripts/guards/run-all.sh`, `extract-schema --check`;
  - the web drift vitests (`test.sh p6-chl-1 web vitest tests/audit-actions.test.ts tests/labels.test.ts`), since
    audit actions change.

  GitHub CI is the full gate. Use only the shared test Postgres through `test.sh`; never `:55432` or the
  `aurora-dev` stack.

## Numbers
D-534; C-1223, C-1224, C-1225; SEC-184; migration `20261201000307`.

## Completion report (2026-11-30, lane `p6-chl-1`)

**Built on** branch `alexiri/p6-chl-1` over `4bf1a899`, with local master `e8a65827` (D-536) merged in mid-lane
(`d7a4ca3f`). Code commits `3b6eff9f`, `23e116b1`, `bd4c5bd8`, `33ec70eb`. Not pushed, not merged.

**Scope change taken in the lane (D-536, from the coordinator):** the agent is a fourth level everywhere below.
Migration `…000307` was amended in place (it was merged nowhere).

### Done, per scope item
1. **Data.** `channel_space_rules` (levels `instance|org|workspace|agent`; composite FK
   `(workspace_id, org_id)` → `workspaces`), `workspaces.channel_max_members`, `agents.channel_max_members`, repo
   `channel_space_rules.rs`; `03` and the schema fixture.
2. **Instance setting.** Section `channels`, `channels.max_members` (2..1 000 000, default 100, raising is flagged
   as a loosening); `movable-keys.txt`, field words, `15`; limits `CHANNEL_MAX_MEMBERS_DEFAULT` and
   `CHANNEL_SPACE_RULES_MAX` with their `02` row.
3. **`space_open`** in `channels/space_rules.rs`: `Levels { org, workspace, agent }`, `SpaceFacts`, `Closed`,
   `effective_limit`, `member_limit`.
4. **Limits** on the organization, workspace and agent `PATCH`es, with stored and effective values on their GETs,
   422 `channel_limit_above_ceiling` and `channel_limits.update`.
5. **Rule routes** for the four levels (`channels/space_rule_routes.rs`).
6. **Picker** `for=rules`; both picker views carry `member_count?`.
7. **Effective rule** `GET /v1/agents/{agent}/channel-rules`.
8. **Docs, contracts.** `03`, `04` (permissions, audit), `05`, `15`, `18 §Channel lists`; audit labels and fixture;
   `permission_matrix` and `route_inventory` rows; `web/openapi.json` (semantically additive) and `schema.d.ts`.

Not built (P6-CHL-2): traffic enforcement, `space.info`, `Space.member_count` in the contract, `closed` on
bindings and on `mine=true&agent_id=`.

### For the security review (SEC-184)
- **Audit rows carry a private channel's label.** `13 §5.15` lists the space label in
  `channel_space_rule.create|delete`, so it was built so: someone who reads the level's audit log and is not in the
  channel can read the label there. SEC-184 (5) speaks of "a picker or an entry" only. Owner's call if the log
  should be narrower.
- **The label rule uses the kind stored when the entry was made.** A channel listed while public and made private
  later keeps showing its label.
- **409 `link_required` against 422 `space_not_listable`:** a caller without a linked account who already holds a
  private channel's opaque ref learns that it is a private channel the bot is in (C-1225 asks for
  `link_required`). With a link, a private channel they are not in answers like an unknown ref.
- **Membership** is `space.members`; the Mattermost connector returns the first 200 members, so a member beyond
  them is treated as not one (hides, never shows; as `mine=true` already does). A failed or unanswered membership
  question hides the label. A list page with private entries asks once per private space, all at once.
- An instance admin is one only in a session: their API key gets what its user is in the key's organization.

### Decisions in the lane
- `space_open(pool, instance_max, levels, integration, space)`: the instance's limit comes from the live
  settings, which a pool does not carry, so it is a parameter (`s.ops().channels.max_members`).
- Stored `space_kind` column (the `ChannelSpaceRule` shape and the label rule need it).
- The organization's effective limit is `Org.effective_channel_max_members` (beside `settings`, as the
  workspace's and agent's are top-level fields).
- `PATCH /v1/orgs/{org}`: an org admin may send the limit alone or with `share_tool_problems`; anything else beside
  it needs the owner. A refused limit writes nothing of the request, at all three levels.
- The agent's `PATCH` stays `can_use`; sending `channel_max_members` (even `null`) needs own `can_own`.
- `channel_space_rule.*` is best-effort; `channel_limits.update` commits with its change. Agent-level rows also
  carry `agent_id`.
- The effective rule requires `integration_id` and needs the integration **offered** to the agent's organization
  (served not required). Its entries come instance, organization, workspace, agent.
- A rule can be added only while the integration is `active` (else 404 `integration_not_found`); entries can
  always be listed and removed.
- `TODO(P6-CHL-2)` twice: the entry's space is found in `spaces.list` (first 1000 of the bot's spaces) until
  `space.info` exists; `member_count` is read beside the protocol's `Space` (`ListedSpace`) until the contract has
  it. No protocol change here.
- The picker's items reuse `MySpace`, so they also carry `bot_present: true`.

### Left for later
- **P6-CHL-3:** section `channels` has no topic page in `web/src/lib/routes.ts` (`SETTINGS_SECTION_PAGE`), so All
  settings shows it under "Other" until the panel exists.

### Tests
- New: `crates/aurora-db/tests/it/channel_space_rules.rs` (4), `deletion.rs`
  `channel_space_rules_cascade_from_every_scope`, the unit tests in `space_rules.rs`, and
  `services/aurora-api/tests/it/channels_space_rules.rs` (21).
- Changed: `permission_matrix.rs` (13 rows, POST bodies, the spaces exemption's reason), `route_inventory.rs`
  (the agent and workspace routes under OWN), `channels_instance.rs` (helpers made `pub(crate)`),
  `web/tests/fixtures/audit-actions.json`. No existing assertion was removed or loosened. The old pin "400 without
  `mine=true`" in `channels_mgmt.rs` still holds unchanged (no `mine`, no `for`).
- **Seen failing first:** the database tests before the migration (5/5), and again before the agent level (5/5);
  the unit tests against a stub that always answered "open" (10 failed; the 4 that passed assert open or the JSON
  shape). The integration tests were written before the routes but **not** run against the code without them; instead
  six guards were broken on purpose after the commit (label hiding, ceiling, served check, private membership,
  picker view, agent-limit ownership) and 11 of the 21 failed. The files were then restored.

### Gate (commands and results)
All Rust tests through `scripts/dev/test.sh p6-chl-1`.
- `rust -p aurora-db channel_space_rules deletion schema_matches_spec schema_6_11 migration_order gateway_grants
  instance_integrations own_workspace_access`: 24/24 (its first run found a `created_at` row in `03` that `§Conventions`
  leaves implicit; removed).
- `rust -p aurora-api permission_matrix route_inventory tenancy:: skill_library skills:: ssh ssh_sessions terminal
  tool_problems_read user_tokens channels_space_rules channels_mgmt`: **341/341**.
- The wider run before it (`… channels_space_rules permission_matrix route_inventory openapi channels_mgmt
  channels_instance tenancy settings agents:: audit space_rules`): 299/325. Of the 26: `route_inventory` was the
  unclassified new routes (fixed); 23 failed because **the shared `aurora-test-pg` process ended mid-run** (its
  systemd scope closed at 20:32:30 after 68 minutes; no OOM or Postgres error; `test.sh`'s own `up` recreated it;
  this lane ran no `down`), and all of those and the permission matrix passed in the 341 above. The other 2,
  `connect::a_tls_verification_opt_out_…` and `connect::account_test::a_working_account_…`, read
  `plugins/fixtures/dist/fixture-hooks.aurora-plugin`, which is not built in this worktree: **not run green here**.
  Everything else in the 325, `openapi`, `channels_instance`, `settings`, `agents::`, `audit` and the
  `space_rules` unit tests included, passed; no product code changed after it.
- `rust -p aurora-core limits audit`: 3/3. `rust -p aurora-config`: 117/117.
- `cargo fmt --all --check`: clean.
- `heavy.sh p6-chl-1 cargo clippy -p aurora-api -p aurora-db -p aurora-config -p aurora-core --all-targets -- -D
  warnings`: clean (the three unused-workspace-dependency manifest warnings are not from this lane).
- `bash scripts/guards/run-all.sh`: all passed. `python3 scripts/extract-schema.py --check`: up to date.
- OpenAPI regenerated with `UPDATE_OPENAPI=1`; `pnpm run gen:api`.
- `web vitest tests/audit-actions.test.ts tests/arbitrary-values.test.ts tests/ui-text.test.ts tests/labels.test.ts
  tests/routes.test.ts`: 33/33. `pnpm run typecheck` and ESLint on `labels.ts`: clean.
- Not run: Playwright, e2e scripts, whole-crate and whole-workspace suites (GitHub CI).

## Review follow-up (2026-11-30, Opus review against SEC-184: no blocker, no high)

1. **Audit rows no longer carry a private channel's label** (coordinator's decision; replaces the first bullet of
   *For the security review* above). `channel_space_rule.create|delete` metadata is `{ level, integration_id,
   space_ref, space_kind, effect }`, plus `space_label` only when the kind is `channel` (and `agent_id` at the agent
   level). `13 §5.15` *Audit*, `17` SEC-184 (5), `04 §Audit`, `05`.
2. **Membership questions behind labels are bounded.** At most 8 in flight per reading
   (`CHANNEL_LABEL_CHECKS_IN_FLIGHT`). Because a cap alone would make a silent connector cost one 10 s wait per
   eight entries, the first unanswered question also stops the rest of that reading: their labels stay hidden.
   Answers are reused for 60 s per (integration, space, user), in process per replica (`CHANNEL_LABEL_CHECK_TTL`,
   `channels/label_membership.rs`, at most 10 000 kept; `AppState.channel_labels`). Only answers the platform gave
   are kept. Only labels use it: the create checks and the pickers always ask. A caller whose chat links are all
   gone gets nothing from it; one who swaps one linked account for another, or leaves a channel, may still see its
   label for up to 60 s.
3. **The database ties an agent entry to the agent's workspace:** `agents_id_workspace_uq` and the composite FK
   `channel_space_rules_agent_fk (agent_id, workspace_id)`, cascading, in migration `…000307` (merged nowhere). The
   single-column agent FK is dropped: the scope check sets both columns or neither, so it added nothing. No
   `ON UPDATE` action: moving an agent that has entries to another workspace would be refused. No product code moves
   agents; the `peer_tasks` tests that do (no entries) pass.

**Tests added:** `an_agent_entry_names_the_agents_own_workspace` (aurora-db);
`audit_rows_never_carry_a_private_channels_label`, `a_membership_answer_is_reused_for_the_same_person_only`,
`membership_questions_are_bounded_and_stop_at_a_silent_platform`; the cache's two unit tests. Changed:
`an_entry_takes_its_label_and_kind_from_the_platform_and_is_audited` now expects `space_kind` too.
**Seen failing first:** the database test (the row was accepted) and, on the old code, 4 of 24 in
`channels_space_rules` (the three new ones and the changed one). The cache's unit tests came with the cache.

**Gate:** `test.sh … -p aurora-db channel_space_rules deletion schema_matches_spec schema_6_11 migration_order
gateway_grants instance_integrations own_workspace_access` 25/25; `-p aurora-api channels_space_rules
label_membership space_rules permission_matrix route_inventory openapi peer_tasks channels_mgmt` 187/187;
`-p aurora-core limits audit` 3/3; `cargo fmt --all --check` clean; clippy `-p aurora-api -p aurora-db -p
aurora-core --all-targets -- -D warnings` clean; `scripts/guards/run-all.sh` all passed; `extract-schema.py
--check` up to date. No route or DTO changed, so no OpenAPI or `schema.d.ts` change (the snapshot test passed).
Dry-run merge with local master: clean.

**Left for later:**
- The label rule uses the kind stored when the entry was made (a channel made private later keeps showing its
  label, and its audit rows follow the stored kind); P6-CHL-2 refreshes the kind with `space.info`.

