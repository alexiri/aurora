# P6-WARM-1: measure how long an agent's computer takes to start (2026-12-26)

Part 1 of `P6-WARMPOOL.md` (D-379, D-608). Contract **C-1288**, migration **`20261201000322_sandbox_starts.sql`**.
Rust (`aurora-db`, `aurora-api`) and a small web part. Runs beside P6-WARM-3; P6-WARM-2 builds on it.

## Why

Nothing keeps start times: `sandboxes.start_log` is reset by the next boot. Whether pre-created homes or a generic pool are
worth building is decided from these numbers (D-379 (4)).

## Change

1. **Table `sandbox_starts`**, one row per boot (columns in C-1288). No foreign key to `sandboxes` or `agents`: a deleted
   agent's starts still count. `runner_id` references `runners` (cascade).
   - Inserted by `sandboxes::begin_boot` (`crates/aurora-db/src/repo/sandboxes.rs`), in its transaction. `first_boot` =
     no home on record before this boot (`home_backend IS NULL`).
   - `phases` is an object phase → first time seen (RFC 3339, database clock). A key is written once: a repeated phase
     changes nothing. The writers are the places that move `start_phase`: `apply_status` (`starting`/`held` and `running`),
     `hold_channel` (`booting`) and `hosted::record_harness` (`ready`). Do not derive it from `start_log`, which drops
     entries.
   - `outcome`: `ready` at the first `ready` of the boot, with `finished_at`; `failed` where a start failure is recorded for
     this boot (`apply_status` `failed`, `fail_attempt*`), with `failure_code`; `stopped` when the boot ends before `ready`
     for any other reason (`end_boot`). Set once; a later report never changes it. Fenced on `boot_id`.
   - Pruned after 30 days, where `sandbox_start_failures` is pruned.
2. **Metrics**, recorded after the commit and only by the statement that set the outcome (so once per boot):
   `aurora_sandbox_start_seconds{backend, first_boot}` (claim to `ready`), `aurora_sandbox_start_phase_seconds{backend, phase}`
   (a phase lasts until the next one seen) and `aurora_sandbox_starts_total{backend, outcome}`. No ids in labels. Check how the
   exporter is set up: if histograms have no buckets that suit 1–300 s, set them for these two.
3. **`GET /v1/admin/runners/{id}/start-times`** (instance administrators, as `…/start-failures`), C-1288. Percentiles come from the
   table (`percentile_cont`), never from the metric.
4. **Web, Admin › Runners** (`web/src/components/admin/runners-view.tsx`): each runner's card gets one line, for example
   "Starts, last 24 hours: 41. Half were ready in 18 s, 95% in 52 s." and a **Start times** button that opens a table:
   phase (in words, as the Computer tab names them), median, 95th percentile; two rows more for first starts and later
   starts. With no starts: "No starts in the last 24 hours." With fewer than 5 the line says how many and gives the
   median only. Shared primitives and tokens only, both themes, no page scroll at 390 px.

## Tests (through the real paths, no hand-inserted `sandbox_starts` rows)

- A boot through the runner plane (claim, status reports, channel, harness) gives one row with every phase once and in order,
  `outcome = ready`; a repeated phase and a repeated `ready` change nothing.
- A failed start is `failed` with its code; a boot stopped before `ready` is `stopped`; a late report of an older boot
  changes neither its finished row nor the new boot's.
- `first_boot` is true for a new agent, false for its second boot, true again after its home was removed.
- The route: numbers for known times, the runner's own rows only, 24-hour window, no starts, 403/404 as the sibling route.
  Only for this test may the times of rows made by real boots be moved with an `UPDATE`.
- Pruning. Route inventory, permission matrix. vitest for the line's three forms and the table.

## Docs (same commit, as built)

`03` (table; `extract-schema.py --check`), `05` (route), `15` (metrics and what they are for), `14` (Runners page),
`02` if a constant is added, C-1288's "planned" removed, OpenAPI and `schema.d.ts`.

## Not in this task

Nothing that starts or stops a computer. No per-agent or per-organization view. `warm` in C-1288 is P6-WARM-2's.

## Gates

`scripts/dev/test.sh p6-warm-1 rust -p aurora-api <filters>` and `-p aurora-db <filters>` for what you touched (runner plane,
start failures, readiness, runners admin, route inventory, permission matrix); `… web vitest` for every test file that
renders the runners page; clippy, tsc and eslint through `scripts/dev/heavy.sh`; `cargo fmt --all --check`;
`bash scripts/guards/run-all.sh`; `extract-schema.py --check`.
