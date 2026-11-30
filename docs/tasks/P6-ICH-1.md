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
(lane: the migration number as placed; where `served()` lives and its SQL form; the seal-context helper; the callers
that now refuse instance integrations pending P6-ICH-2 (list them, file:function); the test names proving SEC-183's
parts above; anything in C-1215..C-1221 that differs as built, amended in place under "As built".)
