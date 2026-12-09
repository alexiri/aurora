# P6-LIM-8: an idle agent's computer files are removed after 30 days, the agent kept (2026-12-09)

## Owner (2026-12-09)

"We should be able to delete volumes from agents that haven't been used in a given amount of time (say, 30 days by
default?). This would allow us to reclaim storage space that isn't actively used, and the agent doesn't actually lose
memories or skills because those are in the database anyway." Then: "yes, 30 days default, warnings at 7 and 1 days.
then give it to Orchestrator to start implementing it."

Decision **D-593** (amends D-523: on by default at 30 days, notices 7 and 1 days ahead, built now on its own as an
instance setting, before the limits framework), contract **C-1277**, invariant **SEC-206**, migration
`20261201000318_home_idle_retention.sql`. Read D-523, D-593, C-1277 and SEC-206 first. `P6-LIMITS.md` §Idle agent
volumes is the background.

## Why

A home volume (a PVC `home-<sandbox_id>` on Kubernetes, a Podman volume elsewhere; 10 GiB by default, a Manila share
each on CERN clusters) lives as long as its agent. Reconcile removes a home only when no `sandboxes` row has its id
(`services/aurora-runner/src/reconcile.rs` ~204-218, `existing` from `crates/aurora-db/src/repo/sandboxes.rs`
`existing_ids` ~1505), and rows go only with their agent. Sleeping and freezing keep it, so storage grows with every
agent ever woken.

What stays in the database is unaffected: conversations, memories, instructions, skills, schedules, webhooks, watches,
apps and accounts. What is lost: everything on the computer: repository checkouts, installed tools, files the agent
made, the harness's own session files. That is why there are notices and a Keep button.

## What to build

### 1. Setting (C-1277 (1))

Key `hosted.home_idle_retention_days` in the **`agents`** settings section (Admin › Agents & sandboxes). Integer,
default **30**, `0` = never remove, otherwise 14–3650 (422 `settings_invalid`, code `home_retention_out_of_range`).
Movable like every key there: follow `scim.token_max_days` end to end (`crates/aurora-config/src/{raw.rs, settings.rs,
fields.rs, validate.rs}`, `crates/aurora-core/src/limits.rs`, `deploy/helm/aurora/movable-keys.txt`, the config tests,
the web settings views and their tests, `docs/15` table row, `docs/23` row). No `quotas` section and no per-profile
value: P6-LIM-1 may add a profile override later (D-593).

### 2. The idle clock and the notices (C-1277 (2)–(4))

Migration `…318` adds to `sandboxes`: `home_kept_at`, `home_removal_due_at`, `home_notice_week_at`,
`home_notice_day_at`, `home_delete_requested_at`, `home_delete_reason` (`idle` | `requested`, CHECK),
`home_delete_requested_by` (uuid, no FK; null for `idle`), `home_delete_failed_at`, `home_delete_failure` (text),
`home_deleted_at`, `home_deleted_reason` (all nullable `timestamptz`/text). No index unless an `EXPLAIN` on the test
database shows the hourly sweep needs one.

- **Has a home:** `home_ref IS NOT NULL` and not (`home_deleted_at IS NOT NULL` and no boot since). A sandbox that
  never booted has none.
- **Idle since** = `GREATEST(COALESCE(last_active_at, created_at), home_kept_at)`. `last_active_at` is stamped only
  when a boot reports `running` (`sandboxes.rs` ~1147). That is the owner's one test (D-523(a)): **frozen agents and
  agents with schedules, webhooks, watches or parked processes are eligible like any other.**
