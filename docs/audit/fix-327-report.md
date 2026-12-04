# FIX-327 report: three red checks on master (2026-12-04, lane fix-327)

Brief: `docs/tasks/FIX-327.md`. Runs read: 46946535235 (push of P6-CARD-1, 1fbeeb51), 46954692547 (push of P6-XORG-1,
cc1e0cc9), 46850157501 (44a05ecf). Nothing was retried, skipped, given a longer expectation or a looser assertion.

## 1. `rust-deny`

**Cause:** `pin-project-lite` 0.2.17 was yanked upstream (`error[yanked]`, the run's log). **Change:** `Cargo.lock`
only, 0.2.17 to 0.2.19 (`cargo update -p pin-project-lite`; no other crate moved). `cargo check -p aurora-counters`
compiles it.

**The `advisory-not-detected` warning (RUSTSEC-2024-0449) was not a stale ignore.** `unsafe-libyaml` 0.2.11 is still in
the lockfile (through `serde_yaml`) and the advisory still applies: removing the ignore makes cargo-deny 0.20.2 (local)
fail with `error[unmaintained]`. CI runs cargo-deny 0.22.1, and 0.22.0 changed `advisories.unmaintained` to report only
**direct** workspace dependencies (its changelog, PR 924). So since that version CI had silently stopped checking
transitive crates for `unmaintained`, and the ignore matched nothing there. The entry was kept, and
`unmaintained = "all"` was added to `deny.toml` and to the three hook crates' `deny.toml` (a tightening: the behaviour
before 0.22). With it, 0.22.1 (the release binary, checksum verified) reports `advisories ok, bans ok, licenses ok,
sources ok` with no warning on the workspace and the three hook crates; 0.20.2 passes too. **For the owner:** if direct
dependencies only is what is wanted, revert that commit (2ebec075) and the warning comes back.

## 2. `web-mocked (3)`: `connect-dialog.spec.ts:45`

**Reproduced on unchanged web code:** a cold `next dev`, four CPUs (`taskset -c 0-3` around Playwright and its servers),
`--shard=3/8`, 2 workers (what `test.sh` sets; CI uses 3). Spec #131, the same position as in CI, failed after 17.7 s
with the page still at `/o/acme/w/main/apps?tab=apps` after 5 s; the 289 others passed. The three other variants of the
same test, which run after it, passed (5.1, 3.7, 4.5 s).

**Cause:** `next dev` compiles a route on its first visit. The click on "Details of GitHub" is the shard's first visit
to `/o/[org]/w/[ws]/apps/[app]`, so the compile runs inside the spec's 5 s expectation while the other worker and the
browsers use the same four CPUs. A single cold compile can take far longer than 5 s there: in one loaded warm-up below,
`…/internet-access` took 13.3 s and `…/people` 9.4 s.

**Fix (option b, warm-up):** `web/e2e/support/warm-up.ts`, the config's `globalSetup`, requests every page of `src/app`
once (read from the files, so a new page needs no list; dynamic segments filled with `warm-up`; plus one address that
is no page, for the not-found page) before the first spec, one at a time. A 5xx answer stops the run with the route's
name. Each route has a 180 s limit so a hung server fails by name. Not used for the production project or an external
stack. `web/tests/e2e-warm-up.test.ts` covers the list. The log has one `warm-up:` line with the total and the five
slowest routes.

**Why not a production build (option a):** the mocked specs would test less. `openRoute` fails a spec on any console
error, and React prints its warnings only in development; the `fake` harness is hidden outside development
(`harnessVisible`); the `/v1` rewrite and the CSP differ too. (The CSP is already covered by the production project.)

### Numbers (cold server, four CPUs, shared 16-core machine with other lanes)

| shard 3/8, 290 specs | result | Playwright wall | spec time | warm-up | the failing test | load |
|---|---|---|---|---|---|---|
| before | 289 passed, 1 failed | 14.6 min | 28.2 min | none | **failed, 17.7 s** | about 12 |
| after, run 1 | 288 passed, 2 failed (below) | 18.9 min | 33.4 min | 93.7 s | passed, 6.3 s | up to 31, swapping |
| after, run 2 | **290 passed** | 16.5 min | 29.7 min | 75.1 s | passed, 4.7 s | 4 rising to 15 |

The load was different in every run, so the durations are not a paired comparison: the warm-up adds 75-127 s here and
the specs that would have compiled get that time back only in part.

