# P6-XORG-2 report: agent links across organizations, the screens

Built 2026-12-04 on `alexiri/p6-xorg-2`, not merged, not pushed. Web only; no API, DTO or generated file changed.

## Screens and states

| Where | What |
|---|---|
| Manage <org> › Settings › **Agent links** (`/o/<org>/settings?tab=agent-links`, owners and admins) | What crosses and what the other organization's admins see, in plain words |
| the same, **Allow agent links with other organizations** | Off by default (also when the answer carries no setting). Turning it on states the consequence and the partner scope first; turning it off says open tasks end and links pause |
| the same, **Which organizations?** | Any that also allows it, or named ones (search list, at most 100), saved with the save bar. A save that allows more while links are on is confirmed. An empty named list says no link can be made |
| the same, **Only take tasks from organizations whose AI model rules are at least as strict as ours** | On by default; turning it off is confirmed, turning it on is immediate |
| the same, **Links of this organization's agents** | Agent, other organization, other agent, direction, state with the API's pause line, linked by and when. Empty state; "more not shown" at 500. No conversations, no actions |
| Agent › Settings › Other agents › **Link another agent** | An agent of another organization reads "name · workspace · organization"; choosing it says what crosses. Someone in several organizations who is offered none of the others' agents reads the rule |
| the same dialog, refused | 422 `governance_gate` and a 404 for an agent of another organization each give a plain line naming the rule |
| Other agents, a link | "workspace · organization, another organization" (no workspace name when the API blanks it); the task list says "<agent> of <organization>" |
| the same, a side asks | "The first task waits for an approver …" (each side, this side, or the other side) |
| the same, paused | **Paused** badge, the API's line (`setting_off`, `not_partner`, `governance_gate`), and that the link is kept; for the gate, that a direction that doesn't break the rule resumes it |
| the same, **Change direction** | For a link across organizations: a task against the new direction ends at its next step |
| Chat, the approval card that travels back (FIX-252) | A line naming the organization (`payload.organization`); absent for a task inside one organization |

Also changed: the link row's **Manage** button was named "Actions for the link with X", which axe reports as
`label-content-name-mismatch` (serious). It is now "Manage the link with X"; `m5-tabs.test.tsx` and
`other-agents.spec.ts` are updated.

## What the API lacks

**An organization owner or admin cannot name a partner organization they don't belong to.** `partners` is a list of
ids, and no route lets them find or name another organization. The list offers what the viewer can already read
(`GET /v1/orgs`; `GET /v1/admin/orgs` for an instance admin) and the names on existing links. A stored id with no
name shows as "An organization you aren't in (<id>)". There is no field to type an id. Closing this needs an API
decision (which organizations may be discovered, or an add-by-URL-name lookup); it is the owner's.

The picker can still offer an agent that the governance gate then refuses at create (accepted in the XORG-1 review).

## Checks

All through `scripts/dev/test.sh p6-xorg-2` or `scripts/dev/heavy.sh p6-xorg-2`.

- Whole vitest suite: 316 files, 4547 tests passed. After it, only the "What is shared" sentence and docs changed;
  `cross-org-links`, `m5-tabs`, `design-guards`, `copy-guard`, `ui-text` rerun: 45 passed.
- Mocked Playwright `p6-xorg-2` (new, 16: both themes, 1280 and 390 px, axe and overflow), `other-agents`,
  `peer-approval`: 32 passed on the final code.
- Mocked Playwright `stage4-axe` and `stage4-routes`, `-g org-settings` (the new tab added to the route list): 18 passed.
- Mocked Playwright `previews`, `places`, `ia-navigation`, `peer-approval`: 102 passed.
- `pnpm lint`: 0 errors, 7 warnings in files this lane did not change. `pnpm typecheck`: clean. `pnpm build`: passed.
- `scripts/guards/run-all.sh`: all passed. `scripts/extract-schema.py --check`: up to date.
- Not run: the rest of the Playwright suite, the production Playwright project, any real-cluster journey.

## Commits

aa830840 (screens, tests, `docs/14`), b42d1a2c (PROGRESS, FEATURES), and the commit that adds this report.
