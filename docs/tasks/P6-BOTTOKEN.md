# P6-BOTTOKEN: give an agent an existing Mattermost bot by pasting its token (phase 6; owner 2026-12-01; D-541, C-1233, SEC-185, migration `20261201000308`)

## Why
Requested by the owner, 2026-12-01: a way to give an agent its own Mattermost token, so that it can chat without
reusing the shared bot (this had been understood to be possible already). The "pasting an existing bot token" feature
is scheduled for implementation now.

Today an agent's own Mattermost bot (a **dedicated** presence, `13 §5.7`) is always **created** by Aurora:
`presence.provision` calls `POST /api/v4/bots`, adds the bot to the team and mints its token with the connection's
**system-admin token** (`20 §Operations`). Without that admin token the connector narrows `presence_dedicated` off
(`20` capabilities), and only the shared bot is offered. There is no way to use a bot someone already made: the
Mattermost manifest declares `presence_setup: {"dedicated": {"fields": []}}` (`connectors/mattermost/src/connector.rs`
~655). The core already supports pasted presence fields for platforms without provisioning: `presences.rs`
`validate_manual` (~695) runs a correlated `credentials.validate`, checks the tenant, seals the fields under the
agent's organization and scrubs the op payload.

## Decisions (D-541; the owner's request, choices by the coordinator, nothing widened)
1. **Two ways to an own bot.** On a connection that offers them, a workspace's own-right owner (`can_own`, the
   existing dedicated rule) chooses either:
   - **Create a bot for this agent**: as today, and only where the connection has a Mattermost admin token;
   - **Use an existing bot**: paste that bot's access token. This works **without** an admin token.
2. **(Amended by D-542.) A bot or a service account, with no admin rights, in this team.** At CERN an agent's
   identity is usually a service account: a regular Mattermost user that Mattermost can't tell apart from a person.
   - **Accepted:**
     - a Mattermost bot account (`is_bot`);
     - **or** a regular account that **no Aurora person has linked as their own chat account** on that connection
       (`user_links`, any organization), that **is not the pasting person's own account**, and that the owner
       **confirms is a service account** in the dialog.
   - The confirmation is a checkbox, "This is a service account, not a person's account": `service_account: true` in
     the attach body. It is required for a regular account; 422 `attestation_required`.
   - Refusals, each naming nobody:
     - a linked account: 422 `linked_person_account` ("This account is linked to a person in Aurora. Use a service
       account or a bot.");
     - roles including `system_admin`: 422 `account_too_powerful` (least privilege);
     - an account outside the team: 422 `account_not_in_team` ("Add the account to <team> first.").
   - **While an account backs an agent's presence, nobody can link it as their own chat account.** The sign-in link's
     confirm and both auto-links (verified e-mail, SSO username) refuse it, saying it belongs to an agent and naming
     nobody. The core's echo guard already treats a presence's account as this integration's own (check it does for a
     regular account too).
   - The presence reads "Own account @x · service account" (regular) or "Own bot @x · existing bot" (bot);
     `Presence.account_kind: "bot" | "service_account"`.
   - The refusal codes `not_a_bot` and `bot_too_powerful`/`bot_not_in_team` from the first draft become
     `account_too_powerful`/`account_not_in_team`; `not_a_bot` is gone.
   - Speaking as a **person** stays `send_as_me` (`13 §5.11`), with its own approvals.
