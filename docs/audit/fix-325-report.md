# FIX-325 report: CI jobs that fail for no reason (2026-12-02, lane fix-325)

What was measured, what was found, what was changed, what only a real run can show. Raw data: the last 60 `ci` runs on
master (2026-11-28 12:52 to 2026-12-02 00:00 UTC, run ids 46093… to 46764055298) and the last 20 `nightly` runs
(2026-11-13 to 2026-12-02), read with `gh run list` / `gh run view --log-failed` (`gh run view` shows only the last
attempt of a rerun; the first attempts of the three runs that were rerun were read with the attempts API).

## 1. The red runs

"Real" = the failure stayed on a rerun or on the next push, and a code change made it go away. "Flake" = the same code
(rerun) or unrelated code went green and the failure has a race that was found. "Unexplained" = went green, no race
found, not reproduced.

### ci (master pushes)

| Run (sha, time) | Red job: test or step | Verdict | Evidence |
|---|---|---|---|
| 32f02f56, 75a859d8 (11-28 12:52, 13:06) | rust-test (1) and (4): `aurora-supervisor::it previews::*`, `previews.rs:41` (`expect("timeout")`) | real | the same two tests in both runs, green at 13:22 |
| 4673cbb3 (11-28 13:47) | web, mocked: `fix-236.spec.ts:71` (`waitForURL` timed out after 90 s) | **unexplained** (1 failure) | next push green; 230/230 locally without load |
| a8f6e841 (11-28 14:14) | web, `pnpm test`: `connect-dialog.test.tsx` (FIX-232) | real | fixed by the next push |
| ea5fe0cb (11-28 14:44) | web, mocked: `welcome-summary.spec.ts:89` "dark theme, 390 px", element not found | **unexplained** (1 failure) | next push green; 230/230 locally without load |
| 7c1e4324 (11-29 00:53) | rust-build: "Atlassian skill scripts" step | real | green on the next push |
| 358cdeb4 (11-29 13:10) | e2e-hosted: `s43_…` `hosted.rs:3579`, the tool index listed a new tool | real | green on the next push |
| fb67d712, 3bf85d2c, 0da3ba70 (11-29 15:58, 16:27, 16:29) | rust-test (4): `route_inventory::every_scoped_route_is_classified` | real (three pushes in a row) | |
| ac5cebe9, cb3ad4b0, dcd08dbd (11-29 17:04, 17:43, 11-30 16:57) | rust-deny: "override toolchain 'stable-x86_64-unknown-linux-musl' is not installed" | real (action/toolchain file), three runs | fixed by the action's bump |
| ac5cebe9 (11-29 17:04) | e2e-hosted: "Set up job", download of `dtolnay/rust-toolchain` timed out | GitHub (network) | rerun-class, nothing in our code |
| **cb3ad4b0 (11-29 17:43)** | rust-test (4): `gateway pipeline::shared_rule_quota_equals_the_limit_not_n_times` ("two gateways share one count", left 4, right 3) | **flake, fixed** (section 2.3) | the quota is a minute window aligned to the wall clock |
| 29c18542, 22d6f7c1 (11-29 18:09, 18:27) | web, `pnpm test`: `person-name-guard.test.ts` | real | |
| b9858405, 40134848 (11-29 21:59, 22:37) | rust-test: `channels_mgmt::my_chat_platforms…`, `tool_problems_report::the_result_carries_nothing_another_agent_wrote` | real (JSON key order, `ci-fix-key-order`) | green 22:53 |
| 7672b2ef (12-01 01:33) | web, `pnpm test`: `refine-17-18-feeds.test.tsx` | real | fixed by 3cd9a407 |
| **b2929180 (12-01 11:50), attempt 1** | web, mocked: `fix-301-address-sync.spec.ts:260` "a message link in the status rail jumps again" | **flake, fixed** (2.2) | attempt 2 green |
| **c8f881fb (12-01 20:40), attempt 1** | rust-test (3): `channels_space_rules_traffic::an_own_message_in_a_closed_space_can_be_deleted_but_not_edited` | **flake, fixed** (2.1) | attempt 2 green |
| **613609ca (12-01 22:51), attempts 1 and 2** | web, mocked: `fix-301-address-sync.spec.ts:155` "View, Chat, View again", then `:166` | **flake, fixed** (2.2) | attempt 3 green; 12/12 locally |
| images-builder, in 14 of the red runs | "Canceled: context canceled" | **ours, by design, never the cause** (section 5) | |
| images-builder "cancelled" alone (aa09167a, d9de8617; every check green) | job cancelled while others succeed | **ours, fixed** (section 5) | |
| 75b538bc, 024b25af, cde1a63a, 443eb61d (11-29), and aa09167a, d9de8617 (builder only) | every job cancelled (the last two: only `images-builder`) | stopped by hand while newer pushes were queued; the last two are the concurrency group of section 5; not failures | |

