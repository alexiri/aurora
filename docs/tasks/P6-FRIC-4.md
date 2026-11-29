# P6-FRIC-4: Tool problems — known issues back to agents: publish on the issue page, the render inputs, `tools.md`, `SKILL.md`, `api.json`, `aurora-agent describe` and `call` (phase 6, P6-FRICTION Part 3, D-472(f), D-527(j), C-1205, C-1206, SEC-181)

## Why
Once there are issues worth publishing, an instance admin can tell agents about a problem and its workaround where they
look, so they stop hitting it (`docs/tasks/P6-FRICTION.md` Part 3). The owner decided that only admin-written text
reaches agents (D-472(f)): an agent's workaround, published as it stands, would carry text written in one organization,
possibly shaped by what that agent read, into every other organization's agents. This is the one tool-problem path
into an agent's context, so it is security-sensitive.

Read first:
- `P6-FRICTION.md` Part 3 and §Security 3, 6;
- `API_CONTRACTS` **C-1205, C-1206** (all of them), C-1199 (the instance's resolve choices and version order), C-644
  (render inputs), C-1134/C-1135 (app skills), C-653/C-654 (`aurora-agent`, the descriptor);
- `24 §10c` › Known issues, `24 §5.2` (`tools.md`), `§5.3` (the provenance line), `§5.4` (`api.json`), `§7` (home sync),
  `§10a` (`describe`, `call`, exit codes), `§10b` (what releases idle sessions);
- `14 §Tool problems` › The issue page › Known issue;
- `17` SEC-181 (3); `18 §Tool problems` › Known issues.

## Scope

### 1. Migration and `03`
`crates/aurora-db/migrations/20261201000302_friction_known_issues.sql`: `friction_issues.known_issue_text`,
`known_issue_by` (FK users, set null), `known_issue_at`. Move the rows into `03`'s `friction_issues` section and
regenerate `spec_schema.json`. If `000302` is taken, take the next free number and say so.

### 2. Publishing (C-1205)
- `PUT /v1/admin/tool-problems/{id}/known-issue` `{ text }` and `DELETE …` (IA, **session only**): the one-line sanitizer
  and the secret-pattern redaction, then 1..400 characters; refused for an issue whose targets are only `aurora-agent`
  or `sandbox` (422 `known_issue_unsupported`); at most 5 published per app across its operations, the app and its
  skills (409 `known_issues_full`). Critical audit `tool_problem.known_issue_publish|unpublish` through
  `audit::commit_critical`; `known_issue_published` / `known_issue_removed` history events.
- `ToolProblemIssue` gains `known_issue_text` and `known_issue: { applies: boolean, hidden_reason?: "resolved" |
  "fixed_in", fixed_in?: string } | null`; `can.publish`.
- **Applies** (one function, `friction::known::applies(issue, instance_state, agent_version)`): the instance's status
  only (never an organization's); resolved `now` → never; resolved with a version → while the agent's active version is
  older than the fix (package or Aurora: semver; library: pin order); unresolved or ignored → always.
- The filing result (C-1193) gains `known_issue` when one applies to the filing agent.

### 3. Render inputs and home sync (C-1206)
- In the home sync's render-input builder (`services/aurora-api`, where `apps[]` and the `skills` part are built):
  `apps[].known_issues: [{ operation, text }]` (filtered by `applies` for this agent), each app or library skill entry's
  `known_issue`, and the top-level `platform_known_issues: [{ tool, text }]`.
- Generation bumps: a publish, unpublish, or a resolve/unresolve/regression of the instance state of an issue with a
  published text bumps the home-sync generation of every agent whose home lists the app (app, operation and app-skill
  targets), of every agent holding the library skill (library targets), or of every hosted agent (platform tools; batch
  it as the registry-snapshot bump does). Use the existing bump functions; add none of your own.

### 4. Rendering (pure functions)
- `crates/aurora-registry/src/app_folder.rs` `render`: takes `known_issues` and writes, in `tools.md`, the indented
  line under the operation's line and the `## Known issues (from this instance's administrators)` section after the
  header for app-level ones; in `api.json` the operation key `known_issue` (null when none) and the top-level
  `known_issues` (additive within `aurora.app-api/1`; check that the supervisor's reader ignores unknown keys, and if it
  does not, keep an older `aurora-agent` working by adding the keys only where its parser accepts them and say so).
- The app skill's rebuilt `SKILL.md`: after the provenance line (`app_folder.rs`), `> Known issue (from this instance's
  administrators): <text>` and a blank line. A library skill's projected `SKILL.md` (built in the API's skills part):
  the same line right after the frontmatter.
- The text is sanitized again at render and always carries its fixed label; nothing else from tool problems is ever an
  input of the renderer.

### 5. `aurora-agent` (`services/aurora-supervisor/src/agent_cli/`)
- The platform-tool descriptor served on the tools socket gains `known_issue: string | null` (from
  `platform_known_issues`); `describe` prints `Known issue (from this instance's administrators): <text>` after the
  summary for an app operation (from `api.json`) and a platform tool; `call` prints the same line on stderr after an
  upstream HTTP error (exit 1) or a tool error result on that operation or tool, and never after a success or a gateway
  refusal (exit 3: a refusal is policy, not a known problem). Bounded by `AGENT_CLI_PREVIEW_MAX` like the rest.
- No instruction file change: publishing must not release idle sessions (`24 §10b`); a test pins that the instruction
  file is byte-identical with and without known issues.

### 6. The issue page (web)
In P6-FRIC-3's issue page, the **Known issue** section of `14 §Tool problems` (Administration only, for the kinds C-1205
allows): the text or **Publish a known issue**, the `FormDialog` (one field, 400 characters with a counter, the help
sentence, the preview line exactly as agents see it), **Edit**, **Remove** (`ConfirmDialog`), "Agents see it" or the
hidden reason, the 5-per-app count. No control copies a report's text into the field. The list's "Has a known issue"
filter already exists (P6-FRIC-3).

## Not in this brief
Known issues for `aurora-agent` or the sandbox (D-527(j)); any text from reports to agents; model matching (Part 4).

## Tests that fail first
`18 §Tool problems` › **Known issues**:
- API (`services/aurora-api/tests/it/tool_problems_known.rs`): publish by a non-admin (403), with an API key (403,
  session only), for `aurora-agent`/`sandbox` (422), over 400 (422), the sixth for an app (409); the critical audit row;
  `applies` for each status and resolve choice (a version fix hides it from an agent on that version and later and keeps
  it for an older one; Ignore keeps it); the generation bumps reach exactly the agents concerned; the filing result's
  `known_issue`.
- Renderer (`crates/aurora-registry/tests/it/app_folder_render.rs`): golden `tools.md`, `SKILL.md` (app) and `api.json`
  with an operation and an app-level known issue; a text with a newline, backticks and a heading stays one labelled line.
- Skills part: a library skill's `SKILL.md` with the line after the frontmatter.
- Supervisor (`agent_cli` snapshot tests): `describe` for an operation and a platform tool with a known issue; `call`
  prints the line after an upstream 400 and a tool error, not after a success or a gateway refusal; the instruction
  file is unchanged.
- Web (`web/tests/tool-problems-known-issue.test.tsx` and the mocked e2e): publish, edit, remove, the counter, the
  preview line, the hidden reason, the 5-per-app message, not shown on an organization's page; both themes, 390 px.

## Tests move with the change
- Every render golden, `api.json` snapshot, supervisor snapshot, descriptor test, OpenAPI document, `schema.d.ts` and IT
  pin that sees the new keys is updated in the same commit (`rg -n 'known_issue|"operations"' crates/aurora-registry
  services/aurora-supervisor services/aurora-api/tests`).
- Never skip, loosen or delete a test.

## Security review (before merge)
Security review with an Opus reviewer before merge, against SEC-181 (3). The checklist:
- The only tool-problem text in any render input is `known_issue_text`, written by an instance admin in a session.
- It is sanitized at write and at render, bounded, and always under its fixed label; it cannot open a heading, a fence
  or a frontmatter in `tools.md` or `SKILL.md`.
- `applies` reads only the instance's state.
- No route copies report text into the field; the UI has no such control.
- The instruction file does not change.

## Placement
- Size **M**, both stacks. One Sonnet lane (`rust-developer`, then the web part in the same lane, or a
  `nextjs-developer` follow-up in the same worktree after the Rust part merges: the Orchestrator chooses).
- **Depends on**: P6-FRIC-1B and P6-FRIC-3 merged. D-472(l): Part 3 comes once there are issues worth publishing, so
  the Orchestrator places it on the owner's word.
- **Owns**: migration `000302` and its `03` rows; `services/aurora-api/src/domains/friction/known.rs` and the
  render-input additions; `crates/aurora-registry/src/app_folder.rs` (the known-issue parts); the API's skills-part
  builder (the library line); `services/aurora-supervisor/src/agent_cli/**` and the descriptor; the issue page's
  Known issue section; OpenAPI and `schema.d.ts` (regenerated); the SEC-181 row of `docs/tests/security-coverage.md`.
- Do not run beside another lane that edits `app_folder.rs`, the home-sync builder or `agent_cli`.
- **Lane gates** (D-491): `scripts/dev/test.sh <lane> rust -p aurora-api` filtered, `-p aurora-registry` filtered,
  `-p aurora-supervisor` filtered to `agent_cli` and the instruction snapshots; `… web vitest` on the touched files and
  the mocked Playwright spec; `cargo fmt --check`, crate clippy, TypeScript and lint through `scripts/dev/heavy.sh`;
  `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`, the OpenAPI check. Your own test
  Postgres through `test.sh`: never `:55432`, never the `aurora-dev` stack.

## Numbers
- D-472(f), D-527(j).
- C-1205, C-1206.
- SEC-181 (3).
- Migration `20261201000302`.

## Completion report
(lane: the migration number as placed; how `api.json`'s new keys meet an older `aurora-agent`; the bump functions used
and how many agents a platform-tool publish touches on a test instance; the rendered golden outputs; anything in
C-1205/C-1206 that differs as built, amended in place.)