3. **One agent per bot.** A bot already used by another presence on the connection, or the connection's shared bot,
   is refused (409). The answer never names another agent, workspace or organization ("This bot already answers for
   another agent."). The existing unique `(integration_id, platform_user_ref)` backs it.
4. **Aurora doesn't own a pasted bot.**
   - Detaching drops the stored token and stops using the bot. It doesn't disable the bot or revoke its tokens.
   - Renames and avatar changes of the agent don't touch the bot's profile.
   - The presence records `origin: pasted` (`created` for Aurora's own).
5. **Replace token.** An own-right owner can paste a new token for the same bot (same `platform_user_ref`, else 422
   `different_bot`), for example after rotating it in Mattermost. A presence whose token died (`credential_dead`)
   offers it alongside Re-attach and Detach.
6. **Everything else is the dedicated presence as it is:** the channel rules (`13 §5.15`), reach, linking, the
   connector's one WebSocket per bot token, sealing under the agent's organization, and the token never shown again.

## Contract (C-1233; write it into `API_CONTRACTS` under "P6-BOTTOKEN", plus `13 §4`/`§5.7`, `20`, `05`, `03`)
- **New capability `presence_provision`** (bool): the connector can create a dedicated account itself.
  - Absent from a manifest, it equals `presence_dedicated`, so other connectors keep today's behaviour.
  - Mattermost declares it. At `credentials.validate` it narrows **`presence_provision`** off without an admin token,
    no longer `presence_dedicated`.
  - `ephemeral` still needs the admin token, as before.
- **Manifest:** `presence_setup.dedicated` gains `fields_optional: true`. Mattermost declares `fields: [{ name:
  "bot_token", type: "secret", label: "Bot access token", help: … }]` and `fields_optional: true`.
- **Attach:** `POST /v1/agents/{agent}/presences` `{ mode: "dedicated", fields? }`.
  - **With `fields`:** the manual path (`validate_manual`), `origin: pasted`.
  - **Without `fields`:** provisioning, `origin: created`. If `presence_provision` isn't offered, 422
    `provision_unavailable` ("This connection can't create bots; paste an existing bot's token instead.").
  - Refusals:
    - 422 `not_a_bot`;
    - 422 `bot_too_powerful`;
    - 422 `bot_not_in_team`;
    - 409 `bot_in_use`;
    - 422 `credentials_invalid` for a bad or expired token, as today.
- **Options:** `PresenceOption` gains `dedicated_ways: ("create" | "paste")[]`.
- **Presence fields:** `Presence` gains `origin: "created" | "pasted"`.
- **Replace token:** `PUT /v1/presences/{id}/credentials` `{ fields }` (own-right `can_own`; dedicated `pasted`
  only, else 422 `not_pasted`). It validates as above, then requires the same `platform_user_ref` (422
  `different_bot`), re-seals, and discards the old copy after commit.
- **Validation result:** `CredentialsValidateResult` gains `presence_identity?: { platform_user_ref, handle }`. It is
  required when `presence_id` is set and the fields were pasted.
- **Mattermost validation of pasted presence credentials** (`presence_id` set):
  - `GET /api/v4/users/me` with the pasted token: `is_bot`, `roles`, `id`, `username`;
  - `GET /api/v4/users/me/teams`: the connection's team;
  - `tenant_ref` as the integration's;
  - the shared bot's id is refused as `bot_in_use`.
- **Deprovision:** the `presence.deprovision` payload gains `origin`. For `pasted`, the connector does nothing on the
  platform. Renames and icon changes are not enqueued for `pasted`.
- **Data:** migration `20261201000308`: `channel_presences.origin text not null default 'created' CHECK (origin in
  ('created','pasted'))`. Move it into `03` live.

## Security (SEC-185; Opus review before merge)
1. A pasted token is accepted only for a bot account without `system_admin`, in the connection's team, on the same
   tenant. Each check fails closed: a failed lookup is a refusal, never a pass.
2. Only own-right `can_own` attaches it or replaces its token. Detach keeps `can_use`.
3. The token is sealed under the agent's organization, and never returned, logged or left in an op payload. It goes
   through the existing scrub, plus a test that the validate op's payload carries no token after the call.
4. `bot_in_use` reveals nothing about who uses the bot.
5. A pasted bot is never disabled, renamed or re-iconed by Aurora.
6. Nothing else widens: channel rules, reach, linking and D-538/D-539 visibility apply unchanged. An org admin
   without own access sees the presence's summary only, and its `origin` doesn't change that.

## Web
On the agent's Chats › Attach, Identity:
- **Its own bot: create one** (shown only when `create` is offered);
- **Its own bot: use an existing bot**, with a password field "Bot access token" and help text: "In Mattermost: Integrations › Bot
  Accounts › Add Bot Account (or an existing bot › Create New Token). Copy the access token, add the bot to <team>,
  and paste it here. Aurora never shows it again.";
- **Shared bot**.

The presence row says "Own bot @x" (created) or "Own bot @x · existing bot" (pasted), and offers **Replace token…** on
a pasted one. Errors show the refusals in words. The rule for owners in their own right is unchanged
(`ownerOnlyText`).

## Tests (each must fail first)
- **Rust** (`services/aurora-api/tests/it/channel_presences*.rs` or a new `presence_pasted.rs`, with the fake
  connector supporting pasted validation):
  - paste works with no admin token;
  - `not_a_bot`, `bot_too_powerful`, `bot_not_in_team`;
  - `bot_in_use` for the shared bot and for another agent's bot, the latter in another org on an instance connection,
    with a message naming nobody;
  - a plain member gets `presence_attach_owner_only`;
  - provision without the capability gets `provision_unavailable`;
  - detach of a pasted presence enqueues a deprovision with `origin: pasted`;
  - no rename op for a pasted presence;
  - Replace token: same bot OK, different bot `different_bot`, created presence `not_pasted`;
  - no token anywhere in `channel_ops` payloads after attach or replace.
- **Mattermost connector unit tests:** validation for a bot, a person, a `system_admin` bot, not in the team, and
  `/users/me` failing; deprovision of `pasted` makes no call.
- **Protocol schema tests:** regenerate.
- **Web vitest:**
  - the three identities by `dedicated_ways`;
  - the paste field and its help;
  - each refusal message;
  - Replace token on a pasted presence only.
- **Mocked Playwright:** extend the agent chats spec with the paste flow.

## Tests move with the change; the gate covers every test that reaches what you change
- Every existing test pinning the Mattermost manifest, `presence_setup`, offered modes, the attach dialog or the
  presence row (`rg -l` for imports, test ids and `presence_dedicated`).
- The conformance suite and `scripts/e2e` Mattermost journeys: update, don't run.
- Never skip, loosen or delete a test.

## Placement
- **Scheduled now** (owner). One Sonnet lane, size **M**, worktree `p6-bottoken`, branch `alexiri/p6-bottoken`, over
  local master. **Opus security review (SEC-185) before merge.**
- **Owns:**
  - `crates/aurora-protocol` (capability, validate result, schemas);
  - `connectors/mattermost` (manifest, validation, deprovision/rename for `pasted`);
  - `connectors/fake`;
  - `services/aurora-api/src/domains/channels/{presences.rs, deprovision.rs, routes.rs (one route)}`;
  - `crates/aurora-db` (migration, presence repo);
  - `web/src/components/channels/agent-channels-tab.tsx` (attach form, presence row) and `web/src/lib/api/channels.ts`;
  - docs `03`, `05`, `13`, `20`, `API_CONTRACTS`, `14`.
- **Minimal lane gate:**
  - new tests, seen failing first;
  - `scripts/dev/test.sh p6-bottoken rust -p aurora-api <filters>`, `-p aurora-protocol`, the Mattermost and fake
    connector crates, `-p aurora-db` for the migration;
  - the web vitest files reached by the attach form and presence row, the drift vitests, and the related mocked
    Playwright specs;
  - fmt, crate clippy, typecheck and lint through `scripts/dev/heavy.sh`;
  - guards and `extract-schema --check`;
  - OpenAPI and `schema.d.ts` regeneration.

  GitHub CI is the full gate.

## Numbers
D-541, C-1233, SEC-185, migration `20261201000308`.

## Completion report

Built on `alexiri/p6-bottoken`, base `e7450adc` with local master `a35282a4` (D-542) merged. Master has since gained two
docs-only commits (`feffc908`, `a8beeda1`), not merged here. Not pushed, not merged into master. D-542 and the amended
decision 2 override the first draft's "Contract", "Security" and "Tests" wording above (`not_a_bot` is gone).

### Done, by scope item
- **Protocol:** `presence_identity { platform_user_ref, handle, is_bot?, auth_service? }`; `presence.deprovision`
  `origin`; op error codes `account_too_powerful`, `account_not_in_team`, `bot_in_use`; schemas regenerated.
- **Mattermost:** `presence_provision` declared and narrowed instead of `presence_dedicated`; `bot_token` field with
  `fields_optional`; read-only validation of a pasted token (admin, shared bot, team; every failed or unreadable lookup
  refuses); no call on deprovision of a pasted account; stored old narrowing read as `presence_provision: false`.
- **Own-token reads (finding 1, SEC-185 (1)):** one function, `Integ::read_as_acting` (`integ.rs`). It runs only
  without an admin token and uses only the presence named by `as_presence`, which is set for events from that
  presence's own WebSocket (catch-up included) and for operations it sends.
- **Fake:** `fields_optional` paste, pasted validation, pasted deprovision does nothing.
- **API:** `dedicated_ways`, `Presence.origin` and `account_kind`, attach `service_account`, `PUT
  /v1/presences/{id}/credentials`, `provision_unavailable`, re-attach rules, no rename or icon change for pasted
  accounts, linking guard on all four paths under a per-account advisory lock, migration `20261201000308` (both
  columns), read-time compatibility for stored narrowings, `fields_optional` in `GET /v1/connectors`.
- **Account kind** is decided in one core function, `presences::account_kind`. The connector no longer decides it.
- **Web:** three identities, paste field and help, confirmation checkbox, refusals in words, row text, Replace token,
  audit label.
- **Docs:** `03`, `05`, `13`, `14`, `20`, `API_CONTRACTS` (C-1233), operator guide, Mattermost README. `PROGRESS` and
  `FEATURES` are left to the coordinator.

### Decisions in the lane
- **Confirmation UI:** the simpler way. The checkbox appears after the server answers `attestation_required`, and goes
  when the token or the choice changes.
- **Names:** `bot_in_use` is kept. Its message is "This account already answers for another agent." The help text has
  one added sentence about a service account's token. New code `account_belongs_to_agent` for the refused link.
- **"On that connection"** is the integration itself: `(connector_id, tenant_ref)` is unique, so a tenant has one. The
  paster's own link is also checked on every integration of the connector (the same server's other teams).
- The linked-account refusal applies to bots too (stricter).
- The pasted fields travel as a sealed copy opened at claim, so no stored op ever holds them (stronger than scrubbing).
  A pasted deprovision carries **no credential**, so even a connector that ignores `origin` cannot disable the bot.
- A `credential_dead` answer to a check of pasted fields no longer disables the presence. Without this, a typo in
  Replace token would disable a working presence. It also applies to re-attach.
- Re-attach of a pasted presence takes a token of the same account. A refused re-attach of a manual presence from
  before `origin` changes nothing.
- Connection-backed (tracker) presences stay `origin: created`, `account_kind: bot`.

### For the security review (SEC-185)
- **D-538 summary:** an administrator without own access now also sees `origin` and `account_kind` (they describe the
  bot, as `mode` does). Nothing else in the summary changed. Please confirm.
- **Linking guard covers every dedicated presence,** tracker and provisioned ones too: nobody can link such an account.
- **Not covered (by the "on that connection" wording):** an account that backs a presence on one team's connection can
  still be linked on another team's connection to the same server, and can back one agent on each of the two.
- **Shared caches in the connector:** what a presence's own read fetched (channel record, member count, a channel found
  by name) is cached per integration as before, and may serve a later event. No other token is used; the private channel
  name rule still checks the author's membership. A cached "count unreadable" is asked again during a presence's own work.
