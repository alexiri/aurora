# P6-BOTTOKEN: give an agent an existing Mattermost bot by pasting its token (phase 6; owner 2026-12-01; D-541, C-1233, SEC-185, migration `20261201000308`)

## Why
Owner, 2026-12-01: "How can I give my agent its own mattermost token so it can chat without reusing the shared bot?
I thought this was possible." Then: "schedule the 'pasting an existing bot token' feature to be implemented now".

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
2. **Only a bot account, with no admin rights, in this team.** The pasted token must belong to an account with
   `is_bot = true`, whose roles don't include `system_admin`, and which is a member of the connection's team.
   - A person's own token is refused: speaking as a person is `send_as_me`, with its own approvals (`13 §5.11`).
   - An administrator bot is refused, as least privilege. The connector would hold far more rights than posting
     needs.
   - A bot outside the team is refused with "Add the bot to <team> first."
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
