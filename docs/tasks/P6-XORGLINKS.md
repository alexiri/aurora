# P6-XORGLINKS: link agents across organizations — **proposal — phase 6**

> **Status: proposal (2026-12-01), owner's go to write it up (D-543). 2026-12-02: the owner said "start work on
> P6-XORGLINKS too" (D-548); briefs P6-XORG-1 and -2 are written on the recommended answers, but the questions below
> are not yet answered and nothing is built until the owner confirms them (D-539: this loosens a boundary).** Owner: "I should be able to connect my personal agent to other agents in other workspaces that
> I have access to. I'd like to have my Daneel be able to send tasks to NightManager for my service, which is in a
> separate workspace" (the two are in different organizations). After the boundary was explained: "Yes, I like that
> proposal, write it up".

## Goal
A person who can use two workspaces in two organizations links an agent in one to an agent in the other, so the first
can hand the second tasks (`message_agent`, peer tasks) as same-organization agents already do. Both organizations
choose to allow it, and each keeps its own rules on its own side.

## Today
- **Agent links and peer tasks** (`07 §Agent links and peer tasks`; P5-REFINE-10, D-411, C-1085, SEC-142; FIX-110,
  FIX-252, FIX-253, FIX-288):
  - a person with `can_use` on both workspaces links two agents (`POST /v1/agents/{agent}/links`, picker
    `GET /v1/agents/{agent}/linkable`);
  - each side starts `allow` when the creator `can_approve` there, else `ask`;
  - the direction is `both`, `a_to_b` or `b_to_a`;
  - a task runs in the receiver's own conversation, under its own grants and policy, and exactly one report goes back
    to the requester's origin conversation;
  - approvals raised in the task travel back to the origin as a card. Approve and Deny stay `can_approve` in the
    approval's workspace;
  - chains go at most `PEER_CHAIN_DEPTH_MAX` deep.
- **The organization boundary.**
  - The picker lists only agents of the caller's organization, and anything else is a 404 whether it exists or not
    (`crates/aurora-db/src/repo/agent_links.rs` `linkable`: `a.org_id = $2`).
  - `message_agent` resolves its target only in the sender's organization (`find_addressable`,
    `peer_tasks/service.rs` ~207).
  - `agent_links` has no organization column. Its rows are same-org by construction.
- **Why the boundary exists.** An organization is the unit of rules:
  - its own admins;
  - LLM governance (allowed key scopes and providers, `08 §11.2`);
  - egress posture and allowlists;
  - approvals;
  - retention;
  - audit log;
  - emergency read access (D-478);
  - usage and limits.

  A cross-organization link moves data and work between two rulebooks automatically. In detail:
  - the request text is stored in the receiver's organization;
  - the report, which is the receiver's organization's data, possibly read with its credentials, lands in the
    sender's conversation and goes to the sender's model provider;
  - each side's admins see only half of it;
  - schedules and follow-ups run it unattended.

  A person in both organizations can already carry data across by hand; an agent bridge removes the person from each
  transfer. SEC-183 and invariant 7 keep instance chat connections from widening anything between organizations, for
  the same reason.

## Proposal
1. **Both organizations opt in.**
   - A per-organization setting, **Allow agent links with other organizations**, off by default, set by that
     organization's owners or admins.
   - Optionally limited to **named partner organizations** (Q2).
   - A link between agents of organizations A and B needs it on in **both**, at creation **and at every task**.
     Switching it off in either stops new tasks at once, ends open ones with the platform's close line, and keeps the
     links (shown "Paused: <Org> no longer allows links with other organizations").
2. **The person bridges only what they can use themselves.**
   - Creating a cross-org link needs `can_use` **in their own right** (D-473, D-477) on both workspaces. An org admin's
     administer right never counts, on either side.
   - The picker lists agents of every workspace the caller can use in an organization that allows it with the
     sender's organization. Workspaces the caller can't use stay invisible, as today.
   - A cross-org **task** additionally needs its requester (the person speaking in the sending turn) to still have
     own-right `can_use` on **both** workspaces when it opens and at each wake. Otherwise it is refused or closed
     with a plain line.
   - An agent never creates a cross-org link by itself. `message_agent` to an unlinked agent in another organization
     is refused, as an unknown agent is today.
3. **Both workspaces consent.**
   - A cross-org link starts `ask` on each side, unless the creator `can_approve` there (as today).
   - Its first task needs an approver of each `ask` side.
   - Widening the direction needs `can_approve` on both sides, as today.
