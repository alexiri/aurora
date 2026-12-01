# P6-CHL-3: Channel lists — the "Where agents answer" screens (phase 6, P6-CHANLIST, D-534, C-1223..C-1227)

## Why
P6-CHL-1 adds the rules: allow and deny lists, and a member limit, at four levels (instance, organization,
workspace, agent). P6-CHL-2 applies them to the
traffic. This brief gives each level a place to edit them, and shows people why an agent is silent in a space.

Read first:
- `docs/tasks/P6-CHANLIST.md`;
- `13 §5.15` (*Rules, at four levels*, *Who sees what*);
- `API_CONTRACTS` C-1224, C-1225, C-1227;
- `14 §Visual design` (tokens, primitives, page patterns, both themes, 390 px with no horizontal scroll);
- `14 §15` (P6-ICH-3's instance and organization screens: the closest neighbour; copy its structure);
- the BYO field (`web/src/components/settings/byo-field.tsx`): the tighten-only one-sentence hint pattern
  (P5-LAYOUT-5, D-442).

## What you will find (checked 2026-11-30, master 73842009)
- **Instance:** `web/src/app/admin/chat-platforms/page.tsx` → `components/connectors/connectors-admin-view.tsx`,
  `connector-detail.tsx`. Instance settings pages render sections from the registry
  (`web/src/components/admin/settings/*`).
- **Organization:** `web/src/app/o/[org]/chat-platforms/page.tsx` → `components/channels/channels-view.tsx`,
  `integration-settings.tsx`, `instance-org-row.tsx`.
- **Workspace:** `web/src/app/o/[org]/w/[ws]/settings` → `components/settings/general-tab.tsx` (BYO lives there).
- **Agent:** `components/channels/agent-channels-tab.tsx` (bindings, the bind dialog using `GET
  /v1/integrations/{id}/spaces?mine=true`).
- **Generated types:** `web/src/lib/api/schema.d.ts` (P6-CHL-1 regenerates; regenerate again after P6-CHL-2 for
  `closed`).

## Scope (write it into `14` as `### 16. Where agents answer (phase 6, P6-CHL-3, D-534, C-1223..C-1227)`, then build it)

### 1. One component, three places
`WhereAgentsAnswer`: a card titled **Where agents answer**. It contains:

- **Member limit.** A number field labelled "Answer only in channels with at most … members".
  - The hint names the limit from above in one sentence: "Your organization allows at most 80." or "The instance
    allows at most 100."
  - At the instance, the hint is "Default 100."
  - Below the instance, an empty field means "inherit" and shows the inherited value as its placeholder.
  - Saving above the ceiling shows the field error from 422 `channel_limit_above_ceiling`: "Can't be more than
    <ceiling> (the <level> limit)."
  - Direct messages are never limited; say so in the hint's second sentence: "Direct messages are always
    answered."
- **Channels.** One list per integration the level can name. At the organization and workspace levels that means
  the integrations serving the organization. Each list has:
  - rows with the channel's label (`~name`; a hidden private label shows "A private channel"), the platform, and
    **Allowed** or **Blocked** as a badge;
  - a remove button per row;
  - **Add channel**: a dialog with a searchable picker (`GET /v1/integrations/{id}/spaces?for=rules`) that shows
    each channel's member count, plus a two-option choice **Allow** / **Block**.

  Explain allow lists in one line above the list, only when the list has an Allowed row: "Agents here answer only in
  allowed channels on <Platform>."
- **Errors:**
  - 409 `already_listed`: "~<name> is already on this list."
  - 422 `too_many_entries`: "A list holds at most 200 channels."
  - 503 `connector_unavailable`: the shared connector-unavailable text.

Placement:
- **Instance:** Administration › Chat platforms, the integration's detail page. The lists of that integration go
  there. The member limit field goes there too, writing the instance setting (it is one value for every integration;
  the hint says "Applies to every platform."). If the instance settings pages already render section `channels`
  generically, link to the field instead of duplicating it. Pick one and say which in the report.
- **Organization:** the Chat platforms page, as a card below the integrations. The limit is the org's. The lists
  are one per integration in use.
- **Workspace:** Settings › General, a card after Bring-your-own agents. Owners only. Read-only for others, or
  hidden: follow the BYO field's rule.
- **Agent** (D-536): the agent's Channels tab, the same card for the agent's own limit and lists (owners of its
  workspace). The section 2 "Where <Agent> answers" disclosure sits under it and shows the levels above.
  - Lists here are one per platform the agent is on.
  - The limit's hint names the workspace's (or a higher level's) ceiling.

### 2. Why an agent is silent
- **Agent › Channels tab:**
  - A binding with `closed` shows a warning badge **Not answering** and one line with the reason:
    - "Blocked by your organization."
    - "Not on your workspace's allowed channels."
    - "~town-square has 312 members; agents here answer in channels of at most 100 (instance)."
    - "Member count couldn't be read."
  - The line links to the level's page, where the viewer may open it.
  - The bind dialog's space list shows closed spaces disabled, with the same reason as the hint.
  - A 422 `space_closed` on bind shows the same sentence.
- **Effective rule:** a small "Where <Agent> answers" disclosure on the Channels tab (`GET
  /v1/agents/{agent}/channel-rules`). It shows the effective limit with its level, and the entries that affect this
  agent.

### 3. Labels and audit
- Dashboard labels for `channel_space_rule.create`, `channel_space_rule.delete` and `channel_limits.update`, if
  P6-CHL-1 didn't add them.
- Every user-visible string goes through the existing label files.

## Tests
- Vitest for `WhereAgentsAnswer`:
  - the inherit placeholder and hint at each level;
  - the ceiling error;
  - the add dialog: picker, member count, allow/block, `already_listed`;
  - a hidden private label;
  - the allow-list line.
- Vitest for the Channels tab: the closed badge and reason for each `Closed.reason`; disabled spaces in the bind
  dialog; `space_closed` on bind.
- Mocked Playwright (`--project=mocked`), one spec `web/e2e/p6-chl-3-where-agents-answer.spec.ts`:
  - the org adds a Block for ~town-square;
  - the workspace sets the limit to 50;
  - the agent's tab shows a closed binding.
- 390 px: no horizontal scroll on the three pages; both themes.

## Tests move with the UI
Every test that sees the Chat platforms page, the workspace General tab or the agent's Channels tab gets the new card
or fields in the same commit: `web/tests`, `web/e2e` (mocked and production projects), `scripts/e2e`, and fixtures.
Run the drift vitests (`tests/audit-actions.test.ts tests/arbitrary-values.test.ts tests/ui-text.test.ts
tests/labels.test.ts`). Never skip, `fixme`, loosen or delete a test.

## Placement
- One Sonnet lane (`nextjs-developer`), size **M**, worktree `p6-chl-3`, branch `alexiri/p6-chl-3`. It starts after
  **P6-CHL-1** merges, so the API and generated types exist, and after **FIX-314** merges (FIX-314 reworks the
  agent's Chats group, the header and the org connection rows; build on its components). It runs **beside
  P6-CHL-2**. When P6-CHL-2 merges,
  merge it in and regenerate `schema.d.ts` for `closed`. Until then, build section 2 against C-1225's shape with a
  local type, and replace it.
- **Owns:**
  - `web/src/components/channels/where-agents-answer*.tsx` (new);
  - `agent-channels-tab.tsx`, `channels-view.tsx`, `connector-detail.tsx`, `settings/general-tab.tsx`;
  - labels;
  - the tests above;
  - `14 §16`.
- **Minimal lane gate:**
  - the new vitests;
  - the touched components' existing vitests (`scripts/dev/test.sh p6-chl-3 web vitest <files>`);
  - the drift vitests;
  - the new mocked Playwright spec (`test.sh p6-chl-3 web playwright e2e/p6-chl-3-where-agents-answer.spec.ts
    --project=mocked`);
  - `pnpm tsc --noEmit` and lint through `scripts/dev/heavy.sh`.

  GitHub CI is the full gate.

## Numbers
D-534; C-1223..C-1227. No migration.

## Completion report (2026-12-01, lane `p6-chl-3`)

**Built on** branch `alexiri/p6-chl-3` over `c9eec0b1` (local master). Code commit `fb1ee9d4`, then this report.
Not pushed, not merged. A dry-run merge with local master was clean. Web and docs only: no Rust, route, DTO or
migration change, so no OpenAPI or `schema.d.ts` regeneration.

**Left for P6-CHL-2's merge** (it was not in master when this finished):
- `Closed` is a local type (`web/src/lib/api/channel-rules.ts`), added to `SpaceBinding` and `MySpace` in
  `lib/api/channels.ts`, and `useMySpaces` casts the query to send `agent_id`. Each is marked `TODO(P6-CHL-2)`:
  regenerate `schema.d.ts`, use `components["schemas"]["Closed"]`, drop the cast.
- Until then the API ignores `agent_id`, sends no `closed` and never answers `space_closed`, so section 2 shows
  nothing on a real server. It is tested against C-1225's shape only.

### Done, per scope item
1. **The card** (`components/channels/where-agents-answer.tsx`, levels in `…-levels.tsx`): member limit and lists,
   the add dialog over `?for=rules`, a confirmation on remove, the three errors in words. Placed on the instance
   connection page, Organization › Chat platforms, Workspace › Settings › General (own-right owners) and the
   agent's chats (own-right owners; also a bring-your-own agent's Connect page).
2. **Why an agent is silent:** **Not answering** with its line on bound channels, linked only where the viewer may
   open the level's page; disabled options with their reasons in **Add to a channel**; `space_closed` on bind; the
   **Where <Agent> answers** fold.
3. **Labels and audit:** P6-CHL-1 had added the three audit labels. The new words are in `lib/channel-rules.ts`.
4. **`channels` topic page:** `SETTINGS_SECTION_PAGE.channels` is `/admin/chat-platforms`, and All settings groups
   it under **Chat platforms**.
5. **`14 §16`.**

**The instance limit: built, not linked.** No page drew section `channels` (`/admin/settings/<section>` only
redirects to a topic page), so there was no generic field to link to. The field is on the connection's page, as the
brief says, and also alone on **Chat platforms** itself: that is the section's topic page, and without it All
settings and Set in Helm would lead to a page with no field when nothing is connected. Both are one component using
the settings routes (preview, a confirmation on a loosening, Helm lock).

### Privacy
- A card is drawn only for its level's editors. An organization admin without own access to the workspace gets no
  agent card and no rules, effective-rule, bindings or agent read from it (D-538; tested).
- No screen reads a higher role's route. Organization screens never read the instance setting; the workspace card
  never reads the organization's list of platforms or any admin route (both tested).
- A hidden label is **A private channel** ("this private channel" mid-sentence); the space's ref is not shown.

### Decisions in the lane
- **The workspace's platforms** come from `presence-options` of the workspace's first listed agent (the
  integrations that serve the organization, readable by the workspace's people). The only organization-wide list is
  for organization owners and admins. **A workspace with no agent cannot add a channel** (its limit still works,
  and existing entries can be removed). A workspace route listing these platforms would close that; it is an API
  change, so it was not made.
- **An organization with its own lower limit** cannot be told the instance's number (only instance admins read
  it): the hint is "It can be at most the instance's limit." and the empty placeholder "Same as the instance". The
  422 still names the number.
- The instance's lists exist on the pages of connections made **for organizations**. An organization's own
  connection has no instance-level page, so its instance entries have no screen (the API accepts them).
- No member limit on an issue tracker's connection page, or on an agent that is only on trackers. Tracker spaces
  show without `~` and without a count.
- The agent card and its fold are a **Set up** control with their own line, **Member limit and channel lists**
  (altitude id `chat.rules`). **Not answering** shows at every level.
- Amber (`AttentionChip`) only when the line links somewhere; otherwise the danger badge (D-384).
- The add dialog starts on **Block**. **Remove** asks first: removing a block widens where agents answer, and a
  private entry can only be added again by a member.
- A native select can't carry a hint per option: closed ones are marked "(not answering)" and their reasons listed
  under the field.
- `connector-detail.tsx` (in the brief's list) is unchanged: the lists are per connection, so they are on the
  connection's page (`instance-integration-page.tsx`). `agent-next-steps.tsx` (the bind dialog) changed.

### Tests
- New: `tests/where-agents-answer.test.tsx` (the card at the four levels) and
  `tests/where-agents-answer-tab.test.tsx` (the closed states and the D-538 check), 37 tests;
  `tests/support/channel-rules.ts`; `e2e/p6-chl-3-where-agents-answer.spec.ts` (3 journeys × light and dark ×
  390 and 1280 px: no horizontal scroll, no serious axe violation).
- **Seen failing first:** written after the code. With the seven wiring files put back to `c9eec0b1`, 10 of the 37
  failed (the closed states, the bind dialog, the General tab, the topic page). The other 27 render the new card
  directly, whose files don't exist on the base. The e2e spec's first run failed on a real axe violation
  (`label-content-name-mismatch` on the limit's button), fixed in the product.
- Changed for the new card: `agent-next-steps`, `channels`, `tracker-attach`, `tracker-bot-credentials` and
  `tracker-integration` tests mock the new reads, and one expected picker query gains `agent_id=a1`;
  `e2e/support/mock-api.ts` answers the new reads; `ia-4` and `refine-16` locate **Save** with `exact: true`
  ("Save member limit" matched the substring). Nothing was skipped, removed or loosened.

### Gate (commands and results; all through `scripts/dev/test.sh p6-chl-3` or `heavy.sh p6-chl-3`)
- `web vitest` on 37 files (the two new ones, the touched pages' existing ones, and the drift four
  `audit-actions`, `arbitrary-values`, `ui-text`, `labels`): **571/571**.
- `web playwright … --project=mocked`:
  - `fix-314-agent-chats tracker-pings instance-integrations automations fix-127-mattermost agent-tabs refine-16
    admin-settings ia-4 fix-248-webhook-secret`: 216 passed, 8 failed (the two **Save** locators above);
  - after the fix, `ia-4 refine-16 p6-chl-3-where-agents-answer stage4-routes stage4-axe` filtered with `-g
    "ia-4|refine-16|p6-chl-3|chat-platforms|ws-settings"`: **89/89**;
  - `fix-277-reader ia-navigation admin-attention agent-fill-pane tool-problems`: **152/152**.
  - The last two small wording edits (apostrophes, "this private channel") came after these runs; the vitest run,
    typecheck, lint and the new spec once more (**12/12**) came after them.
- `pnpm run typecheck`: clean. `pnpm exec eslint src tests e2e`: 0 errors, 7 warnings, none in a file of this
  lane (ESLint on the changed files alone is clean).
- `bash scripts/guards/run-all.sh`: all passed. `python3 scripts/extract-schema.py --check`: up to date.
  `cargo fmt --all --check`: clean. No clippy (no crate touched).
- Not run: `scripts/e2e/*.sh` and the real-stack Playwright project (their specs have no locator the new card makes
  ambiguous, by search), the production project, the rest of the web suite (GitHub CI).

## After P6-CHL-2 (2026-12-01)

Local master `8ea105eb` (P6-CHL-2) is merged in (`df25689e`), with no conflict. This section replaces *Left for
P6-CHL-2's merge* above: nothing of it is left.

- `pnpm run gen:api` on the merged tree leaves no diff: master's `schema.d.ts` already matches its
  `web/openapi.json`.
- `Closed` is now `components["schemas"]["Closed"]`; `SpaceBinding` and `MySpace` are the generated types;
  `useMySpaces` sends `agent_id` without a cast, and the two return-type annotations added for the local type are
  gone. No `TODO(P6-CHL-2)` is left in `web/`.
- **A count that isn't told** (`SpaceBinding.closed` for a space that isn't a public channel, as built, C-1225):
  the product code already printed no number there, so only a comment was added: "~<name> has more members than
  agents here answer." The limit is left out of that sentence too, and its level with it; the link to the level's
  page stays. **Add to a channel** and the 422 `space_closed` show the count and the limit when the API sends
  them. No other screen reads `member_count` from `Closed`; the rules picker's "N members" shows only when the
  item has a count. `14 §16` says so.
- What else P6-CHL-2 built needs nothing here: `agent_id` needs `can_own` on the agent and a served
  organization, and the picker is only offered to the workspace's own-right owners on an unpaused presence.
  Nothing was widened.
- **Fixtures:** `closed: null` on the bindings of `e2e/support/mattermost-flow.ts` and of the `agent-chats`,
  `agent-next-steps` and `channels` tests. The new spec's and the new tab test's bindings already had `closed`.
- **Test added:** one case in `where-agents-answer-tab.test.tsx`, a `too_many_members` without `member_count`.
  It passed on its first run (the behaviour was already there), so it was not seen failing.

**Gate on the merged tree** (through `test.sh p6-chl-3` / `heavy.sh p6-chl-3`):
- the same 37 vitest files: **572/572**;
- `web playwright … --project=mocked`: `ia-4 refine-16 p6-chl-3-where-agents-answer stage4-routes stage4-axe`
  with `-g "ia-4|refine-16|p6-chl-3|chat-platforms|ws-settings"` **89/89**; `fix-277-reader ia-navigation
  admin-attention agent-fill-pane tool-problems` **152/152**; `fix-314-agent-chats tracker-pings
  instance-integrations automations fix-127-mattermost agent-tabs refine-16 admin-settings ia-4
  fix-248-webhook-secret` **224/224**;
- `pnpm run typecheck` clean; `eslint src tests e2e` 0 errors (the same 7 warnings in other files);
  `scripts/guards/run-all.sh` all passed; `extract-schema.py --check` up to date; `cargo fmt --all --check` clean.
- Not run: as above (real-stack and production Playwright, `scripts/e2e/*`, the rest of the web suite).
