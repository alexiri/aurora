# P6-INSTCHAT: Chat platforms and issue trackers connected once, for every organization — **specified — phase 6**

> **Status: specified (2026-11-30).** The owner decided that an instance admin can connect a chat platform for
> every organization (D-532): the existing arrangement would not work, so instance-level
> connectors are enabled. Then (D-533) the owner decided that Q-P6-ICH-12 is done now and accepted all the other
> recommendations. The
> spec is `13 §5.14` (normative; where it and this proposal differ, `13` wins), C-1215..C-1222, SEC-183, migration
> `20261201000306`; briefs P6-ICH-1..4. The questions below are answered as recommended.

## Goal

Today an **integration** (the link to one platform tenant, with its credential and shared bot) belongs to one
organization, and a tenant can be bound to only one integration (`UNIQUE (connector_id, tenant_ref)`,
`crates/aurora-db/migrations/20261105000010_channels.sql:48`; "first org wins", `13 §2`). The tenant is:

| Connector | `tenant_ref` | Effect |
|---|---|---|
| Mattermost | `<server host>/<team_id>` (`20 §credentials.validate`) | one organization per Mattermost **team** |
| GitLab | normalized server URL (`26`) | one organization per GitLab **server** |
| Jira DC | normalized server URL with base path (`27`) | one organization per Jira **server** |

At an installation where one Mattermost team, one GitLab server and one Jira server serve everyone, as at CERN,
only the first organization that connects each one can use it. Every other organization gets 409
`tenant_already_bound` and has no way in: no integration of its own, no way to share the first one, and no
presences for its agents, which need an integration in their own organization.

After this proposal, an **instance admin** connects a tenant once, and every organization the instance admin
chooses uses it: its agents get shared or dedicated presences, its people link their chat accounts, and its owners
bind spaces. Nothing about the person's experience in the chat changes, except that the shared bot can now answer
for the person's agents in every organization they belong to.

## Today (what this builds on)

- **The connector is already instance-level.** An instance admin provisions, approves and (managed connectors)
  configures it with `instance_setup` (`13 §3`, `§3.1`). Only the integration is per organization (`13 §5.8`,
  `POST /v1/orgs/{org}/channel-integrations`, org owners and admins).
- **Where the integration's organization is used** (spec): linking (`13 §5.9`: the confirming person, the
  verified-e-mail and SSO-username auto-links all require an **active member of the integration's org**), the
  shared bot's direct-message choices (`§5.1` step 3, `§5.9`: "the agents of the integration's organization"), the
  "not set up" replies (`§5.1` step 3), the attachment quota (`§5.1` step 9: "the org's"), the deprovision op's
  seal context and failure audit row (`§4.2`), the org-admin settings (`verified_email_autolink`,
  `sso_username_autolink`, `identity_provider`, the doorbell secret), link management (`DELETE /v1/user-links/{id}`
  by org admins), connector availability (`GET /v1/connector-availability`) and the org's Chat platforms page.
