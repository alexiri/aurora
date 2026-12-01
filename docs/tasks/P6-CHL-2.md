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

## Completion report (2026-11-30, lane `p6-chl-2`)

**Built on** branch `alexiri/p6-chl-2` over `2882afee`. Local master (FIX-316, D-538, D-539) is merged in
(`730f023c`); the one conflict was in `05` (my binding rows and FIX-316's rules-picker row were both kept).
FIX-316's private-channel check in `choosable()` is unchanged, with the `space.info` lookup around it. Code
commits `6d3908c9`, `b892dc8c`, `68fd8f4a`, `b5676514`, `5d015994`. Not pushed, not merged into master.

### Done, per scope item
1. **Contract.** `Space.member_count?`, `SpaceInfoOp`/`SpaceInfoResult`, `OpKind::SpaceInfo`, schemas
   regenerated; the core's correlated call is `channels/space_facts.rs` `info`.
2. **Mattermost.** `stats.rs` (5 min per channel; a failure 30 s; one `warn` per channel per 5 min; bounded);
   counts on `message.posted`, `command.invoked` (post and `/aurora`) and `bot.added`, none on a DM or on
   `bot.removed`; `spaces.list` reads at most 50 uncached counts (8 at a time); `space.info`; `20` updated.
3. **Fake.** `member_count` / `omit_member_count` per space (default 3; none on a DM or in tracker mode) on
   events, `spaces.list` and `space.info`; conformance `s26_spaces_report_their_member_count`.
4. **Core count cache.** `space_facts::SpaceCounts` (5 min, at most 10 000). Inbound decides on the event's own
   count only; an event without one forgets the cached count; a `spaces.list` item without one does not.
5. **Inbound.** Both checks, in `message.posted`/`item.addressed`, `bot.added` (and the select's agents),
   commands and `bind`. The frozen line already ran after routing (the brief's "~165" was out of date), so
   nothing had to move: the second check sits right after routing, ahead of the listen gate. Clicks unchanged.
6. **Bindings.** 422 `space_closed` (dashboard, after the membership check), silent `bind`, refused
   `binding.choose`; `SpaceBinding.closed`; picker `mine=true&agent_id=`; OpenAPI and `schema.d.ts`.
7. **Outbound.** `find_recipient`, `send_message`, `read_conversation`, `send_as_me`, before any approval, and
   again when a held send executes.
7a. **Kind follows the platform.** `channel_space_rules::refresh_space` on every event's space and every
   `space.info` answer.
8. **Docs.** `13` (§5.1, §5.4, §5.10, §5.15 *As built*), `02` (limits), `05`, `18`, `20`, `FEATURES`.
   `choosable()` uses `space.info` (both `TODO(P6-CHL-2)` are gone); a tracker, which has no `space.info`, still
   uses `spaces.list`.

### For the security review (SEC-184)
**Every chat send reachable from inbound processing** (`rg 'send::|send_link_prompt'`):
| Where | What | Why it is safe |
|---|---|---|
| `inbox/message.rs` `route` | link prompt, "none of your agents", DM picker, silent refusal | DM branch only (always open) |
| `inbox/message.rs` `route` → `not_set_up` | private "not set up" | after the check before an agent |
| `inbox/message.rs` after `route` | not-served line, link prompt, refusal and its reaction, reach grant, owner card or e-mail, paused line, quota notice, receipt, `history.read`, `file.fetch` | after both checks |
| `inbox/speaker.rs` `send_link_prompt` | sign-in link | only called from the rows above and from commands |
| `inbox/events.rs` `bot_added` | private "not set up", `binding.choose`, bind hint | after the check before an agent; the select is filtered per agent |
| `commands.rs` | every reply and link prompt | after the check before an agent |
| `commands.rs` `bind` | the announcement | after the agent's check too |
| `bindings.rs` `create` | the announcement | after 422 `space_closed` |
| `messaging.rs` `post_message` | tool posts | own thread, a person, after `outbound_gate`, or after `require_open` (held send) |

`mirror.rs`, `narration.rs` and the cards fan-out post for accepted turns and are unchecked, as the brief says.
`actions.rs` clicks are unchanged except `binding.choose`. `outgoing_webhooks`' `send::post` is not a chat send.
**Fail closed:** a failed rule read retries the event (test); a missing count closes; a silent or wrong
`space.info` answer closes. **No approval before the check:** `outbound_gate` runs before the transaction that
creates one, and its own-thread verdict is the only way past it.

**Gaps outside the brief's list (not changed; they need a decision):**
1. **Doorless turns.** `mirror.rs` still posts a schedule's, watch's or follow-up's answer to the conversation's
   latest or origin thread, and in such a turn `send_message "here"` counts as the own thread (`current_link`
   falls back to the newest link). So a turn **created after** a space closed can still post into it, which is
   more than invariant 8's "except to finish a turn already accepted". The brief excludes `mirror.rs`.
2. **`edit_my_message`** is not checked: for 24 h an agent can put new text into its own earlier post in a space
   that has since closed. The brief and `13 §5.15` do not list it. (`delete_my_message` only removes.)

**Residuals:** bindings and outbound can act on a count up to about 10 minutes old (the connector's 5 minutes,
then the core's 5; inbound only the connector's). `SpaceBinding.closed` shows the owner of the agent's workspace
the reason and member count of a bound space even when they are not in it (C-1225; it carries no new name).

### Found and fixed on the way (present on master since P6-ICH)
`offered_sql`/`served_sql` evaluated to SQL `NULL`, not `false`, for an instance integration with `serves =
'selected'` and no row for the organization. `channel_presences::active_with_agents` selects it as a column, so
**one presence of an unselected organization made every inbound message of that integration fail to decode and
retry**. The first arm is now never `NULL`; `WHERE` results are the same.
`a_paused_or_unserved_agent_says_nothing_in_a_closed_space` failed with exactly that decode error before the fix.

### Decisions in the lane
- The turn's own thread is not asked about by `send_message`, `read_conversation` and `send_as_me` (a held
  `send_as_me` records `own_thread`; one held before this change is asked about).
- A held `send_message` or `send_as_me` is checked again when approved: closed → the action fails.
- Outbound asks only after reach, so nothing is asked about a space the agent cannot reach. A closed space named
  exactly answers `space_closed` rather than "nobody matches".
- `/aurora` now answers `200 {}` in **every** channel (it was an ephemeral "Working…"): the connector answers
  before the core decides and cannot know that a channel is closed.
- A refused `binding.choose` says why in the adder's DM (the click's usual private notice) and does not use up
  the select.
- Only an inbox event's **first attempt** feeds counts and stored kinds: a retried event could otherwise bring
  back an older count, or show a label again.
- Mattermost `space.info` reads the channel afresh, answers only for a team channel that the shared or a
  dedicated bot is in (whatever the admin token could read), and `channel_converted`/`channel_updated` now
  forget the cached channel.
- `mine=true&agent_id=` needs `can_own` on the agent and a served organization; `agent_id` with `for=rules` is 400.
- One reading of bindings asks about at most 8 spaces at once; a silent connector costs one wait per integration.
- New limits `CHANNEL_SPACE_COUNT_TTL`, `CHANNEL_SPACE_COUNTS_IN_FLIGHT`. `ListedSpace` stays as a thin wrapper
  so FIX-316's picker lines did not change.

### Tests
- **New:** `channels_space_rules_traffic.rs` (mounted under `channels_inbox` to use its world); one test or more
  each in `channels_space_rules.rs` (label follows kind), `channels_cards.rs` (2), `user_tokens.rs`,
  `channels_open_spaces.rs`, the protocol, fake and Mattermost tests (`stats.rs`, `integ.rs`), conformance `s26`;
  unit tests in `space_facts.rs`.
- **Seen failing first:** before the core was written, 19 of the new API tests failed (the two that pin unchanged
  behaviour, a card click in a closed space and an accepted turn finishing, passed). The retried-event assertion
  failed before its fix. **Not** seen failing: the protocol, fake, Mattermost, conformance and `space_facts` unit
  tests (written with their code), and the `binding.choose` count answerer.
- **Changed:** fake channel spaces in `channels_inbox`, `channels_instance_traffic`, `channels_mgmt` and
  `channels_messaging` carry a member count; the `channels_messaging` and `channels_cards` worlds answer
  `space.info` (and the messaging test's other fake responders leave it alone); `channels_space_rules`' platform
  answers `space.info`; the Mattermost slash-command test also asserts the empty body. No assertion was removed,
  skipped or loosened.

### Gate (commands and results)
All Rust tests through `scripts/dev/test.sh p6-chl-2`.
- On the merged tree: `rust -p aurora-api channels_space_rules channels_inbox channels_instance
  channels_open_spaces channels_cards channels_mgmt channels_messaging user_tokens turn_person space_rules
  space_facts label_membership permission_matrix route_inventory openapi connector_ops tagged`: **388/388**.
- Before the merge (no later change to these): `--crates aurora-protocol,aurora-connector-fake,
  aurora-connector-mattermost,aurora-conformance-connector`: 46, 8, 135, 33, all passed (conformance against the
  in-process fake); `-p aurora-db channel_space_rules instance_integrations deletion schema`: 21/21.
- One run lost the shared `aurora-test-pg` midway ("Connection refused": the container was up but nothing
  listened on its port). The next `test.sh` run recreated it through its own `up`; this lane ran no `down`.
- On the merged tree: `cargo fmt --all --check` clean; clippy through `heavy.sh` for `aurora-api`, `aurora-db`,
  `aurora-core`, `aurora-protocol`, the fake, Mattermost, GitLab, Jira and conformance crates, `--all-targets
  -- -D warnings`: clean; `scripts/guards/run-all.sh` passed; `extract-schema.py --check` up to date;
  `UPDATE_SCHEMAS=1` and `UPDATE_OPENAPI=1` regenerations committed; `gen:api` leaves no diff; web `typecheck`
  clean. No labels or audit actions changed, so the web drift vitests were not run.
- **Not run:** Mattermost conformance against a real Mattermost (`scripts/conformance.sh --mattermost`),
  `scripts/e2e/*`, Playwright, whole-crate `aurora-api` and workspace suites (GitHub CI).

### Left
- The two gaps above (closed by Follow-up 1).
- P6-CHL-3 (web) still has to show `closed`; the typecheck passes without it. The Playwright mock in
  `web/e2e/support/mattermost-flow.ts` builds bindings without `closed` (web is outside this lane).

## Follow-up 1 (2026-12-01): the two open gaps and the security review's fixes A–G

The coordinator decided both gaps (narrowing, `13 §6` invariant 8) and then passed on the Opus review of
`6833655b` (mergeable, no blocker). Local master is merged again: `ba9e4e4c` has FIX-314. Conflicts were in `05`
(its `GET …/space-bindings` text and my `closed` note are now one row) and `FEATURES` (each side changed its own
row). Commits `cc190ff0`, `07dc2190`, `ba9e4e4c`.

### The rule (`13 §5.15` *Where it applies*, `§5.10`, `§5.2`)
Only a turn whose **door** is that thread link (`mirror::accepted_door`: kind `thread` and the same
`thread_link_id`) uses the thread without being asked. Only the inbox writes that door (one place,
`inbox/message.rs` `door_of`), after both closed checks; a promoted follow-up keeps the door and has no
`source_event_id`, so the door is the evidence, not the event id. Every other turn is asked with `space_open`.
A `direct` thread is a DM and is never asked.

**How a mirrored post waits (a design choice to review).** The mirror and the card fan-out run in transactions,
without `AppState` for the mirror, so they cannot wait for `space.info`; deciding on cached counts alone would
have dropped nearly every schedule report in an open channel. Their ops are queued **held**
(`payload.space_check`, the agents to ask for), and `ops::claim` never takes a held op. When the connector asks
for work, `channels/space_gate.rs` asks, off the request, and releases them (a group at once, then wakes the
poll) or settles them `dropped` / `space_closed`. An error leaves them held. A held working status whose turn
ends first is dropped with no clear. No migration. A doorless post into an open channel now takes one extra
step, and a connector that does not answer `space.info` while polling loses that **chat** post (it stays in the
conversation).

### The review's items
- **A (doorless turns, every site).** `send_message "here"` and `read_conversation` (no target, or the thread's
  space) ask first; "here" in an open space still needs no reach and no approval. `mirror` answer, failure line,
  files and working status: held. Approval cards (gateway and action, `cards/fanout.rs`): held unless the
  request's turn was accepted through that link; a peer task's card in its origin's thread needs both agents
  open. Platform notes, including steer-failed and send-now (`post_platform_note` now takes the turn's door):
  held the same way. Narration needed no change: `narration::target_of` only makes a card for a `thread` door,
  through that door's own link. Tests per class: `a_turn_with_no_door_posts_nothing_into_a_space_closed_since`
  (answer, failure line, status, and a platform count over the limit),
  `a_turn_with_no_door_puts_no_card_into_a_closed_space` (both card kinds, with narration on; the accepted
  turn's two cards still go), `a_platform_note_of_a_turn_with_no_door_stays_out_of_a_closed_space`,
  `send_here_from_a_turn_with_no_door_is_refused_in_a_closed_space` (here under `off`/`ask`/`allow`, and
  `read_conversation`). The narration part passed before the change too.
- **B.** `edit_my_message` is asked before `message.update` is queued, even from the accepted turn; a DM is not.
  `delete_my_message` is unchanged. Test `an_own_message_in_a_closed_space_can_be_deleted_but_not_edited`.
  The error names the binding's label, else the approved grant's, else the platform ref.
- **C.** `choosable()` is back on the shared bot's `spaces.list` (the first 1000), as on master: nothing is
  widened. It still refreshes the stored kind of what it finds. `space.info` is now used only for counts of
  spaces the agent already reaches. So P6-CHL-1's `TODO` about `spaces.list` is deliberately not done;
  C-1224 says so. Test `a_channel_only_a_dedicated_bot_is_in_cannot_be_listed`.
- **D.** `SpaceBinding.closed` (list and patch) has no `member_count` unless the space is a public channel. The
  422 and the bind picker, which are for members, keep it. Test
  `a_closed_private_binding_does_not_say_how_many_are_in_the_channel`.
- **E.** A retried event still updates a stored kind toward `private` (never toward `channel`, and it feeds no
  count). Test: the extended `an_events_space_kind_replaces_an_entrys_stored_one`.
- **F.** `bind` with no agent row answers `bind_not_found` and binds nothing. **No test:** a presence cannot
  outlive its agent row (cascade), so only a deletion racing the command reaches it.
- **G.** New `ActionHandler::prepare`, run before the execution lock: `send_message` and `send_as_me` ask for the
  space's facts there; inside the transaction only the rules are read again (`require_open_as_asked`; nothing
  learnt = closed). Test `an_approval_is_not_locked_while_the_space_is_asked_about` (`send_message`;
  `send_as_me` uses the same hook, and its closed-after-approval case is covered in `user_tokens.rs`).

### What `/aurora`'s empty 200 changed in **open** channels
- Before (`2882afee`, `connectors/mattermost/src/callbacks.rs:188`) the HTTP answer was
  `{"response_type": "ephemeral", "text": "Working…"}`: an acknowledgement shown only to the person who typed
  the command. It never held the command's reply.
- Now (`callbacks.rs:189`) it is `{}`.
- Replies went, and still go, as operations. `commands.rs:104-116` `reply` calls `send::private`
  (`inbox/send.rs:317`: an ephemeral post, `:329`, or a DM where there is no ephemeral, `:334`). The sign-in link
  goes through `send_link_prompt` (`commands.rs:590`), then `send::private` (`inbox/speaker.rs:286`). `bind`'s
  public announcement is `send::say` (`commands.rs:378`). This lane changed none of these paths for open spaces.
- So no reply is lost and nothing became public. The only thing gone is "Working…". A command whose reply is
  slow or never comes now shows nothing in the meantime.
- **Not verified on a real Mattermost** that it shows no error for `{}`. The unit test pins the body; the
  real-server conformance run and e2e were not run here.

### Still outside the rule (not changed)
- **Settling a card on a platform without `edits`** posts a new "decided by …" line in the card's thread. If the
  space closed after the card was posted, that line is still sent (`cards/mod.rs` `settle_card`).
- Removals (reaction, status, deleting a message) are never held back: they only take away.
- The private replies to a **click** are unchanged (the brief: clicks work).

### Tests and gate
- **Seen failing first:** all nine new or extended tests named above: the three for the two gaps, then the six
  for the card, note, D, E, G and C, before their code. For the cards test, one later assertion (no delivery
  after the turn ends) failed on the first implementation run (a `status.clear` for a status never sent) and
  was fixed in `clear_working`.
- **Changed tests:** `a_turn_accepted_while_open_still_finishes_in_its_thread` now checks the answer reaches the
  connector through the claim route; the two `post_platform_note` calls in `channels_cards.rs` pass a door;
  `channels_space_rules`' fake `space.info` also knows a dedicated-bot-only channel. Nothing removed or loosened.
- On the merged tree: `scripts/dev/test.sh p6-chl-2 rust -p aurora-api channels_ connector approval agent_link
  peer_ user_tokens turn_person followup send_ narration schedule space_ label_membership permission_matrix
  route_inventory openapi tagged`: **846/846**; `-p aurora-db channel_ instance_integrations deletion schema`:
  21/21; `cargo fmt --all --check` clean; clippy through `heavy.sh` on the same nine crates, `--all-targets --
  -D warnings`: clean; `scripts/guards/run-all.sh` all passed; `extract-schema.py --check` up to date; `gen:api`
  leaves no diff; web `typecheck` clean. No connector or protocol code changed in this follow-up, so their
  crate tests were not run again. Not run: as listed above (real Mattermost, e2e, Playwright, whole suites).
- Lane note: for the conflict markers, one test string and one repeated field in `cards/requests.rs` I used
  `sed` rather than the edit tool.

## Follow-up 2 (2026-12-01): held posts expire; settle lines are asked

The coordinator accepted the held-op design and asked for two narrowing changes. Local master had not moved since
Follow-up 1. Code commit `88d57c3c`. No migration, route or DTO change.

1. **A held post expires.** New limit `aurora_core::limits::SPACE_HELD_MAX_AGE` (10 minutes, row in `02`). An
   older held op is settled `dropped` with `error_code = space_unknown` and the key removed, by
   `channel_ops::drop_stale`. It runs before every pass of the gate, and in the connector-op sweep (`jobs.rs`),
   so a connector that asks for nothing is covered. `release_held` also refuses an op past the age, so a late
   answer cannot release one the sweep has not reached. The text stays in its conversation; a card's row becomes
   `failed`, like any dropped card.
   - Also fixed: one question that failed ended the whole pass, so it kept every other held post of that
     connector waiting. A failed question is now skipped, the others are decided, and the pass ends when nothing
     more moves.
2. **Settling a card on a platform without `edits`.** `cards::send_settle` now holds the new "decided by" line
   when it goes into a space, whichever turn raised the request, the accepted one included. It asks for the
   requesting agent, and for a peer task's card in another agent's thread that agent too. A request that no
   longer exists is dropped. Not held: an edit of the posted card, a line to a person (`user:` target), and a
   space with a `direct` thread link (a DM). This also covers the second parked-approval line (`resettle_card`).
   This closes the first bullet of Follow-up 1's *Still outside the rule*.

**`/aurora` and a real Mattermost** (replaces Follow-up 1's "not verified" line): the coordinator checked
Mattermost's server source, `app/command.go`, `CreateCommandPost`: an ephemeral or empty `response_type` with
empty text and no attachments posts nothing and raises no error, so `{}` is fine. That check is the
coordinator's; this lane did not read Mattermost's source or run a real server.

**Tests, both seen failing first:** `a_held_post_that_cannot_be_decided_is_dropped_when_it_is_too_old` (the
rules table renamed so the question keeps failing; after 11 minutes the post is dropped and never claimed, with
the rules back too; the same for one nobody asked about for days; its last part, the sweep with no connector,
was added with the code) and `a_card_is_not_settled_with_a_new_post_into_a_closed_space` (the fake connector
without `edits`: both outcome lines posted while open; none once the channel is denied, all four cards settled).
No existing test changed.

**Gate:** `test.sh … -p aurora-api` with Follow-up 1's filter list: **848/848**; `-p aurora-db channel_
instance_integrations deletion schema` 21/21; `-p aurora-core limits` 1/1; `cargo fmt --all --check` clean;
clippy `-p aurora-api -p aurora-db -p aurora-core --all-targets -- -D warnings` clean (the only crates changed);
`scripts/guards/run-all.sh` all passed; `extract-schema.py --check` up to date. Not run: as before (real
Mattermost conformance, e2e, Playwright, whole suites).