- Auto-link on the same connection is already stopped by the echo guard; the new check matters only in the race where
  the account becomes a presence while its message is being processed. The test drives that race through the lock.

### Limits without an admin token
`file.fetch`, `history.read` and `space.info` still never use a presence's token. So files and thread history in a
pasted account's direct messages are unavailable. A post from a turn that did not start in a chat thread (a schedule,
say) into a private channel that only that account is in is not sent once the core's cached member count has expired
(5 minutes). Ordinary replies in the thread are not affected. Lifting this needs `space.info` to name the presence it
asks for: a follow-up if wanted. Documented in `20`.

### What the instance admin sees on upgrade
The Mattermost manifest is widened ("New capability: presence_provision." and a new presence setup field,
`bot_token`), so it **waits for approval** in Administration › Connectors (only `plugins.allow_unsigned`, development,
auto-approves). Until then connections behave as before. After approval, connections saved without an admin token offer
pasting without being saved again.

### Compatibility
A manual connector (fields, no backing connection) must now answer `presence_identity`, else 502. Its presences are
`pasted` from now on (no rename, icon or platform deprovision), and one that is not reported as a bot needs the
confirmation. One existing test's fake answer was updated for this (`presence_manual_setup_fields_are_validated`).

### Tests added and changed
- Added: `tests/it/channel_presence_pasted.rs` (14), two in `channels_inbox.rs` (auto-link race, echo of a service
  account), Mattermost unit tests (pasted validation, deprovision, manifest and narrowing, token isolation, stored
  narrowing), one fake test, `web/tests/presence-pasted.test.tsx` (20), one journey in `fix-314-agent-chats.spec.ts`
  (both themes, 390 and 1280 px, axe and overflow).
