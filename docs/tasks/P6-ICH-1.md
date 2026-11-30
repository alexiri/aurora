# P6-ICH-1: Instance integrations — the data, the admin routes, routes by scope, served organizations, promote, sealing and the connector contract (phase 6, P6-INSTCHAT, D-532, D-533, C-1215..C-1221, SEC-183)

## Why
Today a chat platform tenant (a Mattermost team) or a tracker server (GitLab, Jira) can be connected by one
organization only (`UNIQUE (connector_id, tenant_ref)` and `channel_integrations.org_id NOT NULL`). At CERN one team and
one server serve everyone, so every other organization is locked out. The owner decided an instance admin connects
them once for every organization (D-532) and accepted every recommendation (D-533). This brief builds the foundation:
the instance scope in the database, the instance admin's routes, which organizations an integration serves, promoting
an organization's integration, where the credentials are sealed, and what connectors receive. P6-ICH-2 then moves the
traffic rules onto `served()`.

Read first:
- `docs/tasks/P6-INSTCHAT.md` (the inventory under *Where the code ties an integration to an organization*), **D-532**,
  **D-533** (all of it);
- `13 §5.14` (all of it), the amended `§2`, `§5.8`, `§6` invariant 7, `§7`; `13 §4.2` (self-contained deprovision ops),
  `§5.8`, `§5.9`, `§5.13` (doorbell, connection-backed presences);
- `API_CONTRACTS` **C-1215..C-1221** and C-33, C-39, C-362, C-711, C-1190;
- `03 §Planned changes` › *Instance integrations*; `04 §Audit` (Channels row), `§Permissions` (the new rows);
- `05` (the new rows after the user-links row); `17` **SEC-183**; `18 §Instance integrations`.

## What you will find (checked 2026-11-30, master c3f3d20c)
- `crates/aurora-db/migrations/20261105000010_channels.sql:31-50`: `channel_integrations` with `org_id NOT NULL`,
  `UNIQUE (connector_id, tenant_ref)`. No child table has its own `org_id`; no RLS, trigger or CHECK involves the org.
- Precedent: `app_instances.org_id` nullable = instance-wide (`20261112000020_app_instances.sql`), read with
  `i.org_id.is_none_or(|o| o == t.org)` (`services/aurora-api/src/domains/connect/service.rs`).
- `crates/aurora-db/src/repo/channel_integrations.rs`: `IntegrationRow.org_id: Uuid`, `insert`/`NewIntegration`,
  `page_for_org`, `complete_validation` (tenant conflict), `active_presences`/`FeedPresence.org_id`.
  `repo/orgs.rs`: `ORG_CASCADE_TABLES` (has `channel_integrations`), `delete_cascade`, `managed_refs`.
- Routes: `services/aurora-api/src/domains/channels/routes.rs`; handlers in `channels/integrations.rs`
  (`create` ~414, `probe` ~322, `patch` ~539, `delete` ~728, `load_admin` ~67 = `c.org(row.org_id).require_admin()`,
  `seal_json`/`open_json`/`discard`, the autolink audit events ~157, ~204), `channels/doorbell.rs` `regenerate`,
  `channels/links.rs` `admin_create`, `admin_delete`, the user-link list.
- Sealing: `connectors/mod.rs` `integration_seal_ctx(id, org_id)`, `presence_seal_ctx`; `aurora-secrets` `SealContext.org_id`
  is a required `Uuid`, part of the associated data and of the HashiCorp path. Instance settings' secrets already use
  the nil UUID (`03 §instance_settings`). `user_tokens/service.rs` `create` seals under `integ.org_id`.
  `secrets_migrate.rs` re-keys integrations, presences and user tokens by `i.org_id`.
- Connector plane: `connectors/plane.rs` `do_config` (~332, opens with `i.org_id`), `do_credentials` (~517);
  `crates/aurora-protocol/src/connector.rs:403` `Integration.org_id: Uuid`; `schemas/connector_config_response.json`.
- Instance admin routes live in `connectors/routes.rs` with the `InstanceAdmin` extractor (`/admin/connectors*`).
- Audit: `audit_log.org_id` is nullable; the instance audit view is `domains/audit/routes.rs` `InstanceAuditEntry`.

## Scope

