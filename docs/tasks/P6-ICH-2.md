# P6-ICH-2: Instance integrations — traffic, linking, the shared bot across organizations and "not served" (phase 6, P6-INSTCHAT, D-532, D-533, C-1218, C-1220, C-1222, SEC-183)

## Why
P6-ICH-1 built instance integrations (an integration with `org_id` null that serves every organization or selected
ones), `served()`, the admin routes and the config feed. Every rule that decides something about people and agents on
an integration still reads the integration's organization, and P6-ICH-1 made those paths refuse instance integrations.
This brief moves each of them onto the **agent's** organization or `served()`, as `13 §5.14` says, so two
organizations share one Mattermost team, GitLab or Jira server without seeing each other.

Read first:
- `docs/tasks/P6-INSTCHAT.md` (the inventory table), **D-533** (all of it), P6-ICH-1's completion report (the list of
  callers that refuse instance integrations: that list is your starting point);
- `13 §5.14` (all of it), `§5.1` (steps 2a, 3, 4, 5, 9), `§5.3`, `§5.4`, `§5.5`, `§5.7`, `§5.9`, `§5.10`, `§5.11`,
  `§5.13` (connection-backed presences), `§6` invariant 7;
- `API_CONTRACTS` C-1218, C-1220, **C-1222**, C-39, C-1147, C-1157, C-1182..C-1185;
- `17` **SEC-183**; `18 §Instance integrations` › **Traffic**, **Not served**, **Linking**.

## What you will find (checked 2026-11-30; re-check after P6-ICH-1)
All under `services/aurora-api/src/domains/` unless noted:
- Linking: `channels/inbox/speaker.rs` `link_by_verified_email` (`authz::org_membership(…, ctx.integ.org_id)`),
  `link_by_sso_username` (members by username in `integ.org_id`; audit there); `channels/links.rs` `preview`, `confirm`
  (`c.org(integ.org_id)`), `agent_choice`, `dm_default_options` (`list_own_in_org`); `crates/aurora-db/src/repo/
  identities.rs` `active_members_by_username`, `any_member_username`; `repo/agents.rs` `list_own_in_org`.
- Shared bot: `channels/inbox/message.rs` target resolution and `dm_not_set_up`; `channels/commands.rs` `bind`,
  `unbind`, `agents`, `use`; the `binding.choose` and `dm_default.choose` cards.
- Card clicks: `channels/actions.rs` `authorize` (~246) refuses unless the subject's workspace's org = `integ.org_id`.
- Bindings: `channels/bindings.rs` `visible_integration`, `my_spaces` (`owns_any_workspace(…, integ.org_id)`), `create`
  (`integ.org_id != agent.org_id` refused).
- Presences: `channels/presences.rs` `options`, `integration_for_attach`, `validate_manual`, the seal/discard calls and
  the audit org; `channels/presence_connection.rs` `connection_usable` (connection org = integration org),
  `validate_token`, `token_copy_ctx`.
- User tokens: `user_tokens/service.rs` `create` (`user_org_id = integ.org_id`), `send.rs`, `end.rs` `for_agent`;
  `repo/user_tokens.rs` `live_ids_for_user_in_org`, `live_ids_for_org`.
- Deprovision and org delete: `channels/deprovision.rs` (`Scope::Org` → `repo/channel_presences.rs`
  `dedicated_for_org`, by `i.org_id`), `tenancy/service.rs` `delete_org`, `repo/orgs.rs` `agent_owned_refs`.
- Elsewhere: `people/turn_context.rs`, `me/routes.rs` + `repo/channel_integrations.rs` `platforms_for_user`,
  `access_report.rs` `channel_ties`, `app_setup_requests.rs` `has_chat_platform`.
- Already the agent's: freeze (`message.rs` ~214), the attachment quota (`message.rs` ~1153), most audit rows.

## Scope
1. **Every `integ.org_id` read** in the list above becomes the agent's organization, the subject's organization, or a
   `served()` check, as `13 §5.14` says per rule. When you are done, `rg -n 'integ\.org_id|integration\.org_id|i\.org_id'
   services/aurora-api/src crates/aurora-db/src` returns only P6-ICH-1's helpers (seal context, `served()`, the org
   routes' authorization). List any other survivor in the completion report with its reason.
