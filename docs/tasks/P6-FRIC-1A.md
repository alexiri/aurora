# P6-FRIC-1A: Tool problems — reporting: the `friction_report` tool, the tables, the fingerprint, who sees what, the read routes, settings and retention (phase 6, P6-FRICTION, D-472, D-525, D-527, C-1193..C-1198, SEC-181)

## Why
The owner wants agents to report the tools they struggle with, aggregated so that one problem with 10 000 reports is one
issue with 10 000 +1s (`docs/tasks/P6-FRICTION.md`). The workaround in a report is the useful part: it is close to a
ready-made fix. This brief builds everything that collects and reads reports. P6-FRIC-1B adds triage and Copy
feedback on top; P6-FRIC-3 draws the pages.

P6-FRIC-1 is split in two (D-527(a)): one lane for all of it would own six tables, a platform tool, about twenty routes,
a text builder, a timer job and bulk actions with Undo. Each half is a lane of its own size with its own security
review.

Read first:
- `P6-FRICTION.md` Part 1 (all of it) and §Security;
- `API_CONTRACTS` **C-1193..C-1198** (all of them), the section's limits paragraph, and C-1199's first paragraph (the
  state table you create but do not write);
- `24 §10c` (the tool's exact description, the family line, the instruction paragraph), `24 §5.4`, `24 §10b`;
- `12 §Platform tools` (*Path*, *Tool registry*, the Feedback row of the catalogue);
- `03 §Planned changes` › *Tool problems*; `04` the Tool problems rows of the matrix and the audit table;
- `05 §Tool problems`, `05 §Background jobs` (the tool-problem retention row);
- `10 §Tool problems`, `10 §Agent instructions` › *Reporting tool problems*; `15` the `tool_problems` section;
- `17` SEC-181 (1) and (2); `18 §Tool problems` › Filing, Grouping, Visibility, Retention.

## Scope

### 1. Migration and `03`
- `crates/aurora-db/migrations/20261201000300_tool_problems.sql`: `friction_issues` (with `merged_into`, which
  P6-FRIC-1B writes; **not** the known-issue columns, which are P6-FRIC-4's), `friction_fingerprints`,
  `friction_reports`, `friction_issue_reporters`, `friction_issue_states`, `friction_issue_events` and
  `platform_tool_calls`, exactly as `03 §Planned changes` lists them. If `000300` is taken when you start, take the next
  free number and say so in your report.
- Move those rows into new level-3 sections of `03` in the same commit (the extractor checks them), leaving in
  §Planned changes only `friction_signals` and the known-issue columns.
- Regenerate `crates/aurora-db/tests/fixtures/spec_schema.json` (`python3 scripts/extract-schema.py`).
- Repositories under `crates/aurora-db/src/repo/friction.rs` (one module; `platform_tool_calls` may sit in
  `repo/tool_calls.rs`).

### 2. `platform_tool_calls` (C-1194)
In `services/aurora-api/src/domains/tools/registry.rs` `call`, after the result is known, insert one row (ids, tool,
`ok`, the error code, latency). Best effort: log and count a failed insert (`aurora_tool_call_log_dropped_total`), never
fail the call, never put arguments or result text in the row. Local `process_*` tools run in the supervisor and are not
recorded.

### 3. The tool (C-1193)
New module `services/aurora-api/src/domains/tools/feedback.rs` (registered in `builtin.rs`), family `feedback`,
exposure `on_demand`, `enabled` reads `tool_problems.enabled` live. Not added to `WRITE_TOOLS` (eval turns may
report). The description and argument texts are `24 §10c`'s, pinned by a snapshot test. The logic lives in a new domain
`services/aurora-api/src/domains/friction/`:
- `target::resolve(ctx, target) -> Result<ResolvedTarget, TargetUnknown>`: the grammar and order of C-1193; resolve
  against the agent's home app list, the active snapshot, its catalogue and its effective skills (call the existing
  functions: the home sync's app list, `app_skills::merge`, the catalogue builder; never re-implement them). Every
  refusal returns the one fixed `target_unknown` message.
- `evidence::collect(turn, resolved)`: the request-log and platform-tool-call ids of this turn (C-1193), the flags, and
  the summary. The request log is partitioned by month; query by `turn_id` and a `ts` bound from the turn's start.
- `fingerprint::of(...)`, `issue::file(...)`: one transaction that inserts or bumps the report (the unique daily key;
  `ON CONFLICT` adds to `repeats` and answers `already_reported`), checks the daily cap, routes the fingerprint (insert
  issue and fingerprint; on a unique violation from a concurrent filing re-read and join), updates the counters and the
  reporter row. Sanitize with the existing one-line sanitizer and the secret-pattern redaction (find the ones the
  transcript summary and memory use; reuse, do not copy).
- Maintainer and version per D-527(e): read the active package (`plugin_packages.source`, `source_id`, `publisher`,
  `version`), the library skill's columns, and `env!("CARGO_PKG_VERSION")` for Aurora.
- The result shape; omit `known_issue` (P6-FRIC-4 adds it).

### 4. The instruction paragraph and the family line
In `services/aurora-supervisor` (the instruction renderer), a fragment after *platform tools*, rendered whenever the
catalogue has `friction_report` (both modes), with `24 §10c`'s exact text; the family line comes from the registry's
family data like every family. Snapshot tests pin both. Agent-facing text cites no document, section or id (D-483).

### 5. The linter reservation (D-527(c))
`crates/aurora-registry`: the app ids `aurora-agent`, `sandbox` and `skill` are refused with `app_id_reserved` beside
`aurora` (one list). A test per id. No built-in package changes.

### 6. Visibility and read routes (C-1196, C-1197)
- `domains::friction::visibility`: one function used by every read (list, issue, reports, and later the export and
  history). Instance view: every issue; text only where the report's organization shares now (D-527(f), the owner's "now only": no `shared` column is stored). Organization view: issues
  with a reporter row of the organization; its own reports; its own figures plus `global`.
- Routes: `GET /v1/admin/tool-problems`, `…/{id}`, `…/{id}/reports` (IA) and the three `/v1/orgs/{org}/tool-problems`
  routes (org owner/admin in their own right; an instance admin without a role there gets 404, the D-234 rule). Every
  query parameter of C-1197, `counts` per tab (status from `friction_issue_states`; no row = `unresolved` and New),
  `daily` (30 UTC days) and `trend` from `friction_reports`, the quiet rule. `ToolProblemIssue`'s `history` is `[]` and
  `can` reflects what exists (P6-FRIC-1B fills them).
- OpenAPI (`utoipa`) for every DTO and route; regenerate `web/openapi.json` and `web/src/lib/api/schema.d.ts`; make the
  `05 §Tool problems` rows you built normal catalogue rows (`| GET \`/v1/admin/tool-problems\` | IA | …`), as the
  docs-routes guard expects.

### 7. Settings, sharing, retention (C-1198)
- Register the instance settings section `tool_problems` (`enabled`, `report_retention_days`) in the settings framework
  (field registry with labels and help, defaults, the Helm lock, validation 7..365). Add the keys to the config
  reference if the settings guard asks (`scripts/guards/settings-chart.sh`, `helm-values-docs.sh`).
- `PATCH /v1/orgs/{org}` `settings.share_tool_problems` (org owner/admin), stored at
  `organizations.settings.tool_problems.share`, `Org.settings.share_tool_problems` (absent = true), critical audit
  `org.tool_problems_sharing.update` through `audit::commit_critical`.
- The retention job (`05 §Background jobs`): reports past the setting, `platform_tool_calls` past
  `retention.request_log_days`, in bounded batches, singleton.
- Add the `FRICTION_*` constants this brief reads to `crates/aurora-core/src/limits.rs` and their rows to `02 §Limits`;
  list constants only P6-FRIC-1B or P6-FRIC-4 read in `scripts/guards/limits-gaps.allow` (`unread`).

## Not in this brief
Triage writes, automatic returns, bulk, Undo, merge, split, delete, edits, the history, the Copy feedback text and the
export routes (P6-FRIC-1B); the failed-call job (P6-FRIC-2); any web code (P6-FRIC-3); known issues (P6-FRIC-4); model
matching (Part 4, not specified).

## Tests that fail first
Write each test before the code and see it fail. `18 §Tool problems` › **Filing**, **Grouping**, **Visibility**,
**Retention**, in `services/aurora-api/tests/it/tool_problems_report.rs` and `…/tool_problems_read.rs`, playing the
tool over the real runner plane (`POST /v1/runner/tool-calls` with a fake sandbox, as the existing tool tests do). In
particular:
- each refused target in SEC-181 (1)'s list returns byte-identical `target_unknown`;
- evidence never includes another turn's rows; flagged rows are flagged; the summary has no `path` or `host`;
- two concurrent filings of one fingerprint make one issue;
- an instance admin sees no text of an organization that doesn't share now (including one that shared at filing and
  turned it off later), and does see every report of an organization that shares now, including reports filed while
  it was off (D-527(f)); an organization never sees another's name or text;