- **Where it is not used.** Speaker authorization (`can_use` on the **agent's** workspace, reach grants), clicker
  authorization (`§5.5`, the subject's workspace), thread links, mention anchors, messaging tools' reach filter
  (`§5.10`), presences' attach rule (`§5.7`, the agent's workspace) and approval cards are already per agent or per
  workspace. They need no change.
- **The connector contract carries `org_id`** in the config feed's Integration shape (`13 §4`). The Mattermost
  connector deserializes it as a required `Uuid` (`connectors/mattermost/src/integ.rs:130`) and does not otherwise
  use it.
- **Instance-level precedents.** Instance skill libraries serve every organization, with per-organization state
  (`skill_library_org_state`, P5-SKLIB-2) and a proposed per-organization hide (P6-SKLIB-HIDE). Instance settings'
  secrets are sealed with org = nil UUID (`03 §instance_settings`). App availability is tighten-only below the
  instance (`app_posture`, `07 §App availability`).
- **P6-ORGTREE** keeps channel integrations per organization (`P6-ORGTREE.md`, *Proposed model*). This proposal
  amends that line: an instance integration serves the whole tree.

### Where the code ties an integration to an organization (read 2026-11-30, master c3f3d20c)

The database has no RLS policy, trigger or CHECK tying anything to the integration's organization. The one rule is
`channel_integrations.org_id NOT NULL` (`20261105000010_channels.sql:33`). No child table (`channel_presences`,
`space_bindings`, `dm_defaults`, `user_links`, `link_requests`, `thread_links`, `reach_grants`, `mention_anchors`,
`channel_ops`, `channel_cards`, `user_tokens`) has an `org_id` of its own. Everything else is Rust reading
`integ.org_id`:

| Area | Where (`services/aurora-api/src/domains/` unless noted) | Today |
|---|---|---|
| Repo | `crates/aurora-db/src/repo/channel_integrations.rs` `page_for_org`, `get_owned_presence`, `active_presences` (`FeedPresence.org_id`), `platforms_for_user` (joins `org_members` on `i.org_id`); `channel_presences.rs` `dedicated_for_org`; `user_links.rs`; `user_tokens.rs` `live_ids_for_user_in_org`, `live_ids_for_org`; `orgs.rs` `ORG_CASCADE_TABLES`, `delete_cascade`, `managed_refs`, `agent_owned_refs`; `identities.rs` `active_members_by_username`; `agents.rs` `list_own_in_org` | filter or join by the integration's org |
| Linking | `channels/inbox/speaker.rs` `link_by_verified_email`, `link_by_sso_username`; `channels/links.rs` `admin_create`, `admin_delete`, `preview`, `confirm`, `agent_choice`, `dm_default_options` | member of the integration's org |
| Shared bot | `channels/inbox/message.rs` `dm_not_set_up`; `channels/commands.rs` `bind`, `unbind` (audit org) | the integration's org |
| Card clicks | `channels/actions.rs` `authorize` | **refused unless the subject's workspace is in the integration's org** |
| Bindings | `channels/bindings.rs` `visible_integration`, `my_spaces`, `create` (`integ.org_id != agent.org_id` refused) | same org |
| Presences | `channels/presences.rs` `options`, `integration_for_attach` (same org), `validate_manual` (seal context); `channels/presence_connection.rs` `connection_usable` (**connection's org = integration's org**), `validate_token`, `token_copy_ctx` | same org; sealed under the integration's org |
| User tokens | `user_tokens/service.rs` `create` (`user_org_id = integ.org_id`), `send.rs`, `end.rs` `for_agent` | the integration's org |
| Secrets | `connectors/mod.rs` `integration_seal_ctx`, `presence_seal_ctx`; `channels/integrations.rs` `seal_json`, `open_json`, `discard`; `doorbell.rs`; `connectors/plane.rs` `do_config`, `do_credentials`; `deprovision.rs` (`op_seal_ctx`, payload `org_id`); `connectors/ops.rs` `open_deprovision_copy`; `secrets_migrate.rs` | `SealContext.org_id` is required and part of the associated data (`crates/aurora-secrets/src/store.rs:89`); HashiCorp path `<prefix>/<org_id>/<purpose>/<owner>` |
| Audit | `channels/integrations.rs` create, patch, delete, the auto-link events | the integration's org log (others already use the agent's org) |
| Org delete | `tenancy/service.rs` `delete_org` → `deprovision::prepare(Scope::Org)`, `user_tokens::end::for_org`, `delete_cascade` | deletes the org's integrations |
| Routes | `channels/routes.rs`: integration CRUD, probe, doorbell, user links (`c.org(row.org_id).require_admin()`); `/integrations/{id}/spaces`, `/me/channel-links*`, `/channel-links/*`, `/me/dm-default*` (membership of `integ.org_id`); `connectors/routes.rs` `connector_availability`, `readiness.rs` ("an organization owner connects it") | org admin or member of the integration's org |
| Reports | `access_report.rs` `channel_ties` | by the integration's org |
| Contract | `crates/aurora-protocol/src/connector.rs:403` `Integration.org_id: Uuid` (required; `schemas/connector_config_response.json`); Mattermost stores it, never reads it | — |
| Web | org: `web/src/app/o/[org]/chat-platforms/page.tsx`, `components/channels/*` (`channels-view`, `integration-dialog`, `integration-stepper`, `sso-settings`, `doorbell-dialog`, `tracker-*`, `agent-channels-tab`, `account-channels-view`, `link-confirm-view`; `shared.tsx` maps `tenant_already_bound`); instance: `app/admin/chat-platforms/page.tsx` → `components/connectors/connectors-admin-view.tsx`, `connector-detail.tsx` | — |