Counted: 60 runs, **36 green** (three of them only after a rerun: b2929180, c8f881fb, 613609ca), **14 failed**, **10
cancelled** (4 of those, 29c18542, cb3ad4b0, 40134848 and dcd08dbd, carry a real failure listed above). Failed
attempts by cause: **5 flaky** (in 4 runs: b2929180 once, c8f881fb once, 613609ca twice, cb3ad4b0 once), **2
unexplained** (4673cbb3, ea5fe0cb: one failure each), **1 GitHub network** (ac5cebe9), the rest real (a code or
configuration change fixed them). All five flaky attempts are in the last three days, and four of them in
the last 12 hours, as the web job and the test count grew.

### nightly (20 nights, 11-13 to 12-02)

Red on 11-14..21, 11-23, 11-24; green on 11-13, 11-22 and every night since 11-25 (8 in a row). `mattermost-conformance`
failed five nights in a row (11-15..19), `first-run` six of eight (11-14, 17..20, 24), `hosted-full` 11-15, 11-19, 11-23
(`s13b_…`, `s8d_…`), `kind-e2e` 11-21 and 11-24, `channels` 11-18. Persistent failures are real; the single-night
ones (`hosted-full` 11-23, `kind-e2e` 11-21, 11-24, `first-run` 11-24: bring-up) went green without a rerun, so no
race was found and none is claimed. Not touched by this brief (they run a real stack and are green now).

## 2. The flakes, their races, and the proof

How the proof was made: a stress count on an idle machine did not fail (60/60 and 40/40 with 24 busy loops, for the
Rust test; 75/75 and 75/75 with 16 busy loops for the web specs), so the race was **made to happen on purpose** and
the same injection was run before and after.

### 2.1 `an_own_message_in_a_closed_space_can_be_deleted_but_not_edited` (test helper, not the product)

Race: `with_platform` (the connector stand-in that answers every op while a call runs) was a `select!` between the
work and an endless claim/answer loop. When the work ended, the loop was **dropped in the middle of a round**. A
round is `POST /ops/claim` (a long poll that also kicks the held-post gate, which asks the space question) and the
answers. If the dropped round had already claimed the space question, that op stayed `claimed` under its 60 s lease
and nobody answered it; the held post was never decided, `delivered` found nothing in its three quiet polls, and the
edit saw a post that was not `done`: "That message has not been delivered yet; try again shortly." The product is
right (it refuses to edit a message it has no platform reference for, and the lease would expire and retry it).

Fix: `with_platform` stops between rounds (a flag the work sets), so a claimed op is always answered.
Proof (injected: 300 ms between claim and answer in the loop, 100 ms after the work, which is what a loaded runner
does to the timing): before **0 of 10 passed** (the CI message); after **10 of 10 passed**. Natural stress before the
fix, idle and under 24 busy loops: 60/60 and 40/40 (the race needs the CI runner's timing). The 25 tests of the file
pass. The same `select!` shape exists in `channels_space_rules.rs::call`; no failure was seen there, left as is.

### 2.2 `fix-301-address-sync.spec.ts`: ":155", ":166", ":260" (test script, three tests)

Race: the page writes the address itself (`writeUrl`: `?memory=…`, dropping `?m=`), and Next's router applies that
write in a transition. The script clicked on a link to **the very address the router still held before the write**
(a link back to `tab=memory&memory=grafana…` after Chat; the status-rail link after the page dropped `m`). With the
transition not rendered yet, the router goes from address X to X: no change, the link is ignored. The file already
solved this in two other tests with `recordWrites` and `rendered(page)` ("this script clicks faster than any person");
these three did not.

Fix: those tests install `recordWrites`, wait with `rendered(page)` after the page's own write, and wait for the
Memory address before leaving it (`toChat(page, true)`). No timeout was raised and no assertion changed; a product
change was not needed (a person cannot click inside the transition).
Proof (injected: `Emulation.setCPUThrottlingRate` rate 4 on the page, repeat-each 12 for the Memory tests and 8 for the
rail test): before **`:155` 12/12 failed, `:166` 11/12 failed (`:143`, which was always fine, 1/12), `:260` 7/8 failed**; after
**`:155` 12/12, `:166` 12/12, `:260` 8/8 passed** (the Memory pair: 36/36 passed after against 12/36 before). A change
to `:294` (a file link, same shape) was tried and **not kept**: it did not fail before (8/8), so it stays as it was.

### 2.3 `shared_rule_quota_equals_the_limit_not_n_times` (test clock)

Race (a time assumption): the rule quota is a fixed window **aligned to the wall clock** (`window_start = now - now %
60 s`). Eight requests are made; if the minute turns in the middle, the count restarts and a fourth, fifth request is
allowed (CI: 4 instead of 3). Every `SwitchStore` test is exposed (a few tenths of a percent per run).
Fix: `SwitchStore` uses a fixed clock (`MemoryStore::with_clock`); nothing else in the tests or the product changed.
Proof (injected: a clock that turns the minute after nine reads): before **0 of 10 passed** (`left: 5, right: 3`);
after **10 of 10 passed**. 32 tests of `pipeline::` pass. Left alone: `rate_limit_two_per_minute` and
`memory_default_two_gateways_allow_n_times` use the gateway's own clock (3 and 8 requests, a window of 3-8 ms to
straddle, the same kind of odds as the CI failure but without a test seam: a product change was not made for it).

