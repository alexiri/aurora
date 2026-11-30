# P6-ICH-4: Instance integrations — the real journey: one Mattermost team and one GitLab server for two organizations (phase 6, P6-INSTCHAT, D-532, D-533, SEC-183)

## Why
P6-ICH-1..3 proved instance integrations with the fake connector and mocked screens. The owner's case is real: two
CERN organizations on one Mattermost team, one GitLab server and one Jira server. This brief proves it end to end
with the real connectors.

Read first: `13 §5.14`, D-533, `18 §Instance integrations`, the existing journeys `web/e2e/fix-127-mattermost.spec.ts`,
`web/e2e/support/mattermost-flow.ts`, the GitLab journey of P6-PING-4, and `scripts/e2e/*.sh`.

## Scope
1. A Playwright journey `web/e2e/instance-integrations-mattermost.spec.ts` on the real Mattermost stack the existing
   FIX-127 journey uses: an instance admin connects the team **for every organization**; organizations A and B each
   attach a shared presence for one of their agents; a person in both DMs the shared bot and gets the picker with
   ` · A` / ` · B`; a person in B only gets B's agent; B switches **Use in B** off and B's agent stops answering (the
   "can't answer here any more" line), then on again; promote: a second team connected by A becomes available to B
   with its presences and links intact.
2. The same for GitLab where the P6-PING-4 journey runs: an instance admin connects the server, agents of A and B each
   attach their own account, a tag of B's account wakes B's agent only.
3. A checklist in the completion report of what was run where (CI or a throwaway cluster), with the run ids.

## Not in this brief
Product code. A failure is reported to the coordinator with its evidence; the fix goes to the brief that owns the code.

## Placement
- Last, after P6-ICH-2 and P6-ICH-3 merge. Size **S**, one Sonnet lane (`haiku-tester` is not enough: real stacks),
  worktree `p6-ich-4`.
- Runs through `scripts/dev/heavy.sh` (e2e scripts) and `scripts/dev/test.sh … web playwright`. A throwaway cluster
  only: **never** the `aurora-dev` stack, :4000 or its database. CI is the full gate.

## Numbers
D-532, D-533; SEC-183 (end-to-end evidence).

## Completion report
(lane: the specs added, where each ran, run ids, and any finding with its evidence.)
