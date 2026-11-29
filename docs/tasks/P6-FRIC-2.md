# P6-FRIC-2: Tool problems — failed calls without a report: the daily `friction_signals` job, Most failed operations, and the counts in the issue and Copy feedback (phase 6, P6-FRICTION Part 2, D-472(g), D-527(b), C-1204)

## Why
Agents will not always report, and they sometimes blame a tool for their own mistake (`docs/tasks/P6-FRICTION.md`
Part 2). What already fails is recorded: the gateway's request log, and since P6-FRIC-1A the registry's
`platform_tool_calls`. A daily job counts it, without any text, so that administrators see operations that fail a lot
with no reports, and issues whose reports hide many failures agents recover from at a cost. The owner accepted it as
counts only (D-472(g)).

Read first:
- `P6-FRICTION.md` Part 2;
- `API_CONTRACTS` **C-1204** (all of it), C-1193 (the policy decisions excluded, the signal rule), C-1194, C-1195
  (the fingerprint parts) and C-1203 (section 4 of the copied text);
- `03 §request_log` (partitioned by month on `ts`; `app_id`, `tool_id`, `turn_id`, `status`, `error_code`,
  `decision`), `03` `platform_tool_calls` and `friction_fingerprints` as P6-FRIC-1A landed them, `03 §Planned changes`
  › *Tool problems* › `friction_signals`;
- `05 §Background jobs` (the failed-call row and the request-log retention row);
- `18 §Tool problems` › Failed calls.

## Scope

### 1. Migration and `03`
`crates/aurora-db/migrations/20261201000301_friction_signals.sql`: `friction_signals` as `03 §Planned changes` lists
it (primary key `(day, target_kind, target, version, signal)`, `version` the empty string when none). Move the rows into
a level-3 section of `03` in the same commit and regenerate `spec_schema.json`. If `000301` is taken when you start,
take the next free number and say so.

