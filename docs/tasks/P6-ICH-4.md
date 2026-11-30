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
Lane `p6-ich-4`, 2026-11-30, branch `alexiri/p6-ich-4` over master `dcd08dbd`. **Both journeys pass on real stacks;
no product bug found; no product code changed.**

### A correction to the brief
Neither journey it points at ran on a real stack: `web/e2e/fix-127-mattermost.spec.ts` and P6-PING-4's
`tracker-pings.spec.ts` use the mock API (the real checks that existed are `scripts/e2e/mattermost.sh`, a Rust suite, and
`connectors/gitlab/tests/live_ce.rs` against a fake core). So the lane built the real-stack setup too.

### Added
- `web/e2e/instance-integrations-mattermost.spec.ts` (5 tests) and `instance-integrations-gitlab.spec.ts` (4 tests),
  with `web/e2e/support/{instance-stack,gitlab}.ts`.
- `web/playwright.config.ts`: both in the `real-stack` project, so `mocked` (what CI runs) lists neither. Without the
  stack's variables all 9 are skipped.
- `scripts/e2e/instance-integrations.sh`: `up` (kind cluster `p6-ich-4` on http://localhost:4640 through
  `deploy/dev/kind-dev.sh`, then the lane's values), `mattermost`, `gitlab`, `test`, `stop`, `down`. It refuses
  cluster `aurora-dev` and port 4000.

### The stack
The chart with the dev profile and the builtin connector host; the dev IdP; hosted agents on the fake harness in
sandbox Pods. Mattermost 11.7.15 (the digest of `scripts/mattermost/setup.sh`) and GitLab CE 19.5.9 (the digest of
`26`) as podman containers on the kind network, one at a time. GitLab is `https://gitlab.ich.test` behind a throwaway
CA, because the agent's account is a connection of a self-hosted app (HTTPS only). The values the script adds on top of
the dev profile, all test setup: `extraCaBundle`; the two `ALLOW_PRIVATE_NETWORKS` variables of the connector host;
the two addresses in `*ExtraEgress` and GitLab's in `gateway.allowed_private`; a CoreDNS name for GitLab; an Ingress
without a host for `/connectors` (the platforms call the node's address; the connector's `public_url` names it); and
`config.runner.image_harnesses: ["fake"]`.

Organizations, workspaces and agents are made through the API. Connecting, the picker (a real Mattermost menu click),
the sign-in link page, the account page's choice, attaching, **Use in <Org>** and promote go through the dashboard or
the platform. The one exception: the instance admin links the GitLab tagger through `POST …/user-links` (no screen
creates a link by hand).

### What was run where
Nothing ran in CI: these are not CI jobs (the platforms are heavy; as D-519(i)'s real checks). Everything ran on the
lane's throwaway cluster with `scripts/e2e/instance-integrations.sh test p6-ich-4 <platform>`
(`scripts/dev/test.sh … web playwright … --project=real-stack`). There are no CI run ids; a run is named by the suffix
of the organizations it made (`Physics <id>`), with the UTC time they were made.

| Run | Time | Result |
|---|---|---|
| Mattermost `jik7a` | 17:26 | 5/5 passed (1.2 min) |
| Mattermost `jk9tz` (second run, same stack) | 17:28 | 5/5 passed (1.2 min) |
| GitLab `jstir` | 17:34 | 4/4 passed (2.5 min) |
| GitLab `jw5ar` (second run, same stack) | 17:37 | 4/4 passed (2.0 min) |

- [x] Instance admin connects the Mattermost team for every organization; A and B each see it and attach a shared
      presence (test 1).
- [x] A person in both: the sign-in link, then the picker with exactly the two choices ending ` · Physics <id>` and
      ` · Chemistry <id>`; the choice is saved and only that agent runs (test 2).
- [x] A person in B only: nothing of A offered on the link page or the account page; only B's agent runs; no picker
      in the chat (test 3). The link page also lists the person's own not-yet-attached agents ("will be added"), as
      C-1147 says.
- [x] B switches **Use in B** off: the agent's page reads "Paused for B"; a DM gets exactly "Giskard can't answer here
      any more." and the agent runs nothing, while A's agent goes on answering; on again, B's agent answers, and what
      was said while it was off stays unanswered (test 4).
- [x] Promote: A connects a second team and attaches Daneel; the instance admin promotes it from **Connected by an
      organization**; the link (same id) and the presence (same id, active, served) are unchanged and Daneel answers
      without a new sign-in; B sees it, attaches Giskard, and the same person's picker offers both (test 5).
- [x] GitLab: the instance admin connects the server for every organization (test 1); an agent of A and one of B
      attach their own accounts and each organization sees its one agent on it (test 2); a tag of B's account is
      answered in the issue by B's account only, and A's agent runs nothing in the 40 s after, at a 15 s check
      interval (test 3); the positive control, a tag of A's account, wakes A's only (test 4).

Not covered on the real stacks: Jira (the brief names Mattermost and GitLab), the GitLab webhook (the journey polls),
and the e-mails.

### Other checks
`pnpm typecheck`, `eslint` on the touched web files, `shellcheck` on the script, `scripts/guards/run-all.sh` and
`scripts/extract-schema.py --check`: passed. `--project=mocked --list`: neither new spec.

### Findings
No product bug. For whoever touches these next:
- On a kind dev cluster whose sandbox image is `aurora-sandbox:dev` (`sandbox-min`, the fake harness), the chart
  declares the standard image's harness list because of the image's name, so a `fake` agent's turn fails
  `harness_unavailable`. The script declares `image_harnesses: ["fake"]`; the dev profile
  (`deploy/kind/values-dev.yaml`) was not changed.
- The API logged `ERROR the operation names no agent account` (`user.lookup`) when the admin linked the GitLab
  tagger. This is the known limit in `26 §Posting` (the new link's handle lookup has no presence); the link works.

### Teardown
`down` removed both containers, the cluster and `target/ich`; then the lane's three volumes
`p6-ich-4-kind-dev-{target,cargo-registry,rustup}` were removed by name. No platform volume was ever created
(Mattermost's are tmpfs, GitLab's are directories). Besides those three, one anonymous volume went, at
`kind delete cluster` (the node's). Nothing was pruned. The `aurora-dev` stack and port 4000 were never used.
