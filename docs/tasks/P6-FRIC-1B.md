# P6-FRIC-1B: Tool problems — triage like Sentry (resolve, ignore, regressions, bulk, Undo), merge, split, delete, the history, and the Copy feedback text with both export routes (phase 6, P6-FRICTION, D-525, D-526, D-527, C-1199..C-1203, SEC-181)

## Why
The owner wants the tool-problem dashboards to work like Sentry's issue list (D-526): issues are resolved, ignored and
reopened, one at a time or in bulk, and a problem that comes back shows up again. Each dashboard (the instance's and
each organization's) triages for itself, so one organization's Ignore never hides a problem from the others. The owner
also wants **Copy feedback** (D-525): one issue as plain text a coding agent can fix the tool from, given only a short
prompt. That text feeds agent-written words to an agent with write access to a repository, so it must say whose words
they are and withhold what could be a way around a refusal.

P6-FRIC-1A built the reports, the issues, the state and event tables and the read routes. This brief writes the
states and the history, adds the instance admins' actions, and builds the text and the export routes.

Read first:
- `P6-FRICTION.md` §Triage, §Dashboard (the actions), §Copy feedback (all of it), §Security 6–8;
- `API_CONTRACTS` **C-1199..C-1203** (all of them), C-1195 (merge's effect on counters), C-1196 (visibility, which the
  export and history reuse);
- `03` the `friction_*` tables as P6-FRIC-1A landed them; `04` the Tool problems rows (matrix, audit);
- `05 §Tool problems`, `05 §Background jobs` (the ignore-expiry row);
- `17` SEC-181 (4) and (5) and the residual risk; `18 §Tool problems` › Triage, Copy feedback;
- `24 §3.2` (the skill and agent files of a package), `22-addon-repos.md` (the addon source's `homepage` and manifest
  URL).

## Scope

### 0. First: an organization's view must not show another's target (from P6-FRIC-1A's security review, SEC-181 (2))
As P6-FRIC-1A built it, an organization's list and issue page return the **issue-wide** `title`, `automatic_title` and
`description`, and its `q` searches `coalesce(title, automatic_title)` (`repo::friction::matching_sql`,
`domains::friction::visibility`). That is safe only while an issue has one fingerprint: every reporter named the same
target. Your merge and edits end that: the destination's automatic title may name a target (another organization's app
operation, upload or library skill) that a viewing organization never reported, and an admin's title or description
may quote one. Before merge, split or edit lands, decide what an organization is shown and searches for such an issue
(for example a title built from a target its own reports name), apply it to the list, the issue page, `q`, the history
and the export, and test it with a merged issue whose two targets come from two organizations. `targets`,
`targets_detail`, `q` on targets and `merged_from` already follow the rule (`FP_VISIBLE`). Split's new issue and its
title are the same question. If the contract has to change, ask.

### 1. State and automatic returns (C-1199)
- `services/aurora-api/src/domains/friction/triage.rs`: one function that applies an action to one issue's state in one
  dashboard (`org_id` null or an organization), inside a transaction, writing the state row (`version + 1`) and an
  event with `before` and `after`. A missing row is `unresolved` with New.
