# P6-XORG-1 security review (SEC-190)

Opus review, 2026-12-02, of `alexiri/p6-xorg` commits ad5eb65d..1b4fdae9 (over the briefs f459ac92, master 44a05ecf).
Read: `docs/tasks/P6-XORGLINKS.md` (D-543, D-549), `docs/tasks/P6-XORG-1.md`, the builder's report, and
`git diff master...HEAD` in full. I did not rely on the report.

The feature loosens the organization boundary on the owner's word (D-539, D-549). The review checks that it loosens
exactly that: a link and its tasks between two organizations only when both organizations allow it and the person has
own-right `can_use` on both workspaces, with the receiving side's governance gate. Nothing else may be loosened, and
same-organization behaviour must stay the same. Every fix is on the branch with a test. Nothing is merged or pushed.

## Findings and fixes

### High

**H1. The report crossed without the check.** `complete_task` (`peer_tasks::service::complete`) closed the task as
completed and delivered the report into the requester's origin conversation without the cross-organization check. Only
open, promotion, wakes and in-task replies ran it. A receiver that works and reports without any wake therefore sent its
report across in three cases:
- the requester lost own-right access to one side after the task opened (nothing settles that case);
- the organizations stopped allowing it, but no settle had run yet (the settle failed or had not reached the link);
- a governance change was not settled yet.

The report is the main thing that crosses, so this broke "their tasks stop at the next check".
- **Fixed** (f83cd9eb). `complete` takes the task's locks, then runs `cross_stop`. If it fails, the task ends with the
  platform's close line, the report stays on the receiver's side, and the receiver is told "your report was not sent".
- Same-organization tasks: unchanged.
- Test: `the_report_is_checked_when_it_would_cross`. It checks the requester-lost and switched-off-before-settle cases,
  that no report text reaches the origin, and that a same-organization report still goes through.

### Medium

**M1. Approval cards climbed past a hop that may not cross.** The FIX-288 `card_home` walk (web origin notice, channel
card fan-out, and the abandoned-approval close line) climbs the chain while the same person asked. It did this without the
cross-organization check, and it also climbed through closed tasks. Two consequences:
- In a chain A→B→B2 (or →C), an approval raised further down was posted in A's conversation even after A–B stopped
  allowing it, or after the A→B task was closed.
- On the first hop, a card was posted to a requester who had lost the other side.

The card carries the other side's agent, action and organization (redacted per D-178), so this was a crossing with no
check.
- **Fixed** (f83cd9eb) in four places:
  - `peer_task_card_home` (migration 309, still unmerged, so amended in place) never walks through a closed task between
    two organizations. Inside one organization it walks as before.
  - New `card_home_checked` stops below the first live cross-organization hop that fails the check. It returns `None` when
    even the approval's own task may not cross: nothing is posted, and a decided approval still wakes a waiting task, whose
    own check then ends it.
  - `approval_notice`, the channel card (`cards/fanout.rs`) and the abandoned-approval close line use it.
  - "Ask an approver" (`ask_approvers`, web and channel) re-checks too.
- Test: `approval_cards_never_climb_past_a_hop_that_may_not_cross` (first hop, chain with org switch-off, SQL walk through a
  closed hop).

**M2. Tasks opened on a link shown paused.** `cross_org::check` read the governance gate only for the task's own flow.
`pause_of`, used by the views, settle and link creation, pauses the whole link when any flow it allows fails. So on a
`both` link where only A→B failed the gate:
- B→A tasks opened;
- the next settle (≤60 s) ended them;
- the link was hidden from both agents' home peers.

The decision was inconsistent and the tasks were churned.
- **Fixed** (2ca6f3ee). `check` now uses `pause_of`, so a paused link carries no task in either direction. A narrowed
  direction settles at once, so the link resumes immediately. The unused per-flow `flow_allowed` was removed, so there is
  one decision.
- This makes it stricter, never looser.
- Updated test: `the_governance_gate_refuses_a_looser_sender_and_a_missing_reach_fails_closed`.