- Changed: `channels_mgmt.rs` (pasting world; the manual answer above), `permission_matrix.rs`, `route_inventory.rs`,
  and four web files for the new identity options (`agent-chats`, `channels`, `tracker-attach`,
  `tracker-bot-credentials`). Nothing skipped or loosened.
- **Seen failing first:** 15 API tests against the old implementation (13 of the new file and the 2 in
  `channels_inbox.rs`; all failed). 17 of the 20 web tests against
  the old `web/src` (the other 3 pin behaviour that already held). 6 Mattermost tests against a deliberately broken
  implementation (before D-542 reshaped some of them).
- **Not seen failing:** the Mattermost manifest/narrowing and stored-narrowing tests, the fake test, the legacy
  re-attach test, the new Playwright journey, and the auto-link race test in its final form. The first version of that
  test could not be set up (two connections to one tenant), so it was rewritten after the implementation. In the owner
  test, I corrected the expected 403 code for an org admin to the existing `workspace_access_required`.

### Gate (all through `test.sh` / `heavy.sh`, lane `p6-bottoken`)
- `rust -p aurora-api -E 'test(/^channel/) | test(/^agent_chats::/) | test(/^connector/) | test(/^permission_matrix::/)
  | test(/^route_inventory::/) | test(/openapi/) | test(/space_rule/) | test(/user_tokens::/)'`: final code, 481 of
  482 passed in one run; the last (`permission_matrix_routes_by_principal`) was cut off by my run's own time limit and
  passed when rerun alone.