Already independent of the integration's organization: inbound routing (by integration), freeze (per agent,
`inbox/message.rs`), the attachment quota (the agent's workspace, `message.rs`), retention (not org-scoped), most
audit rows (the agent's org).

**Precedent in the code:** `app_instances.org_id` is nullable, null meaning instance-wide
(`20261112000020_app_instances.sql`), and its readers check scope with `i.org_id.is_none_or(|o| o == t.org)`
(`connect/service.rs`). This proposal follows it.

Tests that pin the one-organization rule and will change with it: `services/aurora-api/tests/it/channels_mgmt.rs`
(`integration_create_requires_org_admin`, `integration_tenant_conflict_is_409`,
`dm_default_options_lists_usable_agents_of_the_integrations_org`, `dm_default_put_enforces_org_and_can_use_on_the_server`,
`my_chat_platforms_lists_my_organizations_connected_platforms`, the `deprovision_*org*` tests),
`channels_inbox.rs`, `channels_open_spaces.rs`, `channels_cards.rs`, `user_tokens.rs`, `tenancy.rs`,
`channel_presence_connection.rs`, `connectors.rs`, `secrets_migrate.rs`, `org_role_admin.rs`;
`crates/aurora-db/tests/it/deletion.rs` (cascade list); web `channels.test.tsx`, `channels-guided.test.tsx`,
`tracker-integration.test.tsx`, `e2e/fix-127-mattermost.spec.ts`. They are not loosened: each gets its
instance-scope counterpart beside it.

## Proposal

### 1. Two scopes, one tenant bound once

An integration has a **scope**: `org` (today's, unchanged) or `instance`. As with `app_instances`,
`channel_integrations.org_id` becomes nullable and null means instance (no separate scope column; the API shows
`scope`). The uniqueness of
`(connector_id, tenant_ref)` stays: a tenant is bound once, either to one organization or to the instance.
Organizations keep connecting their own tenants (their own Mattermost server, a team nobody else uses) as today
(Q-P6-ICH-8).

- **Create** (instance admins): `POST /v1/admin/channel-integrations`, the same body, guided probe
  (`…:probe`) and validation as the org route, plus `served_orgs` (Q-P6-ICH-2). Credentials are sealed under the
  instance (org = nil UUID, as instance settings' secrets). A tenant already bound to an organization is 409
  `tenant_already_bound` with `bound_scope: "org"` and, for instance admins only, the organization's name and the
  offer to **promote** it (§6).
- **The org route** refuses a tenant bound at the instance with 409 `tenant_already_bound`, `bound_scope:
  "instance"`, and the dashboard says "<Label> is already connected for every organization by your instance
  admins." (or "…for some organizations; ask your instance admins", when this organization is not served).
- **Edit, credentials, doorbell secret, delete**: instance admins only, through the same routes under
  `/v1/admin/…` (or the existing `/v1/channel-integrations/{id}…` routes with the authorization rule "org owner or
  admin for an org integration, instance admin for an instance one"; the spec batch picks one and records it).
  Audit rows of the integration itself go to the instance audit log.
- **Connector contract**: unchanged in shape. For an instance integration the config feed's `org_id` is the nil
  UUID (`crates/aurora-protocol/src/connector.rs` `Integration.org_id` stays a required UUID, so connectors keep
  working) and a new optional field `scope:
  "instance"` is added; connectors must not use `org_id` for anything (it never authorized anything; the
  conformance suite gains a case). This is a widening, not a new contract version.

### 2. Which organizations it serves (Q-P6-ICH-2)

The instance admin chooses **every organization** (the default) or **selected organizations**. An organization's
owners and admins can **turn it off for their organization** ("Use <Label> in <Org>"), tighten-only, like app
availability: they cannot turn on an integration the instance does not serve them. Turning it off, or the instance
admin removing the organization from the list, is **"not served"**:

- that organization's agents' presences on the integration go `needs_attention` with `status_reason:
  "org_not_served"` (kept, not deleted; Q-P6-ICH-10); the config feed omits them, so their bots stop answering;
- their space bindings and DM defaults are ignored (kept), as a frozen agent's are;
- turning it back on restores them; an impact preview lists the agents, bindings and people's DM defaults first.

Data: `channel_integration_orgs (integration_id, org_id, served boolean, set_by, set_at)` for the selected list and
the organization's own switch, or two columns on a per-organization state row in the style of
`skill_library_org_state`. Spec batch's choice.

### 3. Linking people (Q-P6-ICH-3, -4, -11)

A user link (platform user ↔ Aurora user) is per integration, so on an instance integration one link serves the
person in every organization. The rules that today say "an active member of the integration's org" say **"an
active member of an organization the integration serves"**:

- **Sign-in link confirm** (`POST /v1/channel-links/confirm`, `13 §5.9`): the confirming person must be an active
  member of at least one served organization (else 403 `not_org_member`, unchanged code, message "…of an
  organization that uses <Label>").
- **Verified-e-mail and SSO-username auto-links**: the switches and `identity_provider` become **instance admin**
  settings on an instance integration (they extend trust to the platform, which the instance admin chose). The
  candidate is a user who is an active member of a served organization; the SSO-username rule's "exactly one"
  counts over all served organizations' members.
- **Managing links**: on an instance integration, instance admins create and delete links (`method = admin`), and
  each person manages their own under Account. An organization's admins **see** the links of their own members
  (with the method) but cannot delete them: the link serves the person in other organizations too (Q-P6-ICH-11).

### 4. The shared bot across organizations (Q-P6-ICH-5, -6)

- **Direct messages** (`13 §5.1` step 3): the person's **own agents** (D-473) with a shared presence here, from
  **every served organization** the person belongs to. Choices name their workspace as today; when the person's
  choices span more than one organization, they also name the organization: `Name (@handle) · Workspace · Org`
  (picker, `agents`, `use`, the link page's question, `GET /v1/me/dm-default-options`).
- **"Not set up" replies.** The direct-message reply is unchanged ("None of your agents answers direct messages
  here yet…"; "You don't have an agent here yet…" now checks every served organization). The channel reply today
  names "owners of workspaces with shared presences on this integration": on an instance integration that list
  would name people of other organizations to everyone in the channel, so it says instead "This channel isn't set
  up. An owner of an agent's workspace can set it up with `bind`, or from <external_url>." and names nobody
  (Q-P6-ICH-6).
- **Space bindings** are unchanged: one active binding per space (409 `space_already_bound`), created by a
  `can_own` person of the agent's workspace who is in the space (`§5.3`); `bind` by an org admin works for agents
  of **their** organization only. A space bound to another organization's agent is changed by that agent's owners
  (`unbind`, or the dashboard). The 409 may name the bound agent and its workspace (the bot's announcement in the
  space already showed them) but no person.
- **The shared bot's name** is the instance's `agents.default_name` (unchanged).

### 5. What stays per organization, now taken from the agent

Every per-organization rule applied to traffic follows the **agent's** organization, which for an org integration
is the same as today. Freeze, the attachment quota and most audit rows already do. What changes:

- **Card clicks** (`actions.rs` `authorize`): the "subject's workspace is in the integration's organization" check
  becomes "the integration serves the subject's organization". The access law on the subject's workspace is
  unchanged (`13 §5.5`).
- **Bindings and attach** (`bindings.rs` `create`, `presences.rs` `integration_for_attach`, `options`): "same
  organization" becomes "the integration is the agent's organization's, or an instance integration serving it".
- **Connection-backed presences** (trackers, `presence_connection.rs` `connection_usable`): the connection must
  be in the **agent's** organization (today the integration's, which is the same thing for an org integration).
- **Sealing.** An instance integration's own credentials and doorbell secret are sealed with org = nil UUID, as
  instance settings' secrets are (`SealContext.org_id` stays required). A presence's credentials, and the
  deprovision op's copy, are sealed under the **agent's** organization: they belong to the agent and must go when
  its organization is deleted. `secrets_migrate` re-keys by the same rules. A person's user token on an instance
  integration (`user_tokens`, `send_as_me`) is sealed under nil UUID too, since it serves the person in every
  organization (Q-P6-ICH-13).
- **Audit.** The integration's own events (create, edit, credentials, auto-link switches, serve/unserve, promote,
  delete) go to the instance log, and serve/unserve also to the organization's. Everything that names an agent goes
  to the agent's organization's log, as now.
- **Org delete** removes the organization's agents' presences on instance integrations (the existing
  `deprovision::prepare(Scope::Org)` must find them by the agent's organization, not the integration's) and its
  served-organization row; the instance integration stays. User links stay (they belong to the person).
- **Reports** (`access_report.rs` `channel_ties`) and `platforms_for_user` count instance integrations that serve
  the organization.

The spec batch replaces every `integ.org_id` read in the inventory above with the agent's organization or "serves
this organization" as listed here. None may fall back to the integration's `org_id`, which is null.

### 6. Promoting an organization's integration (Q-P6-ICH-7)

An instance admin can **promote** an existing org integration to the instance (`POST
/v1/admin/channel-integrations/{id}:promote { served_orgs }`): the row keeps its id, tenant, credential
(re-sealed under the instance), shared bot, presences, user links, bindings, thread links and DM defaults; its
`org_id` becomes null and the former organization is served. The org-admin settings move to the instance admin
(their current values kept). The former organization's owners are told (e-mail and an attention item); audit
`channel_integration.promote` (critical) in both the instance and the organization's log. There is no demotion
(a deletion and a new org integration do the same, Q-P6-ICH-7).

### 7. Deleting an instance integration

As for an org integration (every presence's `presence.deprovision` op, rows deleted), with an impact preview
across organizations (agents per organization, bindings, links) and an e-mail to the owners of every affected
workspace.

### 8. Dashboard

- **Admin → Chat platforms → <platform>** (`/admin/chat-platforms`): a new **Connected for organizations** section listing the instance integrations of the
  connector (label, served organizations, presences per organization, status), **Connect** (the guided setup of
  `13 §5.8`, plus "Use in: Every organization / Selected organizations"), and per integration: settings
  (auto-link switches with the consequences' texts, now naming "every served organization"), credentials,
  doorbell, served organizations, promote (from a list of org integrations of this connector), delete.
- **Org → Chat platforms** (and the tracker pages): instance integrations serving this organization appear as
  cards "Connected by your instance admins", read-only except the "Use in <Org>" switch (owners and admins), with
  the agents of this organization attached. `GET /v1/connector-availability` reports such a connector as `active`
  with `scope: "instance"`; `can_connect` is false for a tenant bound at the instance.
- **Agent → Chat** (attach), **Account → Chat accounts** (links, DM defaults) and the link page list instance
  integrations like org ones; labels are the integration's `tenant_label`, so a person never sees two cards
  for one team.
- Every screen follows `14 §Visual design`; tests that see the changed labels and routes move in the same commit.

## Security (SEC invariants at spec time)

1. **An instance integration widens nothing between organizations.** No person, owner or admin of organization A
   sees, through it, any agent, workspace, binding, link, presence or member of organization B except: a binding's
   agent and workspace in a space where the bot announced it, and the person's own agents in their own
   organizations. Every list route on an instance integration is filtered by the caller's organizations; instance
   admins see everything.
2. **Speaker and clicker authorization are unchanged** (agent's workspace, reach grants, D-473). A user link never
   grants anything by itself.
3. **Auto-links on an instance integration are instance-admin settings**, audited critical, with the consequence
   text naming every served organization.
4. **Not served means silent**: an unserved organization's presences are omitted from the config feed, so its bots
   and its agents' shared-bot answers stop at the host, not only at the core.
5. **`org_id` in the connector contract authorizes nothing** (conformance case).
6. Opus security review before merge of the Rust parts.

## Rejected

- **Several organizations per tenant** (drop the uniqueness and let each organization connect its own bot to the
  same team): every organization would add its own shared bot to the same team (several "Daneel"s), register
  the same `/aurora` slash command, and need its own admin token from the platform's admins; a person would link
  once per organization. It fixes GitLab and Jira (no shared bot) but makes Mattermost worse.
- **An organization shares its integration with others**: the owning organization's admins would hold the
  credential and the auto-link trust for people of other organizations, and deleting that organization would take
  every other organization's presences with it.
- **Instance-only integrations** (remove the org scope): organizations with their own platforms or servers lose a
  working feature.

## Deliverables of the spec batch (when the owner places it)

- `13 §2`, `§4` (config feed: `scope`, nil `org_id`), `§5.1` (steps 3, 4, 9), `§5.3`, `§5.4`, `§5.8`, `§5.9`, `§6`
  (new invariant), `§7` (conformance case).
- `03`: `channel_integrations.org_id` nullable + CHECK; the served-organizations table; migration numbers.
- `05`: the admin routes, `served_orgs`, `:promote`, the `tenant_already_bound` body (`bound_scope`), the org
  switch route, `connector-availability`'s `scope`, list filtering.
- `14`: Admin → Chat platforms (the new section), the org cards and switch, the labels with organizations.
- `04`: the audit actions (`channel_integration.promote`, `.serve`, `.unserve`) and which log each goes to.
- `15`: operators' note (promote an existing integration rather than delete and reconnect).
- `P6-ORGTREE.md`: the channel-integrations line (an instance integration serves the whole tree).
- `17`: the SEC entry.
- C numbers, SEC number, migration number; FEATURES row; PROGRESS rows for the briefs.

## Proposed briefs

| Brief | Scope | Size | Owner |
|---|---|---|---|
| P6-ICH-1 | Data model, admin routes (create, probe, edit, delete, served organizations, promote), authorization of the integration routes by scope, config feed `scope` + nil `org_id`, conformance case | M | Rust |
| P6-ICH-2 | Every `org_id` use in inbound processing, linking, DM choices, bindings, quotas, audit and deprovision ops moved to the agent's or the served organizations' (§3–§5); "not served" (§2); list filtering (SEC 1) | M–L | Rust |
| P6-ICH-3 | Dashboard: Admin → Chat platforms, promote, served organizations; org cards and switch; labels with organizations | M | Next.js |
| P6-ICH-4 | End-to-end: one Mattermost team and one GitLab server connected at the instance, agents of two organizations on each (fake connector in CI; the real check on a throwaway cluster) | S | tests |

P6-ICH-1 before -2; -3 after -1's routes; -4 last. Security review (Opus) of -1 and -2 before merge.

## Questions for the owner (all answered 2026-11-30: D-533, every recommendation accepted; Q-P6-ICH-12 is done now)

- **Q-P6-ICH-1 — Model.** One table, `org_id` null for an instance integration, a tenant bound once (instance or
  one organization). *Recommendation: yes* (the alternatives are under Rejected).
- **Q-P6-ICH-2 — Which organizations.** The instance admin chooses every organization (default) or selected ones,
  and an organization's owners and admins can turn it off for their organization (tighten-only). *Recommendation:
  yes.* (Alternative: no organization switch, the instance admin decides alone.)
- **Q-P6-ICH-3 — Auto-link settings.** On an instance integration the verified-e-mail and SSO-username switches
  belong to instance admins, and the candidate must be an active member of a served organization.
  *Recommendation: yes.*
- **Q-P6-ICH-4 — Who may confirm a sign-in link.** An active member of any served organization.
  *Recommendation: yes.*
- **Q-P6-ICH-5 — One bot for all of a person's agents.** The shared bot offers the person's own agents from every
  served organization they belong to, naming the organization when there is more than one. *Recommendation: yes.*
  (Alternative: the person chooses one organization per integration first.)
- **Q-P6-ICH-6 — The channel's "not set up" reply** names nobody on an instance integration (it would list owners
  of other organizations to the whole channel). *Recommendation: yes.*
- **Q-P6-ICH-7 — Promote.** Instance admins can turn an existing org integration into an instance one, keeping
  everything; no demotion. *Recommendation: yes* (CERN's Mattermost team is probably already connected to one
  organization).
- **Q-P6-ICH-8 — Organizations keep their own integrations** for tenants nobody bound. *Recommendation: yes*, no
  new instance switch to forbid it.
- **Q-P6-ICH-9 — Issue trackers too.** GitLab and Jira integrations get the instance scope by the same rules (they
  have no shared bot, so §4 does not apply to them). *Recommendation: yes*; the same lockout applies to them today.
- **Q-P6-ICH-10 — Not served.** An organization that is not served (switched off or removed) keeps its agents'
  presences, bindings and DM defaults, inactive, and gets them back when served again. *Recommendation: yes*
  (alternative: detach them, which deprovisions dedicated bots).
- **Q-P6-ICH-11 — Link management.** On an instance integration, organization admins see their members' links but
  only instance admins (and the person) delete them. *Recommendation: yes.*
- **Q-P6-ICH-12 — When.** Phase 6, specified and built next, ahead of the waiting phase-6 proposals (P6-WARMPOOL,
  P6-CLAUDESUB, …), because it blocks the second organization at CERN. *Recommendation: yes; your call on the
  order.*
- **Q-P6-ICH-13 — A person's user token on an instance integration** (`send_as_me`, `13 §5.11`) is one token for
  the person in every organization, sealed at instance scope, and the person chooses which of their agents may use
  it as today. *Recommendation: yes.* (Alternative: one token per organization, which means the person pastes the
  same platform token several times.)