4. **Each organization's rules on its own side.** The receiver works under its organization's governance, grants,
   egress and approvals. The sender gets only the task's report and the messages inside the task, nothing else of
   the receiver's (no conversations, files, tools, credentials, memory).
   - **Governance gate on the way back (Q3):** the receiving organization can require that what its agents send
     out goes only to organizations whose LLM governance is at least as strict as its own (allowed key scopes and
     providers). A link whose sender's organization is looser is refused at creation and paused when a setting
     changes, with a line naming the rule, not the other organization's settings.
5. **Visibility and audit.**
   - Both organizations' audit logs record the link (create, direction, delete, pause) and every task (opened,
     report, cancelled) with the other organization's **name** and the agents' names. Not the task text: that stays
     in the conversations.
   - Each organization's admins see, under Organization › Settings (or Agents), the list of cross-org links of their
     organization's agents: agent, other organization, other agent, direction, state, who linked.
   - Following D-538, they see neither side's conversations unless they are workspace members.
   - Emergency read access (D-478) stays per organization: an org owner reading their own workspace sees the
     conversations stored there (including a received task, or a report received), never the other side's.
6. **Approvals that travel back (FIX-252).** A card for an approval raised in B's task appears in A's origin
   conversation with the FIX-252/D-178 redaction. Approve and Deny stay `can_approve` in B. The card also says
   "<Org B>" so nobody mistakes whose rule it is.
7. **Chains (FIX-288).** A chain may cross organizations only through links that each satisfy items 1–3. Its depth
   limit is unchanged. A chain that would return into an organization through a third one is allowed only if every
   hop is allowed (no shortcut).
8. **Data model.**
   - `agent_links` gains nothing structural, because both agents' organizations are known. A derived
     `cross_org` is shown.
   - New `organizations.settings.agent_links_cross_org: { enabled: bool, partners: uuid[] | null }`.
   - A query `cross_org_allowed(org_a, org_b)`: one predicate, one implementation, as `served()` in `13 §5.14`.
9. **Deleting or offboarding.**
   - When an organization is deleted, its agents' links go (cascade, as today).
   - When a person loses access to either workspace, their links stay (other people may use them), but their tasks
     stop at the next check.
   - Removing a link needs `can_use` on either side, as today.

## Questions for the owner (recommendation first)
- **Q-P6-XORG-1: Who switches it on?**
  - (a) Recommended: each organization's owners and admins.
  - (b) Instance admins only.
  - (c) Instance admins enable the feature, then each organization opts in.
- **Q-P6-XORG-2: Partner list?**
  - (a) Recommended: optional. "Any organization that also allows it", or a named list.
  - (b) Always a named list.
  - (c) Never.
- **Q-P6-XORG-3: The governance gate of item 4?**
  - (a) Recommended: on by default for the receiving side, switchable off by its owners and admins.
  - (b) Always on.
  - (c) Not in this proposal.
- **Q-P6-XORG-4: What do the organizations' admins see?**
  - (a) Recommended: the list of item 5 (names, direction, state, who linked) and the audit rows, no task text.
  - (b) Also task counts per link.
  - (c) Nothing beyond the audit log.
- **Q-P6-XORG-5: Personal workspaces.** A person's personal workspace is often in a different organization (as
  Daneel is).
  - (a) Recommended: the same rules; the personal workspace's organization must allow it too.
  - (b) A personal workspace's agents may link out wherever the person has own access, once the *other*
    organization allows it.
- **Q-P6-XORG-6: When it's turned off.**
  - (a) Recommended: switching it off ends open cross-org tasks with a close line.
  - (b) Lets them finish.

## Relations
- P6-ORGTREE (proposal, questions open): within one organization tree, a link between sibling organizations might
  later count as "same tree" rather than cross-org. Out of scope here, and noted for when P6-ORGTREE is decided.
- P6-INSTCHAT, SEC-183: the same "one predicate decides" approach.

## Briefs (after the answers)
- P6-XORG-1: data, the predicate, settings, authorization, audit, and the API (picker, link, task checks).
- P6-XORG-2: the screens (the organization setting and list, the cross-org picker, the "Paused" states, the card's
  organization name).

Each gets an Opus security review before merge (a new SEC row: nothing crosses unless both organizations allow it
and the person may use both sides).

## Numbers
D-543 (the owner's go for this proposal). C, SEC and migration numbers are taken when it is specified.
