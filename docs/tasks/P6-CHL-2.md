# P6-CHL-2: Channel lists — member counts from connectors, and closed spaces silent everywhere (phase 6, P6-CHANLIST, D-534, C-1225..C-1227, SEC-184)

## Why
P6-CHL-1 builds the rules and `space_open`; nothing applies them yet. This brief:
- makes connectors report member counts;
- makes every path that could answer, post, link, grant or notify ask `space_open` first;
- marks closed bindings.

The owner's rule (D-534): a closed space is **silent**.

Read first:
- `docs/tasks/P6-CHANLIST.md`;
- `13 §5.15` (*Member counts*, *Where it applies*), `§4.2` (`space.info`, `Space.member_count`), `§5.1`, `§5.3`,
  `§5.10`, `§6` invariant 8;
- `20` (Transport, the events table, Operations);
- `API_CONTRACTS` C-1225 (`Closed`, `SpaceBinding.closed`, `space_closed`), C-1226, C-1227;
- `17` SEC-184; D-534.

## What you will find (after FIX-313 and P6-CHL-1 merge)
- **Contract:** `crates/aurora-protocol/src/connector.rs`: `Space` (~575), `BotMembership` (~708), `MessagePosted`
  (~677); the op kinds; `schemas/*.json` (regenerate with `UPDATE_SCHEMAS=1` and the crate's schema test).
- **Mattermost** (`connectors/mattermost/src`):
  - `integ.rs` `channel()` (~439) with its lookup cache;
  - `events.rs` `space()` (~145) builds `Space`;
  - `ops.rs` dispatches ops;
  - `spaces.list` lives there too.
- **Fake connector:** `connectors/fake/src/{platform.rs, connector.rs, control.rs}`; the conformance suite is
  `13 §7`.
- **Inbox** (`services/aurora-api/src/domains/channels/inbox`):
  - `message.rs`:
    - the steps: integration check, echo guard, frozen (~165), `route` (~580);
    - the unserved line (~268);
    - `not_set_up` (private since FIX-313);
    - `resolve_speaker`, `refuse`, `notify_owners`, `receipt`;
  - `events.rs` `bot_added` (~61);
  - `tagged.rs` (`item.addressed`).
- **Commands:** `channels/commands.rs` `handle` (~38), including `bind`.
- **Bindings:** `channels/bindings.rs` `create` (~364), `list`; `card_requests.rs` `binding.choose`.
- **Outbound:** `channels/messaging.rs`:
  - `find_recipient` (~561), `lookup_and_pin`, `reachable` (~366);
  - `send_message` (~854), `post_message` (~474), `read_conversation` (~1088);
  - `send_as_me` in `domains/user_tokens/send.rs`.
- **`space_open`, `Levels`, `Closed`:** `channels/space_rules.rs` (P6-CHL-1).

## Scope

### 1. Contract (C-1226)
- `Space.member_count: Option<u32>` (serde default, skip if none).
- `spaces.list` item `member_count`.
- New correlated op `space.info { space_ref } → { space }`.
- Regenerate the schemas.
- Add the core's correlated call helper for it, like `spaces.list`'s.

### 2. Mattermost
- `GET /api/v4/channels/{id}/stats?exclude_files_count=true` → `member_count`, cached 5 minutes per channel. Use
  the existing per-channel cache or a sibling; negative results are not cached longer than 30 s.
- Put the count on every event's `Space` for kinds other than `D`.
- Put it on `spaces.list` items (one stats call per listed channel is too many: fill from the cache, and fetch
  only for the first 50 uncached).
- `space.info`.
- A stats failure leaves the count absent: the core then closes the space. Log `warn` once per channel per 5
  minutes.
- Document in `20` (Transport/events table, Operations table): the endpoint, the cache, what Mattermost counts.

### 3. Fake connector
- A per-space configurable member count (control API), default 3.
- Reports it on events, `spaces.list` and `space.info`.
- A switch to omit it (for the unknown-count tests).
- Update the conformance suite.

### 4. Core count cache
An in-process map `(integration, space_ref) → (count, Instant)`, TTL 5 minutes:
- fed by every inbound event and every `spaces.list` result;
- read by bindings and outbound;
- on a miss, a correlated `space.info`. Its failure means unknown, which means closed.

Inbound uses the event's own count, never the cache, so a connector that stops sending counts closes the space at
once.

### 5. Inbound (`13 §5.15` *Where it applies*)
- **Right after the echo guard:** `space_open(Levels::before_agent(integ), …)`. Closed → stop with
  `ignored { reason: "space_closed", closed }`.
- **After the agent is resolved** (binding, dedicated bot, thread link, DM default), and **before** the frozen line,
  the not-served line, speaker linking, the refusal, reach grants, owner notification, the receipt and context:
  `space_open(Levels::for_agent(agent), …)`. Closed → the same stop.
- Today the frozen check runs before routing (~165). Restructure so a closed space can never post the frozen or
  not-served line. Keep the existing behaviour in open spaces exactly.
- `item.addressed` (`tagged.rs`) gets the same two checks.
- `bot.added` in a space closed before an agent → nothing (no DM, no private reply, no select). Otherwise the
  `binding.choose` select lists only agents for which the space is open; none → the private "not set up" (FIX-313).
- **Commands** in a space (not a DM):
  - closed before an agent → no reply, no effect (the slash command's HTTP answer empty);
  - `bind <handle>` for an agent whose rules close the space → nothing, silently.
- **Clicks** are unchanged.

### 6. Bindings (C-1225)
- `create` (dashboard), `bind` and the `binding.choose` choice refuse a closed space with 422 `space_closed`,
  `details: Closed`. The commands stay silent.
- `SpaceBinding.closed` on every binding view, computed with the cached count (unknown → `member_count_unknown`).
- `GET /v1/integrations/{id}/spaces?mine=true&agent_id=` items gain `closed`.

### 7. Outbound (C-1227)
- `find_recipient` leaves out spaces closed for the agent.
- `send_message`, `read_conversation` and `send_as_me` to a space closed for the agent → tool error `space_closed`,
  with C-1227's text, **before** any approval is created.
- Answers to the turn's own thread (`mirror.rs`, the own-thread path in `send_message`), receipts, narration and
  approval cards are not checked.
- `to: "me"` and person targets are never checked.

### 7a. Labels follow the current kind (from the P6-CHL-1 security review)
An entry's stored `space_kind` decides who may read its label, and it is set when the entry is made. Refresh it:
whenever `space.info` or an event reports the space's kind, update `channel_space_rules.space_kind` (and
`space_label`) for that (integration, space): a cheap `UPDATE … WHERE space_kind IS DISTINCT FROM $kind`, never a
read on the hot path beyond what the event already carries. Add a test: a channel listed while public, then reported private, hides its label from a
non-member.

### 8. Docs
- `13 §5.15` is normative. Fix anything in `13 §5.1`/`§5.3`/`§5.10` the build shows to be unclear, and add an
  *As built* note.
- Update `20`.
- Update the `18 §Channel lists` test list.
- Add the FEATURES row.

## Tests (each must fail first)
`services/aurora-api/tests/it/channels_space_rules.rs`, with the fake connector:
- **Default limit, 101-member channel, binding present:**
  - a mention from an unlinked person: no op of any kind, no `link_requests` row;
  - from a linked person without access: no reach grant, no owner card;
  - from a person with access: no turn.
  - Outcome `space_closed` with `too_many_members`, `level: instance`.
- The same channel at 100 members routes.
- A workspace limit of 50 closes a 60-member channel for that workspace's agent only; another workspace's agent
  bound elsewhere is unaffected.
- **An org deny on an instance integration** closes the space for org A's agent; org B's agent bound in another
  space is unaffected. Before an agent is known, an org deny on an *org* integration silences "not set up".
- **Allow list at the workspace level:** a listed space routes; an unlisted one is silent; a group DM is not
  affected by it.
- An event without `member_count`:
  - in a channel: silent;
  - in a DM: routes;
  - on the fake tracker (`open_spaces`): routes.
- **Frozen agent bound in a closed space:** no frozen line. Unserved agent: no not-served line.
- `bot.added` in a closed space: no op. In an open space with one open and one closed agent: the select offers only
  the open one.
- `bind` in a closed space: no op. Dashboard `POST …/space-bindings`: 422 `space_closed` with details.
- An existing binding whose space grows past the limit: `closed` set in `GET /v1/agents/{agent}/space-bindings`;
  routes again when the count drops.
- `send_message` to a closed space: tool error `space_closed`, no approval row. `find_recipient` doesn't list it.
  `read_conversation` is refused.
- A turn accepted while the space was open still posts its answer after the space closes.
- A card click in a closed space still works.

Elsewhere:
- **Mattermost unit tests:** stats parsing; cache TTL; `D` channels carry no count; a stats failure omits it.
- **Protocol schema tests:** regenerated.

## Tests move with the change
- Every existing inbox, bindings, messaging and open-spaces test whose fake channel now needs a member count. The
  fake's default of 3 keeps them under the limit, so most need nothing. Check them.
- `channels_inbox.rs`, `channels_instance_traffic.rs`, `channels_open_spaces.rs`, `channels_cards.rs`,
  `channels_mgmt.rs`, the messaging tool tests, the Mattermost connector tests, and the conformance suite.
- `scripts/e2e/*` Mattermost journeys: real channels in the throwaway Mattermost have few members, so they should
  pass. Run none here; CI runs what it runs.

Never skip, loosen or delete a test.

## Security review (before merge)
Opus review against SEC-184 (1), (2), (4):
- `rg` every `send::` call reachable from inbound processing and show each is after the check or in an open space;
- fail closed on a missing count and on a failed rule read;
- no approval is created before the outbound check.

## Placement
- One Sonnet lane (`rust-developer`), size **M–L**, worktree `p6-chl-2`, branch `alexiri/p6-chl-2`, over local
  master **after FIX-313 and P6-CHL-1 merge**. It can run beside P6-CHL-3 (web only).
- **Owns:**
  - `crates/aurora-protocol` (connector types, schemas);
  - `connectors/mattermost/**`, `connectors/fake/**`;
  - `services/aurora-api/src/domains/channels/{inbox/**, commands.rs, bindings.rs, card_requests.rs, messaging.rs,
    mirror.rs (read only unless needed)}`;
  - `domains/user_tokens/send.rs`;
  - OpenAPI and `schema.d.ts` for `closed`.
- **Minimal lane gate:**
  - the new tests, seen failing first;
  - `scripts/dev/test.sh p6-chl-2 rust -p aurora-api channels_space_rules channels_inbox channels_instance_traffic
    channels_open_spaces channels_cards channels_mgmt` plus the messaging tool test file;
  - `test.sh p6-chl-2 rust -p aurora-protocol`;
  - `test.sh p6-chl-2 rust -p aurora-connector-mattermost` (check the crate name) and `-p` the fake connector;
  - `cargo fmt --all --check`; crate clippy through `scripts/dev/heavy.sh`;
  - `bash scripts/guards/run-all.sh`, `extract-schema --check`.

  GitHub CI is the full gate. Use only the shared test Postgres through `test.sh`; never `:55432` or the
  `aurora-dev` stack.

## Numbers
D-534; C-1225, C-1226, C-1227; SEC-184. No migration.
