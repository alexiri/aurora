# P6-GL2-4C: what the dashboard of roles and tools still lacks: the API fields P6-GL2-4B could not find, and two words on the raw card (2026-12-06; phase 6; D-572..D-575)

## Owner

The owner's go for P6-GITLAB2 ("Ok, go. Use sonnet subagents for the gruntwork, then review and merge"). P6-GL2-4B built the dashboard of `14 §17` and, as its brief required, reported each API field it needed and did not find instead of working around it. The Opus review of P6-GL2-4B (its screenshots) found two wording faults on the raw card. This brief closes both.

## The rule this serves

**A tool is something a person decides about; an endpoint is not one** (`09 §1` principle 9). Every field added here serves a sentence a person reads about tools and roles; none adds a per-route decision.

## Why (what P6-GL2-4B reported; its Completion report in `docs/tasks/P6-GL2-4B.md`)

1. **`AppDetail.roles` is missing.** C-1259 says `GET /v1/apps/{app}` carries `roles: AppRole[]`; P6-GL2-4A did not build it. So a **new** account's connect journey offers no roles (only existing accounts' `Account.roles` have them), and the organization's limit dialog, which reads `Account.roles` (cut to the current limit, C-1261), can only lower a limit, never raise it.
2. **`asking_more_tools` holds ids** where C-1266 says `[{ id, name }]`, so the conversion review cannot say "Merge and Delete or overwrite now ask first" and falls back to "Some tools now ask first".
3. **An approval has no raw flag**, so the web recognises a raw card by its first two rows being Method and Path (fragile; a package could name rows that way).
4. **"Lowered by <org>'s limit" has no field.** A grant lowered by an organization's limit (C-1261) says nothing about it on the agent's Access tab.
5. **The Act summary cannot say "except Merge"**: it needs the names of the role's asking tools (the ids are in `ConnectionGrant.compiled.asks`; the names are in `AppDetail.tools`, item 1).
6. **The raw card's sentence is not English**: "Daneel wants to a GitLab request Aurora has no description for in GitLab". The sentence is "<agent> wants to <card title> in <app>"; the raw card's title is a noun phrase. And **"This app asks before this action." is shown twice** on a raw hold (in the card and under the buttons).

## Change

API (`services/aurora-api`), then web (`web/`), then the package and docs. One commit per step.