- `rust --crates aurora-db,aurora-connector-mattermost,aurora-connector-fake,aurora-protocol`: 94, 143, 9, 46 passed.
- `web vitest`, 34 files found with `rg` (every test importing the changed components or helpers, plus the drift
  tests): 440 passed; the 20 new ones failed only on a wrong test import, and 20/20 passed after the fix.
- `web playwright --project=mocked`: `fix-314-agent-chats` 16, `tracker-pings` 12, `agent-tabs` 14, `automations` 28,
  `p6-chl-3-where-agents-answer` 20, `instance-integrations` 14, all passed.
- `cargo fmt --all --check`; `cargo clippy -p aurora-protocol -p aurora-connector-mattermost -p aurora-connector-fake
  -p aurora-db -p aurora-api --all-targets -- -D warnings`; `cargo check --workspace --all-targets`: clean.
- `bash scripts/guards/run-all.sh`: all passed. `python3 scripts/extract-schema.py --check`: up to date.
- `pnpm typecheck` clean; `pnpm lint` 0 errors, 7 warnings, none in the files I linted from this change.
- `web/openapi.json`, `schema.d.ts` and `schemas/` regenerated.

### Left
- **No real Mattermost was used.** The connector is tested against a mock server only. Still to prove on 11.7: a bot
  token and a service account's token can read `users/me` (`is_bot`, `roles`) and `users/me/teams`, and an agent
  answers a direct message to a pasted account on a connection without an admin token.
