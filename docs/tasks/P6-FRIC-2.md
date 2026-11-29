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
(lane: the migration number as placed; the job's query plan on a month partition; how the active version is found;
anything in C-1204 that differs as built, amended in place.)