1. **`AppDetail.roles`** (C-1259, as written): `{ id, name, description, tools }` from the active version, narrowest first; empty for an app without roles. In `domains/apps/dto.rs` and its service. `Account.roles` keeps C-1261 (cut by the limit).
2. **`asking_more_tools: [{ id, name }]`** (C-1266, as written) in `PluginImpactApp`.
3. **`Approval.summary.raw: bool`** (the card is `Approval.summary`; amend C-1264 in `docs/API_CONTRACTS.md`: one sentence): true when the hold's card is a raw card (`approvals.<route>.raw`). Set where the card is built (gateway hold → the approval row's card JSON) and read through the DTO. An older approval without it reads `false`.
4. **The lowered-by-limit fact** (amend C-1261): when a limit lowers a grant (`plan_lowering`/`set_limit_in_tx`), store on the grant who lowered it and when (`grants.lowered_by_org_id uuid NULL`, `grants.lowered_at timestamptz NULL`; **migration `20261201000315_grant_lowered_by_limit.sql`**; cleared when a person saves the grant again). `ConnectionGrant` gains `lowered_by_limit: { org_name, at } | null`. Update `03` (live sections, since the migration exists) and `extract-schema`.
5. **Regenerate** `web/openapi.json` and the web types (`UPDATE_OPENAPI=1 scripts/dev/test.sh <lane> rust -p aurora-api -E 'test(openapi_matches_checked_in)'`; `pnpm gen:api` via `heavy.sh`).
6. **Web** (`14 §17`, the same components P6-GL2-4B touched; read its Completion report):
   - the connect journey of a new account offers the roles from `AppDetail.roles`;
   - the organization's limit dialog lists every role from `AppDetail.roles` (raise and lower), with the preview as now;
   - the conversion review names the tools: "Merge and Delete or overwrite now ask first…" from `asking_more_tools[].name`;
   - the raw card is recognised by `summary.raw`, not by its row labels;
   - the Access tab shows "Lowered by <org>'s limit" from `lowered_by_limit`;
   - the Act summary says "…except Merge." (the role's asking write tools by name, from `compiled.asks` and `AppDetail.tools`);
   - "This app asks before this action." appears **once** on a raw hold (keep the one under the buttons, where every package-asked hold has it).
   Every new field reader tolerates the field being absent (a test each).
7. **The raw card's title** reads as a verb phrase: in `plugins/builtin/gitlab/plugin.yaml` the `other_changes` card title becomes `send a request Aurora has no description for` (the sentence then reads "Daneel wants to send a request Aurora has no description for in GitLab"); the same words in `docs/09-app-plugins.md` (the two examples), `docs/06-gateway.md` (the raw card), `docs/14-web-dashboard.md` §17, `docs/26-gitlab-connector.md`. This is a card text change only: GitLab stays 2.0.0 (built-in, not yet deployed anywhere; say in the report if a version test objects, and bump to 2.0.1 only if it must). The GitHub app's `other_changes` titles are P6-GL2-6's (its lane is told separately). Update the GitLab fixtures and card tests that assert the old title.

## Security

Nothing loosened. `summary.raw` is display only: the gateway still decides what is held and what is refused. `lowered_by_limit` shows an organization's name to people who can see the agent's access, which C-1261's preview already shows them; no other organization's data. Check: `AppDetail.roles` lists only the app's declared roles, no grant data.

## Tests (must fail first)

- API: `AppDetail.roles` (an app with roles, one without); `asking_more_tools` names in the activation impact of the GitLab 1.20.0 → 2.0.0 conversion test (`services/aurora-api/tests/it/grants_conversion.rs`); `card.raw` on a held raw-card request and false on another (gateway hold test, then the API DTO); `lowered_by_limit` set by a lowering and cleared by a person's save (real path through `PATCH` of the limit and `PUT` of the grant).
- Web: the vitests of every component touched (by import and test id), the Playwright specs `p6-gl2-4b.spec.ts`, `connect-journey`, `org-accounts`, `approvals-question`, `agent-access` at 390 px in both themes with axe; a new e2e step: a new account's journey offers the roles; the limit dialog can raise.
- Package: `check_builtin.py` (gitlab), the summary gitlab card test.

## Lane rules

Own worktree `p6-gl2-4c`; Edit/Write tools only (never sed, python, heredocs, `cat >>`). Tests only through `scripts/dev/test.sh <lane> …`; heavy commands through `scripts/dev/heavy.sh <lane> …`; never `cargo test` by hand; database tests use `aurora_testkit::TestDb`; never start a database container; never port 55432. Tests move with the UI in the same commit; none skipped or loosened. Agent-facing text cites no FIX/D/C/SEC id. Gate: targeted tests of every touched crate, web vitests by reach, the Playwright specs above, `pnpm typecheck`, lint, build, `cargo fmt --check`, clippy `--tests -D warnings` of touched crates, `bash scripts/guards/run-all.sh`, `python3 scripts/extract-schema.py --check`. Commits start with `P6-GL2-4C`, no Co-Authored-By; no push, no merge.

## Tracking

PROGRESS row P6-GL2-4C; FEATURES (the tools-as-capabilities row's evidence). Completion report below.

## Placement

After P6-GL2-4B (merged). Beside P6-GL2-6 (that lane owns `plugins/builtin/github`). Size M, one Sonnet lane. Orchestrator (Opus) review before merge.

## Handover

None outside this repo.

## Handoff (in progress)

Lane `p6-gl2-4c`, worktree `/home/alex/orca/workspaces/aurora/p6-gl2-4c`, master merged in (3fc73a86, GitHub 3.0.0 included).

**Done (one commit per step, `P6-GL2-4C: ...`)**
1. `AppDetail.roles` (`apps/dto.rs` `AppRole`, `service.rs`); test `app_detail_lists_the_declared_roles_and_none_without` (grants_roles.rs).
2. `asking_more_tools: [{id,name}]` (`plugins/dto.rs` `ToolRef`, `convert.rs` `AppPlan.tool_names`, `upgrade.rs`); asserted in `grants_conversion.rs` (both tests).
3. Raw flag: the card is `Approval.summary` (not `card`), so `ApprovalSummary.raw: bool` in `aurora-summary` (set true in `raw_card`), API DTO `summary.raw` (default false); gateway test `a_raw_card_hold_shows_the_request_and_is_never_parked` asserts true and an ordinary card not raw; API test `the_card_says_whether_it_is_raw` (hand-inserted rows, as the other approval API tests do). C-1264 amended.
4. `lowered_by_limit` (migration `20261201000315`, `repo/grants.rs` columns + `mark_lowered_by_limit`, upsert clears, `set_limit_in_tx` marks, DTO `LoweredByLimit`), docs/03, spec_schema regenerated; real-path assertions at the end of `the_limit_by_role_refuses_at_save_and_lowers_with_the_limit`.
5. `web/openapi.json` and `web/src/lib/api/schema.d.ts` regenerated.
6. Web: `summary.raw` recognition and the app's "asks" line once (`approval-question.tsx`); conversion review names tools (`conversion-review.tsx`); new account's journey offers `AppDetail.roles` and gives the role by PUT after the account exists (`connect-journey.tsx`, connect call carries levels only); limit dialog lists all app roles (`limit-control.tsx`); "Lowered by <org>'s limit." (`access-control.tsx`); "…except Merge" (`agent-summary.tsx`, `lib/summary/agent.ts`, optional `asking` map). Vitests added for each, with the field absent.
7. GitLab raw card title `send a request Aurora has no description for` (plugin.yaml, tests/fallbacks.yaml, docs 06, 07, 09, 14, 26). No version bump needed so far.

**Gate run results (read after the handoff)**: `aurora-summary` 114, `aurora-db` 100 passed; `aurora-gateway` 639/640 (the one failure, `llm_bedrock_large_body_from_a_full_client_socket_is_answered` says "nothing was exercised": a socket-buffer test, unrelated, rerun to confirm); `aurora-api` filtered 489/490 (`github_3_0_0_converts_from_2_9_0` needs `plugins/fixtures/dist/fixture-hooks.aurora-plugin`, not built here: environment). `check-builtin.sh gitlab` failed to compile `aurora-hookhost` (`raw` missing in `validate.rs`): fixed in the next commit, `cargo check --workspace --tests` is clean; rerun `check-builtin.sh gitlab`.

**Left**
- Gate results: a background run wrote `/tmp/claude-1000/-home-alex-agent-platform-aurora/34ac6054-8f93-416b-9e19-2038a20c4ae5/scratchpad/gate1.txt` (check-builtin gitlab, then rust crates aurora-summary,aurora-db,aurora-gateway, then aurora-api filtered). Read it; rerun any failing piece. Also `openapi_matches_checked_in` after the merge, `labels.test.ts`, `cargo fmt --check`, clippy `--tests -D warnings` (aurora-summary, aurora-db, aurora-gateway, aurora-api) via heavy.sh, `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`, `pnpm typecheck`, lint, build.
- New e2e steps (in `web/e2e/p6-gl2-4b.spec.ts` or `connect-journey.spec.ts`): (a) a new account's journey offers roles: in `connect-journey.spec.ts` copy the "Ask before changes sends level ask" test and add a route (after `openJourney`) for `/v1/apps/github` that cannot reuse `mock-api.ts` output, so extend `e2e/support/mock-api.ts` line ~737 (`apps.find(...)` detail) with `roles` for a flag; expect the role cards, the connect body with no `grant`, and a `PUT /v1/agents/<id>/grants/connections/<id>` with `mode: "role"`; (b) the limit dialog raising (org-accounts spec, account with `roles` cut and `/v1/apps/<app>` returning all roles); (c) add `lowered_by_limit` to the grants mock of the role-controls test in `p6-gl2-4b.spec.ts` and expect "Lowered by Acme's limit.". Then run Playwright `--project=mocked` for `p6-gl2-4b`, `connect-journey`, `org-accounts`, `approvals-question`, `agent-access` (390 px, both themes, axe) via `scripts/dev/test.sh p6-gl2-4c web playwright <spec> --project=mocked`, screenshots to the scratchpad.
- Vitest by reach once more (tests importing `approval-question`, `access-control`, `agent-summary`, `limit-control`, `connect-journey`) after the merge.
- PROGRESS row P6-GL2-4C to "done in lane, awaiting review", FEATURES evidence, and this Completion report.

**Notes for the report**
- Slips: I appended one test with a `cat >>` heredoc (grails_roles.rs, `app_detail_lists_…`), against the lane rules; the content is plain test code.
- `tool-lines.test.tsx` and one `accounts.test.tsx` test began to fail after the `lowered` read was added to `access-control.tsx` (the table was still loading when the test read it); the `open` helper and that test now wait for the lines (`findAllByLabelText(/: what happens$/)`). Opus to judge whether that hides a real timing change.
- Contract names `card.raw`; the real DTO field is `summary.raw`.
- `AppSummary.has_roles` (C-1259) is still not built; not in this brief.
- A role given to a new account is a second call after the connect (the connect request carries levels only); a refusal shows on Done and Retry gives the role again.

## Completion report
