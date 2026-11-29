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
(lane: the transaction and lock order of merge; how the library version order is read; the golden files' names; the
trial's result — what the coding agent was given, what it changed, whether it was right; the test names proving
SEC-181 (4) and (5); anything in C-1199..C-1203 that differs as built, amended in place.)
