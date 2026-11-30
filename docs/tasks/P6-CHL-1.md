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
- **Instance admins**, and owners/admins of the integration's own organization (org integration): every space in the
  bot's `spaces.list`.
- **Anyone else** who may edit rules at some level for this integration: the `channel` spaces, plus the `private`
  ones their linked account is a member of (`space.members`, as `my_spaces` does).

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
    - an instance admin (all spaces);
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
- the picker's two views;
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