### 1. Migration and `03` (C-1215)
`20261201000306_instance_integrations.sql` (take the next free number if gone): drop `NOT NULL` on
`channel_integrations.org_id`; add `serves` with its CHECKs; create `channel_integration_orgs` exactly as `03 §Planned
changes` says. Move the rows into the live `§channel_integrations` and a new `§channel_integration_orgs` in `03`.
`crates/aurora-db/tests/it/deletion.rs` gains the new table. `extract-schema --check` passes.

### 2. `served()` and the repo
One function `served(integration, org) -> bool` (and its SQL form for queries) in the channels repo, exactly as `03`
defines it, plus `offered(integration, org)`. `IntegrationRow.org_id: Option<Uuid>`, `serves`. Every repo function in
the inventory that filters by `i.org_id` keeps working for org integrations; where it must also cover instance
integrations (`page_for_org` for C-1220, `active_presences` for the feed) use the predicate. Do not change the traffic
callers (inbox, links, bindings, actions, presences, user tokens): that is P6-ICH-2. Where the compiler forces a change
in them because `org_id` became optional, keep today's behaviour for org integrations and **refuse** for instance ones
(a clear internal error or 422 `integration_not_served`), never a fallback to some organization; P6-ICH-2 replaces
those refusals.

### 3. Admin routes (C-1216, C-1217, C-1219)
`GET/POST /v1/admin/channel-integrations`, `POST …:probe`, `PUT …/{id}/served-orgs`, `POST …/{id}/promote`, all
`InstanceAdmin`, reusing the org create/probe path (C-33 synchronous validation, FIX-300 doorbell). Create's
409 bodies for both scopes (C-1216). `usage` per organization in the list (counts of the organization's agents'
presences, bindings, DM defaults). Served orgs: write the rows (keep switches; delete rows with both flags false);
audit `channel_integration.serve`/`.unserve` in the instance log and each affected organization's; the e-mail to an
organization that lost the offer (use the existing e-mail outbox; one per organization). Promote: re-seal as `13
§5.14` *Promote* (seal new copies before the transaction, swap in it, discard old after commit, discard new on abort;
503 `secret_store_unavailable` leaves everything), the org-admin settings stay in `config`, the former organization
always selected under `selected`; critical audit `channel_integration.promote` in both logs; e-mail the former
organization's owners and admins. If `channel_integration.promote` needs adding to the critical-action list, do it
where `channel_integration.doorbell_rotate` is handled.