- after deleting the request-log rows of a report, the issue's `signals` are unchanged;
- a conversation's deletion deletes its reports and leaves the counters;
- the registry records a `platform_tool_calls` row for a success and a failure, and a forced insert failure still
  returns the tool's result;
- the linter refuses the three reserved ids;
- supervisor snapshot: the paragraph rendered with `friction_report` in the catalogue, absent without it.

## Tests move with the change
- Every test, fixture or snapshot that sees a changed DTO (`Org.settings`), the OpenAPI document, `schema.d.ts`, the
  platform-tool catalogue (count of tools, family list), the instruction file snapshots, the permission matrix or the
  audit list is updated in the same commit. Grep the IT JSON pins (`rg -n '"settings"|"families"' services/aurora-api/tests`).
- Never skip, loosen or delete a test.

## Security review (before merge)
Security review with an Opus reviewer before merge, against SEC-181 (1) and (2). The checklist:
- `target::resolve` is the only resolver; every refusal is the same bytes; no lookup outside what the agent can use.
- Evidence is chosen by the server from this turn only; ids from the agent are impossible (the schema has none).
- Text is sanitized and redacted before the insert; nothing renders it as Markdown or HTML in any response.
- One visibility function serves every read; the sharing rule is "the organization shares now"; no route returns another
  organization's name, label or text to an organization.
