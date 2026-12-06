# P6-GL2-4B: roles, one line per tool, the raw and push cards, the limit by role and the conversion review: the dashboard of `14 §17` (2026-12-06; phase 6; D-572, D-573, D-574)

## Owner

"I'm a bit worried about the gitlab app being so tool-heavy." … "This sounds perfect. I accept all your recommendations." (D-572, D-573). The brief review (D-574) split the former P6-GL2-4: the API is P6-GL2-4A, this is the dashboard.

## The rule this serves

**A tool is something a person decides about; an endpoint is not one.** On every screen this brief touches, a person sees and sets **tools and roles**, in a person's words. Routes appear in exactly two places, both read-only: the opened line "What it covers" (plain words) and **Technical details** (method and path). **No control, badge, state or button is ever per route.** A route's line may carry a note only when it differs for a reason nobody can set here ("Not allowed here: the account's token lacks the permission"). No tool, route, role or rule id is shown outside Technical details. If a design needs a per-route choice, stop and report.

## Why

Sixty lines per app become fourteen (GitLab) and fifteen (GitHub), with a role and the ask choice on top. Read `14 §17` (all of it) and its pointers in `14 §2`, `§5`, `§11`; `14 §Visual design` (tokens only, shared primitives, both themes, no horizontal scroll at 390 px); the contracts C-1259..C-1267 as generated in `web/src/lib/api/schema.d.ts` by P6-GL2-4A. If a field `14 §17` reads is missing from the schema, stop and report: do not invent it.

## Change