- **Regression**, decided in P6-FRIC-1A's filing transaction (add the call there): for each dashboard whose state is
  `resolved` and that counts this report (the instance always; an organization only its own agents' reports), apply
  the C-1199 rule for `now`, `next_version` and `version` (semver for packages and Aurora; pin order for a library), and
  return it to `unresolved` with `regressed` and a `regressed` event (`by: null`). A report on an older version only
  counts.
- **Ignore until N more agents**: at filing, when the report's agent is a new reporter of the issue in that dashboard's
  scope, compare the scope's distinct agents with `agents_seen + agents`; when reached, `unresolved` with
  `back_from_ignore` and an event.
- **Ignore for a time**: the `friction_ignore_expiry` job (every 10 minutes, singleton, `05 §Background jobs`) returns
  states past `ignore_ends_at`.
- Badges: `new` clears on any status change or Mark reviewed; `regressed` and `back_from_ignore` clear on the next
  status change or Mark reviewed.
- The list and issue reads of P6-FRIC-1A now read real states (they already join the table).

### 2. Triage routes, bulk and Undo (C-1200)
- `POST /v1/admin/tool-problems/triage` and `POST /v1/orgs/{org}/tool-problems/triage`: validate the body (1..100 ids,
  the action's own fields, the note: one line after the sanitizer, ≤ 300; `version` semver or a 40-hex commit by the
  issue's target), then one transaction **per issue**, results per issue, one `action_id` for all. The organization
  route resolves its scope from the path and can write only `org_id = {org}` rows; an issue it may not see is
  `not_found` in the results.
- Undo routes: by `action_id` and the same dashboard; each issue restored to its event's `before` only while the state's
  `version` is the one the action wrote; `changed` otherwise; `undo_expired` after `FRICTION_UNDO_WINDOW`.
- Best-effort audit `tool_problem.<action>` per issue (`{ issue, action_id, scope, how? }`, never the note).

### 3. Instance admins' actions (C-1201)
- `PATCH /v1/admin/tool-problems/{id}` (title, description; `title: null` restores the automatic one).
- `POST /v1/admin/tool-problems/merge`: in one transaction move reports, reporter rows (summing on conflict),
  fingerprints and counters into `into`; set `merged_into` on each source; re-point aliases of a source; keep `into`'s
  states; for an organization with a source state and no `into` state, copy the source's; events `merged_from` /
  `merged_into` on both sides. Lock the rows in id order so two merges cannot deadlock.
- `POST …/{id}/split`: a new issue with no fingerprint, the selected reports moved with their reporter figures,
  `unresolved` and New, a `split` event on both.
- `POST …/delete` (`confirm_count`) and `DELETE …/{id}`: everything goes (FK cascades); critical audit
  `tool_problem.delete`.
- Organization routes have none of these: the org router exposes no such path (a request is 404/405), and the triage
  body has no merge or delete action.

### 4. History (C-1202)
Fill `ToolProblemIssue.history` (newest first, at most 100, `history_more`). Each dashboard sees its own status events
with their notes and the instance-level events (merge, split; later known issue) without notes. Use C-1196's
visibility function for the scope.

### 5. Copy feedback (C-1203)
- `services/aurora-api/src/domains/friction/export.rs`: `build(input) -> String`, a **pure** function over loaded rows
  (no database, no clock), so golden files pin it. A loader assembles the input under C-1196's visibility for the
  caller's dashboard.
- Sections 1–5 exactly as C-1203: the fixed preamble; the issue; one Affected block per target (from the issue's
  fingerprints and its reports' targets); occurrences (an organization's copy: its own figures and the global line);
  the reports, grouped (category, outcome, tried, happened, workaround compared lower-cased with white space
  collapsed), ordered, limited by `FRICTION_EXPORT_MAX_REPORTS` and `FRICTION_EXPORT_MAX_CHARS` without ever cutting a
  group, each field on one line indented two spaces after its key, flagged groups marked and their workaround withheld,
  and the closing `not included` line whose parts add up.
- **Affected details**: for an app operation, the method, path template and description from the active snapshot's
  catalogue (never a requested path), and other operations named in the evidence summaries; `documented in:` the app's
  skill and agent files that contain the operation id; `maintained by:` per C-1203 (addon: the source's `homepage`, else
  the repository derived from its manifest URL, D-527(g); library: url, directory, commit; built-in: Aurora's repository
  and `plugins/builtin/<dir>`). Add `repository` to the workspace `Cargo.toml` `[workspace.package]` and read it as
  `AURORA_SOURCE_URL` at build time (an environment override wins). Strip user info, query and fragment from every URL.
- Routes `GET /v1/admin/tool-problems/{id}/export` and `GET /v1/orgs/{org}/tool-problems/{id}/export` with the headers,
  rate class `export`, best-effort audit `tool_problem.export`.
- Section 4's failed-call line is left out until P6-FRIC-2 adds it (keep a slot in the input struct, `None`).

### 6. Docs as built
Make the `05 §Tool problems` rows you built normal catalogue rows; amend C-1199..C-1203 in place under "As built" where
the build differs.

## Not in this brief
The failed-call counts (P6-FRIC-2), the pages (P6-FRIC-3), known issues (P6-FRIC-4), model matching (Part 4).

## Tests that fail first
Write each test before the code and see it fail. `18 §Tool problems` › **Triage** and **Copy feedback** in
`services/aurora-api/tests/it/tool_problems_triage.rs` and `…/tool_problems_export.rs`, golden files in
`services/aurora-api/tests/fixtures/tool_problems/`. The §Deliverables acceptance of `P6-FRICTION.md`:
- **Triage:** a report joins a resolved or ignored issue instead of opening another; a regression for each way of
  resolving (now, next version, in version; package, Aurora and library) and none from an older version; each ignore
  condition, counted per dashboard; an organization's triage changes nothing in the instance's or another organization's
  view, and it cannot call the instance admins' actions; merge, split and delete as C-1201 states; bulk at 100 and 101;
  Undo (restores, `changed`, `undo_expired`, another dashboard's action 404).
- **Copy feedback:**
  - a golden-file test of the whole text for a merged issue with two targets and two versions (and one for an
    organization's copy of it);
  - the error signals are still there after the request-log rows are deleted;
  - an instance admin's text has nothing from an organization that does not share, and an organization's text has
    nothing from another;
  - report text that imitates a heading (`== Issue ==`) or the preamble stays inside its indented field, and a flagged
    report's workaround is absent;
  - the `not included` counts add up when each limit applies;
  - no organization, workspace, agent or person name, and no id or link of a report, in any golden file.
- **The trial.** Seed a problem in a built-in app skill in a scratch checkout (for example a wrong parameter name in
  an Indico skill), file a few reports against it through the tool in a test instance, copy the text from the export
  route, and give a fresh coding agent (a new Sonnet subagent with no other context) only that text, "Fix this" and the
  scratch checkout. Record in the completion report whether it found the right file and fixed the problem, and what
  in the text it used. Do not commit the seeded problem.

## Tests move with the change
- Every test, fixture or snapshot that sees `ToolProblemIssue`, the OpenAPI document, `schema.d.ts`, the audit list or
  the permission matrix is updated in the same commit; grep the IT JSON pins (`rg -n '"history"|"status"'
  services/aurora-api/tests/it/tool_problems_*`).
- Never skip, loosen or delete a test.

## Security review (before merge)
Security review with an Opus reviewer before merge, against SEC-181 (4) and (5) and the residual risk. The checklist:
- The organization triage path can write only its own state row, and no organization path reaches merge, split,
  delete or edit.
- Automatic returns count only the dashboard's own scope.
- The export uses C-1196's visibility, never its own filter; no name, id or link leaks; the preamble is fixed text.
- Report text cannot leave its indented field: no newline survives, and a heading or the preamble inside a field is
  just text after a key.
- A flagged report's workaround never appears in the export.
- Notes never reach the export or another dashboard.
- Undo cannot overwrite a newer change or another dashboard's state.

## Placement
- **Second**, size **M–L**. One Sonnet lane (`rust-developer`).
- **Depends on**: P6-FRIC-1A merged.
- **Owns**: `services/aurora-api/src/domains/friction/{triage,export,history}.rs` and the route additions; the
  regression and ignore hooks in P6-FRIC-1A's filing function; the expiry job; the workspace `Cargo.toml`
  `repository` line; golden files; OpenAPI and `schema.d.ts` (regenerated); the SEC-181 row of
  `docs/tests/security-coverage.md` (updated).
- P6-FRIC-2 and P6-FRIC-3 start after it merges (they can run side by side: disjoint files).
- **Lane gates** (D-491): `scripts/dev/test.sh <lane> rust -p aurora-api` filtered to the tool-problem tests and the
  touched ones; `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`;
  `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`, the OpenAPI check. CI is the full gate.
  Your own test Postgres through `test.sh`: never `:55432`, never the `aurora-dev` stack.

## Numbers
- D-525, D-526, D-527.
- C-1199..C-1203.
- SEC-181 (4), (5).
- No migration (the tables are P6-FRIC-1A's).

## Completion report
Lane `p6-fric-1b`.

**Item 0, what an organization is shown.** An organization's title and automatic title are built from the oldest of its
own stored reports, and the row's target kind, category and signal come from that report. With none left, the issue's
are used only if every reporter named the same target (the routes name one target and nothing was merged in); else the
title is "A problem your agents reported (TP-n)". **An organization never sees the administrators' title or
description** (`description` is null), because either may quote another organization's target. The same rule covers the
list, page, `q`, `kind`, `app`, history and copy (`repo::friction::{one_target, view_targets, matching_sql}`). Targets
now come from the routes **and** the reports, because a split issue has no route. No wire shape changed; the rule is
under "As built (P6-FRIC-1B)" in `API_CONTRACTS`.

**Lock order.** Whoever changes an issue (filing, a repeat included, triage, Undo, expiry, merge, split, delete) locks
its `friction_issues` row first, and several rows in id order; state, report and reporter rows come after. A filing
takes its agent's advisory lock before that, and no admin action takes one. Merge is one transaction: lock all, copy the
organization states `into` lacks, move reports, reporters (summed), routes and aliases, empty each source, recompute the
counters, move the "N more agents" marks, write the events. A filing that locks a row and finds it merged or deleted
rolls back and routes again (up to 5 times).

**Library version order.** `next_version`: the report's pin (`version_at`) is later than the resolve. `version`: the
report's commit is the named one, or its first record is at or after the named commit's first record. A first record
is the earliest `skill_library_heads.created_at` or report of the commit. It is not `seen_at`, which moves when a head
is seen again (C-1199 amended under "As built"). The heads table keeps 20 per library, so an older commit with no report
left has no record.

**Files.** New: `crates/aurora-db/src/repo/friction_triage.rs`;
`services/aurora-api/src/domains/friction/{triage,manage,history,export,export_load}.rs`;
`tests/it/tool_problems_{triage,export}.rs`; golden files
`services/aurora-api/tests/fixtures/tool_problems/{instance_merged,organization_merged}.txt`. Changed:
`repo/friction.rs`; `friction/{dto,issue,routes,visibility,mod}.rs`; `jobs.rs` (`friction_ignore_expiry`, every
10 minutes, singleton); `http/apilimit.rs` (class `export`); `aurora-core/audit.rs` (`tool_problem.delete` critical);
workspace and API `Cargo.toml` (`repository`; `AURORA_SOURCE_URL` overrides it at build time); `limits-gaps.allow`; the
OpenAPI document and `schema.d.ts`; the web audit labels and action list; the permission matrix; `05`,
`API_CONTRACTS`, `tests/security-coverage.md`. No migration.

**Trial (Copy feedback).** In a scratch export of HEAD I seeded `indico-category-events/SKILL.md` to give
`list_category_events` the date arguments `start`/`end` instead of `from`/`to`. A temporary, uncommitted test installed
that package (marked built-in) in a test instance. Three agents filed through `friction_report` (two on the skill, one
on the operation), the two issues were merged, and the export route gave 2.5 KB of text. A new Sonnet subagent got only
that text, "Fix this" and the scratch checkout, told to stay inside it. **It was right**: it changed only that file,
back to `from`/`to` in the example and the bullet. It used the target names, the package directory and `documented in:`
to find the file, report 2's pointer to the operation's own parameter list to find the cause, and checked the names in
`operations.json` itself. It did not use the `jq` workaround. It said that the version was not bumped, and that without
a bump installed copies may not pick up the fix. One gap in the text: an app skill's block has no `documented in:` line
for its own file (C-1203 gives it to operations only). Here the operation's block covered it.

**Fail first.** All 17 tests of the two new files failed on the unchanged code (the triage, edit, merge and export
routes answered 404; the expiry job was a stub added so the tests would compile). Later,
`a_target_with_two_maintainers_has_two_blocks_with_their_own_versions` failed against my own loader (both blocks showed
the first one's versions) and passes with the fix. The pure unit tests in `export.rs`, `triage.rs` and `export_load.rs`
were written with their code and were not run failing.

**Changed existing tests.** `tool_problems_read`: `history` is now the first sighting and `can` is true where the action
exists. `library_skill` moved to `tool_problems_common` (it now takes a `pin` helper), and the test package's skill
names `search_things`.

**Tests run** (through `scripts/dev/test.sh`): `aurora-api` filtered to
`tool_problems|friction|permission_matrix|route_inventory|audit_atomic|openapi|apilimit|jobs`, 90/90 (the new tests,
every 1A tool-problem test and the new pure unit tests among them); `aurora-core` and `aurora-db` filtered to
`audit|friction|migrat|schema|limits|sql`, 3/3 and 26/26; web vitest (audit-actions, arbitrary-values, ui-text, labels,
routes) 32/32; `tsc --noEmit`; clippy `-D warnings` on `aurora-api`, `aurora-db` and `aurora-core`;
`cargo fmt --all --check`; `extract-schema.py --check`; `guards/run-all.sh` (with one new, justified
`integration-names.allow` entry for the manifest-URL to repository mapping of D-527(g)). No shell script changed. No
Playwright (no page). The full pipeline is left to CI.

**Security notes** (SEC-181 (4), (5), the checklist):
- Own state only, no instance action for organizations:
  `an_organizations_triage_changes_no_other_dashboard_and_has_none_of_the_instances_actions` (also checks that no state
  row has another `org_id`), and the permission matrix. The organization router has only triage, Undo and export.
- Automatic returns in the dashboard's scope: `each_ignore_condition_returns_counted_per_dashboard`. An organization's
  `next_version` compares with its own reports' versions only. A library's commit order is instance-wide.
- The export reads through `visibility::{issue, export_reports}` (`READABLE`); its structured loads bind `IN_VIEW`:
  `each_copy_holds_only_the_text_its_dashboard_may_read` and both golden files (no id or name).
- Text stays in its field; flagged workarounds: `report_text_stays_in_its_field_and_a_flagged_workaround_is_withheld`
  and `export::tests`. A flagged report's workaround is also withheld from other groups that gave the same words. Only
  readable reports are compared, so a flagged report an instance admin may not read withholds nothing.
- Notes: never in the export, an audit row or another dashboard
  (`each_dashboards_history_holds_its_own_status_events_and_notes`, the Undo test).
- Undo: `undo_restores_what_the_action_found_only_where_nothing_changed_since` (version check under the issue's lock;
  `changed`, 409, 404 for another dashboard).
- Residual: an organization with no report left on a merged issue still sees the issue's category and target kind
  (both fixed enums).

**Security review of `bf0303aa`** (Opus: no MUST), one commit each, each test seen failing first:
- An organization's history gave the other issue's `TP-n` even for an issue it gets 404 on. It now gets one only when
  that issue is live and has a reporter of its own (`an_organizations_history_names_only_issues_it_can_see`).
- The owner accepted that an organization sees the name of the instance admin who merged or split (2026-11-29;
  SEC-181, D-527(n)). `by.id` is now null on organization dashboards, for every entry
  (`each_dashboards_history_holds_its_own_status_events_and_notes`; C-1202 amended).
- `public_url` returned text it couldn't parse unchanged. It now returns nothing; an addon whose home page is no web
  address is named by its manifest's repository in the copy and has no link on the page
  (`text_that_is_not_a_web_address_is_not_shown_at_all`, `a_known_issue_target_is_described_by_where_it_is_maintained`).
- Gate after the fixes: the same `aurora-api` filter, 92/92; clippy on `aurora-api` and `aurora-db`; `fmt --check`;
  `extract-schema.py --check`; `guards/run-all.sh`; the OpenAPI document and `schema.d.ts` regenerated, `tsc --noEmit`.
