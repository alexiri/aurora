# P6-XORG-1: agent links across organizations — data, the predicate, settings, authorization, audit, the API (phase 6; owner D-543)

> **HELD: do not start until the owner confirms the six recommended answers (Q-P6-XORG-1..6 in `P6-XORGLINKS.md`).** This
> feature loosens the organization boundary; the owner's rule (D-539) is that it is built only after the owner's explicit
> confirmation of the design. Owner said "start work on P6-XORGLINKS too" (2026-12-02) without answering the questions; the
> briefs below assume the recommended answers and nothing is built until they are confirmed.

Read `docs/tasks/P6-XORGLINKS.md` in full (the goal, how links and peer tasks work today, and why the boundary exists) and
`docs/07-*.md` §Agent links and peer tasks. Web is P6-XORG-2.

## Answers assumed (the proposal's recommendations)
Q1 owners and admins of each organization switch it on; Q2 optional partner list ("any organization that also allows it", or a named
list); Q3 the governance gate is on by default for the receiving side and switchable off by its owners and admins; Q4 admins see the list
and the audit rows, no task text; Q5 a personal workspace follows the same rules (its organization must allow it); Q6 switching off
ends open cross-org tasks with a close line.

## Change
1. **The setting and the one predicate.** `organizations.settings.agent_links_cross_org: { enabled: bool (default false),
   partners: uuid[] | null, governance_gate: bool (default true) }` (JSON settings; check whether a migration is needed for
   validation). One function `cross_org_allowed(org_a, org_b)` in one place (as `served()` in `13 §5.14`): both organizations
   enabled, each lists the other or has `partners: null`. Every read of "may these two organizations link or exchange a task"
   goes through it. Owners and admins of an organization (and no one else) write its setting through the existing org settings
   route; audited (critical).
2. **Creating a link.** `POST /v1/agents/{agent}/links` and the picker `GET /v1/agents/{agent}/linkable`
   (`crates/aurora-db/src/repo/agent_links.rs` `linkable` ~367 has `a.org_id = $2`; `services/aurora-api/src/domains/agent_links/`):
   a cross-organization target is listed and linkable only when `cross_org_allowed` and the caller has **own-right** `can_use` on both
   workspaces (D-473, D-477: an org admin's administer right never counts, on either side). A workspace the caller can't use stays
   invisible; an agent in an organization that doesn't allow it is a 404 as an unknown agent is today. Each side starts `ask` unless
   the creator `can_approve` there; widening the direction needs `can_approve` on both sides (as today).
3. **Tasks.** `find_addressable` / `message_agent` (`peer_tasks/service.rs` ~207) resolve a cross-org target only through an existing
   link. A cross-org task re-checks, when it opens **and at every wake**: `cross_org_allowed` (both directions), the requester's own-right
   `can_use` on both workspaces, the link's consent state on both sides; otherwise it is refused or closed with a plain line that
   names no settings of the other organization. An agent never creates a link by itself.
4. **Governance gate.** When the receiving organization's `governance_gate` is on, a link whose sender's organization has looser LLM
   governance (allowed key scopes and providers, `08 §11.2`; define "at least as strict" precisely and put it in the doc) is refused at
   creation and paused when a setting changes, with a line naming the rule, not the other organization's settings.
5. **What crosses.** The receiver works under its own organization's governance, grants, egress and approvals; the sender gets only the
   task's report and the messages inside the task. No conversations, files, tools, credentials or memory of the other side, and no
   internal ids in any text the agents read (D-483). Approvals raised in B's task appear in A's origin conversation with the FIX-252/D-178
   redaction and **name Organization B on the card**; Approve and Deny stay `can_approve` in B. Chains (FIX-288): every hop must satisfy the
   above; depth limit unchanged.
6. **Switching it off.** New tasks stop at once; open ones end with the platform's close line (Q6 a); the links stay and read
   "Paused: <Org> no longer allows links with other organizations".
7. **Audit and visibility.** Both organizations' audit logs record link create, direction change, delete, pause, and every task
   (opened, report, cancelled) with the other organization's **name** and the agents' names, never the task text. An endpoint lists an
   organization's cross-org links (agent, other organization, other agent, direction, state, who linked) for its owners and admins,
   who see neither side's conversations unless members (D-538); emergency read access (D-478) stays per organization.
8. **Deleting and offboarding.** Organization deletion cascades its links; a person who loses access to either workspace keeps the links
   (others may use them) but their tasks stop at the next check; removing a link needs `can_use` on either side, as today.

## Security (Opus review before merge; new SEC row)
The reviewer attacks: every path that resolves an agent across organizations (picker, link create, `message_agent`, schedules, follow-ups,
approval cards, chains, report delivery, search and read tools that list peers); a user with admin but not own-right access; an old link
after the setting flips; a personal workspace's organization; an organization with `partners` set; race between setting change and task open;
data in audit rows; the 404-vs-403 oracle for other organizations' agents; the governance comparison; nothing for a deleted organization.
**Never loosen** any existing authorization or privacy rule; the cross-org path is additive and denied unless the predicate holds.

## Tests
Targeted: `cross_org_allowed` truth table; picker and create (own-right vs admin, setting off/on, partners, 404s); tasks at open and at wake
(each re-check failing); governance gate; switch-off closes open tasks; chains; audit rows in both organizations; the list endpoint's
authorization; approval cards naming the organization; old same-org behaviour unchanged (run the existing agent-link and peer-task
suites). Docs: `07`, `04`, `05` (routes), `API_CONTRACTS.md` (C-1248..C-1251), `17-security.md` + `tests/security-coverage.md` (SEC-190), PROGRESS, FEATURES.

## Not in this brief
Screens (P6-XORG-2). Organization trees (P6-ORGTREE).
