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
(lane: the components and their scope prop; screenshots of both pages in both themes at 1280 and 390 px; the test names
for each acceptance item; anything the contracts lacked and how it was settled with the Orchestrator.)
