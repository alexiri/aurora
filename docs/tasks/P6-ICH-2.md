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
Built on `alexiri/p6-ich-2`, over `alexiri/p6-ich-1`, with its follow-up `f30a83bb` (F5) merged in. Scope items 1–9 are
done, with the P6-ICH-1 review's F1–F4 and the two write-back checks the coordinator added. The Opus security review is
still to come.

### `rg` of Scope item 1
`rg -n 'integ\.org_id|integration\.org_id|i\.org_id' services/aurora-api/src crates/aurora-db/src`. No path under
`domains/channels`, `domains/user_tokens`, `people`, `me`, `access_report.rs` or `app_setup_requests` matches. What is
left:

| Where | Why it stays |
|---|---|
| `connectors/plane.rs` (4 lines) | the config feed: the integration's seal context and C-1221's wire `org_id` / `scope` (P6-ICH-1) |
| `secrets_migrate.rs` (user tokens) | the seal context of a token |
| `repo/channel_integrations.rs` (2) | `instance_offered_to` and `page_for_org`: P6-ICH-1's offered/listing helpers |
| `repo/channel_presences.rs` (`integration_org_id`) | the seal context of the integration's credentials in a deprovision |
| `repo/user_links.rs` (`UserLinkRow.org_id`) | the org routes' authorization of a link delete, and the link's audit log |
| `repo/user_tokens.rs` lines 33, 357, 406 | a token's and an ended token's seal organization, and the log of the token's own audit rows |
| `repo/user_tokens.rs` `live_ids_for_org` | unchanged, as Scope item 7 says: tokens on the organization's **own** integrations end with it |
| `repo/user_tokens.rs` `live_ids_for_user_in_org` | the same rule for a SCIM deprovisioning: one organization does not end a token that serves others (its use for that organization's agents already fails the access law) |
| `repo/{app_instances,invitations,usage}.rs`, `apps/setup.rs`, `connect/service.rs`, `oauth_clients/service.rs` | other tables aliased `i` (app instances, invitations) |

`require_org_integration`, `send::Ctx::org_id()` and `agents::list_own_in_org` are gone. Two named accessors replace
the remaining reads that are not decisions: `IntegrationRow::is_instance()` and `owner_org()` (the log of the
integration's own audit rows and the wire `org_id`; its doc says it never decides who may use an integration).

### SEC-183 (1)–(5)
(`t::` = `services/aurora-api/tests/it/channels_instance_traffic.rs`, a submodule `traffic` of `channels_instance`.)
- **(1)** one predicate: the `rg` above; `served_sql` is the only implementation (feed, presence rows, inbound
  routing, choices, bindings, links, reports, queued ops). `t::reports_count_the_instance_integrations_that_serve`,
  `t::each_organizations_agents_attach_bind_and_answer`,
  `t::attach_bindings_and_dm_default_of_an_unserved_organization_are_422`.
- **(2)** `t::a_card_click_needs_the_access_law_and_a_served_organization` (A's linked member refused on B's approval;
  B's approver refused while B is not served; the typed code too).
- **(3)** `t::an_organizations_owner_reads_nothing_of_another_organization` (presences, bindings, options, usage),
  `t::a_pending_or_suspended_members_link_is_not_listed_to_the_organization` (with P6-ICH-1's
  `an_organization_sees_its_own_members_links_and_changes_none`),
  `t::choices_name_the_organization_only_when_they_span_several` (B's member gets only B's agents, no organization),
  `t::an_organization_admin_binds_only_its_own_organizations_agents`,
  `t::the_not_set_up_replies_name_nobody_of_another_organization`,
  `t::an_unserved_binding_routes_nothing_blocks_nobody_and_is_replaced` (the removed binding's audit row names nobody),
  `t::the_owners_of_affected_workspaces_are_told_when_an_organization_stops_being_served`.
- **(4)** `t::auto_links_count_members_of_served_organizations_only`,
  `t::the_sign_in_link_needs_a_member_of_a_served_organization`.
- **(5)** `t::an_unserved_agent_gets_no_turn_and_one_line_per_interval`, `t::every_inbound_event_kind_follows_served`,
  `t::queued_posts_of_an_unserved_agent_are_dropped`,
  `t::an_unserved_agent_is_left_out_of_its_home_and_tools_and_its_views_say_so`;
  `channel_presence_connection::{an_unserved_presences_connection_takes_no_write_back,
  a_report_about_an_unserved_presence_is_not_found}`.

### P6-ICH-1 review findings
- **F1** (commands): `bind`, `use`, `approve`/`deny` and `agents` follow `served()`; a binding, the unserved one it
  replaces and their audit rows are one transaction (`bindings::bind_space`, also used by the dashboard and the
  `binding.choose` card). `t::bind_and_use_leave_nothing_behind_for_an_unserved_organization`,
  `t::a_binding_from_chat_is_not_kept_without_its_audit_row` (an org integration),
  `t::a_card_click_needs_the_access_law_and_a_served_organization`.
- **F2** (`bot.added`): `t::the_not_set_up_replies_name_nobody_of_another_organization`,
  `t::every_inbound_event_kind_follows_served`. `setup_owners` also takes the organizations to name and skips unserved
  agents.
- **F3** (token added across a promote): the insert's transaction share-locks the integration row and re-reads its
  owner. `t::a_token_added_across_a_promote_is_refused_and_discarded` (it answered 201 before).
- **F4** (links of inactive members): `t::a_pending_or_suspended_members_link_is_not_listed_to_the_organization`.
- The per-event-kind test the review asked for: `t::every_inbound_event_kind_follows_served` (`message.posted`,
  `item.addressed`, `command.invoked`, `action.invoked`, `bot.added`, `bot.removed`, `presence.removed`; its
  `action.invoked` step only shows a refusal, the served rule for clicks is in the card test).

### The "not served" line's rate limiter
`freeze::service::should_reply(SilentLine::NotServed, …)`: the frozen line's in-process limiter, once per
(integration, space, thread, person) per `FREEZE_REPLY_INTERVAL` and per replica, keyed apart from the paused line.

### As built
C-1222 and the other contract differences are under **As built (P6-ICH-2)** in `API_CONTRACTS.md`; behaviour under
**As built (P6-ICH-2)** at the end of `13 §5.14` (the coordinator's answers: the default that is not served, nothing
goes out either, the owners' notice with `credential_dead`'s promised notice still unbuilt, the write-backs).

One consequence of "dropped, never retried": an approval card queued (or posted by the fan-out) while the agent's
organization is not served is not posted again after it is served again. The approval stays pending and is decided in
the dashboard or, where it has a card already, there.

**Outside the brief's "Owns"** (needed for the rules above): `channels/{mirror, narration, messaging, integrations,
instance}.rs`, `freeze/service.rs`, `connectors/{ops, presence_token}.rs`, `user_tokens/events.rs`, `aurora-db`
`repo/{channel_ops, channel_integrations, space_bindings, app_setup_requests, hosted}.rs`. No web source was edited;
only the generated `openapi.json` and `schema.d.ts`.

**Tests that existed.** One P6-ICH-1 test pinned the interim refusal and now proves the same refusals for an
organization that is not served:
`traffic_routes_refuse_an_instance_integration_that_does_not_serve_the_organization` (the DM-default options answer is
now 403 `not_org_member`). Nothing was skipped or loosened. No file was rewritten with a script; `cargo fmt` only.

**Seen failing first.** The new tests, before the implementation: 23 of 41 failed. Many failed only because attaching
to an instance integration was still refused; F1's audit test, F3 and F4 failed on the behaviour itself, as did later
the two write-back tests. So afterwards four guards were disabled at once (the inbound `served()` re-check, the
nameless `bot.added` reply, the card click's `served()` check, dropping queued ops): 5 of the 22 traffic tests failed
(`the_not_set_up…`, `queued_posts…`, `a_card_click…`, `every_inbound…`, `an_unserved_agent_gets_no_turn…`) and the
code was restored from the last commit.

**Gates:**
- `scripts/dev/test.sh p6-ich-2 rust -p aurora-api channels_ channel_ user_tokens tenancy org_role_admin openapi
  --no-fail-fast` (the final code): 355 run, 355 passed.
- `scripts/dev/test.sh p6-ich-2 rust -p aurora-api channels_ channel_ user_tokens tenancy org_role_admin openapi
  narration connector freeze access_report app_setup secrets_migrate permission_matrix scim deletion admin_delete audit
  foundation jobs picker_fallback agent_text cards turn_context messaging me_ evals_refusal peer outgoing
  --no-fail-fast`: 965 run, 960 passed. The 5 failures were 3 `connect::…` tests that need the gitignored fixture
  packages and 2 checks of mine that matched a short handle inside random ids. After
  `scripts/dev/heavy.sh p6-ich-2 bash scripts/fixtures/build.sh` and the two assertions fixed:
  `scripts/dev/test.sh p6-ich-2 rust -p aurora-api connect:: channels_instance channel_presence_connection
  --no-fail-fast`: 155 run, 155 passed. After this wider run only a type was named in `channels/instance.rs` (clippy);
  the first command above ran after it.
- `scripts/dev/test.sh p6-ich-2 rust -p aurora-db --no-fail-fast`: 88 run, 88 passed.
- `scripts/dev/heavy.sh p6-ich-2 cargo clippy -p aurora-api -p aurora-db --all-targets -- -D warnings`: clean.
- `UPDATE_OPENAPI=1 scripts/dev/test.sh p6-ich-2 rust -p aurora-api openapi_matches_checked_in`, then `pnpm gen:api`
  (through `heavy.sh`); `pnpm typecheck`: clean, with no web source change.
- `cargo fmt --check`, `python3 scripts/extract-schema.py --check` and `bash scripts/guards/run-all.sh`: pass. No
  migration.
- Not run: the rest of `aurora-api`, the other crates (none changed), web tests, lint and build, Playwright. CI is the
  full gate.

## Follow-up: the P6-ICH-2 security review (R1–R7)
The Opus review of `244d8b80` found no blocker and confirmed F1–F4. (`t::` as above.)

- **R1** (ops of a deleted agent or organization went out). One predicate, "speaks for an agent that is gone or not
  served" (`unreachable_speaker_sql`, a `NOT EXISTS`, so a missing agent counts), only for ops that name an agent.
  `drop_unserved` runs it at the switch, the served-set change and the deletion of an agent, a workspace or an
  organization, in their transactions. `t::deleting_an_agent_drops_what_it_had_queued_on_a_shared_connection`,
  `t::deleting_an_organization_drops_what_its_agents_had_queued_on_a_shared_connection`.
- **R2** (receipts never dropped): the receipt is sent through `ctx.clone().speaking_for(agent)`.
  `t::a_receipt_not_yet_delivered_is_dropped_when_the_organization_stops_being_served` (reaction, status,
  placeholder). The mirror still cancels a finished turn's pending receipt itself, as before.
- **R3** (the requester's peer-card buttons): both call `require_served` before the token is consumed.
  `t::ask_an_approver_and_cancel_the_task_need_a_served_organization`.
- **R4**: the claim's CTE evaluates the same predicate, and its one `UPDATE` settles such an op instead of claiming it
  (`Claimed::not_served`); the separate pass before each claim is gone. A batch that was all settled claims again at
  once. `t::a_claim_never_hands_out_an_op_of_an_agent_that_is_gone_or_unserved` (an agent row deleted and a switch
  written directly, so no platform pass runs).
- **R5** (the line through a bot the connector no longer has): the shared bot posts it, else it is skipped with
  `{"result":"not_served","line":"no_shared_bot"}`. `t::the_line_of_an_unserved_dedicated_bot_needs_the_shared_bot`;
  `t::every_inbound_event_kind_follows_served` now claims the line and checks its sender. The shared bot is not
  necessarily a member of the dedicated bot's direct conversation, so the platform may refuse that one post.
- **R6**: the access report lists ties on **offered** integrations; a switched-off one carries `served: false`
  (C-1163 amended). `t::reports_count_the_instance_integrations_that_serve`. The report is a CLI command, so OpenAPI
  and `schema.d.ts` do not change.
- **R7**: `for_org_agents` takes only grants of tokens that are not revoked, so after `for_org` it writes only for
  tokens that outlive the organization. `t::deleting_an_organization_writes_each_ended_grant_once`.
- **Test gaps**: a pending member's link in
  `t::a_pending_or_suspended_members_link_is_not_listed_to_the_organization`;
  `t::an_organization_admins_implicit_role_cannot_bind_its_agent`. Both pass on the code as it was: `can_own` rests
  on access in the person's own right (D-477), and F4's fix already required `active`.

**Seen failing first:** before the fixes, 8 of 52 `channels_instance` tests failed, each on its finding (R1 ×3
including the claim-only one, R2, R3, R5, R6, R7); the delivery assertion added to the per-event test then failed on
the dedicated bot's sender. No web file was touched.

**Gates** (on the committed code):
- `scripts/dev/test.sh p6-ich-2 rust -p aurora-api channels_ channel_ user_tokens tenancy org_role_admin openapi
  narration connector access_report deletion admin_delete jobs agents peer_task send_as_me turn_context messaging
  freeze --no-fail-fast`: 596 run, 596 passed (`openapi_matches_checked_in` among them: no OpenAPI change). The run
  before it had 3 failures, all in the new tests: their helper counted the finished turn's placeholder, which the
  mirror had cancelled itself.
- `scripts/dev/test.sh p6-ich-2 rust -p aurora-db --no-fail-fast`: 88 run, 88 passed.
- `scripts/dev/heavy.sh p6-ich-2 cargo clippy -p aurora-api -p aurora-db --all-targets -- -D warnings`: clean.
- `cargo fmt --check`, `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`: pass.