### 2. The job (C-1204)
`services/aurora-api/src/jobs/friction_signals.rs` (or the jobs module's convention), a singleton (advisory lock), run
daily after 00:30 UTC for the previous UTC day and at start-up for every missed day of the last 7.
- **Request log**: rows of the day with `app_id` and `tool_id` set, `status >= 400`, and a decision that is not a
  policy one (the C-1193 list; one shared function with P6-FRIC-1A's flagging, never a second copy). Target
  `app_operation` `<app_id>/<tool_id>`; signal as C-1193 (`error_code`, else `http_<status>`). Query by `ts` within the
  day so only that day's partition is read.
- **Platform tool calls**: `ok = false`, the same exclusion by error code; target `platform_tool` `aurora/<tool>`;
  signal the error code.
- **Recovered / unrecovered**: per `(turn_id, target)`, a failed call is *recovered* when a later call in the same turn
  to the same target succeeded, *unrecovered* when the turn's last call to it failed. Count each failed call once.
- `agents` and `organizations`: distinct per row.
- **Version**: for an app, the package version that was active at the call (the snapshot active then; when unknown, the
  version the day's reports name, else empty); for a platform tool, the release.
- `fingerprint_prefix`: hash the C-1195 parts without the category (kind, target, maintainer, major, signal), so an
  issue of the same target and signal is found whatever its category.
- Upsert per day, so a re-run of a day replaces it (idempotent). Prune rows older than `tool_problems.report_retention_days`.
- Bounded: aggregate in SQL (`GROUP BY`) rather than loading rows; one day's query must not hold a transaction open for
  long on a busy instance (batch by `app_id` if a day is large).

### 3. Route and fields (C-1204)
- `GET /v1/admin/tool-problems/failed-operations?days=7` (IA; `days` 1..30): at most 50 rows, most failed first, each
  with `issue` (an issue whose fingerprint matches the prefix: the one with the most agents) or null.
- `ToolProblemIssue.failed_calls` (instance view only) for the last 7 days of its targets and signals.
- Copy feedback's section 4 gains `failed calls (7 days): <n>, recovered <n>, unrecovered <n>` through the slot
  P6-FRIC-1B left in the export input; update the golden files.
- Make the `05 §Tool problems` row a normal catalogue row once it is in the OpenAPI document; regenerate
  `web/openapi.json` and `schema.d.ts`.

## Not in this brief
Any text, any web page (P6-FRIC-3 draws Most failed operations), organization-level failed counts (not in this
version), known issues (P6-FRIC-4).

## Tests that fail first
`18 §Tool problems` › **Failed calls**, in `services/aurora-api/tests/it/tool_problems_signals.rs` with fixture rows
inserted into `request_log` and `platform_tool_calls`:
- failed, recovered and unrecovered per day and target (a turn with fail → success, one with success → fail, one with
  fail → fail);
- `blocked`, `approval_denied`, `eval_read_only` and `read_only_connection` rows are left out;
- a re-run of the same day gives the same rows;
- a row links the issue with the same target and signal (and another category), and none when there is no issue;
- the issue's `failed_calls` and the export's section 4 line (golden files updated);
- a day with rows in two partitions' boundary reads the right day only.

## Tests move with the change
- The export golden files of P6-FRIC-1B gain the line in the same commit (never loosened); the OpenAPI document and
  `schema.d.ts` are regenerated; any IT pin of `ToolProblemIssue` is updated.
- Never skip, loosen or delete a test.

## Placement
- Size **S–M**. One Sonnet lane (`rust-developer`). No security review beyond the Orchestrator's: it reads ids and
  counts and writes no text (D-472(g)).
- **Depends on**: P6-FRIC-1B merged (the export slot and `ToolProblemIssue`). Runs beside P6-FRIC-3 (disjoint files);
  merges before P6-FRIC-3 so the web lane's fold has its route.
- **Owns**: migration `000301` and its `03` rows; the job; the route; the export's section-4 line and its golden files;
  OpenAPI and `schema.d.ts` (regenerated).
- **Lane gates** (D-491): `scripts/dev/test.sh <lane> rust -p aurora-api` filtered to `tool_problems_signals` and the
  touched export tests; `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`;
  `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`, the OpenAPI check. Your own test
  Postgres through `test.sh`: never `:55432`, never the `aurora-dev` stack.

## Numbers
- D-472(g), D-527(b).
- C-1204.
- Migration `20261201000301`.

## Completion report
Built 2026-11-29 (lane `p6-fric-2`). **Migration `20261201000301_friction_signals.sql`**, as numbered.

### As built
- `domains/friction/signals.rs` (the job's logic and the two reads) and `aurora-db` `repo/friction_signals.rs` (SQL); the
  singleton wrapper and its timer are in `jobs.rs` (the jobs module is one file). Each replica looks every 10 minutes
  and sweeps once for each day that falls due (start-up included). A sweep counts the due days of the last 7 that have
  no rows; a day with no failures has none, so a later sweep counts it again, to the same result.
- A day is computed by plain statements (one per source, aggregated with `GROUP BY` in the database); only the
  replacement of the day's rows is a transaction (delete, then insert), so a row an earlier run left behind goes.
- **No batching by `app_id`**: `request_log` has no index on `ts` alone, so a batch per app would scan the day's
  partition once per app. One statement reads it once.
- **One rule each, shared with P6-FRIC-1A**: the policy list (`evidence::POLICY` and `POLICY_REQUEST_CODES`, bound into
  the SQL, and the same constants flag a report's evidence), `tool_failed`, and the maintainer
  (`target::maintainer_of`). The signal's `coalesce(error_code, 'http_<status>')` is written in SQL. The fingerprint
  prefix is `fingerprint::prefix`, with its SQL twin `route_prefix!` over `friction_fingerprints` (the link tests
  compare the two).
- **How the active version is found**: a stored snapshot is active from its `activated_at` to the next one's. The
  snapshots whose interval overlaps the day give `(app, package, version, digest, publisher)` windows, and each call
  takes the window its `ts` is in. With none, the version most of the day's reports on the app name, else empty. The
  maintainer comes from the installed package row of that version (else the report's).
- **Export line**: `failed calls (7 days): <n>, recovered <n>, unrecovered <n>` (replaces the wording of the empty
  P6-FRIC-1B slot, which never printed).

### The query plan (the request log's statement, a day at a month boundary)
`EXPLAIN` from `a_day_at_a_partition_boundary_reads_its_own_day_only` (tiny tables, so costs mean nothing):
`CTE failed -> Seq Scan on request_log_p202603` (the other partitions are pruned by the `ts` bounds); the later
successes come by `Index Scan using request_log_p202603_turn_id_idx` for the turns that had a failure; then a
`GroupAggregate`. The test asserts that neither the next month's partition nor the default one is in the plan. It was
**not measured on a large partition**.

### C-1204, amended in place
- `agents` and `organizations` of the route are **the largest single day's** distinct count in the window, "peak agents
  in one day" (asked; the coordinator chose this on 2026-11-29): daily distinct counts can't be added.
- Also written down: a call outside a turn is neither recovered nor unrecovered; excluded calls are no success either;
  `tool_failed`; rows live `tool_problems.report_retention_days`; the window's bounds; the organization's copy and page
  never have the failed calls.

### Known limits
- A row's target is the **catalogue tool** a request was logged under, as C-1204 says. A report that names an
  `operations.json` operation whose id differs from its tool is not linked, and that issue shows no failed calls. All 89
  built-in operations have the tool's id; an addon's may not. (The golden test therefore logs its requests under the
  issue's own operation name.)
- A turn that passes midnight is judged on each day's part: a failure before it that succeeds after it is unrecovered.
- Activating a stored snapshot again moves its `activated_at`, so after a rollback an earlier day can take another
  snapshot's version (or none).
- The platform tools' version is the release running when the day is counted.

### Files
Migration; `aurora-db` `repo/{friction_signals.rs,mod.rs}`, `spec_schema.json`; `aurora-core` `limits.rs`
(`FRICTION_FAILED_OPERATIONS_MAX`); `aurora-api` `domains/friction/{signals,dto,evidence,export,export_load,fingerprint,
mod,routes,target,visibility}.rs`, `jobs.rs`; tests `it/{tool_problems_signals.rs (new),tool_problems_export.rs,
permission_matrix.rs,main.rs}`, `fixtures/tool_problems/instance_merged.txt` (one line added; the organization's golden
file is unchanged); `web/openapi.json`, `schema.d.ts`; docs `02`, `03`, `05`, `API_CONTRACTS` (C-1203, C-1204).

### Tests and checks
- **Fail first** (stubs, migration in place): the 9 tests of `tool_problems_signals` and the export golden test, **10
  of 10 failed** on assertions (no rows; the route parsed as `{id}`; `failed_calls` null; no export line).
- After: `test.sh … -p aurora-api -E 'test(/tool_problem/) | test(/domains::friction/) |
  test(permission_matrix_routes_by_principal) | test(openapi_matches_checked_in)'`: 74 run, 73 passed. The one failure
  was the new version test's own setup (it filed a report after rewriting activation times, `target_unknown`); with the
  filing moved first, `-E 'test(/tool_problems_signals/)'`: **9 passed**.
- `-p aurora-db -E 'test(/schema_matches_spec/) | test(/gateway_role|grants/)'`: 6 passed.
- `web vitest` audit-actions, arbitrary-values, ui-text, labels: 25 passed. `openapi.json` by `UPDATE_OPENAPI=1`,
  `schema.d.ts` by `pnpm gen:api`.
- `cargo clippy -p aurora-core -p aurora-db -p aurora-api --all-targets -- -D warnings`: clean (3 manifest warnings
  that were there). `cargo fmt --all --check`, `python3 scripts/extract-schema.py --check` and
  `bash scripts/guards/run-all.sh`: pass.
- No whole-crate or whole-suite run; the full pipeline is left to CI.
