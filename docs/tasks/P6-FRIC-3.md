# P6-FRIC-3: Tool problems in the dashboard — the two pages (Administration and the organization), the issue page, triage with bulk actions and Undo, Copy feedback, settings and sharing (phase 6, P6-FRICTION, D-472, D-525, D-526, D-527(h), C-1196..C-1204, SEC-181)

## Why
Administrators need a work queue for the problems agents report (`docs/tasks/P6-FRICTION.md` §Dashboard): a list laid
out and used like Sentry's issues page, an issue page with the numbers, the reports and the history, triage one at a
time or in bulk with Undo, and **Copy feedback** on every row and issue page (D-525). The instance and each organization
triage separately (D-526). The API is P6-FRIC-1A, 1B and 2; this brief draws it.

Read first:
- `docs/14-web-dashboard.md` **§Tool problems** (all of it: it is the screen spec), §Visual design (tokens, primitives,
  page patterns, both themes, 390 px), §Information architecture (topics, the rails), §Organization (Manage is a
  place; members are redirected), §Instance administration (the rail groups, Settings live in their topics);
- `API_CONTRACTS` **C-1196..C-1204** (the DTOs and routes; C-1205 is P6-FRIC-4's);
- `P6-FRICTION.md` §Triage and §Dashboard for intent; `17` SEC-181 (2), (5);
- `web/src/lib/routes.ts` (`ADMIN_RAIL_GROUPS`, `ORG_RAIL_GROUPS`, `visibleTopics`), `web/src/lib/url-state.ts`
  (`writeUrl`, D-521), `web/src/components/ui/*` (the primitives), an existing list page with filters in the address
  (for example the workspace Activity page) and an existing admin page with a settings fold.

## Scope

### 1. Places and routes
- Administration: `web/src/app/admin/tool-problems/page.tsx` and `…/[id]/page.tsx`; the entry **Tool problems** in
  `ADMIN_RAIL_GROUPS`' THIS INSTALLATION group after Health & runners.
- Organization: `web/src/app/o/[org]/tool-problems/page.tsx` and `…/[id]/page.tsx`; the entry in `ORG_RAIL_GROUPS`'
  Oversight group after Data, visible to owners and admins (members are redirected by `ManageGate` like every Manage
  address).
- One set of components under `web/src/components/tool-problems/` serves both, with a `scope` prop
  (`{ kind: "instance" } | { kind: "org", org }`) that picks the routes and hides what the organization cannot do
  (merge, delete, edit, split, the organizations column, the failed-operations fold, the settings fold). Never a second
  copy of a component per scope.
- API calls only through `openapi-fetch` with the generated types.

### 2. The list
As `14 §Tool problems` › The list: status tabs with counts; search; filter chips; sort; rows as a `ResponsiveTable`
(cards at 390 px) with badges, the sparkline, the counts and dates, versions, status in All; the row's **Copy feedback**
button and `…` menu; the `EmptyState`/`Loading`/`ErrorState` per tab.
- **State in the address**: `tab`, `q`, the filters, `sort` and `cursor` through `writeUrl` (D-521; never a raw
  `history.pushState`, the guard refuses it). Back returns to the view; a bookmarked address opens it.
- **Bulk bar** with Resolve (Now · In the next version), Ignore (Forever · 7/30/90 days · Until N more agents),
  Unresolve, Mark reviewed, and on Administration Merge… and Delete… with their confirmations' exact sentences
  (`14 §Tool problems`). At most 100: "Select all on this page" never selects beyond the page.
- After an action, rows that left the tab disappear and a toast offers **Undo** (`POST …/actions/{action_id}/undo`);
  per-issue `changed` results are listed in words; `undo_expired` says "Too late to undo: change it back by hand."
- Administration only: the closed fold **Most failed operations (7 days)** (C-1204).

### 3. The issue page
As `14 §Tool problems` › The issue page: header with ref, badges, status and the actions; Resolve and Ignore
`FormDialog`s with their choices, the version field (validated client-side as semver or a 40-hex commit by the issue's
target, the server still decides) and the optional one-line note (≤ 300); the menu; the numbers (an organization's
own and "All organizations"), the 30-day graph coloured by version, breakdowns, Affected, error signals, the reports
with **Load more**, the flagged-report notice, the hidden counts, evidence links where returned, the history, Split….
The known-issue section is P6-FRIC-4's: leave a placeholder-free page (nothing rendered) that it can add to.

### 4. Copy feedback (D-525)
On every row and the issue page: fetch `GET …/export` (text), write it with `navigator.clipboard.writeText`, then the
toast with the counts from `X-Aurora-Reports-Included` / `-Omitted` and the sentence about checking it before posting
it anywhere public. When the clipboard is refused (permissions, an insecure context, a thrown error), open a `Dialog`
with the text in a read-only, focused and selected text area, a **Copy** button and the same sentence. One hook
(`useCopyFeedback`) used everywhere.

### 5. Settings and sharing
- Administration: a **Settings** fold on the page rendering the `tool_problems` section with `SettingField`s (C-772's
  shape; the Helm lock badge as everywhere), saving through `PUT /v1/admin/settings/tool_problems`.
- Organization: the sharing switch with its label and help (`14 §Tool problems` › Settings), `PATCH /v1/orgs/{org}`;
  owners and admins only.

### 6. Primitives
Add **`Sparkline`** and **`BulkBar`** to `web/src/components/ui/` and document them in `14 §Visual design` › Page
patterns (the rows are already planned there: remove "planned" once built). Tokens only, both themes; `Sparkline` has a
text alternative; `BulkBar` is sticky and becomes a card at 390 px.

### 7. Text is text (SEC-181 (2))
Every report field, title, description, note and target is rendered as a text node: no `dangerouslySetInnerHTML`, no
Markdown renderer, no auto-linking. Evidence links are built from ids the API returned, never from report text.

## Not in this brief
Known issues (P6-FRIC-4); any API change (ask the Orchestrator if a contract is missing a field; never invent one).

## Tests that fail first
`18 §Tool problems` › **Dashboard**, as `web/tests/tool-problems-*.test.tsx` (vitest) and
`web/e2e/tool-problems.spec.ts` (Playwright, `--project=mocked`). The §Deliverables triage acceptance for this brief:
- the tabs, search, filters, sorts and bulk actions with their state in the address, Back returning to the view;
- Undo (restores; per-issue `changed`; `undo_expired`);
- the issue page's history;
- on both dashboards (the organization's without merge, delete, edit, split and the organizations column), in both
  themes and at 390 px (no horizontal scroll), axe clean.
And for Copy feedback: the button on a row and on the issue page; the toast's counts and sentence; the dialog when
`clipboard.writeText` rejects, with the text selected. And: report text with `<script>`, Markdown and a link renders as
text; the sharing switch and the settings fold; the empty, loading and error states.

## Tests move with the UI
- Every test that sees the rails (`ADMIN_RAIL_GROUPS`, `ORG_RAIL_GROUPS`, rail snapshots, the Ctrl K entries, the
  route list), a changed primitive or the regenerated `schema.d.ts` is updated in the same commit.
- Never skip, loosen or delete a test.

## Security review (before merge)
Security review with an Opus reviewer before merge (a short one), against SEC-181 (2) and (5): report text is never
rendered as HTML, Markdown or a link; the organization's pages show nothing of another organization; the copied text
is the server's, unmodified; the confirmation's warning is always shown.

## Placement
- Size **L**. One Sonnet lane (`nextjs-developer`).
- **Depends on**: P6-FRIC-1B merged (every route but the failed-operations one). Runs beside P6-FRIC-2; the
  failed-operations fold is built against C-1204 with a mocked route and merges after P6-FRIC-2.
- **Owns**: `web/src/app/admin/tool-problems/**`, `web/src/app/o/[org]/tool-problems/**`,
  `web/src/components/tool-problems/**`, `web/src/components/ui/{sparkline,bulk-bar}.tsx`, the two rail entries in
  `web/src/lib/routes.ts`, the tests above, and the `14 §Visual design` rows.
- P6-FRIC-4 starts after it merges (it adds the known-issue section to the issue page).
- **Lane gates**: `scripts/dev/test.sh <lane> web vitest` on the new and touched test files, `scripts/dev/test.sh
  <lane> web playwright web/e2e/tool-problems.spec.ts --project=mocked`, TypeScript check and lint through
  `scripts/dev/heavy.sh`, `bash scripts/guards/run-all.sh`. CI is the full gate (the production build included).

## Numbers
- D-472(c), (d), D-525, D-526, D-527(h), (i).
- C-1196..C-1204 (consumer).
- SEC-181 (2), (5).
- No migration.

## Completion report
(lane `p6-fric-3`, Sonnet, 2026-11-29.)

### Components and the scope prop
One set under `web/src/components/tool-problems/` serves both dashboards. `ProblemScope` (`lib/api/tool-problems.ts`) is
`{ kind: "instance" } | { kind: "org", orgId, slug, name }`: it picks the routes and hides what an organization cannot do
(Merge, Delete, Edit, Split, the Organizations column, the failed-operations and settings folds; the issue page also
needs the server's `can`). `ProblemList` and `ProblemIssue` are the two pages; `OrgProblemScope` is the owner/admin gate;
`useCopyFeedback` (every Copy feedback), `useTriage` (action, Undo, per-issue results); `dialogs.tsx`, `problem-rows`,
`list-toolbar`, `filters` (the address, through `writeUrl`), `issue-sections`, `issue-reports`, `evidence`,
`failed-operations`, `settings` (the settings fold and the sharing switch). Four routes; the two rail entries.

Primitives: **`Sparkline`** is new. **`BulkBar` already existed** (`ui/bulk-bar.tsx`, P5-REFINE-19, Expert only), so it
was extended rather than built twice: `alwaysOn`, `onSelectAll`, `sticky`, `bulk` now optional; `BulkCheckbox` takes
`alwaysOn`. Accounts, Automations and People are unchanged. Also: `ResponsiveTable fit`, `Fold onToggle`,
`useSettingsSection(section, enabled)`. `14 §Visual design` rows updated.

### Choices within the spec
- The list is six columns: versions, and in **All** the status, sit in the row's first cell, because as columns of their
  own the table scrolled inside its card at 1280 px and hid the row's actions (the Playwright spec now checks this).
- Failed operations: `agents` and `organizations` are the **peak of any one day** in the window (C-1204, as P6-FRIC-2
  amended it), so they are one column **Peak per day**; the version sits under the operation. `14` now says so.
- The settings' labels and help are the API's field words (C-972): "Agents may report tool problems", "Keep tool
  problem reports for". `14` quotes slightly different sentences.
- "n were deleted after 90 days": the contracts give an organization no retention value, so Administration names the
  days it read from the settings, and otherwise the page says "by retention".
- Merge, Delete and Split also say "This can't be undone." (C-1200). **Ignore instead** ignores forever from the bulk
  bar, and opens the Ignore dialog on the issue page.
- Evidence links are resolved when asked for (**Show evidence links**): conversation → agent → workspace →
  organization, each through its own route and checks. The request-log link is the workspace's Activity page filtered
  to the agent (there is no per-request page).

### Settled with the Orchestrator (2026-11-29, "1a 2a")
1. **Graph in one colour**, with the Version breakdown beside it; `14` amended. C-1196 gives `daily: int[30]` (totals
   only) and totals by version, with no count per day and version, and no field was invented.
   **Follow-up: colour the graph by version.** It needs a contract field first (`daily_by_version`: the 30 daily counts
   for each version, per dashboard, in the API and C-1196), then the chart.
2. **The badge reads "A policy decision"**; `14` amended. `§Vocabulary` retires "Policy" and `tests/ui-text.test.ts`
   refuses it as a label; the guard is unchanged.
3. P6-FRIC-2 (master `cb3ad4b0`) is merged into this branch: `failed_calls` and the failed-operations route and item use
   the generated types of `schema.d.ts`; the hand-written ones and the cast are gone. The names matched. The browser
   tests still answer the route with a mock.

### Tests, by acceptance item
Fail first: the six `web/tests/tool-problems-*.test.tsx` files were run before any component existed and all six failed
(unresolved imports of `@/components/tool-problems/*`). Individual assertions changed afterwards where the test was
wrong, or where the layout or the P6-FRIC-2 note changed what the page shows. The one defect found in review (below)
has its own test, seen failing on the written code.
- **Tabs, search, filters, sorts in the address, Back**: `tool-problems-list` ("opens on Unresolved…", "writes the tab,
  sort, search and filters to the address…", "shows each active filter as a chip…", "opens a bookmarked address… and
  Back returns…", "pages with the cursor…", rows, row menu, empty tabs, loading and error).
- **Bulk actions, Undo, `changed`, `undo_expired`**: `tool-problems-bulk` (bar, 100 limit, each action's body, "offers
  Undo…", "lists in words the issues an Undo left alone…", "says an Undo came too late", merge, delete and Ignore
  instead, the organization's bar, Resolve in version).
- **Issue page and history**: `tool-problems-issue` ("tells the history newest first…", header, numbers, graph,
  breakdowns, Affected, signals, reports and Load more, flagged, hidden, evidence, edit, split, delete, merge, the
  organization's page).
- **Copy feedback**: `tool-problems-copy` (exact text, counts and sentence on a row and the page; the dialog with the
  text selected for a refused, a throwing and a missing clipboard; Copy again; a failed export).
- **Text is text**: `tool-problems-text` (`<script>`, Markdown and links on both pages; no component can render HTML or
  Markdown; nothing of another organization after switching).
- **Settings, sharing, failed operations, rails, primitives**: `tool-problems-settings`.
- **Both dashboards, both themes, 1280 and 390 px, no horizontal scroll, axe**: `web/e2e/tool-problems.spec.ts`
  (mocked), 24 passed; `stage4-routes` and `stage4-axe` filtered to the two new routes, 4 and 4 passed.
- Updated for the new rail entry: `context-switcher`, `places`, `roles`, `visible-topics`; `e2e/ia-navigation` and
  `e2e/places`; `e2e/support/mock-api.ts` (both routes, `share_tool_problems`).

### Gate (minimal; the full pipeline, the production build included, is left to CI)
All of this ran **after master with P6-FRIC-2 was merged in**: vitest on 22 new and affected files, 259 passed (the drift
guards `audit-actions`, `arbitrary-values`, `ui-text`, `labels` among them); mocked Playwright `tool-problems` 24,
`ia-navigation` 60, `places` 22, and `stage4-routes` and `stage4-axe` filtered to the new routes 4 and 4, all passed.
`pnpm typecheck` clean; `pnpm lint` 0 errors (7 warnings, none in files of this lane); `extract-schema.py --check` up to
date; `guards/run-all.sh` passed. This lane changed no Rust.

Screenshots (both dashboards: list, bulk bar, folds, issue page, refused clipboard; light and dark; 1280 and 390 px):
`/tmp/claude-1000/-home-alex-orca-workspaces-aurora-p6-fric-3/fd132e2a-479c-4faa-92e7-a92efe74bb2a/scratchpad/shots/`
(not committed; `AURORA_SHOTS=<dir>` on the spec makes them again). The settings fold's words in them are the mock's.

### Security notes (SEC-181 (2), (5))
- Every report field, title, description, note, target, maintainer, address, name, version and model is a React text
  node or a form value. No `dangerouslySetInnerHTML`, Markdown renderer or auto-link (a test reads the sources).
  Maintainer addresses are text. The only links are internal, built from ids and slugs the API returned.
- An organization's pages call no `/v1/admin/` route (asserted). Query keys carry the dashboard. **Found and fixed in
  this lane**: the list kept the previous result while refetching, so after a switch of organization the first one's
  rows stayed under the second's heading until its list arrived. The kept result is now limited to the same dashboard,
  and the organization's page is keyed by it, which also drops messages, dialogs and a copy text.
- The copied text is the response body as text, written to the clipboard or shown in a read-only field, unchanged.
- The delete warning is the dialog's required description, from the bulk bar and from the issue page; the copy warning
  is in both the toast and the refused-clipboard dialog.

### Security review: the fixes (2026-11-29)
Everything else passed (text-only rendering, organization isolation, instance-only actions, Copy feedback, guards).
1. **The sharing switch's help said the opposite of what happens.** "Turning it on doesn't share reports written while it
   was off" came from `14`; sharing is decided when a report is read (D-527(f), SEC-181 (2), C-1196, C-1198), so turning
   it on also shows the older reports. This switch is the organization's consent, and the lane had copied the sentence
   without holding it against the contract. It now reads "…Turning it on also shares the reports written while it was
   off.", in `settings.tsx`, `14` and the test.
2. The organization's issue page is keyed by organization and issue, as the list page is by organization: with both
   organizations cached, a dialog and its typed note stayed open on the other one's page.
3. `14`: the failed-operations fold's agents and organizations are the peak of one day (C-1204).

Fail first: `tool-problems-settings` ("has its label and help, and saves the one setting", with the new sentence) and the
new `tool-problems-org-page` ("carries no dialog over when the organization in the address changes", the old dialog
still on screen) both failed before the change. Gate after it: vitest `tool-problems-settings`, `tool-problems-org-page`
and the four drift guards, 39 passed; `pnpm typecheck` clean; `pnpm lint` 0 errors (the same 7 warnings, none in this
lane's files); `extract-schema.py --check` up to date; `guards/run-all.sh` passed. Playwright was not run again.