2. **Linking** (`13 §5.14` *Linking*): "active member of a served organization" for preview, confirm, the admin link
   target and both auto-links (the SSO "exactly one" over served organizations' members); the settings' "No member…"
   wording.
3. **The shared bot** (*The shared bot across organizations*): own agents across served organizations; ` · Org` when
   choices span organizations (picker, `agents`, `use`, the link page's question via `dm_default_options` with
   `org_name`, C-1222); the DM "none" reply over served organizations naming the owners of the person's own served
   organizations; the channel "not set up" reply naming nobody on an instance integration; `binding.choose` over served
   organizations; `bind` by an admin limited to the admin's organization's agents.
4. **Card clicks, bindings, attach, DM default PUT**: `served()` for the subject's / agent's organization; 422
   `integration_not_served` where C-1222 says.
5. **Not served** (*Not served*): inbound re-checks `served()` for the resolved agent before anything reaches it (the
   config feed may be stale): the rate-limited line "<Agent> can't answer here any more." (reuse the frozen-line rate
   limiter with its own text), no turn; an unserved DM default ignored; an unserved binding routes nothing, does not
   block `bind`/`create`, and is removed when another agent is bound there (`space_binding.delete`, `reason:
   "replaced_not_served"`); `Presence.served` in presence views; the agent's home "where you talk" fragment and
   messaging tools leave the integration out; the presence notice to the affected workspaces' owners when an
   organization stops being served (hook into P6-ICH-1's served-orgs and switch writes).
6. **Connection-backed presences**: the connection must be in the agent's organization.
7. **User tokens** (D-533(m)): on an instance integration sealed under the nil organization through P6-ICH-1's helper;
   `user_org_id` in op payloads = the nil UUID for an instance integration, the integration's organization for an
   org one; `end::for_org` ends only tokens on the organization's own integrations (unchanged); grants to agents
   (`user_token_agents`) keep working for agents of any served organization.
8. **Org delete**: `Scope::Org` finds dedicated presences by the **agent's** organization, so the organization's agents'
   bots on instance integrations are deprovisioned too; `agent_owned_refs` likewise. Instance integrations and user
   links stay.
9. **Reports**: `channel_ties`, `platforms_for_user`, `has_chat_platform` count served instance integrations.

## Not in this brief
Admin routes, sealing helpers, the feed, the migration (P6-ICH-1); screens (P6-ICH-3).

## Tests that fail first
`18 §Instance integrations` › **Traffic**, **Not served**, **Linking** in `channels_instance.rs` with two
organizations on one instance integration and the fake connector. The SEC-183 (1)–(5) proofs: B's owner cannot read A's
presences, bindings, usage or members' links; B's member's picker shows only B's own agents and no organization; A's
admin `bind` cannot bind B's agent; B's approval card refused to a linked A member without access; an event resolving
to an unserved agent creates no turn even with a stale feed; an unserved organization's member is never auto-linked;
the "not set up" channel reply names nobody.

## Tests move with the change
`channels_inbox.rs`, `channels_cards.rs`, `channels_open_spaces.rs`, `channels_mgmt.rs` (DM default options and PUT,
bindings, deprovision on org delete, my chat platforms), `user_tokens.rs`, `tenancy.rs`, `channel_presence_connection.rs`,
`org_role_admin.rs`: keep passing for org integrations; JSON pins gain `org_name`, `served`. Never skip, loosen or
delete a test.

## Security review (before merge)
Opus review against SEC-183 (1)–(5): the `rg` of item 1; each list filtered to the caller; inbound re-check of
`served()`; no person or agent of another organization named anywhere a member can read.

## Placement
- After P6-ICH-1 merges, **beside P6-ICH-3** (no shared files: this lane is Rust only). Size **M–L**, one Sonnet lane
  (`rust-developer`), worktree `p6-ich-2`.
- **Owns**: `services/aurora-api/src/domains/channels/{inbox/**, commands.rs, actions.rs, bindings.rs, presences.rs,
  presence_connection.rs, links.rs (except the admin routes), deprovision.rs, cards}`, `user_tokens/**`,
  `people/turn_context.rs`, `me/routes.rs`, `access_report.rs`, `app_setup_requests.rs`, `tenancy/service.rs`
  (`delete_org` only); `crates/aurora-db/src/repo/{channel_presences.rs, user_links.rs, user_tokens.rs, identities.rs,
  agents.rs (list_own_in_org), orgs.rs (agent_owned_refs)}`; OpenAPI/`schema.d.ts` regeneration for C-1222's fields.
- **Lane gates** (D-491): `scripts/dev/test.sh <lane> rust -p aurora-api` filtered to `channels_instance`,
  `channels_inbox`, `channels_cards`, `channels_open_spaces`, `channels_mgmt`, `user_tokens`, `tenancy`,
  `channel_presence_connection`, `org_role_admin`, `openapi`; `-p aurora-db` for the repo tests; `cargo fmt --check` and
  crate clippy through `scripts/dev/heavy.sh`; `bash scripts/guards/run-all.sh`. CI is the full gate. Own test
  Postgres through `test.sh`; never `:55432` or the `aurora-dev` stack.

## Numbers
D-533; C-1218, C-1220, C-1222; SEC-183.

## Completion report
(lane: the `rg` result and any survivor with its reason; the test names proving SEC-183 (1)–(5); the "not served" line's
rate limiter; anything in C-1222 that differs as built, amended in place under "As built".)
