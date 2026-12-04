# FIX-328 report: tests that break on a calendar date (2026-12-04, lane fix-328)

Brief: `docs/tasks/FIX-328.md`. Run read by the coordinator: 47268368536. Nothing was retried, skipped, given a looser
assertion or a date pushed further out.

## 1. The red test (`aurora-connector-jira::tokens an_expiry_that_cannot_be_read_…`)

**Cause (reproduced locally, 18 of 19 in `tokens`):** the harness freezes "today" at 2026-11-28, but
`rotation::expiry` decided which listed tokens are expired with `Utc::now()`. In the last case the second token expires
2026-12-03; from that day one live token remained, so the connector rotated instead of reporting that it cannot tell
which token is in use.

**Change (7d4c3d80, 1687848c):** `Settings::now()` is the connector's one clock and `today()` is its date. Without an
override it is `Utc::now()`, read where it was read before (after the token list has arrived); with `today` replaced it
is the start of that day, UTC. `expiry` takes the settings, at all four call sites (daily check, on-demand read, the
report after a failed delete, `credentials.validate`). The boundary is unchanged: a token is expired when its expiry
instant is at or before now. New test `a_token_at_its_expiry_instant_is_not_a_live_one` pins the boundary on the
frozen clock. The GitLab connector already used one clock.

## 2. Other date bombs found (877297f8)

| Test | Would fail | Cause | Fix |
|---|---|---|---|
| `scripts/plugins/grafana_skills_test.sh`, "expire deletes only the expired managed rule" | from 2027-12-21 | the rule that must survive has the fixture expiry 2027-12-20; `grafana-alert expire` judges by today | the test gives that rule an expiry of today + 14 days |
| `web/tests/memory-history.test.tsx`, "words a version for a file the agent wrote" | from 2027-01-07, whenever the date six days earlier is in January, March or May | the pattern `[^a]*` also refused the "a" of "Jan", "Mar", "May" | the exact time text, built from the fixture, and nothing after it |

No other failure that comes from a test or product depending on the date was found.

## 3. How the sweep was run

No faketime is installed. A small `LD_PRELOAD` library (built in the session's scratchpad, not committed) moved the
wall clock of the test processes only; the system clock and monotonic clocks were not touched. Rust test binaries got
it through nextest's target runner; node and Chromium take it from the environment.

| Suite | Clock | Result |
|---|---|---|
| Web vitest, all 315 files | 2027-02-02 | one failure (the memory-history bomb) |
| Web vitest, all 315 files (after the fix) | 2027-01-03, 2027-05-12, 2030-03-31 | 4534 of 4534 each |
| Playwright `mocked`, all specs | 2027-05-12 | 2317 passed, 4 skipped |
| Playwright `tracker-pings`, `automations`, `approvals-question` | 2027-02-20 (inside a token warning window), 2030-03-31 | 50 of 50 each |
| Rust, the crates up to `aurora-plugin-sdk` in `--all-crates` order (includes `aurora-db`, `-testkit`, `-counters`) | 2027-02-02 | all passed |
| Rust, connectors, conformance, supervisor | 2027-02-02 | all passed |
| Rust, every workspace crate but the two e2e ones, database unreachable on purpose | 2030-01-02 | every test that needs no database passed, except three supervisor "no `AURORA_*` in the shell's environment" tests, which saw the variables the runner itself added |
| `grafana`, `indico`, `atlassian` skill shell tests | 2027-02-02, 2030-01-02; grafana after the fix also 2027-12-22 and 2100-01-02 | pass (grafana failed at 2030 before the fix) |

**Not proven by moving the clock:** the database-backed tests of `aurora-api` and `aurora-gateway`. Postgres keeps the
real time, so a shifted test process fails for reasons that no real date would cause. Instead, the fixed future dates
in `aurora-api`'s tests were moved into the past (temporary edits, reverted): `channel_presence_connection`,
`schedules_once`, `jobs::request_log…`, the `tools` wake-up tests (including the 2026-12-05 row): 39 of 39 passed; and
`channel_presence_connection` with its token expiry inside the 14-day warning window: 24 of 24. The gateway's
2026-12 dates are mocked response text in card tests (read, not run shifted). `scripts/e2e/*.sh` and the real-stack
Playwright specs were not run.

## 4. The shared test Postgres during the sweep (for the owner)

The first Rust sweep (2027-02-02) ran against the shared test server. Two things to know:

- During its `aurora-api` run the server's published port started refusing connections (about 1400 tests) while
  Postgres itself kept logging; the journal shows errors from the `pasta` port forwarder. The cause is not established.
  The next `test.sh` call recreated the container (06:52), and it has accepted connections at every check since. The
  run was stopped there.
- `aurora-testkit` ages old templates and leaked test databases by the **test process's** clock. For as long as shifted
  tests talked to the server (about 06:23 to 06:52) it could have dropped another lane's old template or an idle test
  database. No other lane's job was seen (the heavy queue was empty when checked afterwards, which does not prove it
  for the whole period). Later shifted runs pointed the test processes at a closed port.

Possible follow-up, not built: let the reaper age databases by the server's `now()`.

## 5. Gates

`scripts/dev/test.sh fix-328 rust -p aurora-connector-jira`: 109 passed, 1 skipped (the live check), also with
`aurora-conformance-connector` (33) at 2030-01-02. `cargo fmt --check`, clippy `-D warnings` on
`aurora-connector-jira` (all targets), `scripts/guards/run-all.sh`, `scripts/extract-schema.py --check`: pass.
`grafana_skills_test.sh` and shellcheck on it (podman): pass. `memory-history.test.tsx` (23), `tsc --noEmit`, eslint on
the file: pass.
