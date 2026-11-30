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