### 2.4 Not explained

`fix-236.spec.ts:71` (a 90 s `waitForURL`) and `welcome-summary.spec.ts:89` failed once each in the old 4-worker job
on a 4-vCPU runner (the log of the first also has the dev server's `ECONNREFUSED 127.0.0.1:4101` proxy noise, the
mock API port nobody listens on). 230 of 230 passed locally (10 repeats of the two files), so no race was found and
none is claimed. What changed for them is the load (below) and that a failure now keeps its trace and screenshot.

## 3. The web job (section 4 of the brief)

Measured (36 green runs): `web` min 41, median 47, p90 63, max 68 minutes, of which the mocked Playwright step is
43.6 minutes on average (2316 specs, 4 workers on 4 vCPUs plus the `next dev` server, so 5 processes for 4 cores);
`pnpm test` 2.9, lint 0.8, build 0.7, typecheck 0.4, the production Playwright project 0.8, Playwright browser 0.6.
A run's wall time: median 56 minutes; `web` was the critical path of almost every run, so every push waited for it.

Now (`.github/workflows/ci.yml`):

* `web-checks`: install, lint, typecheck, vitest, build, API drift, browser, the production-build project: ~7 min.
* `web-mocked`: matrix `shard: [1..8]`, `playwright test --project mocked --shard=i/8 --reporter=list,json`,
  `AURORA_E2E_WORKERS=3`. The project is `fullyParallel`, so the 2316 tests are split by position into 8 slices of
  ~290; a local run of shard 1 (2 workers, a busy 16-core machine) ran 290 tests in 12.8 minutes (25.2 minutes of test
  time), i.e. 4.4 s a test per worker; at the CI job's measured 4.5 s a test per worker that is about **7 minutes of
  tests per shard with 3 workers, plus ~2.5 minutes of install and browser**: **expected 9-11 minutes** against 44.
  Workers: a hosted runner of a public repository has 4 vCPUs; the dev server takes one, so 3 workers (4 was the
  tuning for a 16-core desktop). 8 shards were chosen over 4 so that a shard is as small as a Rust shard.
* `web`: `needs: [web-checks, web-mocked]`, `if: always()`, fails unless both are `success` (a skipped or cancelled
  shard cannot pass). It is the only name the publishing jobs (`needs:`) wait for, and the builder watchdog's check
  regex now also matches `web-checks` and `web-mocked (n)`. If branch protection on GitHub lists the required checks
  by name, `web` still exists with that name; **the repository setting was not read** (no API access to it from here),
  so look at it once: if it lists `web`, nothing to do.
* Expected effect on a push: the web leg goes from ~50 minutes to ~10 minutes; the run is then bound by `images-builder`
  (19 min), `rust-build` + `rust-test` (10 + 7) and `e2e-hosted` (15): **roughly 20-25 minutes instead of 56**. The cost is
  8 runners of ~10 minutes (80 runner-minutes) instead of one of 50.
* A failed spec keeps its trace and screenshot (`trace: retain-on-failure`, `screenshot: only-on-failure`, only when
  `CI` is set), uploaded as `playwright-failure-mocked-<shard>`; retries stay off. The 20 slowest specs of each shard
  and the specs that did not pass first time are in the job summary (`scripts/ci/slowest-specs.mjs`).

## 4. Slowest specs and tests

