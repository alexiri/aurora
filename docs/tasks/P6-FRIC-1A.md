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
- Routes: `GET /v1/admin/tool-problems`, `…/{id}`, `…/{id}/reports` (IA (session)) and the three `/v1/orgs/{org}/tool-problems`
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
Lane `p6-fric-1a`.

**Migration**: `20261201000300_tool_problems.sql`, as placed. `03 §12` holds the seven tables; §Planned changes keeps
`friction_signals` and the known-issue columns.

**Files**: new `crates/aurora-db/src/repo/{friction,tool_calls}.rs`,
`services/aurora-api/src/domains/friction/{mod,target,evidence,fingerprint,issue,text,visibility,dto,routes}.rs`,
`domains/tools/feedback.rs`. Changed: `domains/tools/{registry,builtin,mod}.rs` (the call record, the
`instance_enabled` gate), `domains/hosted/home.rs` (family purpose; `granted_connections_pooled`),
`domains/tenancy/{dto,routes,service}.rs`, `repo/orgs.rs` (`lock`), `jobs.rs`, `app.rs` (router; `tool_problems.` in
the live-ops prefixes), `domains/timeline/computer.rs` (`redact_segment` visible), `aurora-config` (the section),
`aurora-core` (limits, the critical audit action), `aurora-registry` (reserved ids; public `app_folder::operation_tool`,
which is the `api.json` renderer's own matcher), `aurora-supervisor/instructions.rs`, the OpenAPI document and
`schema.d.ts`, the web audit label and action list, `movable-keys.txt`, `limits-gaps.allow`, `02`, `03`, `05`,
`API_CONTRACTS`, `tests/security-coverage.md`.

**Sanitizer and redaction reused**: `aurora_core::sanitize::one_line`, `sanitize::reason` (the transcript tool
summaries' masks) and `domains::timeline::computer::redact_segment` (the timeline's credential shapes). I found no
secret-pattern code in the memory domain.

**How `resolve` reads each kind**: `aurora/<tool>`: the catalogue now (`tools::catalogue`). `aurora-agent`, `sandbox`:
always. `skill/<name>`: `skills::service::effective`; a winner resolves only with `library_id`, otherwise
`app_skills::effective_of`. `<app>[/<op>]`: `granted_connections` (the home's list), then the active snapshot; an
operation through `app_folder::operation_tool` over the package's operations file and the catalogue.

**Evidence queries**: `request_log` by `ts >= turn start − 5 min` (prunes older monthly partitions), `turn_id`,
`agent_id`, `app_id`, `status >= 400` and the catalogue tool, newest 10. `platform_tool_calls` by `turn_id`, the same
bound, `agent_id`, `NOT ok`, newest 10. Turn start = `coalesce(started_at, dispatched_at, created_at)`.

**As built**: see `API_CONTRACTS` › P6-FRICTION, "As built (P6-FRIC-1A)".

**Security review** (Opus: no MUST). Both SHOULDs are fixed, each with a test seen failing first:
- A SCIM settings save wrote `organizations.settings` back without a lock and could turn sharing back on. It now locks
  the row first (`scim_settings_put::a_scim_save_never_undoes_a_settings_change_made_beside_it`; the barrier is
  Postgres reporting the lock wait).
- `app_skills::effective_of` held one pool connection while it took a second, and refused targets were not counted.
  It now holds none, and unknown targets are limited per agent
  (`filing_needs_no_second_connection_whatever_the_target`, `refused_targets_are_limited_per_agent`,
  `concurrent_probes_stay_within_the_allowance`). The limit is per API replica.

The notes: repeats stop counting at 20 per report (`repeats_stop_counting_at_the_daily_ceiling`); a malformed
`settings.tool_problems` shares nothing, in the SQL and the DTO (`a_malformed_sharing_setting_does_not_share`);
`visibility::list` now sorts, pages and counts **in SQL** (`repo::friction::{issue_page, status_counts}`;
`each_sort_orders_by_its_own_figure_and_pages_follow_it`, which passed before the move too and pins the order); the
organization view's title note is below and at the top of P6-FRIC-1B's brief.

**Found while testing, fixed here**:
- `app.rs` did not reload `tool_problems.*` live, so switching the setting off would have done nothing until a restart.
- The first resolver held a pool connection while `granted_connections` took another: six concurrent filings timed out.
- `PATCH /v1/orgs/{org}` rewrote `settings` whole without a row lock, so a concurrent PATCH could have turned sharing
  back on.

**Tests** (through `scripts/dev/test.sh`; the full pipeline is left to CI):
- Fail first: all 14 `tool_problems_report` tests (`unknown_tool`); 7 of 8 `tool_problems_read` (the eighth checks the
  setting's validation, whose config section was added just before); `the_ids_tool_problem_targets_use_are_reserved`;
  `the_reporting_paragraph_follows_the_catalogue`.
- Passing: aurora-api 177/177 (the new tests, tools, permission matrix, route inventory, OpenAPI, tenancy, settings,
  jobs, audit, home render inputs), then 64/64 after the last edits; aurora-db schema/migration filter 30/30;
  aurora-config 55/55; aurora-registry 44/44; aurora-core audit/limits 3/3; aurora-supervisor `instructions::` 21/21;
  web vitest (audit-actions, arbitrary-values, ui-text, labels, routes, admin-settings, settings-in-words) 46/46;
  `tsc --noEmit`; clippy `-D warnings` on the six touched crates; `cargo fmt --all --check`;
  `extract-schema.py --check`; `guards/run-all.sh`.

**Security notes** (for the review, SEC-181 (1), (2)):
- (1) `every_refused_target_gets_the_same_target_unknown_bytes`,
  `each_target_kind_resolves_and_records_its_maintainer_and_version`,
  `one_report_a_day_and_at_most_twenty_new_ones`,
  `evidence_is_only_this_turns_failures_flags_policy_ones_and_has_no_path_or_host`,
  `evidence_is_capped_at_ten_and_all_policy_rows_give_policy_refusal`; the schema refuses unknown keys, so an agent
  cannot send ids.
- (2) `the_schema_the_workaround_rule_and_sanitizing_and_redaction`,
  `instance_admins_read_text_only_where_the_organization_shares_now`,
  `an_organization_sees_its_own_issues_and_text_and_nothing_of_another`, the permission-matrix rows.
- Every read goes through `domains::friction::visibility`; the two SQL rules are `repo::friction::{IN_VIEW, READABLE}`.
  `READABLE` fails closed on a non-boolean share value, as `Org.settings.share_tool_problems` does.
- Redaction is pattern-based: a secret with no recognizable shape or name stays. A long identifier with a digit
  (24+ characters) is redacted too.
- For P6-FRIC-1B (also the first item of its brief): the organization view returns the issue-wide `title`,
  `automatic_title` and `description`, and its `q` searches the title. That holds only while an issue has one
  fingerprint. Once 1B adds merges and edits, they may name a target the viewing organization never reported, which
  an organization's view must not show. The target lists already hide such targets.
- The instance routes are session-only (the `InstanceAdmin` extractor, `05`'s definition of IA). C-1197 said "session
  or key"; the coordinator decided on session only (2026-11-29), and C-1197, `05` and this brief now say IA (session).