Cold start of the first spec of every shard slice (one test line each, fresh `.next`, without and with the warm-up):

| shard | first spec | without | with | warm-up |
|---|---|---|---|---|
| 1 | `access-requests.spec.ts:36` (light, 1280) | 12.9 s | 6.9 s | 127.1 s |
| 2 | `agent-header-widths.spec.ts:55` (light, 820) | 13.5 s | 2.7 s | 110.8 s |
| 3 | `chat-composer.spec.ts:174` (dark, 1280; an axe scan) | 14.1 s | 13.8 s | 90.2 s |
| 4 | `fix-235.spec.ts:76` | 11.3 s | 3.2 s | 80.4 s |
| 5 | `model-levels.spec.ts:75` (light, 1280), two pairs | 16.9, 23.4 s | 23.3, 16.8 s | 112.7, 79.2 s |
| 6 | `skill-libraries.spec.ts:21` (skills, dark; 1256, 768, 390) | 36.1, 36.1, 4.2 s | 7.7, 7.9, 6.2 s | 89.5 s |
| 7 | `stage4-axe.spec.ts:85` (Evals, 390, run) | 11.9 s | 6.3 s | 77.8 s |
| 8 | `stage4-routes.spec.ts:21` (admin platform runners, dark) | 8.8 s | 1.8 s | 96.9 s |

All passed in both modes. Shards 3 and 5 start with long journeys whose time is not mainly compiling; shard 5's two
pairs point opposite ways and follow the load.

First visit per route on a cold server, four CPUs, one request at a time after `/`: 0.05 to 2.6 s for each of the 66
pages (slowest `/admin` 2.6, `…/agents/[handle]` 2.4, `/o/[org]/agents` 2.1, `…/w/[ws]/people` 1.7; the failing test's
`…/apps/[app]` 1.0). These are the quiet figures; under a running suite they are several times that. Afterwards the
server used no CPU while idle (102 CPU seconds, unchanged over 60 s), so the warm-up leaves no background work behind;
its memory was 3.3 GB against 0.95 GB after `/` alone, and `.next` 303 MB.

### Left

* Run 1 after the fix, on a machine at load 24-31 with heavy swapping (another lane compiling Rust):
  `chat-memory-cards.spec.ts:141` and `:148` (dark, 390 px; specs #17 and #18) missed a 5 s expectation. Both passed in
  the baseline (5.8 s for `:141`) and in run 2 (8.9 and 9.3 s). Every spec of that stretch was 2-3 times slower than
  usual. Read as overload; not reproduced and not claimed fixed. CI keeps the trace if it shows there.
* The second dev server (the `tracing` project, port 4120) is not warmed: no mocked spec uses it.
* A local run of one spec on a fresh checkout now waits for the warm-up too. With an existing `.next` cache it should be
  much shorter; not measured.

## 3. `web-checks`: the audit-action drift

**Cause:** P6-XORG-1 added six audit actions without their sentences, and its worktree had no `node_modules`, so the
drift test never ran there. **Change:** sentences in `web/src/lib/labels.ts` for `agent_link.pause`,
`agent_link.resume`, `peer_task.cross_org.open`, `.report`, `.close` and `org.agent_links_cross_org.update`, written from
the reading organization's side with the names the row carries; the system actor `cross-org-links` reads "Links between
organizations"; the fixture list; one test of the sentences. `report` and `close` rows name the sending agent as actor
whoever ended the task, so their sentences do not say who did. Nothing else was broken by the regenerated
`schema.d.ts`.

## Checks run

`cargo deny check` (0.20.2 and 0.22.1) and `scripts/plugins/deny-hooks.sh`: pass. `cargo check -p aurora-counters`,
`cargo fmt --check`, `python3 scripts/extract-schema.py --check`, `scripts/guards/run-all.sh`: pass. Web: `pnpm
typecheck` pass; full vitest 315 files, 4534 tests pass; `pnpm lint` 0 errors, 7 warnings (run before the warm-up;
eslint on the warm-up's files clean). actionlint 1.7.7 on `ci.yml` (a comment was added): only findings that follow
from the YAML anchors it cannot read. Not run: the other seven shards in full, the production project, any Rust test.

## What only a real run shows

The eight shards on 4 vCPU runners with 3 workers: the `warm-up:` line (expected roughly 1-2 minutes), each leg's wall
time (11-12 minutes expected against 9.5-14.5 before), that spec #131 of shard 3 passes, and memory on the runner.
`rust-deny` with the CI action's own advisory database.
