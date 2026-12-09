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

_(lane)_