### 4. Routes by scope (C-1218) and the organization's view (C-1220, the API half)
`load_admin` becomes scope-aware: org integration → today's rule; instance → `InstanceAdmin`, except `GET`, which an
owner or admin of an **offered** organization may read (C-1220's view). Apply it to GET/PATCH/DELETE, doorbell, and
the user-link routes (org admins of an offered organization list their own members' links only; create and delete 403
`instance_integration`). `GET /v1/orgs/{org}/channel-integrations` adds offered instance integrations with `scope`,
`in_use`, `usage_here`, `editable: false`, no `served_org_ids`. `PUT /v1/orgs/{org}/channel-integrations/{id}/use`
(org owner/admin; 404 unless offered) with its audit. `GET /v1/connector-availability` gains
`instance_integrations` (C-1220). The org route's 409 gains `bound_scope` and `offered`. DELETE of an instance
integration: C-362 unchanged, each op's payload `org_id` = the agent's organization (the presence's agent), seal
contexts as today.

### 5. Sealing
Instance integration credentials and doorbell secret: `SealContext` with `org_id = Uuid::nil()`, same purpose and
owner. One helper decides the organization of a seal context from the integration (`org_id.unwrap_or(nil)`) and is the
only place that does. Presence credentials: seal under the **agent's** organization (`presence_seal_ctx(…,
agent.org_id)`); for org integrations this is the same value as today, so no re-seal and no data migration.
`secrets_migrate.rs` follows the same helpers. User tokens are P6-ICH-2's (they follow the same helper there).

### 6. Connector contract (C-1221)
`aurora-protocol` `Integration` gains `scope: Option<IntegrationScope>` (`#[serde(default, skip_serializing_if)]`);
`do_config` sends the nil UUID and `scope: "instance"` for an instance integration and opens its credentials with the
nil context. Regenerate `schemas/connector_config_response.json`. Conformance (`aurora-connector-sdk` suite and the
fake connector): an instance integration served like an org one (`13 §7`). The Mattermost connector needs no change
(check it deserializes the new field; add one unit test).

### 7. OpenAPI and web types
Regenerate the OpenAPI document and `web/src/lib/api/schema.d.ts`; the minimal web type edits that keep `pnpm
typecheck` green (`org_id` nullable). No UI: P6-ICH-3.

### 8. Operator doc
`docs/operator/plugins-and-connectors.md`: a short section "Connecting a platform for every organization" (Admin ›
Chat platforms, who uses it, promote rather than delete and reconnect, organizations can switch it off).

## Not in this brief
Inbound processing, linking, DM choices, bindings, card clicks, presence attach, user tokens and "not served"
behaviour beyond the config feed (P6-ICH-2); every screen (P6-ICH-3); the end-to-end journey (P6-ICH-4).

## Tests that fail first
`18 §Instance integrations` › **Data**, **Routes**, **Connector contract**, in a new
`services/aurora-api/tests/it/channels_instance.rs`, `crates/aurora-db/tests/` and the conformance suite. In
particular: an org owner gets 403 on every admin route; the 409 body to an org caller names no organization; promote
keeps every row and the old refs no longer open; an unserved organization's presences are absent from
`/v1/connector/config` (SEC-183 (5), the feed half); the nil-org seal context opens only for the instance integration.

## Tests move with the change
The tests that pin the org scope today (`channels_mgmt.rs` `integration_create_requires_org_admin`,
`integration_tenant_conflict_is_409`, the doorbell and user-link tests, `connectors.rs`, `secrets_migrate.rs`,
`deletion.rs`) stay and keep passing for org integrations; JSON pins of `ChannelIntegration` and `tenant_already_bound`
gain the new fields in the same commit (`rg -n 'tenant_already_bound|"org_id"' services/aurora-api/tests`). Never skip,
loosen or delete a test.

## Security review (before merge)
Opus review against SEC-183 (1), (3), (5), (6), (7): one `served()`; no instance integration opened, listed or
changed through an org admin's rights except C-1218's `GET` and the switch; the nil seal context used only for instance
integrations; promote's re-seal ordering; the feed omits unserved organizations' presences.

## Placement
- **First of the four, now** (D-533(l)), size **M–L**. One Sonnet lane (`rust-developer`), worktree `p6-ich-1`.
- **Owns**: the migration and its `03` rows; `crates/aurora-db/src/repo/{channel_integrations.rs, orgs.rs}` (the
  parts above); `services/aurora-api/src/domains/channels/{integrations.rs, doorbell.rs, routes.rs}`, the user-link
  routes in `links.rs` (admin list/create/delete only), `connectors/{mod.rs, plane.rs, routes.rs, readiness.rs}`,
  `secrets_migrate.rs`; `aurora-protocol::connector`, the schema, `aurora-connector-sdk` conformance, the fake
  connector; OpenAPI and `schema.d.ts`; the operator doc; `docs/tests/security-coverage.md` row for SEC-183 (partial).
- P6-ICH-2 and P6-ICH-3 start after it merges, side by side.
- **Lane gates** (D-491): `scripts/dev/test.sh <lane> rust -p aurora-api` filtered to `channels_instance`,
  `channels_mgmt`, `connectors`, `secrets_migrate`, `openapi`; `-p aurora-db` (migration, deletion, schema);
  `-p aurora-protocol`; `-p aurora-connector-sdk`; `-p aurora-connector-mattermost` (deserialization); web vitest for
  touched files and `pnpm typecheck`; `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`;
  `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`. CI is the full gate. Your own test
  Postgres through `test.sh`: never `:55432`, never the `aurora-dev` stack.

## Numbers
D-532, D-533; C-1215..C-1221 (amends C-33, C-39, C-362, C-711, C-1190); SEC-183; migration `20261201000306`.

## Completion report
Built on `alexiri/p6-ich-1` (over `alexiri/p6-instchat`, a283f22a). Scope items 1–8 are done. The Opus security
review is still to come.

**Migration.** `20261201000306_instance_integrations.sql` (the planned number was free). The `serves` value check is
named `channel_integrations_serves_values_check`, because an inline check would have taken the name `03` gives the
scope check, `channel_integrations_serves_check`. `03` has the live rows and `§channel_integration_orgs`.

**`served()`.** `crates/aurora-db/src/repo/channel_integrations.rs`: one implementation, the SQL fragment
`served_sql(alias, org_expr)` over `offered_sql`; the async `served()` / `offered()` run those fragments. The config
feed (`active_presences`, `active_bindings`), the admin-link target (`is_member_of_served_org`) and connector
availability (`instance_offered_to`) use it; the organization list (`page_for_org`) uses `offered_sql`. SQL form:
`(i.org_id = o OR (i.org_id IS NULL AND (i.serves = 'all' OR EXISTS (<selected row>)))) AND (i.org_id IS NOT NULL OR
NOT EXISTS (<switched_off row>))`.

**Seal-context helper.** `domains::connectors::integration_seal_org(org_id: Option<Uuid>)` (`unwrap_or(nil)`), used by
`integration_seal_ctx` (now takes `Option<Uuid>`), promote, the ends of user tokens and `secrets_migrate`. Presence
credentials are sealed under the agent's organization: `PresenceRow`, `OwnedPresence`, `FeedPresence` and
`DeprovisionTarget.org_id` read `agents.org_id` (`DeprovisionTarget.integration_org_id` is new). The feed's wire
`org_id` is the nil UUID by C-1221, which is not a sealing decision.

**Refusing instance integrations until P6-ICH-2** (under `services/aurora-api/src/domains/`; the shared helpers are
`channels::require_org_integration` and `inbox::send::Ctx::org_id`):
- `channels/inbox/message.rs`: the message handler ignores the event (`integration_not_served`); behind it
  `inbox/speaker.rs` (`link_by_verified_email`, `link_by_sso_username`), `message.rs::dm_not_set_up` and
  `commands.rs` (`bind`, `unbind`) read `Ctx::org_id()`.
- `channels/actions.rs::authorize`: the subject's organization never equals a null one, so such a click is refused.
- `channels/links.rs`: `preview`, `confirm`, `agent_choice` (DM default `PUT`), `dm_default_options`.
- `channels/bindings.rs::visible_integration` (so `create` and `my_spaces`).
- `channels/presences.rs`: `integration_for_attach` (attach, probe), `reattach`; `options` lists none.
- `channels/presence_connection.rs`: `connection_usable` (false), `validate_token`.
- `user_tokens/service.rs`: `create`, `grant`; `user_tokens/send.rs`: `standing` (not eligible), the approved send.
- `channels/integrations.rs::view_of`: no `sso_username_seen` on an instance integration.

**Interim effect.** Between this brief and P6-ICH-2, a **promoted** integration carries no inbound messages, and its
connection-backed (tracker) presences are served `needs_attention` / `connection_unavailable`. Do not release
P6-ICH-1 without P6-ICH-2 to an installation that will promote. The operator guide says so.

**Changed in files P6-ICH-2 owns** (rows with a null `org_id` would not decode, or promote could not keep and re-seal
people's tokens): `repo/{channel_presences, user_links, user_tokens, orgs}.rs`; `user_tokens/custody.rs`
(`reseal_token`); `user_tokens/end.rs` (nil-organization discard, instance-log audit). `dedicated_for_org` and
`agent_owned_refs` already go by the agent's organization (the two queries of P6-ICH-2 item 8).

**Left to P6-ICH-2:** `Presence.served`; `scope` and served instance integrations in presence options;
`platforms_for_user`, `channel_ties`, `has_chat_platform`; the presence notice to workspace owners when an
organization stops being served (hook: `channels/instance.rs`, `set_served_orgs` and `set_use`).

**Also touched:** `audit.rs` (`AuditEvent::org_opt`); the `aurora-core` critical set
(`channel_integration.promote`); web labels and `audit-actions.json` for the five new actions (`pnpm typecheck` needed
no other web edit); `permission_matrix.rs` rows for the six new routes; the `channels_mgmt.rs` test world made
`pub(crate)` for `channels_instance.rs`; three existing tests pass `Some(org)` to `integration_seal_ctx`. No test was
skipped or loosened.

**SEC-183, the parts built here** (`api::` = `services/aurora-api/tests/it/channels_instance.rs`):
- (1) `aurora-db/it/instance_integrations.rs::served_and_offered`;
  `api::{an_organizations_rights_read_an_offered_integration_and_change_nothing,
  traffic_routes_refuse_an_instance_integration, the_admin_routes_need_an_instance_admin}`.
- (3) `api::{a_bound_tenant_answers_for_each_scope_and_names_no_organization_to_one,
  an_organization_sees_its_own_members_links_and_changes_none, served_organizations_and_the_organizations_switch,
  connector_availability_names_the_integrations_offered_to_the_caller}`.
- (5), the feed half: `api::the_feed_carries_the_nil_organization_and_omits_unserved_organizations`.
- (6) `api::{an_instance_admin_connects_a_tenant_for_every_organization,
  new_credentials_of_an_instance_integration_stay_under_the_nil_organization,
  a_write_back_keeps_each_credential_under_its_own_organization,
  secrets_migrate_moves_an_instance_integration_and_its_presences,
  promote_keeps_every_row_and_the_old_references_no_longer_open,
  promote_changes_nothing_when_the_secret_store_is_unavailable,
  deleting_an_instance_integration_deprovisions_each_agent_in_its_organization}`.
- (7) `aurora-conformance-connector::s25_an_instance_integration_is_served_like_an_organizations`;
  `aurora-connector-sdk::an_instance_integration_is_served_like_an_organizations`;
  `aurora-connector-mattermost::an_instance_integration_deserializes`.

**Seen failing first.** The `aurora-db` and `aurora-api` tests were run before the implementation and failed to
compile (no `served` / `offered`, no optional seal organization), so that was not a behaviour failure. The API tests
passed on their first full compile, so two guards were then broken on purpose (the feed's `served` filter, and
"offered is read-only"): `the_feed_carries_the_nil_organization_and_omits_unserved_organizations`,
`an_organizations_rights_read_an_offered_integration_and_change_nothing` and
`an_organization_sees_its_own_members_links_and_changes_none` failed, and passed once restored. The contract tests
(`s25`, SDK, Mattermost) were not run before the protocol field existed.

**Contracts.** What differs as built is under *As built (P6-ICH-1)* after C-1222's table in `API_CONTRACTS.md`. The one
to look at: the admin routes are **session only**, like every `/admin` route (this brief says `InstanceAdmin`; the
contract table said "S/K instance admin").

**Gates:**
- `scripts/dev/test.sh p6-ich-1 rust -p aurora-api channels_ channel_ connector secrets_migrate openapi
  permission_matrix user_tokens tenancy audit access_report org_role_admin foundation deletion admin_delete jobs scim
  --no-fail-fast`: 625 run, 623 passed. The 2 failures (`connect::…`) needed the gitignored fixture packages; after
  `scripts/dev/heavy.sh p6-ich-1 bash scripts/fixtures/build.sh`, `scripts/dev/test.sh p6-ich-1 rust -p aurora-api
  a_tls_verification_opt_out a_working_account_is_ok`: 2 passed.
- `scripts/dev/test.sh p6-ich-1 rust --crates aurora-db,aurora-core,aurora-protocol,aurora-connector-sdk,aurora-connector-mattermost,aurora-conformance-connector,aurora-connector-fake --keep-going`:
  88, 107, 45, 12, 127, 32 and 7 passed.
- `scripts/dev/test.sh p6-ich-1 web vitest` on `audit-actions`, `labels`, `audit-sentences`, `audit-view`,
  `channels`, `channels-guided`, `tracker-integration`, `connectors-admin`: 109 passed.
- `pnpm typecheck` clean; `pnpm lint` 0 errors (7 warnings); `schema.d.ts` regenerated with `pnpm gen:api`.
- `cargo fmt --check` clean; `scripts/dev/heavy.sh p6-ich-1 cargo clippy -p aurora-api -p aurora-db -p aurora-core -p
  aurora-protocol -p aurora-connector-sdk -p aurora-connector-mattermost -p aurora-conformance-connector -p
  aurora-connector-gitlab -p aurora-connector-jira -p aurora-connector-fake --all-targets -- -D warnings` clean.
- `python3 scripts/extract-schema.py --check` and `bash scripts/guards/run-all.sh` pass.
- Not run: the GitLab and Jira connector tests (their only change is `scope: None` in test fixtures, which clippy
  compiles), the rest of `aurora-api`, the production web build, Playwright (no screen changed). CI is the full gate.
