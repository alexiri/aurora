# P6-CARD-1: approval cards that show what a request points at — the format, the gateway lookups, the release re-check (phase 6; owner D-546, D-547)

Read `docs/tasks/P6-CARDLOOKUP.md` first (the proposal and the owner's answers; every recommendation was accepted). This brief
builds the core. P6-CARD-2 (Indico, the sweep) and P6-CARD-3 (GitLab apply) build on it and wait for it.

## The mechanism, as built here
A package may declare, per approval entry, **lookups**; a card field may take its value from one.

```yaml
approvals:
  cancel_booking:
    title: Cancel a booking
    lookups:
      booking:
        vars:                                  # what the template may use: values of the HELD request, each validated
          id: { source: path, segment: 4, pattern: "^[0-9]{1,12}$" }
        get: "/rooms/api/bookings/{id}"        # GET only, the held request's own host (and instance base path), no query unless declared in the template
        take:                                  # JSON pointers into the 200 answer (the existing `json` decoder rules)
          room: /room/full_name
          start: /start_dt
    fields:
      - { label: Room, source: lookup, lookup: booking, take: room }
      - { label: Starts, source: lookup, lookup: booking, take: start }
    lookup_required: false                     # true: refuse the request instead of asking when a lookup could not verify
```
`vars` reuse the existing field sources (`path`, `query`, `header`, `body` with steps) plus a **mandatory anchored `pattern`**
(digits, a uuid, a slug...; bounded length) so a value can never add a path segment, a query, a second host or `..`.

## Where it goes (found in the code; verify)
- **Manifest model**: `crates/aurora-registry/src/manifest/model.rs` (`Approval` ~1044, `Source` ~1067): add `lookups`,
  `lookup_required` and `Source::Lookup`. Sanitizer `manifest/sanitize.rs`, linter `validate/mod.rs` (~844-912: model the checks
  on `Source::Header`), limits in `crates/aurora-core/src/limits.rs` (new `CARD_LOOKUPS_MAX = 2`, `CARD_LOOKUP_RESPONSE_MAX = 64 KiB`,
  `CARD_LOOKUP_WALL_MS`, a per-card total budget; take values from the proposal, justify any change in the report).
- **Linter must refuse**: a `get` that is not a path starting with `/`, contains `//`, `..`, a scheme, a host, `?`/`#` unless
  the template itself declares the query, or a variable not declared in `vars`; a var without an anchored bounded pattern;
  more than `CARD_LOOKUPS_MAX` lookups per entry; a `Source::Lookup` naming a lookup or `take` that does not exist; a lookup on an
  entry whose tool has `hooks` only; any non-GET. A lookup never names a host: it is the held request's own.
- **Manifest diff** (`crates/aurora-registry/src/diff.rs` `widens`): adding or changing a lookup is a **widening** that an
  instance admin approves, like a new host or tool (it widens what the gateway reads for the package). Show the lookup's path.
- **Card engine**: `crates/aurora-summary/src/template.rs` (`summarize`, `source_value` ~469, `run_steps` ~510): the template
  stays **pure and synchronous**. The gateway runs the lookups first and passes their results in `Input` (a new map
  lookup-name -> `Verified{values}` | `NotVerified{reason}`); `Source::Lookup` reads from it. A not-verified field shows
  **"not verified: <reason>"** (reasons from a closed list: could not be read, timed out, answered with an error, did not contain
  the value, too large) and a `Warning` field (as `two_readings` does) is pushed first. Never the id as a fallback. Values are
  clamped like every platform value (quoted text, no markup).
- **Executor**: new gateway module (`services/aurora-gateway/src/lookup.rs`), called from the approval hold
  (`decide.rs` step 8 -> `hold.rs` `build_summary` ~254; `build_summary_hooked` too). **Central design question:** the hold
  runs on the first pass *before any credential is opened*. A lookup needs the connection's credential. Decide, document and
  have the reviewer attack: open the credential only inside the executor, through the same resolution, refresh and injection code
  as a normal request (`inject_and_route`, `finalize_request`, `Upstream::send` through the `Guard`: SSRF and private-address checks,
  instance base path D-467 via the one resolver, self-hosted allowance D-511); never keep, log or put it in a card or an audit
  row; a refresh failure is "not verified". No redirects followed. Status other than 200, a body over the cap, invalid JSON, a missing
  pointer: not verified.
- **Policy**: a lookup is not a tool call and is not itself held or policy-evaluated, but it runs **only for a request policy has
  already decided to ask about** (a denied request never looks anything up), only for the tool whose package declared it, with the
  connection the request would use. It counts toward the connection's rate limit (find the nearest hook in
  `services/aurora-gateway/src/ratelimit.rs`; `take_webhook` ~138 is the closest) and is written to the request log
  (`RequestLogRow`, `reqlog.rs`) as a gateway-made read with the lookup's name and the approval, not as an agent request.
- **Release re-check** (`decide.rs` second pass `handle_with(again, Some(released))` ~1790, `tests/it/hold_recheck.rs`): at release the
  lookups run again; if a card value differs from what the approval's stored summary showed (or a lookup that verified now
  fails), the request is **not executed**: it goes back to ask with a new card (as a changed policy does), is not charged twice
  (`NoCount`), and the audit says why. A package without lookups behaves exactly as today.
- **lookup_required**: when set and any lookup of the entry is not verified at hold time, the request is refused with a stable
  error code and a plain sentence the agent can read (no approval is created); the same at release.
- **Fixtures**: the package fixture runner (`aurora-gateway check-snapshot`, `scripts/plugins/check-builtin.sh`) records upstream
  and makes no real calls. Extend the fixture format with per-lookup mocked answers (`lookups: { booking: { status: 200, body: {...} } }`)
  and expected lookup requests, so packages can test their cards, including a failing lookup and a hostile value.

## Security (Opus review before merge; new SEC-188)
Attack list for the reviewer: the credential at hold time; SSRF and path injection through vars (patterns, encoding, unicode, `%2e`, `%2f`);
host and base-path confusion; redirects; a hostile answer (huge, deep JSON, non-JSON, strings that forge a card line, bidi, control
characters, markup); the card showing a value for a different object than the one released (the re-check); a lookup used as a read oracle
(what an agent can make the gateway read and who sees it: approvers only, only the declared `take`s, clamped); lookups of a request
policy denied; timing and amplification (two lookups per card, caps, budget, concurrency with many holds); the audit and counters;
the old rules for cards (repeated fields, folded names, form bodies) still hold; old packages and old gateways (a gateway that does not know
`lookups` must refuse the snapshot, as for an unknown mechanism, `06 §Registry snapshot`; additive in contract 1, `min_core`).

## Tests
Registry linter (every refusal), diff (a widening), summary (verified, not verified per reason, clamp, hostile text), gateway
integration (`services/aurora-gateway/tests/it/`: hold with a lookup, failing/timeout/oversize/redirect, `lookup_required`,
release re-check changed and unchanged, denied request makes no lookup, counters, request-log row), fixture runner. Targeted only.

## Docs
`06 §Approval holds`, `09 §approvals` and the format reference, `18`, `API_CONTRACTS.md` (C-1242..C-1245), `17-security.md` and
`tests/security-coverage.md` (SEC-188), PROGRESS and FEATURES. Agent-facing text cites no internal ids (D-483).

## Not in this brief
Any package's lookups (P6-CARD-2, P6-CARD-3). A hook with egress.
