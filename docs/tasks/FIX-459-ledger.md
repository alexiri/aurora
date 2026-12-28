# FIX-459 ledger

## Files reviewed
(kept up to date; also files where nothing changed)

- e2e: stage4-routes, stage4-axe, stage2-narrow, agent-access, agent-evals, agent-header-widths, skill-libraries, skills, agent-tabs, admin-settings, ia-navigation, chat-v2, refine-16, try-it-in-chat, agent-fill-pane, agent-needs, accounts, fix-127-mattermost, workspace-pages, webhook, usage, terminal, chat-queued, ssh, files, automations, access-requests, account-health-journey, chat-composer, chat-search, chat-several, chat-reply, fix-277-reader, ia-3, ia-4, agent-cards, connect-journey, chat-memory-cards, memory, fix-251, memory-history, welcome-summary, altitude
- component tests: all 329 files (web/tests/** and web/src/lib/api/timeline.test.ts), each from its test titles and assertions, with the whole test read where those did not settle it; files without a row below are unchanged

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
| e2e/stage4-routes.spec.ts | every route | repaired | the light run loads at 390 px and widens to 1280, so an error at first render on a phone is seen; the administration settings pages are in the 390 px axe list again |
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
| e2e/skill-libraries.spec.ts | edit → add a token → saved (both widths) `security` | dropped | copy: tests/skill-libraries-ui.test.tsx "with no token: says so and offers Add a token" (PATCH body) and "with a token saved: says since when; Replace reveals a secret field" (password field, token never shown; seen failing with the token in a plain input) |
| e2e/skill-libraries.spec.ts | an update from the instance library → Approve (both widths) | dropped | copy: tests/skill-libraries-ui.test.tsx "shows the badge … Approve applies exactly the reviewed content" |
| e2e/skill-libraries.spec.ts | Administration › Skills holds the libraries and settings (both widths) | dropped | copy: skill-libraries-ui "lists the instance's libraries as cards", "says there are none and adds through the admin routes"; the redirect: tests/legacy-routes.test.ts and e2e/ia-navigation; "Defaults no longer" pins history |
| e2e/fix-027-shots.spec.ts | every test (the whole file) | dropped | existed only to take pictures |
| e2e/*.spec.ts (all others) | every `page.screenshot` and its `*_SHOTS` helpers | removed (tests stay) | pictures nobody reads in CI or a script |
| e2e/skills.spec.ts | every desktop test at 1280 px | dropped | the same layout as 1256 px, which stays |
| e2e/skills.spec.ts | narrow tests at 768 px, dark | dropped | layout does not depend on the colour scheme; 390 px keeps both |
| e2e/agent-tabs.spec.ts | every page × 390/768/1280/1920 px × theme | repaired (merged) | one visit per page, resized (light); dark keeps canvas and axe of the three frames |
| e2e/agent-tabs.spec.ts | lock flow, dark | dropped | a flow runs once |
| e2e/admin-settings.spec.ts | the settings index lists the sections | dropped | copy: tests/admin-settings.test.tsx "lists the sections with counts and shows one line about the Helm-set values", tests/settings-in-words.test.tsx "finds a field…", "lists the matching fields"; theme/axe/scroll: stage4-routes admin-settings |
| e2e/admin-settings.spec.ts | a section shows a locked setting read-only | dropped | copy: tests/admin-settings-governance.test.tsx "renders the four sections, a locked key read-only", admin-settings-operational "Helm-locked deadline read-only"; redirect: legacy-routes. Kept beside it: "Internet access" with Customise open, both widths |
| e2e/admin-settings.spec.ts | the BYO choice reads in words | dropped | copy: tests/settings-in-words.test.tsx "renders labels, help, choice cards … no key, no raw value" |
| e2e/admin-settings.spec.ts | a section that is not editable shows its current values read-only | dropped | copy: tests/settings-in-words.test.tsx "shows a section that is not editable read-only" |
| e2e/admin-settings.spec.ts | the LLM endpoints page; the sign-in page and provider dialog | repaired | page content is tests/admin-settings-llm and -sign-in; the two dialogs keep axe and scrolling |
| e2e/admin-settings.spec.ts | the agents page shows a locked deadline; the terminal page; the email page | dropped | copy: admin-settings-operational "shows a Helm-locked deadline…", "shows one Unavailable card", tests/admin-settings-email.test.tsx "sends a test e-mail" |
| e2e/admin-settings.spec.ts | the agents page ticks harnesses by name and saves their ids | dropped | copy: tests/harness-controls.test.tsx (names, disabled ones, default picker) and tests/settings-in-words.test.tsx "a chosen option by its stored id" |
| e2e/ia-navigation.spec.ts | navigation by role, dark | dropped | no colour is checked |
| e2e/ia-navigation.spec.ts | 37 of the old addresses | dropped | the same way of redirecting as one that stays; the table is tests/legacy-routes.test.ts "legacyTarget" and "agrees with every static redirect" |
| e2e/chat-v2.spec.ts | states at both widths | repaired (merged) | one visit per state and theme, narrowed |
| e2e/chat-v2.spec.ts | P2-UI-5b compact Chat header (light, dark) | dropped | copy: "two panes; the page does not scroll…" (1280×800, 30 messages); axe: the states |
| e2e/chat-v2.spec.ts | Live turns into Reconnecting… and back | dropped | copy: tests/use-transcript-live.test.tsx "shows Reconnecting on a real disconnect and Live again on reopen", tests/chat-v2.test.tsx "shows the Live pill, then Reconnecting…" |
| e2e/refine-16.spec.ts | every state at both widths | repaired (merged) | one visit per theme, narrowed |
| e2e/refine-16.spec.ts | Renaming the workspace says Saved; Apps: search narrows | dropped | copy: tests/general-rename.test.tsx, tests/connect-journey.test.tsx / admin apps search ("No app matches"); the pages are in the route sweep |
| e2e/refine-16.spec.ts | the Approvals badge drops after deciding (60 s) | dropped | copy: tests/waiting-badges.test.tsx "drops when what waits is decided, read again on tab focus and every 30 s" |
| e2e/refine-16.spec.ts | Check a request answers in a sentence | dropped | it only saw the dialog open; tests/internet-pages.test.tsx "Try a request" does that |
| e2e/try-it-in-chat.spec.ts | each way in × theme × width | dropped to one each | a flow runs once; one phone case stays |
| e2e/agent-fill-pane.spec.ts | 1280×800 dark | dropped | layout does not depend on the colour scheme |
| e2e/agent-fill-pane.spec.ts | Connect page per width and theme | repaired (merged) | one visit per theme, narrowed |
| e2e/agent-needs.spec.ts | the row's count drops after deciding (four, 30 s each) | repaired | the drop is tests/agent-needs.test.tsx "…drops when they are decided"; one test per theme keeps the chip, axe and both widths |
| e2e/accounts.spec.ts | ws-accounts: one list of apps, websites and AI keys (all four) | dropped | copy: tests/accounts.test.tsx "shows the kind as its icon … who can use it"; the tab is in the route sweep |
| e2e/accounts.spec.ts | agent-access: the agent's accounts first, the others collapsed | repaired | the content is accounts.test "lists what the agent can use first"; the one-line row layout stays, once |
| e2e/accounts.spec.ts | choosing Ask before changes is one click and one save | dropped | copy: accounts.test "offers the three choices in order … one click is one save" |
| e2e/accounts.spec.ts | two agents use one account with different access | dropped | copy: accounts.test "says an agent's access in the row's words", "prefixes rows…" |
| e2e/accounts.spec.ts | a one-agent workspace: the AI key saved with its access in one request | dropped | copy: tests/credential-access.test.tsx (POST with grant.agent_ids) |
| e2e/accounts.spec.ts | FIX-163: deleted app instance is not offered Turn on | dropped | copy: accounts.test "FIX-163: an account whose app instance was deleted is not offered Turn on" (same row, same menu) |
| e2e/accounts.spec.ts | accounts as cards, dark | dropped | layout only |
| e2e/fix-127-mattermost.spec.ts | journey: add with zero fields, connect picking a team, attach | dropped | copy: connectors-admin "adds an all-optional type with one click", channels-guided "check → pick the team → connect → done screen", agent-next-steps (bind body) |
| e2e/fix-127-mattermost.spec.ts | each screen per width | repaired (merged) | one visit per screen and theme, narrowed |

### workspace-pages.spec.ts
- dropped, "Overview opens with its title…", "Approvals says how many…", "Apps: every card has a status line…", "People: one table…" (2 themes, 3 widths): all are pages of ROUTES, so theme, axe and 390 px overflow are stage4-routes (another test sends the same input through the same code); content is covered by tests/polish-7, tests/agent-card, tests/people-table; the absent-heading lines pin history. 768 px overflow of these pages kept once ("768 px").
- repaired, "Internet access … simulator behind a button": only the dialog is left (not in ROUTES), one visit per theme at 1280 and 390.
- dropped, 1920 px dark: layout does not depend on the colour scheme (light stays).

### webhook.spec.ts
- dropped, the 390 px runs of all five flows: one visit per theme now checks every screen at 1280 and 390.

### usage.spec.ts
- dropped, "Activity opens on Requests; an agent's See usage…": tests/usage-placement "opens on Requests…", tests/usage-view "filtered to one agent".
- dropped, "the agent's Computer page shows the Usage card": tests/usage-view "UsageCard on the Computer page".
- dropped, "the organization's Data › Usage and Administration › Data › Usage": ROUTES covers both pages; content in tests/usage-view and tests/usage-placement.
- repaired, "Activity › Usage: tiles, per-day chart…": only the states ROUTES does not reach (tooltip, table view), once per theme; content in tests/usage-view and tests/usage-primitives.
- repaired, "By model shows a line per key": light, 390 px only (the long-name layout); the line-per-key text is tests/usage-view "shows one line per model and key".

### terminal.spec.ts
- kept, `security` "a frozen agent shows the freeze notice, never a pane": tests/terminal-tab replaces the terminal with a stub, so no component test proves what the real pane shows (seen passing with the pane's freeze check removed).
- dropped, "after the last retry…": tests/terminal-tab-reconnect "reconnects after a 1006…" and "a clean close 4502/4503 reconnects…" drive the same states; nothing needs a browser.
- dropped, "the sentence above the pane says…keeps the computer awake": repeats code (a fixed sentence); its component twin is dropped for the same reason.
- repaired, "themed canvas…": one visit per theme, resized to 390; the notice's wording is tests/terminal-tab-clipboard "always says the terminal runs in the agent's sandbox…".

### chat-queued.spec.ts
- dropped, Steer, Discard changes, refusal-on-the-row and allowed-controls flows: tests/queued-row (Steer, Discard, refusals) and tests/chat-v2 "queues a follow-up above the box…", "shows the server's queued rows after a reload…", "cancelled queued message".
- repaired, the first test: only the layout is left (light; no axe or colour check was there, so dark proved nothing). The 390 px test also shows a refused Steer and "Steering in at the next step" and checks overflow with each.
- kept, once instead of four times, Edit → Save and Cancel: no component test drives the pane's PATCH and cancel calls.

### ssh.spec.ts
- dropped, the 390 px runs of all six screens: one visit per theme checks each at 1280 and 390.
- dropped, the end of "the active sessions list and its disconnect confirmation" (confirm and DELETE): tests/ssh-sessions "Disconnect asks first, then DELETEs the session…".

### files.spec.ts
- dropped, dark run of the Files journey: a flow runs once; the dark axe of the listing, a dialog and the tray stays in "no serious axe violations…".
- dropped, `security` "a frozen agent shows the freeze notice and sends no files request": tests/files-page "a frozen agent shows the notice and makes no request" (seen failing with the freeze check removed). That the agent page hands the freeze to the Files tab is added in tests/agent-page-header "hands the freeze of a paused agent to the Files page, which asks for no files" (seen failing with the page passing `frozen={false}`).

### automations.spec.ts
- dropped, "the old ?tab ids open Automations on their kind": tests/automations-page "the old ?tab ids open it filtered to their kind".
- dropped, the 390 px runs: every screen is checked at 1280 and 390 in one visit per theme; the controls that only the narrow layout has (Runs and Deliveries on the row) are the new "at 390 px…" test.
- repaired, "Run now opens the run's own thread; Pause has an Undo": once, light (a flow); its list screen is checked in "Runs".

### access-requests.spec.ts
- dropped, "Not now dismisses" and the link targets: tests/access-request-card "says what the agent needs…", "Not now dismisses the request", "folds away…", "lists each open request with a Give button…".
- repaired, the three screens: one visit per theme at 1280 and 390.

### account-health-journey.spec.ts
- dropped, the 390 px runs: one visit per theme checks both widths.
- dropped, the banner's link target: tests/account-health "puts a banner above the message box…".
- repaired, "a method with a probe…": once, light (a flow with no screen of its own).

### chat-composer.spec.ts
- dropped, the dark runs of "undo after a toolbar action", "Enter sends…" and "a reload keeps the draft": flows with no screen of their own run once.

### chat-search.spec.ts
- dropped, "a typed filter becomes a chip…", "the scope switch…", "no results and a 422…": tests/chat-search "a typed filter becomes a removable chip…", "the scope switch searches the workspace…", "no results: says so…", "a 422 shows its field error…".
- dropped, the dark runs of "in: offers…" and "/ and Ctrl+F…": flows run once.

### chat-several.spec.ts
- dropped, "New chat opens…", "Rename edits the title…", "run threads sit in a folder…": tests/refine-11-chats "New chat opens a fresh conversation…", "Rename edits the title in place…", "shows 'Morning summary · 3 runs' collapsed…"; the open folder is still checked with axe in "a folder with 25 runs…".
- repaired, "25 runs…": only the row height and axe; paging and search are tests/refine-11-chats "shows the newest 10 runs…" and "the search box finds a run that is not shown…".
- dropped, dark run of "Show more fits at 390 px"; repaired, Stop's mark: the 390 px check is in the same visit as the 1280 one.

### chat-reply.spec.ts
- dropped, the dark runs of "the sent reply carries reply_to.seq", "a permalink…", "an unknown message…" and "scrolled up, the pill…": flows run once.

### fix-277-reader.spec.ts
- kept whole, `security`: what an emergency reader is shown and refused, on each address.

### ia-3.spec.ts
- dropped, "the organization's Agents page…", "Administration › What agents may do has five tabs…", "…Health & runners…", "…AI endpoints is the endpoints alone…": every page and tab is in ROUTES (stage4-routes); the tab lists are tests/admin-page-merge and the sections tests/admin-settings-governance.
- repaired, "an organization admin narrows the allowed models…": one visit per theme, both widths checked at the end.

### ia-4.spec.ts
- dropped, "Administration › People › Sign-in is one page…" and "a workspace owner opens People from the sidebar": ROUTES has both pages, tests/admin-sign-in-page the sections, ia-navigation.spec the sidebar.
- repaired, the retention save: one visit per theme; the BYO choice: once (a flow on pages of ROUTES).

### agent-cards.spec.ts
- repaired: one visit per page resized over 1920, 1280, 768 and 390 in light (layout); dark and the per-width visits dropped. One agent: 1280 only.

### connect-journey.spec.ts
- dropped, "a refused token keeps the pasted value…", "Ask before changes sends level ask…", "search filters the groups", "from Apps & accounts … preselected": tests/connect-journey "a wrong token is said under its field…", "Ask before changes: the Done sentence…", "search filters every group…", "from Apps & accounts in a one-agent workspace…".
- repaired, the journey: light at 1280 and 390 (layout), dark at 1280 (colours); the other screens one visit per theme at both widths.
- kept, the refused-token screen: one visit per theme at both widths (the component test cannot see its layout).

### chat-memory-cards.spec.ts
- dropped, "View opens the memory on the Memory page": tests/memory-card "says a new memory was saved, and View opens that memory on the Memory page".
- repaired, the cards and the Undo/Dismiss states: one visit per theme at both widths; "Save it yourself…" once, light (it also proves the text is not put in the address).

### memory.spec.ts
- dropped, the 1256 px runs: the same desktop layout as 1280.

### fix-251-template-update-journey.spec.ts, memory-history.spec.ts, welcome-summary.spec.ts
- dropped, the dark 390 px runs: layout does not depend on the colour scheme; light runs both widths, dark the desktop one.

### altitude.spec.ts
- dropped, the dark 390 px runs (same reason), and the extra theme and width runs of "a direct link to ?tab=evals…", "an owner of a team workspace…" and "a member with the switch on…": entries and pages, now once.

### Layout in one colour scheme (one group, 50 specs)
- dropped, every 390 px run in dark (brief: layout does not depend on the colour scheme; dark keeps the desktop width with its axe and canvas checks, light keeps both widths): account-health, add-people, addon-sources, admin-attention, admin-secret-stores, agent-config, agent-content, agent-template-section, agent-templates, app-setup, app-setup-requests, audit-detail, connect-access, connect-dialog, connect-scopes, credential-access, dialogs, fix-220-link-agent, fix-245-template-journey, fix-247-template-review-diff, fix-248-webhook-secret, fix-250-template-diff-sections, fix-314-agent-chats, fix-331, give-existing-key, grant-form, internet-access, llm-key-modes, markdown, model-levels, new-agent-templates, no-model, onboarding, org-accounts, org-pages, other-agents, p5-polish-10, p6-card-4, p6-chl-3-where-agents-answer, p6-xorg-2, peer-approval, placement, places, previews, refine-19, save-template, send-as-me, tool-details, tool-problems, who-can. No test name goes; each keeps its light 390 px run.

## Assertions that something is absent

A script collected every such assertion in `web/tests` and `web/e2e` (1800) and listed those whose name neither `web/src` nor the test's own data can produce; the list was then read by hand. Names held in variables or built by CSS selectors are outside the script.

### Repaired (the name can now be produced)

- e2e/fix-277-reader, what a reader of another person's conversation must not have: the buttons are named as the card names them now ("Allow once", "Block", "Always allow…"); seen failing with the buttons shown to a reader.
- tests/activity-sentences, no request path under Details: the test's row now carries a path; seen failing with the path printed.
- tests/admin-settings, the write-only secret: the test's setting now carries a value; seen failing with the form showing it.
- tests/governance, no discard button before a change: named "Discard", as the save bar names it.

### Dropped (75): each only pinned that removed words or controls stay removed

In the same tests the other assertions stay.

- account-settings: "as an owner of"
- add-from-library: "Cannot be added"
- add-people: "Not offered here yet", "invited to Acme"
- admin-apps-list: "pending approval"
- admin-audit-view: "Filter", "Action prefix"
- admin-settings-governance: "Instance rules"
- admin-settings-operational: "Manage skill libraries", "shared with every organization"
- admin-template-review: "Use it when"
- agent-card: "Came with this workspace"
- agent-empty-states: "Select a memory", "Select a skill", "Skills this agent receives"
- agent-page-header: "More computer", "Came with this workspace", "Pause or delete", "Pause or delete"
- app-setup-page: "oauth client"
- approvals: "this is what", "Answer later"
- auth-views: "Password", "forgot", "create an account", "Create account", "Password"
- automations-page: "needs more controls"
- channels-guided: "operator must start"
- connectors-admin: "Server URL", "(s)"
- context-switcher: "workspace-selector", "Select organization"
- credential-access: "AI keys this agent uses"
- e2e/credential-access: "Model readiness"
- e2e/fix-250-template-diff-sections: "Show the whole file", "current text"
- e2e/ia-4: "Storage quota"
- e2e/m1: "Create account"
- e2e/memory: "Select a memory"
- fix-170: "Automatic"
- governance: "Rules for Acme", "Origin: organization ids", "LLM posture", "All AI keys follow these rules."
- groups: "Members with access"
- instances: "from the gateway"
- internet-pages: "History", "Only owners and admins"
- llm-key-form: "Allowed key scopes"
- memory-page: "Select a memory", "are written in", "Technical details"
- new-agent-page: "Use it when"
- onboarding: "use Test"
- place-picker: "switcher-attention-badge"
- places: "You're in"
- policy: "Save draft"
- polish-2-primitives: "operator guide"
- skill-libraries-ui: "Connect a repository"
- skills-page: "Use it when", "Skills this agent receives"
- starter-key-card: "was created before"
- status-rail: "Edit instructions", "Came with this workspace", "Recent actions"
- storage: "Attachment limits", "Storage quota"
- ui-foundations: "coming soon"
- webhook-card-settings: "Send test to alerts", "Update outgoing webhooks"
- webhook-dialogs: "receiver answered"
- webhook-journey: "Open it from the account"
- welcome: "risky actions"
- workspace-skills: "home sync"

## Component tests

| File | Test | Action | Reason; covered by |
|---|---|---|---|
| tests/accounts.test.tsx | (P5-LAYOUT-2, D-440) is a CardGrid labelled Accounts | dropped | repeats class names; cards with their menus are asserted by "shows the kind as its icon…", the columns by e2e/accounts.spec "cards per row" |
| tests/account-pages-refine16.test.tsx | the profile is only the profile | dropped | pins history: that two sections which moved are absent |
| tests/admin-orgs.test.tsx | no reauth_error notice (FIX-157) (the whole block) | dropped | pins history: nothing reads reauth_error any more |
| tests/admin-page-merge.test.tsx | the merged pages | dropped | repeats code (the tab id lists and route strings); "?tab=%s selects %s" opens them |
| tests/admin-page-merge.test.tsx | is the endpoints alone: the AI key rules | dropped | pins history: a tab that was removed |
| tests/agent-page-header.test.tsx | (access-3) the give-key action | dropped | repeats class names (jsdom has no layout); e2e/no-model.spec.ts "no AI key: the empty chat says so…" measures the boxes at 390 and 1280 |
| tests/agent-sections.test.ts | maps every legacy ?tab= id | dropped | repeats code (the mapping written out again); agent-page-header "opens old deep links…" and "the old Schedules, Webhooks and Channels ids open the one Automations page" |
| tests/altitude-registry.test.ts | rows marked later name the brief | dropped | pins history: the form of a bookkeeping string nothing reads |
| tests/app-families.test.tsx | every app-naming surface imports the shared helper | dropped | repeats code: reads source files for an import line; the names shown are asserted by "shows one tile per product" |
| tests/app-icon.test.tsx | is 64 px (size-16) by default | dropped | repeats class names and fixed size attributes |
| tests/app-icon.test.tsx | the AI key tile matches the app icon | dropped | repeats a class name |
| tests/agent-template-review-changes.test.tsx | (D-520) is the widest dialog | dropped | repeats a class name |
| tests/agent-template-review-changes.test.tsx | says that memories are never changed by an update | dropped | a constant text of the same component, shown in every state |
| tests/agent-templates.test.ts | has the six chips in order | dropped | repeats code (the constant list of labels); the fallback to General assistant is "templateFor falls back…" |
| tests/auth-views.test.tsx | mentions no sign-in-again step | dropped | pins history: nothing shows a reauth_error notice any more; deleting in one click is "deletes on the first click, with no re-authentication" |
| tests/card-grid.test.tsx | the whole file (two tests) | dropped | repeats class names; columns by width are measured in e2e/accounts.spec.ts "cards per row" |
| tests/chat.test.tsx | shows a plain member a read-only card (RFE-012), and a person with no role `security` | kept (the no-role case added) | the only test of the card an approval without detail gets; both cases seen failing with the card's own role check removed |
| tests/components.test.tsx | renders name, handle, kind and default badge | dropped | copy: agent-card "shows the name link, the handle, the kind chip and Chat to the agent" and "shows the needs-you chip above zero only, and …" |
| tests/components.test.tsx | shows empty state | dropped | copy: agent-card "says so when there are no agents" |
| tests/cn.test.tsx | Badge keeps its label size (the whole block) | dropped | same branch: the class merge is proven by "text-%s is a size…"; the rest repeats class names |
| tests/confirm-ladder.test.tsx | pins Cancel and the verb in the dialog | dropped | repeats class names; a pinned footer is layout, which e2e/dialogs.spec.ts measures |
| tests/connect-dialog.test.tsx | (D-520) size 3xl is 80 rem | dropped | repeats a class name |
| tests/context-switcher.test.tsx | has no Members item in the workspace nav | dropped | copy: agents.test "lists Approvals, People and Settings for an owner…" asserts the whole list and no Members link |
| tests/diff-view.test.tsx | always wraps long lines | dropped | repeats class names; wrapping is layout, measured in e2e/skill-libraries.spec.ts |
| tests/diff-view.test.tsx | has no Show the whole file switch | dropped | pins history: a switch that was removed |
| tests/diff-view.test.tsx | with a 300-character line, keeps the fold row | dropped | repeats class names; the three buttons are "labels the fold row with the lines it hides…" |
| tests/diff-view.test.tsx | long lines wrap inside the box | dropped | repeats class names; layout is measured in e2e |
| tests/directory.test.tsx | shows no reauth_error notice | dropped | pins history: nothing reads reauth_error any more |
| tests/copy-value.test.tsx | wraps a long value and uses tokens only | dropped | repeats class names; the token rule is design-guards |
| tests/copy-as-curl-webhook.test.tsx | has no From your terminal box on the list | dropped | pins history: a box that was removed |
| tests/cron.test.ts | there is no preset shorter than five minutes | dropped | repeats code (the constant labels); automations-page "offers presets from Every 5 minutes (none shorter)…" asserts the same list on screen |
| tests/governance.test.tsx | has one page: no tabs, no Egress | dropped | pins history: sections that moved to other pages |
| tests/labels.test.ts | names decisions, harnesses and audit actions in words | dropped | repeats code (the label constants); that every enum value has words is "has a label for every value of every schema enum it covers" |
| tests/labels.test.ts | says every skill library status in words | dropped | repeats code (the label constants); covered by "has a label for every value of every schema enum it covers" |
| tests/labels.test.ts | says a waiting peer task in words | dropped | repeats code (the label constants); covered by "has a label for every value of every schema enum it covers" |
| tests/m5-approvals-chat.test.tsx | card is plain text | dropped | copy, and weaker: "renders the summary as plain text, decides, and refreshes…" also asserts no element was made |
| tests/model-levels.test.tsx | nothing names the component that carries (the whole block) | dropped | reads a hand-picked list of source files for a word; pins a wording decision, not behaviour |
| tests/needs-you-feed.test.tsx | a time inside a sentence (the whole block) | dropped | copy: format-date "inside a sentence …" sends the same inputs through the same function |
| tests/onboarding-guide.test.ts | a click never completes anything | dropped | cannot fail: a pure function compared with itself |
| tests/model-roles-instructions.test.tsx | shows no role warning on the page | dropped | pins history: an element the page no longer has; the line per size is model-levels "says it under that size only…" |
| tests/polish-2-primitives.test.tsx | Badge is sentence case in every tone | dropped | copy: design-guards "keeps the pending tone and uppercase out of badge.tsx" reads the one component |
| tests/placement.test.tsx | says in words why a new user waits | dropped | repeats code: one entry of the error message constant |
| tests/queued-row.test.tsx | uses tokens and primitives only | dropped | repeats code: class names; design guards cover tokens, the chat e2e covers phone width |
| tests/refine-11-chats.test.tsx | a long automation name wraps | dropped | repeats code: class names only |
| tests/refine-2-shell.test.tsx | does not put a plate on the monogram | dropped | cannot fail for a reason that matters: the monogram has no image to plate |
| tests/refine-2-shell.test.tsx | is top-anchored at a fixed offset | dropped | repeats code: class names of the dialog |
| tests/refine-2-shell.test.tsx | maps Notice tones | dropped | repeats code: the tone class map |
| tests/refine-2-shell.test.tsx | maps Badge tones | dropped | repeats code: the tone class map |
| tests/refine-2-shell.test.tsx | maps StatusLine tones | dropped | repeats code: the tone class map |
| tests/responsive-table.test.tsx | has no inner scroll container | dropped | repeats code: class names; the 390 px route visits catch overflow |
| tests/responsive-table.test.tsx | keeps today | dropped | repeats code: class names |
| tests/responsive-table.test.tsx | the stylesheet turns a data-stack | dropped | repeats code: matches the stylesheet text; the 390 px route visits check the layout in a browser |
| tests/refine-17-org.test.tsx | an Admin can invite people | dropped | repeats code: a constant list |
| tests/refine-17-org.test.tsx | the fold lists the three roles | dropped | repeats code: fixed text |
| tests/secret-once.test.tsx | shows a 120-character token | dropped | repeats code: class names of the box |
| tests/self-hosted-apps.test.tsx | the rename is complete (the whole block) | dropped | pins history: a finished rename, read from source text |
| tests/shortcuts.test.ts | knows the four go-to chords | dropped | repeats code: a constant list; the chord test above uses them |
| tests/skill-library.test.tsx | wraps long lines in the review | dropped | repeats code: class name |
| tests/skills-page.test.tsx | clamps a row | dropped | repeats code: class names |
| tests/status-rail.test.tsx | overlays the transcript below 1400 px | dropped | repeats code: a constant |
| tests/terminal-refine-15.test.tsx | replaces the old explanation by the keep-awake | dropped | repeats code: fixed text; pins a removed sentence |
| tests/terminal-tab-clipboard.test.tsx | names the platform | dropped | repeats code: fixed help text |
| tests/thread-header.test.tsx | the dot before a segment that hides | dropped | repeats code: class name |
| tests/ui-foundations.test.tsx | names the logo Aurora | dropped | repeats code: a fixed label |
| tests/ui-foundations.test.tsx | Badge and StatusDot always carry text | dropped | cannot fail for a reason that matters: the components print the text the test passes in |
| tests/usage-placement.test.tsx | Activity, Data (organization) | dropped | repeats code: tab id and route constants; the Activity and Data tab tests render them |
| tests/who-can.test.tsx | has the fixed role phrases | dropped | repeats code: a constant table; the sentence tests use the phrases |
| tests/who-can.test.tsx | a tab strip scrolls without drawing | dropped | repeats code: class names |
| tests/webhook-snippets.test.ts | the sentence under the panel title | dropped | repeats code: fixed sentences |

## Changed specs: tests and seconds, before and after

Seconds before are CI test time; seconds after are not measured, only scaled by the test count.

| Spec | Tests before | CI seconds before | Tests after | Estimated seconds after |
|---|---|---|---|---|
| agent-header-widths.spec.ts | 114 | 494 | 57 | 247 |
| skill-libraries.spec.ts | 82 | 374 | 28 | 128 |
| admin-settings.spec.ts | 44 | 248 | 6 | 34 |
| agent-tabs.spec.ts | 14 | 385 | 8 | 220 |
| ia-navigation.spec.ts | 60 | 212 | 18 | 64 |
| accounts.spec.ts | 36 | 171 | 7 | 33 |
| try-it-in-chat.spec.ts | 24 | 181 | 7 | 53 |
| workspace-pages.spec.ts | 34 | 146 | 5 | 21 |
| skills.spec.ts | 40 | 315 | 25 | 197 |
| usage.spec.ts | 20 | 134 | 3 | 20 |
| chat-queued.spec.ts | 24 | 123 | 3 | 15 |
| connect-journey.spec.ts | 32 | 146 | 9 | 41 |
| refine-16.spec.ts | 35 | 162 | 13 | 60 |
| stage4-routes.spec.ts | 238 | 776 | 208 | 679 |
| chat-memory-cards.spec.ts | 16 | 140 | 5 | 44 |
| ia-3.spec.ts | 20 | 101 | 2 | 10 |
| agent-cards.spec.ts | 32 | 102 | 4 | 13 |
| fix-127-mattermost.spec.ts | 45 | 168 | 22 | 82 |
| automations.spec.ts | 28 | 149 | 12 | 64 |
| ia-4.spec.ts | 16 | 97 | 3 | 18 |
| agent-evals.spec.ts | 17 | 78 | 1 | 5 |
| webhook.spec.ts | 20 | 145 | 10 | 72 |
| agent-needs.spec.ts | 4 | 129 | 2 | 64 |
| chat-v2.spec.ts | 50 | 238 | 37 | 176 |
| account-health-journey.spec.ts | 16 | 106 | 7 | 46 |
| agent-fill-pane.spec.ts | 28 | 159 | 18 | 102 |
| chat-search.spec.ts | 15 | 105 | 7 | 49 |
| ssh.spec.ts | 25 | 115 | 13 | 60 |
| agent-access.spec.ts | 10 | 56 | 1 | 6 |
| chat-several.spec.ts | 18 | 99 | 9 | 49 |
| access-requests.spec.ts | 10 | 110 | 6 | 66 |
| altitude.spec.ts | 24 | 83 | 12 | 42 |
| memory.spec.ts | 14 | 96 | 8 | 55 |
| tool-problems.spec.ts | 26 | 158 | 20 | 121 |
| chat-reply.spec.ts | 11 | 68 | 7 | 43 |
| fix-251-template-update-journey.spec.ts | 12 | 98 | 9 | 74 |
| agent-config.spec.ts | 17 | 89 | 13 | 68 |
| chat-composer.spec.ts | 16 | 109 | 13 | 88 |
| app-setup.spec.ts | 20 | 80 | 15 | 60 |
| fix-314-agent-chats.spec.ts | 16 | 79 | 12 | 59 |
| welcome-summary.spec.ts | 12 | 78 | 9 | 59 |
| terminal.spec.ts | 26 | 124 | 22 | 105 |
| p6-xorg-2.spec.ts | 16 | 75 | 12 | 56 |
| onboarding.spec.ts | 22 | 76 | 17 | 59 |
| p6-chl-3-where-agents-answer.spec.ts | 20 | 69 | 15 | 52 |
| addon-sources.spec.ts | 22 | 76 | 17 | 59 |
| credential-access.spec.ts | 16 | 67 | 12 | 51 |
| memory-history.spec.ts | 8 | 64 | 6 | 48 |
| peer-approval.spec.ts | 12 | 64 | 9 | 48 |
| give-existing-key.spec.ts | 12 | 64 | 9 | 48 |
| add-people.spec.ts | 12 | 62 | 9 | 47 |
| org-pages.spec.ts | 16 | 62 | 12 | 47 |
| places.spec.ts | 22 | 68 | 17 | 53 |
| new-agent-templates.spec.ts | 12 | 90 | 10 | 75 |
| who-can.spec.ts | 12 | 57 | 9 | 43 |
| connect-dialog.spec.ts | 17 | 61 | 13 | 46 |
| fix-250-template-diff-sections.spec.ts | 12 | 56 | 9 | 42 |
| agent-templates.spec.ts | 24 | 84 | 20 | 70 |
| org-accounts.spec.ts | 12 | 55 | 9 | 41 |
| account-health.spec.ts | 12 | 54 | 9 | 41 |
| refine-19.spec.ts | 25 | 51 | 19 | 39 |
| fix-248-webhook-secret.spec.ts | 4 | 45 | 3 | 33 |
| model-levels.spec.ts | 4 | 44 | 3 | 33 |
| dialogs.spec.ts | 12 | 43 | 9 | 32 |
| no-model.spec.ts | 12 | 42 | 9 | 31 |
| agent-template-section.spec.ts | 12 | 40 | 9 | 30 |
| llm-key-modes.spec.ts | 8 | 39 | 6 | 29 |
| files.spec.ts | 23 | 112 | 21 | 102 |
| agent-content.spec.ts | 11 | 51 | 9 | 42 |
| p5-polish-10.spec.ts | 8 | 33 | 6 | 25 |
| fix-245-template-journey.spec.ts | 8 | 63 | 7 | 55 |
| fix-331.spec.ts | 8 | 31 | 6 | 23 |
| admin-secret-stores.spec.ts | 8 | 30 | 6 | 23 |
| fix-247-template-review-diff.spec.ts | 4 | 30 | 3 | 22 |
| send-as-me.spec.ts | 16 | 29 | 12 | 22 |
| admin-attention.spec.ts | 12 | 43 | 10 | 36 |
| markdown.spec.ts | 4 | 28 | 3 | 21 |
| app-setup-requests.spec.ts | 8 | 26 | 6 | 20 |
| tool-details.spec.ts | 4 | 25 | 3 | 19 |
| grant-form.spec.ts | 4 | 25 | 3 | 18 |
| p6-card-4.spec.ts | 8 | 24 | 6 | 18 |
| connect-scopes.spec.ts | 4 | 23 | 3 | 17 |
| audit-detail.spec.ts | 4 | 17 | 3 | 13 |
| internet-access.spec.ts | 10 | 42 | 9 | 38 |
| connect-access.spec.ts | 4 | 16 | 3 | 12 |
| fix-220-link-agent.spec.ts | 4 | 12 | 3 | 9 |
| placement.spec.ts | 4 | 12 | 3 | 9 |
| other-agents.spec.ts | 4 | 11 | 3 | 8 |
| previews.spec.ts | 8 | 21 | 7 | 19 |
| save-template.spec.ts | 4 | 10 | 3 | 7 |
| tracker-pings.spec.ts | 12 | 72 | 12 | 72 |
| place-picker.spec.ts | 12 | 39 | 12 | 39 |
| p6-gl2-4b.spec.ts | 8 | 25 | 8 | 25 |
| instance-integrations.spec.ts | 14 | 75 | 14 | 75 |
| agent-page-p5.spec.ts | 16 | 64 | 16 | 64 |