- The tool result carries nothing written by another agent.
- `platform_tool_calls` holds no argument or result text.
- The sharing switch is critical-audited in its transaction.

## Placement
- **First of the five**, size **L**. One Sonnet lane (`rust-developer`).
- **Depends on**: this spec batch merged. D-472(l) placed Parts 1 and 2 right after P6-WARMPOOL Parts 1–2, which are
  not specified yet: the Orchestrator confirms with the owner that this lane may start first.
- **Owns**: migration `000300` and its `03` rows; `crates/aurora-db/src/repo/friction.rs` (and `tool_calls.rs`);
  `services/aurora-api/src/domains/friction/**` (new) and `domains/tools/{feedback.rs,builtin.rs,registry.rs}` (the
  call record only); the org settings key; the settings section registration; the retention job; the supervisor's
  instruction fragment; the `aurora-registry` reserved-id list; `limits.rs` (`FRICTION_*` only) and the `02` rows;
  OpenAPI and `schema.d.ts` (regenerated); `docs/tests/security-coverage.md` row for SEC-181 (status partial).
- Do not run beside another lane that edits `domains/tools/registry.rs` or the supervisor's instruction renderer.
- P6-FRIC-1B starts after it merges; P6-FRIC-3 after P6-FRIC-1B.
- **Lane gates** (D-491, owner 2026-11-27): `scripts/dev/test.sh <lane> rust -p aurora-api` filtered to the new and
  touched tests, `-p aurora-db` filtered, `-p aurora-registry` filtered, `-p aurora-supervisor` filtered to the
  instruction snapshots; `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`;
  `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`, the OpenAPI check. CI is the full gate.
  Use your own test Postgres through `test.sh`: never `:55432`, never the `aurora-dev` stack.

## Numbers
- D-472, D-525 (the evidence summary), D-527.
- C-1193..C-1198 (C-1199's table only).
- SEC-181 (1), (2).
- Migration `20261201000300`.

## Completion report
(lane: the migration number as placed; the sanitizer and redaction functions reused; how `resolve` reads each kind;
the request-log query and its partition bound; the test names proving SEC-181 (1) and (2); anything in
C-1193..C-1198 that differs as built, amended in place under "As built".)
