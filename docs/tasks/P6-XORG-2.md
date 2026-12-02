# P6-XORG-2: agent links across organizations — the screens (phase 6; owner D-543)

> **HELD** with P6-XORG-1 until the owner confirms the recommended answers. Starts after P6-XORG-1's API is merged
> (the routes and DTOs are in the generated OpenAPI; do not invent shapes).

Read `P6-XORGLINKS.md`, `P6-XORG-1.md`, and `docs/14-web-dashboard.md` §Visual design: tokens only, the shared UI primitives and
page patterns, both themes, no horizontal scroll at 390 px. No one-off styling.

## Change
- **Organization settings**: "Allow agent links with other organizations" (off by default; owners and admins only), with the optional
  partner list (any organization that also allows it, or named ones), the governance-gate switch (on by default) and plain help text
  that says what is shared (task text and report, nothing else) and what the other organization's admins see (names, never task text).
  The consequence is stated before turning it on, as for other trust-widening switches.
- **The link picker** (an agent's Links tab): lists agents of other organizations the person can use and the organization allows, each
  with its **organization name**; refusals (not allowed, governance gate) in a plain line naming the rule, not the other side's settings.
- **States**: "Paused: <Org> no longer allows links with other organizations", a gate-refused link, `ask` on each side, the first-task
  approval by each side's approver. Approval cards raised in another organization's task name that organization.
- **Admin list**: under Organization › Settings (or Agents), the cross-organization links of the organization's agents: agent, other
  organization, other agent, direction, state, who linked. Owners and admins only; no conversations.
- Tests move with the UI (a section in every brief): every test that sees a changed label, route or screen is updated in the same
  commit; no skip or loosening. Web lane gate by reach: run every test file that renders a changed component (search imports and test ids).
  Mocked Playwright spec for the journey; axe and 390 px checks as the existing screens have.

## Not in this brief
The API (P6-XORG-1).