- The conformance suite and `scripts/e2e` journeys were not run (CI). I found nothing in them to change; they compile.

## Review follow-up (SEC-185 review of `0ac1ffa2`)

Local master is merged (up to `b2929180`, with FIX-321; `choices_truncated` added to the new struct literal; two doc
conflicts, both sides kept). **This section replaces what the report above says** under "On that connection", the D-538
summary, "Shared caches", "Not covered", "Limits without an admin token" and the stored-narrowing rule.

API tests are in `tests/it/channel_presence_pasted.rs` (`api:`); connector tests in `connectors/mattermost` (`mm:`);
web tests in `web/tests/presence-pasted.test.tsx` (`web:`).

- **A, server-wide scope.** "In use" (any dedicated presence or any integration's shared bot), "linked" (any
  `user_links` row) and the linking guard are asked over all the connector's integrations. The guard includes shared
  bots. The connector gets all of them as `_shared_bot_refs`. The paster no longer needs a case of their own.
  Tests: `api: an_account_in_use_on_another_teams_connection_is_refused` (same service account on two teams; another
  team's shared bot), `a_linked_persons_account_is_refused_and_names_nobody` (linked only on team 2; this assertion is
  reversed from before), `an_agents_account_cannot_be_linked_on_another_teams_connection`.
- **B, roles.** Only the five listed roles; anything else, custom or none, is `account_too_powerful`.
  Test: `mm: a_pasted_account_with_any_role_outside_the_list_is_refused`.
- **C, D-538.** `origin` and `account_kind` are `null` in the summary. A service account's handle is hidden in C-1229,
  C-1230 and C-1231 (the last two never carried the two fields).
  Tests: `api: an_administrators_summary_says_nothing_of_a_pasted_account`; `web: reads a summary without origin or kind…`.
- **D, caches.** What only a bot's own token read is not cached: channel, user, channel by name, member count and
  membership. So such reads are repeated each time. A channel is named only when the sending bot is in it; a post as a
  person uses the shared bot's membership. Tests: `mm: what_a_bots_own_token_read_serves_nobody_else`,
  `a_channel_is_named_only_when_the_sender_is_in_it`.
- **E, re-check.** Before each socket open and with each token check, for pasted presences only (the feed's `Presence`
  gains `origin`). `presence.removed` gains `account_too_powerful` and `account_not_in_team` → `needs_attention` with
  that reason; the feed then leaves the presence out, and the connector refuses that credential version itself. An
  unanswered check opens no new socket and keeps an open one. Tests: `mm: a_pasted_account_that_may_no_longer_be_one_is_dropped`
  (socket-open path; the periodic tick calls the same function but no test drives it, as it needs a WebSocket server),
  `api: an_account_that_may_no_longer_be_one_needs_attention`.
  Left as is: an operation, or a catch-up started by another bot's socket, can use the token before its own first check.