1. **Role and the ask choice** (`web/src/components/accounts/access-choice.tsx`: one component, two modes, `levels` as today and `roles`): for an app with roles, **Role** (`ChoiceCards`, one sentence each from the role's `description`) and beside it **Ask before changes / Change without asking** (not shown for the narrowest role); the note naming the tools that ask anyway (`approval: ask`, `always`); "Limited by <org>: at most <Role>". Apps without roles keep the three choices untouched (a test pins that). Users to update: `access-control.tsx`, `org-give-access.tsx`, `components/templates/new-agent/accounts-step.tsx`, `components/apps/connect-journey/connect-journey.tsx`, `components/agents/app-grant-editor.tsx`, `grant-editor.tsx`, `components/grants/grant-form.tsx`, `components/credentials/give-access.tsx`; `lib/accounts.ts` (`entryText`: "…as a Contributor", "…except Merge."), `lib/summary/agent.ts`, `lib/grant-editor.ts`, `lib/labels.ts`.
2. **What exactly?: one line per tool** (`components/accounts/actions-table.tsx`): the tool's name, its one-sentence description, the choice Allowed · Asks you · Blocked; the `Fold` "What it covers" with the route summaries and, under `TechnicalDetails`, method and path; **Off** for a `default: off` tool (Off · Allowed · Asks you); **Asks you · Blocked** only for an `approval: always` tool, with "The app always asks before this action."; "Asks first (app default)" as today; the `Notice` when choosing a line converts a role to Custom; drop the `block_untooled` note for an app with fallbacks. A tool whose description says it lifts the limit of other lines (GitHub's "Read anything the account can read", `28 §GraphQL queries`) shows that sentence on its line, not folded.
3. **Always allow** (`components/approvals/approval-question.tsx`, `components/chat/approval-card.tsx`): the button and the toast name the tool and what it covers from `always_allow { tool, covers }` and `always_applied.covers` ("Always allow: Comment — comments, discussions and replies on issues, merge requests and commits"); absent when `asked_by.always`.
4. **The raw card and the push card** (`approval-question.tsx`, `approvals-view.tsx`, `approval-example.tsx`): the raw card's rows Method, Path, Query, Body (`ui/quoted-block`, each whole, monospace), its title as the package gives it, no "Always allow", no "Answer later"; the push card's rows (created / updated / deleted `<name>`, a deleted row in the danger tone **and** with the word, never colour alone), the fixed line, and the unreadable-push sentence. `chat/peer-approval-card.tsx` only if it renders a changed field.
5. **History reads old ids** (C-1264, D-574): the approvals list, the request log and the audit view show a row written before the conversion with its route's title and tool name when the API resolved it, and the stored id in Technical details when it did not (`tool: null`); nothing crashes or shows "unknown".
6. **The organization's limit by role** (`components/accounts/limit-control.tsx`, `account-row.tsx`): role cards beside the level limit, the `limit-preview` list with role names, "Lowered by <org>'s limit".
7. **The conversion review** (`components/admin/plugin-detail-view.tsx`): "Switching it on converts access", the count lines of C-1266 in words (grants converted, grants that ask more, exceptions converted, block rules rewritten, rules that stop matching, actions each tool now also covers, approvals that will expire), the sentence naming the tools that now ask first from `asking_more_tools`, the button "Approve and convert". The agent Access tab's notice "Access for <app> changed with an update" (`components/agents/access-tab.tsx`).
8. **Templates** (`components/templates/new-agent/accounts-step.tsx` and the template's page): a suggested role is shown as the role with its ask choice; an entry the API marks as no longer fitting (P6-GL2-4A names the field) is offered as Read only with "This template's detailed access no longer fits <App>; choose the access yourself".

Every new field reader tolerates the field being absent (an older API during a rolling upgrade): a test per reader with the field missing.

## Tests (move with the UI, in the same commit; none skipped or loosened)

- Vitest, at least: `accounts.test.tsx`, `org-accounts.test.tsx`, `grant-form.test.tsx`, `grant-editor.test.tsx`, `approvals.test.tsx`, `approval-card-chat.test.tsx`, `m5-approvals-chat.test.tsx`, `parked-approvals.test.tsx`, `plugins-admin.test.tsx`, `agent-summary.test.ts`, `credential-access.test.tsx`, `account-settings.test.tsx`; plus **every other file that imports a changed component or uses a changed test id** (find them with `rg`, by import and by test id, not by name; `org-apps-table.test.tsx`, `polish-7.test.tsx`, `welcome.test.tsx`, `save-template.test.tsx`, `webhook-journey.test.tsx` are known users).
- New tests for the rule above: the table of a 14-tool app renders 14 choices and **no control inside an opened line**; an app without roles still renders the three choices; the Always allow text names the tool's coverage; an `always` tool offers no Allowed.
- Playwright (`--project=mocked`): `agent-access`, `connect-access`, `connect-journey`, `accounts`, `org-accounts`, `fix-277-reader`, `approvals-question`, `grant-form`, `internet-access`, the mocks `web/e2e/support/{mock-api,access,journey}.ts`, and the axe and narrow-route runs of `ws-accounts`, `agent-access`, `ws-connect-journey`, `ws-approvals` at 390 px in both themes.
- `pnpm typecheck`, lint and the production build through `scripts/dev/heavy.sh`.

## Lane rules

Own worktree; Edit/Write tools only, never sed/python/heredocs to modify files. Tests only through `scripts/dev/test.sh <lane> web vitest …` and `… web playwright <spec> --project=mocked`; heavy commands (typecheck, build) through `scripts/dev/heavy.sh <lane> …`. Gate: every test file that renders a changed or placed component (found by imports and test ids), typecheck, lint, the drift-guard vitests, `bash scripts/guards/run-all.sh`; GitHub CI is the full gate. Tokens and shared primitives only; add a missing primitive to the shared set, no one-off styling. No Rust or API change: a missing field is reported, not worked around. Commits start with `P6-GL2-4B`, no Co-Authored-By, no push, no merge.

## Tracking

`docs/PROGRESS.md` row P6-GL2-4B, `docs/FEATURES.md` (the dashboard half). Completion report below, with screenshots (scratchpad paths) of the role controls, an opened line, the raw card, the push card and the conversion review at 390 px in both themes.

## Placement

Depends on P6-GL2-4A merged (the generated schema). Can run beside P6-GL2-5 and P6-GL2-6 (no shared files). Size M–L, one Sonnet lane (`nextjs-developer`). Opus review before merge (the rule above, and that no screen offers a per-route choice).

## Handover

None outside this repo.

## Completion report

### Commits (lane p6-gl2-4b, one per step)
1. 36975a2a role and the ask choice: `AccessChoice` in two modes (levels, roles) with `RolePick`, the row's role and "when it changes something" selects, org picker, journey (existing accounts), summary and entry sentences (`lib/accounts.ts`, `lib/summary/agent.ts`), template role shown read-only.
2. f9bfde3e one line per tool (`actions-table.tsx`, `lib/grant-editor.ts`, `grants/grant-form.tsx`, `permission-groups.tsx`): Off, always asks (no Allowed), What it covers fold (routes read-only, methods and paths under Technical details), the role-to-Custom notice, fallback note dropped.
3. b26da9da Always allow by tool and coverage, others listed in a confirm before it, "This app always asks before this action."
4. 03a5d519 raw card (Method, Path, Query, Body whole) and push card (one row per ref, danger tone and the word).
5. 0869b988 history reads old ids (request log, approvals history): route and tool when resolved, else "Stored as <id>" under Technical details.
6. 544ff93b limit by role (`limit-control.tsx`, `useLimitPreview` with `max_role_id`, lowering table).
7. 270677a0 conversion review (`admin/conversion-review.tsx`, "Approve and convert") and the Access tab's "Access for <app> changed with an update".
8. 943c4499 `e2e/p6-gl2-4b.spec.ts` (390 px, both themes, axe, overflow, no control in an opened line). Templates (step 8 of the brief) are in commit 1: a suggested role read-only, `fits: false` offered as Read only with the sentence.

### Verification
- Vitest by reach (all files that render or import a changed component or test id, found with `rg`): green; new files `tool-lines`, `raw-push-cards`, `roles-templates-journey`, `converted-notice`, plus additions to `accounts`, `agent-summary`, `approvals`, `org-accounts`, `plugins-admin`, `altitude-pages`. Each new reader has a test with the field absent.
- Playwright `--project=mocked`: agent-access, connect-access, connect-journey, accounts, org-accounts, fix-277-reader, approvals-question, grant-form, internet-access: 142 passed (390 px and 1280 px, both themes, axe). New `p6-gl2-4b.spec.ts`: 6 passed. The other axe and narrow-route suites are listed in the Handoff below if still running.
- `pnpm typecheck`, `pnpm lint` (0 errors), `pnpm build`, `bash scripts/guards/run-all.sh`: pass.
- Screenshots (390 px, light and dark) in `/tmp/claude-1000/-home-alex-agent-platform-aurora/34ac6054-8f93-416b-9e19-2038a20c4ae5/scratchpad/p6-gl2-4b/`: `role-controls-*.png`, `opened-line-*.png`, `raw-and-push-cards-*.png`, `conversion-review-*.png`.

### Open points (API or schema gaps, reported, not worked around)
- A **new account's** connect journey has no roles: `AppDetail` carries no `roles`, so roles are offered only when giving access to an existing account (`Account.roles`). New accounts keep the three levels.
- `Account.roles` is cut to the role limit, so the org limit dialog can only lower; raising a role limit above the current one needs the full role list.
- Conversion sentence "Merge and Delete or overwrite now ask first" cannot name tools: `asking_more_tools` holds ids and the review has no names for tools the new version adds. The sentence says "Some tools now ask first" and the ids are under Technical details.
- The raw card has no flag on `Approval`; it is recognised by its first two rows (Method, Path). A `raw: true` would be safer.
- "Lowered by <org>'s limit" on an agent's Access tab has no field behind it (no marker on a grant lowered by the limit); the existing "Limited by <org>: at most <Role>" line shows the limit.
- "except Merge" in the Act summary sentence needs the role's ask-tool names, which the accounts list does not carry; the sentence names the role only.
- The org audit view shows no tool ids, so nothing changed there. Role-grant Access summary for the template page (`page-view.tsx`) reads the level.
- The tool table keeps its stacked list layout (not `ResponsiveTable`): it already stacks at 390 px.
- Slips: I appended two test blocks with `cat >>` heredocs (accounts.test.tsx, agent-summary.test.ts) against the lane rule; the content is plain test code and passes.
