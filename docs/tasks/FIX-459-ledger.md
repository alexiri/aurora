# FIX-459 ledger

## Files reviewed
(kept up to date; also files where nothing changed)

- e2e: stage4-routes, stage4-axe, stage2-narrow, agent-access, agent-evals, agent-header-widths

## Ledger

| File | Test | Action | Reason; covered by |
|---|---|---|---|
| e2e/stage4-axe.spec.ts | every route, 1280 px and the named routes at 390 px, both themes (the per-route tests) | dropped (moved) | a second visit of the same route; stage4-routes does canvas, axe at 1280 and 390, and scrolling in one visit |
| e2e/stage4-axe.spec.ts | connector, Access-tab and Evals screens, both widths and themes | dropped (moved) | second visit; stage4-routes "screens inside a page" checks canvas, axe and scrolling at both widths |
| e2e/stage4-axe.spec.ts | `/o/acme/w/main/apps` and `/o/acme/apps?tab=accounts` › each tab (both themes) | dropped | copy: every tab is in `ROUTES` (ws-apps-*, org-apps-*); the dark icon variant is tests/app-icon.test.tsx "renders the app's icon route, and the dark variant too" |
| e2e/stage4-axe.spec.ts | agent Chat tab at 1280 and 390 px | dropped | copy: route `ws-agent` (opens on Chat: agent-tabs "a hosted agent opens on Chat"), axe at both widths |
| e2e/stage2-narrow.spec.ts | the whole file (four pages, connector, Access and Evals screens, the tab strip at 390 px) | dropped | copy: stage4-routes checks the same pages and screens at 390 px; the tab strip is agent-tabs "one line per row … no horizontal scroll" |
| e2e/stage4-routes.spec.ts | agent Computer tab with a failed start, per width | repaired (merged) | layout per width: one visit per theme, narrowed |
| e2e/stage4-routes.spec.ts | admin runners Start diagnostics drawer, dark; sidebar background, dark | dropped | layout does not depend on the colour scheme |
| e2e/stage4-routes.spec.ts | all screenshots (p4-mcon-3, fix-022, fix-029) | dropped | pictures nobody reads |
| e2e/agent-access.spec.ts | an action the app asks about first by default … (all four) | dropped | copy: tests/accounts.test.tsx "(P5-TOOLASK) the row says Asks first (app default) and offers Allowed as the override"; theme/axe/scroll: stage4-routes |
| e2e/agent-access.spec.ts | an organization's Read only limit shows the changes as Blocked (all four) `security` | dropped | copy: tests/accounts.test.tsx "is text for someone who may not change the access" (seen failing with the table made editable) and "opens the same table … reasons appear only where something else decided" |
| e2e/agent-access.spec.ts | row layout at 390 px, dark | dropped | layout does not depend on the colour scheme (light stays) |
| e2e/agent-evals.spec.ts | a run's page shows what changed (all four) | dropped | copy: tests/evals-page.test.tsx "a run's page shows results, the reason in words and only the changed configuration fields"; theme/axe/scroll: stage4-routes |
| e2e/agent-evals.spec.ts | question-dialog / schedule-dialog fits (all eight) | dropped | copy: stage4-routes "agent Evals question-dialog / schedule-dialog"; cron words: tests/evals-page.test.tsx "describes the common shapes" |
| e2e/agent-evals.spec.ts | the page lists questions, the judge, runs and schedules (four) `security` SEC-116 | repaired | repeated per width and theme; one phone test keeps the stacked list and the storage/URL check, the rest is stage4-routes and tests/evals-page.test.tsx |
| e2e/agent-evals.spec.ts | the screens list is the one the other suites run | dropped | a constant against its own value |
| e2e/agent-header-widths.spec.ts | every test, dark | dropped | layout only; light runs the same widths |
| e2e/skill-libraries.spec.ts | each screen × 1256/768/390 px × theme (themed, no scroll, accessible) | repaired (merged) | one visit per screen and theme, narrowed; same checks. These screens carry library data the route sweep's mock has not |
| e2e/skill-libraries.spec.ts | no diff scrolls sideways (dark) | dropped | layout does not depend on the colour scheme |
| e2e/skill-libraries.spec.ts | Load more lists the skills of the next page | dropped | copy: tests/skill-library.test.tsx "lists every catalogue page: Load more follows next_cursor (FIX-100)" |
| e2e/skill-libraries.spec.ts | add a GitHub page address → check → add (both widths) | dropped | copy: tests/skill-libraries-ui.test.tsx "step 2 shows what Aurora found … Add library saves what was found" (same URL and body) |
| e2e/skill-libraries.spec.ts | edit → add a token → saved (both widths) `security` | dropped | copy: tests/skill-libraries-ui.test.tsx "with no token: says so and offers Add a token" (PATCH body) and "with a token saved: says since when; Replace reveals a secret field" (password field, token never shown) |
| e2e/skill-libraries.spec.ts | an update from the instance library → Approve (both widths) | dropped | copy: tests/skill-libraries-ui.test.tsx "shows the badge … Approve applies exactly the reviewed content" |
| e2e/skill-libraries.spec.ts | Administration › Skills holds the libraries and settings (both widths) | dropped | copy: skill-libraries-ui "lists the instance's libraries as cards", "says there are none and adds through the admin routes"; the redirect: tests/legacy-routes.test.ts and e2e/ia-navigation; "Defaults no longer" pins history |
| e2e/fix-027-shots.spec.ts | every test (the whole file) | dropped | existed only to take pictures |
| e2e/*.spec.ts (all others) | every `page.screenshot` and its `*_SHOTS` helpers | removed (tests stay) | pictures nobody reads in CI or a script |