- **F, stored narrowing.** My `connector_id == "mattermost"` check failed the guard
  `the_channels_domain_names_no_connector`; on the coordinator's answer it is a declared capability,
  `legacy_dedicated_narrowing`, which only Mattermost declares, applied only under an approved manifest. The guard is
  untouched. **A third-party connector could opt in only through an admin-approved manifest, and that changes only how
  its own integrations' stored narrowing is read.** The upgrade now shows the admin that capability too. Documented in
  `13 §4.5` and `20`, with the explicit-capability-list note. Tests:
  `api: a_connector_without_the_marker_keeps_a_stored_narrowing_as_written`,
  `a_narrowing_stored_before_presence_provision_offers_pasting`;
  `mm: a_narrowing_stored_before_presence_provision_keeps_dedicated` (with and without).
- **G, re-attest.** `service_account` on re-attach and replace, own-right as before. The row's form shows the same
  checkbox. Tests: `api: a_regular_account_can_be_confirmed_again_with_its_new_token`;
  `web: Replace token… / Re-attach asks to confirm a service account…`.
- **H, SSO username.** The auto-link's predicate, now one function (`speaker::sso_member`). It includes the opt-in:
  **with SSO-username linking off, nothing is asked.** Test:
  `api: a_regular_account_named_like_a_members_sign_in_username_is_a_persons`.
- **I, own operations.** Without an admin token, the presence's token also serves its `file.fetch` and `history.read`
  (the core already named it on those ops) and `space.info` for its own post (`presence_id` in the payload, so a dead
  shared token is never blamed on the presence). The core names it for held posts, tool posts and approved sends; not
  for listings, bindings, button clicks or `send_as_me`. The scheduled-post limit above is gone. All of it goes
  through `Integ::acting_token`. Tests: `mm: a_dedicated_bots_token_serves_only_its_own_operations`,
  `a_dedicated_bots_token_reads_only_for_its_own_events`;
  `api: a_held_posts_space_is_asked_about_as_the_posting_presences_own` (the tool-post and approved-send paths have no
  test of their own for the id).

**Noticed, not changed (not in the list).** The checks run when an account becomes an agent's, or a link is made. The
reverse is not checked: creating or re-credentialing an integration can make an account that already backs a presence,
or is linked, its shared bot. The core's cached member count is still per integration and space, so a count learned
through a presence's `space.info` answers later open-or-closed questions about that space.

**Tests moved.** The cross-team link assertion (A) and the stored-narrowing setup (F) changed because the rule did.
The Jira, GitLab and conformance struct literals gained `origin: None`. Nothing skipped or loosened.

**Seen failing** with the fix deliberately broken: B, D (both), E (connector); the three own-token tests (I,
connector); nine API tests for A (3), C, E, F (the rewritten narrowing test, before the marker), G, H and I. The two
new web checkbox tests failed against the previous row component. **Not seen failing:** the without-marker API test,
the without-marker assertion in the connector test, and the web summary test.

**Gate on the final code** (lane `p6-bottoken`):
- `aurora-api`, the filters above plus `domains::{channels,connectors,user_tokens}` and `turn_person`: 537/537.
- `aurora-db` 94, `aurora-protocol` 46, Mattermost 148, fake 9, Jira 107 (1 skipped), GitLab 88 (1 skipped).
- Web vitest, the same 34 files: 468/468. Mocked Playwright: `fix-314-agent-chats` 16, `tracker-pings` 12,
  `agent-tabs` 14, `automations` 28, `p6-chl-3-where-agents-answer` 20, `instance-integrations` 14.
- fmt, clippy (the eight touched crates, `-D warnings`), `cargo check --workspace --all-targets`, typecheck, lint
  (0 errors; none of the warnings in changed files), guards, `extract-schema --check`.
- Still not tried against a real Mattermost.

## Review follow-up 2

**This replaces, in the section above,** "A, server-wide scope" and the first part of "Noticed, not changed" (the
reverse check now exists). Test prefixes as above.