Mocked specs (shard 1 of 8, 290 specs, run locally with the new reporter and 2 workers; the CI summary will give all
eight). Seconds, slowest first; a spec that runs per theme or width appears once per variant:
`admin-settings.spec.ts:35` (a locked setting read-only) 21.1, 14.5, 13.8, 11.9 · `admin-settings.spec.ts:117` (sign-in
providers dialog) 11.0 · `agent-config.spec.ts:41` (old `?tab=` links) 10.5, 8.9 · `add-people.spec.ts:53` 10.3 ·
`access-requests.spec.ts:36` 9.8 · `agent-content.spec.ts:182` (an app's skill, accessible) 9.8, 9.5, 9.1, 9.0, 8.9 ·
`admin-settings.spec.ts:89` 9.6 · `access-requests.spec.ts:65` 9.6 · `access-requests.spec.ts:55` 9.5 ·
`agent-fill-pane.spec.ts:90` 8.5, 8.5 · `admin-settings.spec.ts:186` 8.5. Nothing is slow enough alone to matter (the
slowest is 21 s of a 90 s timeout); the total is what mattered: 25 minutes of spec time in this shard, ~4.4 s a spec.
Rust: each shard now lists its 20 slowest tests in its summary (nextest JUnit, `scripts/ci/slowest-tests.mjs`). The
local figures for `aurora-api` (the whole crate, `--profile ci`, 4 test threads on the shared machine, 2997 tests,
27.6 minutes wall, 110 minutes of test time; times are inflated by other lanes' load): `permission_matrix::
permission_matrix_routes_by_principal` 133 s (by far the longest; one test, 5x the second), `agent_chats::
presences_are_read_by_users_and_administrators_with_their_binding_count` 32 s, `channels_space_rules_traffic::
a_turn_with_no_door_posts_nothing_into_a_space_closed_since` 25 s, `conversation_lifecycle::export_zip_…` 24 s,
`connect::link_connect::the_servers_answer_decides_…` 23 s, `channels_mgmt::binding_patch_delete_need_can_own` 22 s,
then fourteen between 13 and 20 s (mostly `channels_space_rules_traffic`, `channels_cards`, `channels_inbox`). The
132 s test sits alone on one shard slot, which is what makes a shard longer than its test count suggests: a candidate
for splitting, left for the owner. (37 `connect::` tests failed in this lane's worktree only because the fixture
packages `plugins/fixtures/dist` are not built here; CI builds them in `rust-build`. Nothing else failed.)

## 5. images-builder

* "Canceled: context canceled" **is our own watchdog**: `scripts/ci/stop-builder-on-failed-check.sh` polls this run's
  jobs and, when a required check has failed, sends SIGTERM to `docker buildx build` (BuildKit then reports exactly
  that). It ran 41 s after `rust-test (3)` failed in run 46740430580 (failed 21:00:43, cancelled 21:01:25). It appears
  in every run where a required check failed (14 of the 60) and is never the cause; the "why the builder stopped" step already says so in the log.
* A *separate* cancellation (runs aa09167a and d9de8617: `images-builder` "cancelled" after 3 and 11 minutes while every
  other job went green) was ours too: the job had `concurrency: {group: images-builder-<ref>, cancel-in-progress: false}`,
  which keeps one running and one **pending** job and cancels the older pending job when a newer push queues. Two
  pushes inside the builder's 19 minutes cancelled the first builder. The builder pushes nothing and only writes
  cache scopes (`services-<sha>` is unique; `services` is last-writer-wins), so the group was removed. The publishing
  jobs keep theirs.

## 6. What only a real run shows / what was verified only by reading

* The workflow YAML parses and passes `actionlint` 1.7.7 (podman); its only findings are the existing ones (YAML anchors
  it cannot follow, one SC2015 note in `nightly.yml`). The shard matrix, the `--shard` syntax, the aggregate job and the
  `needs:` wiring were **checked by reading only**. Watch the first run for: the eight `web-mocked (n)` legs starting
  together; `web` turning green only after them; their wall time (expected 9-11 min; if a leg is above ~15 minutes, 3
  workers on 4 vCPUs is too many or 8 shards too few); the artifact upload on a failure; the job summary tables
  (`playwright-report.json` and the nextest `junit.xml` found by `find`: if the second prints "no nextest junit.xml found"
  the file is somewhere else); `images-builder` no longer showing "cancelled" in a burst of pushes.
* Whether `web` is a required status check in branch protection (a setting, not in the repository).
* `Emulation.setCPUThrottlingRate`, the busy loops and the injected delays were temporary and are not in the tree.
* Not done: marking "failed then passed" in nextest (retries are off, so it cannot occur; the JUnit summary lists any
  `flakyFailure` should retries ever be turned on). The Rust tests of the other crates were not stress-tested.

## 7. Remaining

* Unexplained single failures: `fix-236.spec.ts:71`, `welcome-summary.spec.ts:89` (both from the 50-minute job under
  load). If they come back in a shard, the trace is kept.
* `channels_space_rules.rs::call` has the same dropped-round shape as `with_platform`; no failure seen.
* `rate_limit_two_per_minute`, `memory_default_two_gateways_allow_n_times`: a window straddle possible in principle.
* The nightly's persistent failures are not flakes and were not looked into.