- **Eligible states:** `stopped`, `failed`. Never `starting`, `running`, `stopping`.
- **Sweep**, hourly, in `services/aurora-api/src/jobs.rs` with `try_singleton` (copy the `RETENTION_SWEEP_EVERY`
  loop and `run_scim_expiry_notices`' threshold shape; reload settings each tick). For each eligible sandbox with a
  home, `target = idle_since + retention`:
  - retention `0`: clear `home_removal_due_at` and both notice stamps (a pending `idle` order is cancelled, §3).
  - `target − now ≤ 7 d` and no week notice: send it (below), stamp `home_notice_week_at = now`, set
    `home_removal_due_at = max(target, now + 7 d)`. **So turning it on, or an upgrade, or shortening it, always gives
    the full 7 days**, however long the agent has been idle (D-523(b)). After an upgrade every agent idle 23 days or
    more gets its notice in the first hour.
  - `target > home_removal_due_at` (retention lengthened): clear the due date and both stamps; the cycle restarts.
  - `home_removal_due_at − now ≤ 1 d` and no day notice: send it, stamp `home_notice_day_at`, and set
    `home_removal_due_at = max(due, now + 1 d)` (a late day notice never shortens the last day).
  - `due ≤ now`, both notices sent: set `home_delete_requested_at = now`, reason `idle` (§3).
  - Every claim is a conditional `UPDATE … WHERE` the stamp is still null, so two replicas or a retry never send twice.
- **Anything that wakes the computer**, and **Keep**, clear `home_removal_due_at`, both notice stamps and an `idle`
  order not yet claimed. Clear them where `last_active_at` is stamped (the same statement) and in Keep.
- **Who is told:** the agent's workspace administrators (`can_administer`; for a personal workspace, its person), as
  the existing agent notices do (`AgentCannotAnswer`). For a frozen agent also whoever may unfreeze it at the level it
  was frozen (find the set in `domains/freeze`; do not widen it), since files can't be kept by using a frozen agent's
  computer.
- **How:** an e-mail per notice (copy `mail_token_expiry`'s shape) and an attention item **`computer_files_expiring`**
  in the workspace feed and Needs you from the week notice until a wake, Keep or the removal (copy `AccountExpiring`,
  `domains/admin/dto.rs` and `domains/attention/service.rs`; push as that kind does). Text, both: "<Agent>'s computer
  hasn't been used for <N> days. Its files will be removed on <date>: repositories, installed tools and anything else
  saved on it. Its memories, skills, instructions and conversations stay." Action **Keep files**. The day notice
  says "tomorrow, <date>".
- **Best-effort** audit row `agent.home_removal_notice` (`threshold`: `week` | `day`, `due_at`) per notice.

### 3. The order and the runner (C-1277 (5)–(7))

The API orders a removal; reconcile never infers one (D-523(c)). There is no work-item table: the runner's `POST
/work` items are computed in `services/aurora-api/src/domains/runner_plane/work.rs` `compute()` from `sandboxes`
columns, under `lifecycle_lease_until` leases.

- **New arm `home.delete`**, new `WorkItemBody::HomeDelete { sandbox_id, home_ref, order_id }`
  (`crates/aurora-protocol/src/runner.rs`; `order_id` is a fresh UUIDv7 stored in `sandboxes` with the claim). Every
  `WorkItem` carries a `boot_id` today: give this item the sandbox's last boot id **only as an envelope value**, and
  make sure nothing in the runner treats it as a start or fences boots with it. If making `boot_id` optional for this
  kind is cleaner, do that instead; say which in the completion report.
- **Claimed only when** `home_delete_requested_at` is set, the state is `stopped` or `failed`, no lifecycle lease is
  live, and the target runner may reach the home (`reaches_home`, `sandboxes.rs` ~42-80: Kubernetes same location;
  Podman the holder only) **and reports the new capability `home_delete`** at registration (older runners skip unknown
  kinds, `executor.rs` ~597, and would loop). No qualifying runner: the order waits; the Computer section says so.
- **A wake wins** when it comes first: the start arm does not wait for an `idle` order that is not claimed; it cancels
  it (clears the request) and starts as today. A `requested` order (a person asked) goes first: the start waits for it,
  then starts with an empty home. While an order is claimed, the start arm waits for the lease as it does for a stop.
- **Runner** (`executor.rs` names and `handle`, both backends): list the sandbox's containers/Pods by sandbox label;
  any (gated or not, any boot) → report `refused` `container_present`. Look the home up **by `home_ref`**; its
  `aurora.sandbox` label must equal the sandbox id (the `provision_home` fence) or report `refused` `label_mismatch`
  and touch nothing. Delete it (Kubernetes PVC; Podman volume). Kubernetes: report `deleted` only once the claim is
  gone (bounded wait, e.g. 60 s; still terminating → `pending`, retried). Missing already → `absent`.
  `runner.orphan_reap = log_only` does not apply: this is an order, not a reap. Log the volume name and size if known.
- **Report** `home.delete_result { sandbox_id, order_id, outcome: deleted | absent | pending | refused, code?, detail? }`
  (new runner → API message beside `sandbox.status`; ignore one whose `order_id` is not the current order).
  - `deleted` / `absent`: one transaction, **critical audit** `agent.home_deleted` (`reason`, `idle_since`,
    `retention_days` or the person, `home_ref`, `runner_id`) via `audit::commit_critical`, add it to
    `SECURITY_CRITICAL_ACTIONS` and `tests/it/audit_atomic.rs`. Set `home_deleted_at`, `home_deleted_reason`; clear the
    order, due date, stamps, `home_backend`, `home_location`, `home_runner_id` (any runner may start the next boot)
    and `home_ref` back to its default only if `work.rs` needs that. Reset every conversation's harness session for
    the agent (`lifecycle::switch_harness_sessions` semantics, `crates/aurora-db/src/repo/lifecycle.rs` ~378: epoch
    bump, reference cleared). Mark the agent's `parked` processes `lost` and end watches that belonged to them with
    reason `home_deleted` (find the end path watches use when their process is lost; don't invent a second). Mark
    pending `session_purges` of the agent done. Resolve the attention item.
  - `refused`: stamp `home_delete_failed_at`, `home_delete_failure` (code), clear the claim; an `idle` order is not
    retried until the next wake/Keep cycle; administrators see the failure on the Computer page. `container_present`
    is retried after `RECONCILE_INTERVAL` (a Pod may be terminating), at most 5 times, then recorded as failed.
  - `pending`: keep the order, release the lease; the arm retries.
- **The agent is told.** The first turn delivered in each conversation after the removal carries one line in
  `input.notices`: "Your computer's files were removed on <date> because it hadn't been used for <N> days (or: <Person>
  removed them). Your memories, skills and instructions are unchanged; repositories, installed tools and other files
  you kept on the computer are gone." Compare the conversation's previous delivery with `home_deleted_at` if that is
  enough; otherwise add a marker column in `…318`. No internal references (docs, decision or brief ids) in this text.

### 4. Routes (C-1277 (8)–(10))

- `POST /v1/agents/{agent}/sandbox/keep-files`: `can_use` (the wake rule). Stamps `home_kept_at`, clears the due date,
  stamps and an unclaimed `idle` order. 200 `SandboxView`. 409 `not_hosted`; 409 `files_removal_in_progress` when an
  order is claimed; 200 unchanged when nothing is due. Best-effort audit `agent.home_keep`. Works on a frozen agent.
- `POST /v1/agents/{agent}/sandbox/delete-files`: **`can_administer`** on the workspace. Body `{ confirm: "<agent
  handle>" }` (422 `confirmation_mismatch`). Sets a `requested` order (`home_delete_requested_by`). An awake computer
  is first put to sleep exactly as Sleep now (409 `sandbox_busy` `details { reasons }` when `turn`, `process` or
  `watch` holds it, nothing written). 202 `SandboxView`. **423 `frozen`** (a frozen agent's files are evidence; only
  the retention setting removes them, D-523(a)). 409 `not_hosted`; 409 `no_files` when there is no home. Rate limited
  with the shared wake budget. Best-effort audit `agent.home_delete_requested`; the deletion itself is the critical row.
- `SandboxView` gains `files: { removal_due_at: Timestamp | null, removal_reason: "idle" | "requested" | null,
  removal_pending: boolean, removal_failed: string | null /* administrators only, else null */, removed_at: Timestamp
  | null, removed_reason: "idle" | "requested" | null, retention_days: integer /* 0 = never */ }`. `removed_*` until
  the next boot reports `running`.
- OpenAPI (`UPDATE_OPENAPI=1`), `web/openapi.json`, `lib/api/schema.d.ts`; `python3 scripts/extract-schema.py --check`.

### 5. Web (`web/`)

Follow `docs/14-web-dashboard.md` §Visual design (tokens, shared primitives, both themes, 390 px).

- **Computer state line** (`components/agents/computer-state.tsx`): with `removal_due_at`, a `Notice` (warning tone):
  "Its files will be removed on <date> because the computer hasn't been used for <N> days." with **Keep files**
  (`can_use`). Pending: "Removing its files…" / with no runner able to reach them: "Its files will be removed when its
  computer's runner is back." After: "Its files were removed on <date> (not used for <N> days | by <person>). The next
  start begins with an empty computer." until the next boot.
- **Details page** (`computer-tab.tsx`): **Delete files now** in the administrators' area, a destructive button that
  opens a confirm dialog asking for the agent's handle (the repo's existing type-to-confirm dialog; find it), copy:
  "Delete <Agent>'s files? Repositories, installed tools and anything else saved on its computer are removed. Its
  memories, skills, instructions and conversations stay. This can't be undone." Disabled for a frozen agent ("A paused
  agent's files are kept for investigation."). `removal_failed` shown there to administrators.
- **Attention item** `computer_files_expiring` renders with **Keep files**.
- **Admin › Agents & sandboxes**: "Remove an idle computer's files after" (days; 0 = never), help: "When an agent's
  computer hasn't started for this many days, its files are removed. People responsible for the agent are told 7 days
  and 1 day ahead and can keep them. Memories, skills, instructions and conversations stay."
- Test ids: `computer-files-notice`, `computer-files-keep`, `computer-files-delete`, `computer-files-removed`.

### 6. Spec edits (in the lane's commit)

`11` §Lifecycle (Stop: idle removal; Delete), §Homes (removal order, any runner after), §Reconcile (still never infers
one); `05` two routes and `SandboxView.files`; `03` the columns (live section, migration `…318`); `04` §Freeze step 3
and `docs/operator/freeze.md` line 25 ("kept until the idle retention removes it; copy or snapshot the volume if the
evidence must last longer"); `10` the notice; `14` Computer section and attention kind; `15` settings row and an
upgrade note (on by default: after the upgrade, agents idle 23+ days get the 7-day notice at once; pin
`hosted.home_idle_retention_days: 0` in Helm to keep today's behaviour); `23` the key; `docs/operator/runners.md`
beside the `Retain` line: a removal frees storage only with a `Delete` reclaim policy; `docs/tests/security-coverage.md`
SEC-206 row. The release notes say the upgrade turns it on.

## Security (SEC-206)

Data loss, so: no removal without both notices sent and the due date passed, or a workspace administrator's typed
confirmation; never while any container of the sandbox exists or its state is not `stopped`/`failed`; only the home
named by `home_ref` carrying the sandbox's own label; only on an explicit order (reconcile unchanged); a wake cancels
an unclaimed idle order; a frozen agent can't be emptied by hand; a critical audit row per removal, failing closed.
Keep is `can_use`; Delete files now is `can_administer`; notices go only to people who already administer the agent or
its freeze. Opus security review before merge.

## Tests (must fail first)

Real path only (the no-seeded-state rule): boot sandboxes through the fake runner and the ordinary start/stop arms,
move time with the repo's clock seam (find it; don't hand-edit `last_active_at`), and drive the sweep through its job
function. `TestDb::with_pool()`.

- Sweep: idle 23 d → week notice once (two sweeps, two replicas: one mail, one item); due = max(target, now+7 d);
  retention turned on for an agent idle 200 d → due 7 d later; lengthened → cycle restarts; `0` → cleared; day notice
  once, never shortening; due passed with both notices → order `idle`.
- A wake (start arm `running`) and Keep each clear the due date, stamps and an unclaimed order; a frozen agent and an
  agent with an enabled schedule are still swept.
- Arm: claims only `stopped`/`failed`, only for a runner with `home_delete` that reaches the home; a start demand
  before the claim cancels an `idle` order and boots the old home; a `requested` order runs before the start, then
  the start gets an empty home.
- Runner (fake and Podman/Kubernetes unit tests where the backends have them): container present → `refused`;
  label mismatch → `refused`, nothing deleted; missing → `absent`; deleted → `deleted`.
- Result: critical audit row (and rollback when it fails, `audit_atomic`), placement cleared, every conversation's
  session reset, parked processes `lost`, watches ended, purges done; next start provisions afresh on any runner;
  the first turn in each conversation carries the notice once.
- Routes: Keep (`can_use`, frozen OK, 409 while claimed); Delete files now (`can_administer` only, confirmation,
  busy 409, frozen 423, `no_files`); `SandboxView.files` for user vs administrator; permission matrix rows.
- Settings: default 30, 0 and 14–3650 accepted, 13 refused; movable-keys test.
- Web vitest: state-line notice and Keep, pending, removed line, Delete dialog (handle must match, disabled when
  frozen), attention item, the settings field. Playwright mocked spec for the Computer section if one covers it.
- **Tests move with the UI:** update every test that sees the Computer state line, `SandboxView`, the attention kinds
  or the Agents & sandboxes form (`rg "computer-state|SandboxView|AttentionKind|agents_defs|AccountExpiring" web/tests
  web/e2e services/aurora-api/tests crates`). Never skip or loosen. Web gate by reach.
- Run: `scripts/dev/test.sh p6-lim-8 rust -p aurora-api <filters>`, `… rust -p aurora-db <filters>`, `… rust -p
  aurora-runner <filters>`, `… rust -p aurora-config`, `… web vitest <files>`, `… web playwright <spec>
  --project=mocked`; `cargo fmt --all --check`; `scripts/dev/heavy.sh p6-lim-8 cargo clippy -p aurora-api -p aurora-db
  -p aurora-runner -p aurora-protocol -p aurora-config --all-targets -- -D warnings`; `tsc --noEmit`, eslint on touched
  files; `bash scripts/guards/run-all.sh`; `python3 scripts/extract-schema.py --check`.

## Tracking

FEATURES `P6/11§idle-home-retention` → done with evidence; PROGRESS P6-LIM-8 row → done (or "awaiting Opus review").
Completion report at the end of this brief.

## Placement

One Sonnet lane (`p6-lim-8`), size L, API + DB + runner + protocol + web. Independent of P6-LIM-1..7 (D-593). Must not
run beside a lane editing `runner_plane/work.rs`, `aurora-protocol::runner`, the runner's `executor.rs` or
`repo/sandboxes.rs`. Opus security review before merge. If the lane runs long, split at the protocol boundary: Rust
(sections 1–4) first, web (section 5) after.

## Handover

None outside this repo.

## Completion report

**Status: Rust sections 1–4 built (commit `075ee817` and the test commit after it), awaiting the Opus security review. Section 5 (web) is NOT built** (the lane stopped at the split the brief allows; `web/node_modules` is absent here, so the web lane starts with an install). The spec edits of section 6 are in the Rust commit, except the web-facing details that wait for the web part (`14` is written as designed).

**Files.** Migration `crates/aurora-db/migrations/20261201000318_home_idle_retention.sql` (the brief's columns plus `home_delete_order_id`, `home_delete_runner_id`, `home_delete_refusals`, `home_delete_retry_at`, `home_deleted_idle_days`, `home_deleted_by`, and `conversations.home_removed_notice_at` for the agent's one-line notice). Setting: `aurora-config` (`raw.rs`, `settings.rs`, `fields.rs`, `validate.rs`), `aurora-core` (`limits.rs`, `audit.rs`, `dash_paths.rs`), `movable-keys.txt`. DB: new `repo/home_retention.rs` (every guard is one conditional statement), `repo/sandboxes.rs` (start arm waits for a claimed or `requested` order and cancels an unclaimed `idle` one; the running report clears the cycle). Protocol: `WorkItemBody::HomeDelete`, `ReportBody::HomeDeleteResult`, capability `home_delete`. API: `runner_plane/work.rs` (arm 3b), `runner_plane/home_delete.rs` (result), `hosted/home_retention.rs` (sweep, notices, `files_view`), `hosted/routes.rs` (keep-files, delete-files), `hosted/dto.rs`, `hosted/dispatch.rs` (the agent's notice), `attention/*` (kind `computer_files_expiring`), `jobs.rs` (hourly `sweep_home_retention`). Runner: `backend.rs` (`judge_home_delete`, the one place the guards live), the fake, Podman and Kubernetes backends, `executor.rs`. Schemas, `web/openapi.json` and `spec_schema.json` regenerated. `lib/api/schema.d.ts` is not regenerated yet (needs `pnpm gen:api`, web lane).

**Decisions where the code differed from the brief (for the reviewer).**
- `HomeDelete` and `HomeDeleteResult` carry no `sandbox_id` in the body: both are flattened beside the envelope's `sandbox_id`, so a second field is a duplicate-field decode error (found by the first runner test). C-1277 says so.
- The work item keeps `boot_id` in the envelope (the sandbox's last boot, nil if none): nothing in the runner uses it.
- There is no clock seam in the repo (tests move `now()` timestamps in SQL). The sweep takes `now` as a parameter instead (`jobs::sweep_home_retention(pool, mail, days, now)`); tests drive it with a later `now`. Wording "tomorrow" in the item follows the wall clock.
- "Has a home" = `home_ref` and `home_backend` set (recorded when a boot reports `running`, cleared by a removal).
- A claim whose lease lapsed is claimed again under a new order id (idempotent: a home already gone ends `absent` and still writes the audit row); the result is fenced on order id AND the claiming runner, not on the sandbox's last runner.
- A removal also clears `runner_id` and `owner_replica_id` so any runner may start the next boot; the start arm also waits for `requested` orders.
- Extra, tighter guards: an `idle` claim also needs retention still on (`0` set after the order stops it at once), and a `requested` claim needs the asking administrator on record and an agent that is not frozen (frozen after the order).
- "N days" in the agent's line and the Computer line is the retention setting (not the exact idle days). Contract additions: `files.removed_idle_days`, `files.removed_by`.
- **Open for review:** Delete files now follows the brief literally (`can_administer`), so on a personal workspace an organization administrator may delete by hand although notices go to the person only. I did not tighten it.
- Process slip: one python edit (adding test code) and one `sed` (a `mod` line) instead of the file tools; content reviewed, nothing else.

**Tests (all run through `scripts/dev/test.sh`, lane `p6-lim-8`).**
- `aurora-config`: `home_idle_retention_days_default_and_bounds` + the settings/movable-key tests (24 pass).
- `aurora-runner`: 17 pass (`home_delete.rs`: 8, `k8s_mock.rs` delete_home: 6 against the Kubernetes fake API, `backend.rs` unit tests: 3).
- `aurora-api` `home_retention.rs`: 23 pass (sweep once/two replicas, full week for 200 days idle, day notice never shortens, lengthened/zero restart, order only with both notices, frozen and scheduled agents swept, recipients incl. personal workspace and instance-admin freeze, wake/Keep clear, wake cancels an unclaimed order, claim only for a down computer / capable runner / reach, requested order before the start then empty home, result atomic with the critical row, fail-closed with audit down, stale order/other runner ignored, refusals and retries, routes, view for user vs administrator, the agent's notice once per conversation, statement-level guards).
- Existing tests touched and run: `route_inventory` (3), `permission_matrix`, `openapi_matches_checked_in`, `audit_atomic`, `runner_plane`, `computer_view`, `sandbox_wake`, `watches`, `hosted` (288 selected, pass after the fixes below). `cargo fmt --all --check` exit 0; clippy `-D warnings` on api, db, runner, protocol, config, core clean; `extract-schema.py --check` up to date; `scripts/guards/run-all.sh` exit 0.
- Fixed while testing: a NULL in the demand test made every idle claim fail (`coalesce`); `delete-files` takes its body with a default so rights are checked before the body (route inventory walks with empty bodies; its ADMINISTER walk gets a `state_refusal` allowance for this route because the walk's agent is a BYO one).

**Fail-first evidence.** The code and tests were written together, so "unchanged code" runs do not exist. Instead each guard was removed in turn (temporary edit, restored with `git checkout`) and its test run: container check removed → `a_container_of_the_sandbox_refuses` (unit + runner) fail; label check removed → 3 tests fail (unit, runner, k8s); idle-claim notice/due conditions removed → `an_idle_order_without_both_notices_is_never_claimed` fails; retention-off condition removed → `turning_retention_off_stops_…` fails; start-arm cancel removed → `a_wake_cancels_an_idle_order_nobody_has_claimed` fails; `commit_critical` replaced by a plain commit → `the_removal_fails_closed_…` fails; order statement's notice conditions removed → `the_order_statement_itself_refuses_…` fails; `running` added to the claimable states → `a_running_computer_is_never_claimable_…` fails. Two first mutation attempts survived (the notice condition in the claim, the state set) because another layer also held; the statement-level tests above were added for them.

**Security notes, guard by guard (SEC-206).**
1. *Both notices sent and the due date passed, or an administrator's typed confirmation.* Idle: `repo/home_retention.rs:138` (`order_idle_removal`, conditions in the statement) and again at claim time `:256-262` (notices, due ≤ order time, retention on). Tests: `an_idle_removal_is_ordered_only_with_both_notices_and_the_due_date_passed`, `the_order_statement_itself_refuses_…`, `an_idle_order_without_both_notices_is_never_claimed`, `turning_retention_off_…`. By hand: `hosted/routes.rs:676` (`administer`), `:690` and `:723` (frozen refused), the handle compared at `delete_files`; claim `:256` needs the requester on record and `NOT frozen`. Tests: `delete_files_checks_who_asks_…`, `delete_files_refuses_busy_frozen_and_external_agents`, `a_requested_order_is_not_carried_out_for_an_agent_frozen_since`.
2. *Never while a container exists or the state is not stopped/failed.* API: `HAS_HOME` (`repo/home_retention.rs:16`) in every sweep/claim statement; `a_running_computer_is_never_claimable_…`, `an_order_waits_for_the_computer_to_be_down_…`. Runner: `backend.rs` `judge_home_delete` (`container_present`, first check) used by all three backends (`podman.rs:609`, `kubernetes/mod.rs:942`, `fake.rs:238`) plus the executor's own refusal for a sandbox it runs (`executor.rs:592`). Tests: `backend::home_delete_tests`, `home_delete::a_container_of_the_sandbox_refuses_and_the_home_stays`, `a_sandbox_the_runner_runs_is_refused`, `k8s_mock::delete_home_refuses_while_a_pod_of_the_sandbox_exists`.
3. *Only the home named by `home_ref` with the sandbox's own label.* The order carries `home_ref` from the row (`work.rs:225` claim → `HomeDelete`); backends look it up by that name and `judge_home_delete` refuses `label_mismatch` unless the label is the sandbox's. Tests: `home_delete::a_home_without_the_sandboxs_own_label_is_refused_and_untouched`, `k8s_mock::delete_home_refuses_a_claim_without_the_sandboxs_own_label`, unit tests.
4. *Only on an explicit order.* Reconcile is untouched (`reconcile.rs` not edited); the only delete path is `Executor::delete_home` on a `home.delete` item, handed out only by `claim_deletes` to a runner reporting `home_delete` (`work.rs:221`). Tests: `home_delete::without_an_order_nothing_is_deleted`, `an_order_waits_for_…` (older runner gets none).
5. *A wake cancels an unclaimed idle order.* `repo/sandboxes.rs:494` (start claim) and `:1176` (the `running` statement); the removal arm yields to a waiting start (`claim_deletes` demand clause). Tests: `a_wake_cancels_an_idle_order_nobody_has_claimed`, `an_idle_order_is_not_claimed_while_a_start_is_waiting`, `a_wake_and_keep_each_clear_the_cycle`.
6. *Critical audit row, fail closed.* `runner_plane/home_delete.rs:76` (`audit::commit_critical` in the bookkeeping transaction; `agent.home_deleted` in `SECURITY_CRITICAL_ACTIONS`, which the `audit_atomic` source scan covers). The result is fenced on order id and runner at `service.rs:203` → `lock_order`. Tests: `the_removal_fails_closed_when_the_audit_row_cannot_be_written`, `a_result_for_another_order_or_another_runner_is_ignored`, `a_removal_is_recorded_atomically_…`.
7. *Notices only to people who already administer the agent or its freeze.* `repo/home_retention.rs` `recipient_sql` (used for e-mail and the feed). Test: `the_week_notice_goes_once_to_the_people_who_administer_the_agent`, `the_notice_goes_to_the_person_of_a_personal_workspace_and_to_who_may_lift_a_freeze`.

**Web (section 5), commit `4795e1e3` and the one after the fixes.** `computer-files.tsx` (state-line notice with Keep files, removing/removed lines, Delete files now with `TypeToConfirm` for the handle, Cancel deletion, refused-removal line for administrators), `KeepFilesAction` in both attention rows, the settings group "Unused computers", `useKeepFiles`/`useDeleteFiles`/`useWithdrawDeleteFiles`, `schema.d.ts` regenerated. `tests/computer-files.test.tsx` (14 tests) plus the touched files (`computer-page`, `needs-you-feed`, `refine-17-18-feeds`, `places`, `tracker-expiry`, `agent-sandbox-failure`, `status-rail`, `admin-settings-operational`) pass; `tsc --noEmit` and eslint clean; the Playwright mocked spec `agent-tabs.spec.ts` (Computer page) passes.

**Opus review fixes (commit `a3c726bb`; each has a test that failed first, all in `tests/it/home_retention.rs`).**
- B1 (blocker): a `pending` result or an unclassified backend error now keeps the claim (`repo::defer_claim` clears only the lease and sets the retry time); only a refusal that deleted nothing (`container_present`) releases it. Test `refusals_are_recorded_and_pending_keeps_the_order` flipped and extended (a wake does not cancel the claim and the start keeps waiting). Comment in `sandboxes.rs` made true.
- S1: the idle clock is `GREATEST(last_active_at/created_at, last_engaged_at, home_stopped_at, home_kept_at)`; `home_stopped_at` is stamped by a trigger in migration `…318` whenever the state leaves `running` (backfilled from `updated_at` for computers that are down), used in candidates, `lock_order`, `expiring_for`. Test `a_computer_that_ran_for_weeks_is_idle_from_when_it_stopped` (the one hand-set clock: it started 35 days before it stopped).
- S2: owner answer 2026-12-09 recorded in D-593 (e): administrators keep Delete files now in a personal workspace, and the person is told by e-mail and push when someone else orders it (`notify_personal_delete`, reusing the self-grant push channel). Test `the_person_of_a_personal_workspace_is_told_…`.
- S3: the removal routes answer an administrator who cannot use the agent with state and files only (`state_and_files_only`). Test `delete_files_shows_an_administrator_who_cannot_use_the_agent_only_state_and_files`.
- S4: Keep answers 409 `files_removal_in_progress` for a person's order; an administrator withdraws an unclaimed `requested` order with **`DELETE /v1/agents/{agent}/sandbox/delete-files`** (chosen over widening Keep, which is `can_use`; 200, 409 once claimed; audit `agent.home_delete_withdrawn`); the start arm does not hold for a `requested` order unless a connected runner that reaches the home reports `home_delete`. C-1277 (8), (9), (9a), (9b) and SEC-206 (6)–(9) updated. Tests `a_requested_order_is_withdrawn_by_an_administrator_until_it_is_claimed`, `a_requested_order_does_not_hold_a_start_when_no_connected_runner_can_carry_it_out`.
- S5: `home_delete.rs` calls `approvals::resume::end_parked(…, "home_deleted")` so the conversation gets the notice (new cause text). Test `parked_approvals_end_with_a_notice_when_the_files_are_removed` (parked approval row inserted as in `approval_park.rs`, the gateway's part is outside this lane).
- Nits: delete on a claimed idle order answers `files_removal_in_progress` (test `delete_files_on_a_claimed_idle_order_says_it_is_in_progress`); `valid_volume_name` rejects `.` and `..` (unit test extended; written with the code, not run first).
- Also found while doing this: the first Rust commit left `schema_matches_spec::migrated_schema_matches_03` failing (docs/03 rows grouped several columns of different types); the docs/03 rows are one per column now and the test passes. Permission matrix and route inventory got the DELETE row; OpenAPI regenerated.

**Left (superseded).** Section 5 (web) was left at the first report; it is built now, see above. Original list: computer state line, Delete dialog, attention item with Keep files, settings field, their vitest/playwright tests, `pnpm gen:api`. A Playwright mocked spec if one covers the Computer section. Tracking: PROGRESS/FEATURES say "Rust built, awaiting review; web left".