- **Reverse check.** Create, a `PATCH` that re-validates and promote refuse a shared bot that backs an agent's
  dedicated presence (422 `account_belongs_to_agent`, "This account already answers for an agent.") or is anyone's
  linked account (422 `linked_person_account`, "This account is linked to a person."), under the per-account lock.
  Nobody is named; a refused create leaves nothing, a refused change or promote changes nothing. A create is judged on
  the validated `tenant_ref`. Tests: `api: a_new_integration_cannot_take_a_taken_account_as_its_shared_bot`,
  `new_credentials_cannot_make_a_taken_account_the_shared_bot`,
  `a_connection_whose_shared_bot_is_taken_is_not_promoted`.
- **No use before the first re-check** (Mattermost). Until a pasted presence's check has passed once (connector
  start, newer credentials, each socket open) its token is used for nothing else: no socket events, no operations, no
  own read, no catch-up. An operation that needs it checks first; refused marks the presence as in E; unanswered is
  `unavailable` (`space.info` goes on with the shared bot's token alone, as its `credential_dead` would disable the
  integration). This closes the item "Left as is" under E. Test:
  `mm: an_unchecked_pasted_accounts_token_is_used_for_nothing`.
- **A-scope.** Every account question (in use, shared bot, linked person, the guard on all four link paths, the
  reverse check, H, `_shared_bot_refs`) is asked over the same connector **and account scope**: the integration alone,
  as on master, unless the approved manifest has `account_scope: "host"`, which makes it the connector's integrations
  whose `tenant_ref` has the same part before the first `/`. Only Mattermost declares it, always (also with an
  explicit capability list). One addition beyond the request, stricter only: a manifest that **drops** it waits for
  approval, since otherwise the checks would shrink unseen. On upgrade it takes effect when the new manifest is
  approved (that approval is already asked for the new capabilities). Documented in `13 §4.5`/`§5.7`, `20`, `17`,
  C-1233. Tests: the cross-team ones now run host-scoped on two teams of one host;
  `api: the_same_id_outside_the_account_scope_is_somebody_else` (another host; no capability, with different and with
  equal host text: linking, pasting and a shared bot all allowed);
  `domains::connectors::manifest` `what_widens_a_connectors_reach_waits_for_approval`; the Mattermost manifest test.
- **H-scope.** H asks every integration in the account scope that links by sign-in username, each among the members
  it serves. Test: `api: a_username_known_to_another_team_of_the_server_is_a_persons` (opt-in on the other team only:
  refused; another host: allowed).
- **Accepted, noted.** H applies only where SSO-username linking is configured on a connection in the scope (`20`).

**Known limits** (accepted by the coordinator):
- The rendering of a post sent as a person (D) names a channel by the shared bot's membership, not the person's
  (as before this change; master showed more).
- The core's cached member count, kept per integration and space, can be learned through a presence's own
  `space.info` and then answer later open-or-closed questions about that space. A count is shown for public channels,
  and otherwise only in "my spaces" to a person just verified as a member.
- "One agent per account" also refuses the same agent using one service account on two teams of one server.
- No test drives the periodic re-check tick (it needs a WebSocket server), and nothing was tried against a real
  Mattermost.

**Seen failing.** The first-use test, with `may_use` forced true (Mattermost 148 passed, 1 failed). With the scope
made connector-wide again, H limited to its own integration, the reverse check skipped and the widening rule off, all
at once: six tests fail (the three reverse-check ones, the other-scope one, the other-team username one, the widening
one), 25 pass.

**Gate on the final code** (lane `p6-bottoken`): `aurora-api` (the same filters) 542/542; `aurora-db` 94,
`aurora-protocol` 46, Mattermost 149, fake 9, Jira 107 (1 skipped), GitLab 88 (1 skipped); fmt, clippy (the eight
touched crates, `-D warnings`), `cargo check --workspace --all-targets`, guards, `extract-schema --check`. No web,
route or DTO change, so no web tests were run again and nothing was regenerated.
