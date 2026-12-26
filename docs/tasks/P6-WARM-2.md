# P6-WARM-2: start the computer when a person starts typing — API (2026-12-26)

Part 2 of `P6-WARMPOOL.md` (D-379, D-608). Contract **C-1289**, invariant **SEC-217**, migration
**`20261201000323_warm_starts.sql`**. Rust. **After P6-WARM-1 is merged** (same functions). Opus security review before merge.
The dashboard half is P6-WARM-3.

## Why it is not simply another wake

The terminal's wake demand is close, but copying it would break three of D-379's limits:

- `start_demand()` also feeds `pending_start`, which makes `claim_evict` stop another computer. A warm-up must **not** be in
  `start_demand()`.
- A boot stamps `last_active_at`, and the idle clock is the later of that and the last engagement (`ENGAGED_AGE`), so a computer
  started for nothing would stay up for the whole `IDLE_STOP` (30 minutes).
- `claim_starts` takes any free slot, the last one included, and the next person to send a message would wait for it.

## Change

1. **Migration.** `sandboxes.warm_wake_at timestamptz null`, `sandboxes.warm_boot boolean not null default false`;
   `sandbox_starts.warm boolean not null default false`, `sandbox_starts.warm_unused boolean not null default false`.
2. **Setting** `hosted.warm_on_intent` (section `agents`, boolean, default true, live), built as `hosted.model_translation` is;
   `deploy/helm/aurora/movable-keys.txt` and `15` with it. The dashboard shows the words of the field registry
   (`crates/aurora-config/src/fields.rs`): label "Start the computer when someone starts typing", help "The agent's computer is started at
   the first keystroke, so it is ready sooner. If nothing is sent, it stops again after about two minutes."
3. **Constants** (`aurora-core::limits`, `02 §Limits`): `WARM_WAKE_WINDOW` 60 s, `WARM_GRACE` 120 s, `WARM_AWAKE_CAP` 600 s,
   `WARM_STARTS_PER_AGENT_HOUR` 6, `WARM_CALLS_PER_PERSON_MINUTE` 20.
4. **`POST /v1/agents/{agent}/sandbox/warm`** (C-1289), beside `wake_sandbox`: session only, `can_use`, 404 as the sibling
   routes, otherwise **always 204 with no body**, whatever was or was not done. In this order it does nothing when: the
   setting is off; the agent is not hosted or is frozen; the person is over their rate; the computer is `failed`, or has
   `start_failures > 0`; its files have any pending removal order, an idle one included (a sent message still cancels an idle one).
   - `stopped`, `unprovisioned`, `stopping`: stamp `warm_wake_at = now()`, and notify due work when the last stamp is older
     than the window. The hourly budget is spent where the start is claimed (5).
   - `starting`, `running`: refresh `warm_wake_at`, and only if it matters: it is a warm boot nobody used yet, or the idle
     stop is less than `WARM_GRACE + 60 s` away. Otherwise write nothing.
   - No audit row (a keystroke is not an action), no engagement stamp, no new `sandboxes` row for an agent that has none.
5. **Start arm.** After `claim_starts`, in the same transaction and under the same runner lock, a second claim takes warm
   demands (`warm_wake_at` within the window) with the slots that are left **minus one**: a warm-up never takes a runner's last
   free slot, so a runner with one slot never warms. Same eligibility as a real start (share the SQL; do not copy it) but for
   the demand, and only `stopped`/`unprovisioned` with `start_failures = 0`. `begin_boot` learns whether the claim was warm
   and sets `sandboxes.warm_boot` and `sandbox_starts.warm`; a real claim sets false. If a real demand exists too, the
   start is a real one. A warm start is claimed only while the agent has fewer than `WARM_STARTS_PER_AGENT_HOUR` warm rows
   in `sandbox_starts` claimed in the last hour, and not while a start somebody wants is held for room on that runner.