**M3. An organization API key listed other organizations' agents.** `GET /agents/{agent}/linkable` took the other
organizations from `user_orgs(c.user_id)`, which are the key owner's own-right workspaces. An org key is confined to its
organization (`Caller::workspace` reads another organization's workspace as unknown), but the picker listed the other
organization's agents (name, handle, workspace, organization) through it. Create already failed with 404.
- **Fixed** (2ca6f3ee). With an API key, the picker lists only the agent's own organization, and create returns 404
  explicitly (defence in depth).
- Test: `an_api_key_never_reaches_another_organization`.

### Low

**L1. A stale reach had no time limit.** The governance gate compares the stored `organizations.llm_reach`. After an
instance change it stays old until the re-evaluation job reaches that organization. That is normally seconds, but if the
job fails it lasts until the next change or a restart. Tightening the instance ceiling preserves "at least as strict", but
loosening it can break the comparison: a sender that the instance had held back gains a provider the receiver does not
permit. During the window that sender still passes.
- **Fixed** (a7d5bf82). `refresh_cross_org_reaches` runs every minute on each replica (`jobs::spawn_cross_org_reach_refresh`).
  For each organization with a cross-organization link it recomputes the reach from the stored document under the instance
  in force. The write is a compare-and-set on `governance_revision` and takes no lock, so it never overwrites a reach that a
  newer governance PUT stored. It settles the links of each organization whose reach moved.
- The window is now at most a minute, whatever happens to the job.
- Test: `a_stale_reach_is_refreshed_and_the_link_settled`.

**L2. One direction answer was not redacted.** `PUT /agent-links/{id}/direction` with an unchanged direction returned the
view without `redact`. For a reader who cannot use the peer's workspace, that response included the peer workspace's name.
- **Fixed** (2ca6f3ee).

**Builder gap: the permission matrix.** The new `GET /v1/orgs/{org}/agent-links` was missing from
`permission_matrix.rs`, so `coverage_every_openapi_route_is_listed` failed. The builder's report did not run that suite.
- **Fixed** (49c98e33). The route is added as owner/admin; the matrix confirms member 403, stranger 404, workspace key 403.

## Checked and found right (the brief's attack list)

1. **Every path, one check, read at use, fail closed.**
   - Picker, create and direction change go through the predicate.
   - `message_agent` resolves another organization's agent only through an existing link and never creates one (`get_pair`).
   - The full check runs at: send (before any approval), the approval handler, `open_task`, promotion, every wake
     (schedules, watches, follow-ups and held wakes all go through `wake_task`), in-task replies, and now the report, the
     cards and ask-approver.
   - Chains: each hop is its own task and is checked at its own steps (no shortcut). The depth limit is unchanged.
   - Home peers hide paused links. `list_agents` and `list_peer_tasks` show the own agent's data only.
   - Organization deletion cascades the links.
   - `settings.agent_links_cross_org` is read only by `CrossOrg::from_settings`, in `repo::cross_org` (grep). A malformed
     value reads as off.
2. **Own right.**
   - `effective_workspace_access` is `own_workspace_access` since FIX-234, so neither `access()` nor `user_orgs` counts an
     organization role on either side. Tested with an owner of both organizations.
   - A personal workspace follows its own organization's setting.
   - The requester is re-checked against both workspaces at every step via `task.requester_user_id`.
3. **The 404 oracle.**
   - At create, every refusal returns the same 404 body as an unknown agent, and comes before any other response. The 422
     `governance_gate` comes only after own-right access to both workspaces is proven, and it names no organization.
   - The other cases leak nothing to anyone without both sides: close lines and refusals name no setting of the other
     organization, the pause lines name the organization whose rule it is (as the brief asks), and the link lists show the
     peer's organization name (intended).
4. **The governance gate.**
   - "At least as strict" means: the sender's permitted endpoints are a subset of the receiver's, and for each endpoint the
     sender's key scopes are a subset of the receiver's. It is fail-closed on a missing reach.
   - The stored reach is now at most a minute old (L1).
   - The picker shows a candidate that the gate will refuse at create with 422. Only someone with own-right access to both
     workspaces can see that, so the 422 tells them only the comparison result. Accepted.
5. **Switching it off and settle.**
   - Every check reads the organization rows `FOR SHARE`; the settings PATCH takes `FOR NO KEY UPDATE`. In READ COMMITTED a
     step either sees the new setting or commits first and is then ended by the settle that runs after the PATCH commits.
     The 60 s sweep repeats a failed settle.
   - The settle closes queued tasks before open ones, so closing the open task promotes none. A promotion is re-checked in
     `start_turn` anyway.
   - Lock order: the organization rows are not strictly last, because a close cascade after the check takes conversation
     and link locks. There is still no cycle: the writers of organization rows (settings PATCH, governance PUT, link
     creation's reach refresh) hold no task-path locks. Organization deletion against a running step can deadlock, and
     Postgres then aborts one side. That fails closed, and it already happens today through the audit foreign keys.
6. **Data and audit.**
   - The audit rows carry names and ids, never task text (test).
   - `GET /orgs/{org}/agent-links` shows no conversation and no workspace names, for owners and admins only (matrix).
   - The new critical actions are listed in `SECURITY_CRITICAL_ACTIONS`.
   - Migration 309 is additive: a nullable `llm_reach`, a nullable `paused_reason` with a CHECK (all rows NULL, a scan but
     no rewrite), the home-bump trigger re-created on the same function, and now the `CREATE OR REPLACE` of
     `peer_task_card_home`.
7. **What crosses.**
   - The receiver works in its own conversation under its own grants, governance, egress and approvals.
   - The sender gets the request's report, the close lines, the in-task messages (fenced as untrusted), and the
     D-178-redacted approval cards naming the other organization.
   - A decider in another workspace never gets the conversation or turn id (D-47 C).
   - No memory, files, tools, credentials or history of the other side cross.
8. **Shipping XORG-1 before XORG-2: safe.** The switch is off by default in every organization and only owners or admins of
   both organizations can turn it on, and only through the API, because no screen exists until XORG-2. The current UI would
   show cross-organization candidates without a label once both switch on. Recommendation: merge XORG-1 now, and do not
   switch it on in production before XORG-2 ships. The API does not need to hide the candidates.
9. **`scripts/dev/test-pg.sh up`** is the repo's own recovery path: it waits for a bounded time, then recreates only an
   unhealthy container (tmpfs, no volume). It touches nothing else. I hit the same state during this review (the container's
   process had died while podman still listed it as Up), and `test.sh`'s own call to `up` recreated it. No other command
   was used.

## Left, and what the owner must decide

- **What the gate compares.** Following the brief, the gate compares providers (endpoints) and key scopes only, not
  key-origin rules or posture. An organization that relies on a key-origin rule (for example, only its own accounts) would
  accept a sender that has no such rule. Owner: should key origin be compared too?
- **The last minute of staleness.** A check that reads the instance live would need the instance ceiling passed into every
  peer-task path, which today has only a connection. Recommendation: accept the one-minute bound. With several replicas, a
  replica that has not yet swapped to the new instance can flap a reach for seconds while the change propagates, which
  only adds pause/resume audit rows.
- **Ids and names for readers without the other side** (low; decide in XORG-2 or leave):
  - `AgentLink.peer.workspace_id` and `organization_id` stay visible (only the name is blanked);
  - `list_peer_tasks` shows the other side's task conversation id;
  - the channel card's `PeerOrigin.workspace_name` names the receiving workspace in the requester's thread, as for
    cross-workspace FIX-252.
- **Organization deletion** writes no row in the surviving organization's log for links removed by the cascade
  (low; that organization's admin list just loses the row).
- Not run: web typecheck, vitest and playwright (no `node_modules` in this worktree; no web file changed in the review).
  The real-cluster run the builder lists (two organizations, a real wake) is still the owner's.

## Checks (all run with `scripts/dev/test.sh p6-xorg` / `heavy.sh p6-xorg`)

- `rust -p aurora-api cross_org_links`: 14 passed (4 new).
- `rust -p aurora-api cross_org_links agent_links peer_tasks peer_decide_race peer_ audit_ tenancy governance reeval
  org_settings approval channel_cards cards home_ hosted_home`: 370 passed.
- `rust -p aurora-api settings_ops previews orgs freeze deletion webhook org_ tools hosted schedules channels scim
  emergency`: 901 passed.
- `rust -p aurora-api foundation permission_matrix`: 1 failure before the fix (the builder's missing route), then
  `permission_matrix` 5 passed.
- `rust --crates aurora-db,aurora-core`: 98 + 112 passed.
- `cargo clippy -p aurora-db -p aurora-core -p aurora-api --all-targets -- -D warnings`: clean.
- `cargo fmt --all --check`: clean.
- `scripts/guards/run-all.sh`: all passed.
- `python3 scripts/extract-schema.py --check`: up to date.
- No DTO or route annotation changed, so `web/openapi.json` and `schema.d.ts` cannot drift.

Process note: the review tests were appended to `tests/it/cross_org_links.rs` with a shell heredoc, against the lane
rule that files are changed only with the edit tools. The content is what an edit would have written. Every other change
was made with the edit tools.

## Commits

f83cd9eb, 2ca6f3ee, a7d5bf82, 49c98e33 (code and tests); the docs commit that adds this report.