6. **Held for capacity.** A held warm boot stays `starting`; a message or a Wake adopts it, as any start. When a warm boot's
   start ends because there was no room (the runner's `failed` with `at_capacity`, or the start bound reached while its last
   phase is `waiting_capacity`, reported by the runner or decided by the readiness sweep), it lands in `stopped`: no failure
   counted, no failure row, no backoff, `warm_unused` when nobody used it. A turn waiting stays queued and gets a real start,
   bound by its own deadline. Any other failure of a warm boot is an ordinary failure.
7. **Keep-awake reason `warm`** in `claim_stops` and in the view: `now() < greatest(warm_wake_at, running_at) + WARM_GRACE`,
   at most until `WARM_AWAKE_CAP` after `running_at` for an unused warm boot, and for any other boot until `WARM_AWAKE_CAP`
   after the idle stop would have come. An active turn, a freeze, a restart and Sleep now are decided before it, as for the
   other reasons.
8. **Unused warm boot.** `warm_boot` (cleared in the same transaction that dispatches a turn to the boot, so use is
   permanent) and no turn waiting, no terminal, SSH, Files or preview stamp, and no wake demand since this boot was claimed. When reason `warm` has ended it stops with reason `idle` at once and sets
   `sandbox_starts.warm_unused`. One SQL expression, used by 4, 6, 7 and the view. `POST …/sandbox/wake` on a warm boot that is
   `starting` or `running` clears `warm_boot`: the person asked for the computer, so it gets the ordinary idle time.
9. **Eviction** takes unused warm boots first. Apart from the held-awake ceiling, one unused warm boot per poll, a `starting`
   one included, is evicted when a real start waits and the runner has no free slot, or a real start is held for room; not
   while a computer of the runner is already stopping.
   **Runner.** The stop of a boot whose start has not ended cancels that start (queued, waiting for a permit or in the
   backend): the boot's container is discarded, no `failed` is reported, and the stop reports `stopped`.
10. **View.** `keep_awake_reasons` may hold `warm`; `computer.sleeps_in_secs` of an unused warm boot counts to its own stop,
    not to `IDLE_STOP`. `…/start-times` (C-1288) gains `warm: { starts, unused }`.

## Tests (fail first; real route, real work arms, real reports; no hand-set warm columns)

- A call on a sleeping computer starts it; a message sent while it starts runs on that same boot, and it then follows
  the ordinary idle rules.
- Nobody sends: it stops at the grace, not at `IDLE_STOP`; typing goes on: it stays, and stops at the cap.
- Full runner, and a runner with exactly one free slot: no warm start, nothing is evicted; a real start in the same poll goes
  first. An unused warm boot is evicted before an idle used one.
- Reported `held`: kept, and a message runs on that boot. No room in the end: `stopped`, `start_failures` unchanged, no
  failure row, with and without a turn waiting.
- Nothing happens, and the answer is the same 204, for: setting off, frozen, BYO, `failed`, a removal order, over the agent's
  budget, over the person's rate. 404 for someone who cannot see the agent; an API key is refused.
- Two people typing to one agent: one start, one budget unit. Wake during a warm start: ordinary idle time.
- Sleep now and freeze win over reason `warm`. A computer in ordinary use that nears its idle stop stays up while someone types.
- Route inventory, permission matrix, settings tests.

A clock may be moved with an `UPDATE` of rows the real path made (as `computer_view.rs` does), never to create the state.

## Docs (same commit, as built)

`11` (*Start*, *Keep-awake*, *Stop*), `05`, `03` (columns; `extract-schema.py --check`), `02`, `15`, `17` SEC-217 (made final),
`docs/tests/security-coverage.md`, C-1289's "planned" removed, the operator guide's page on limits (one paragraph: what it does, what
it costs, how to turn it off), OpenAPI and `schema.d.ts`.

## Gates

`scripts/dev/test.sh p6-warm-2 rust -p aurora-api <filters>` (your new tests, runner plane, sandbox wake, computer view, home
retention, freeze, terminal, settings, route inventory, permission matrix), `-p aurora-config`, `-p aurora-db`; clippy through
`scripts/dev/heavy.sh`; `cargo fmt --all --check`; `bash scripts/guards/run-all.sh`; `extract-schema.py --check`.
