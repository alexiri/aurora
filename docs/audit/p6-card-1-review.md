# P6-CARD-1 security review (Opus, 2026-12-02, lane p6-card-1)

Reviewed: `git diff master...HEAD` on `alexiri/p6-card-1` (brief 25a8386b, build d19a2886..1265b4b3 over master
44a05ecf), read in full, not from the builder's report (`docs/audit/p6-card-1-report.md`). The rules of the
FIX-322/323 and FIX-324 reviews were checked again on the lookup variables. SEC-188 in `17-security.md` and
`tests/security-coverage.md`. The feature makes the gateway send a request with a person's credential on the
strength of what an agent sent, so the review compared the lookup's credential path, line by line, with the one of
a normal request (`handle_with` steps 9 to 12).

## Findings and changes

| # | Severity | Finding | Change |
|---|---|---|---|
| 1 | **High** | **The lookup's credential could go where a request to the same path would not take it.** `one_lookup` injected with the held request's host entry and checked `instance_guard` against the held request's registration, but its own path was never identified. A read tool of the app may serve a path outside the entry's `path_prefix` (tools are not bound to the entry's prefix): on a host shared by several apps under different prefixes, or with no claim at all for that path, the lookup sent this app's credential to a path where a request would carry another app's credential or none. The same for a lookup path under another registration's base path on the same host. Proved by test (the read went out before the fix). | The lookup's full path now goes through the one identification requests use (`identify_request`: host entry, registration, app path, person-pinned server) and must be served by the **same** host entry under the **same** registration with the lookup path as its app path (`decide/card_lookups.rs::served_alike`); else nothing is sent ("could not be read"). The fixture runner checks the same with the functions it uses for a case's request. Test `card_lookups::a_lookup_outside_the_host_entry_that_serves_the_request_sends_nothing` (fails without the fix). 134d3d38 |
| 2 | Medium | **The connection's secret could reach the card.** Only credential values placed in the address were needles (FIX-104). An app that echoes its bearer token, API key or password in a field a `take` points at (reflecting servers, debug endpoints, a person-pinned server, D-275) put it on the card, which approvers see, not the connection's own agent. | Every secret value (declared secret fields and `access_token`/`refresh_token`/`id_token`), raw, percent-encoded, base64 and base64 of `user:secret`, is a needle for the answer's headers and body (`Exec::secret_values` + `inject::secret_needles`, as for a person-pinned server). Test `an_answer_that_echoes_the_credential_is_not_shown` (raw and base64; fails without the fix). 134d3d38 |
| 3 | Medium | **A lookup variable read the first of a repeated header.** `X-Booking: 42` + `X-Booking: 43`: the card named booking 42 while a receiver that reads the last (or joins) acts on 43, the same class as FIX-322's repeated query names. | A header given more than once gives no value to a lookup variable (nothing sent, "could not be read"). Test `a_header_given_twice_is_no_lookup_variable`. 134d3d38 |
| 4 | Low | Parity with a normal request: a read tool's `refuse_query` and `body_check` (which refuse an agent's request first) did not apply to the lookup; a lookup path the gateway intercepts (a token endpoint answered locally) would have been sent upstream. | `read_tool_accepts` (gateway and fixture runner); an intercepted path is never sent. Test `a_read_tool_that_refuses_a_query_refuses_the_lookups`. 134d3d38 |
| 5 | Low | The base path was derived as `path.strip_suffix(app_path)`: for a request to the base path itself (app path `/`) it was empty, so the lookup lost the base path (the gateway then refused it at `instance_guard`, a false "not verified"; the fixture runner showed a wrong URL). | Both use the registration's own base path (D-467). Fixture test `a_request_to_the_base_path_itself_keeps_the_base_path_on_the_lookup`. b74f6b30 |
| 6 | Low | A lookup's request-log row said `injected = 1` even when nothing was sent (no read tool, another destination, a limit). | `injected` is 1 only when the request may have left with the credential (a timeout counts as sent). Asserted in tests 1 and `the_read_is_logged_…`. b74f6b30 |
| 7 | Low | The admin's widening line showed the lookup's path but not what it takes and shows. | `Widening::Lookup` carries the `take` pointers; `GET /v1/admin/plugins/{id}` says "reads <get> with the connection and shows <pointers> of the answer on the approval card of <tool>" (C-1242 text updated). Tests `reg` `lookups::adding_or_changing_a_lookup_is_a_widening`, `aurora-api` `plugins::dto::tests::a_lookup_widening_names_its_path_and_what_it_shows`. b74f6b30 |

## The credential sequence, compared with a request's

What `one_lookup` now does the same way as `handle_with`, through the same functions: the winner of the normal
candidate selection (granted to the agent, transport rule, `x-aurora-connection`); the one identification of the
path (finding 1); `instance_guard` and `tenant_guard`; `reauth_required`; `context_map`; `ensure_fresh` (spawned,
so a lookup's 3 s timeout cannot cancel a refresh halfway; a failure is "not verified", no account-health line);
`get_connection`; `Exec`; `inject_and_route` and `finalize_request` on an empty header map (so there is no agent
header to strip, and no `x-aurora-*` reaches the upstream); `self_hosted_allowance` (D-511) from the serving
registration and the connection's instance; `Upstream::send` through the same `Guard`, egress proxy and extra CAs
(its own pool); hyper follows no redirect. What it does differently, on purpose: no stale retry, no transform, no
projection (only the declared pointers are read), the stricter echo check (finding 2). The sequence is still a copy
of about 60 lines rather than code shared with `handle_with`: factoring it out would touch the early returns of the
request path for every request; the copy is now pinned by tests on each divergence found. Recommended follow-up,
not done here: extract steps 9 to 12 into one function both call.

## Reviewed, sound, unchanged

- **Reach of the hold-time read:** only for `needs_approval` (a denied, eval read-only, BYO-refused or body-refused
  request returns before step 7b), only for the matched tool's own approval entry, with the request's winner; no
  connection or a secret winner: nothing sent. A tool with lookups is never parked or granted, so no earlier
  approval can execute a changed request without a re-read (both guards `tool_approval.is_none()`).
- **Release:** the second pass reads again before anything is injected; a changed value, verified to not verified
  and the reverse each re-hold (`NoCount`, no second charge, row `approval_card_changed`); not verified twice runs
  (the person accepted "not verified"); `lookup_required` refuses at hold and release; the comparison is with what
  the same pass built the stored card from (`lookup_keys` of the same results, the clamped values). A policy that
  now allows without asking executes without comparing (nobody needs to be asked). Each re-ask needs a person: no
  loop without one.
- **Address:** the closed pattern grammar admits only `[A-Za-z0-9_-]` with 1..128 characters, so `%2e`, `%2f`,
  `%00`, double encoding, unicode, backslashes, `?`, `#`, `/` and empty values cannot match; the rendered path is
  rechecked as a whole; a path variable is the raw segment (a percent-encoded id fails its pattern: fail closed);
  query and body variables share the FIX-322 doubts (repeated, folded, form-shadowed, multipart, truncated).
- **Answers:** non-200 (redirects included), `Content-Encoding` other than identity, a `Content-Length` over
  64 KiB, a body that grows past 64 KiB (never cut), a slow or endless body (the 3 s wall), non-JSON, JSON deeper
  than serde's limit, a repeated name, a missing, null, non-scalar or blank value: each a closed reason.
- **The card:** "not verified: <reason>" from the closed list, the Warning row first (it survives the chat card's
  field cut), the id never in a name's place, values through the same `one_line` clamp as every card value (no
  newline, control, bidi or format character; 200 characters), so no value forges another row; the old rules hold
  and the lookups' variables are added to them (stricter only).
- **Rate and amplification:** two reads per card at the hold and two at release, 60/min and 5 000/day per
  connection on the shared counters (a failing store is "not verified"), 16 in flight per gateway, 3 s each.
- **Compatibility, tested against master's own parser:** a snapshot JSON with `source: lookup` and one with only
  `lookup_required`, parsed by the registry code of master 44a05ecf (a scratch worktree, an example binary, nothing
  committed): both **refused** (`unknown variant lookup`, `unknown field lookup_required`), the same snapshot
  without them accepted. An old gateway therefore keeps its previous snapshot, as for an unknown mechanism.
  Old packages: unchanged bytes and hash (builder's test). The manifest diff treats a new or changed lookup as a
  widening (and now shows the takes).
- **The builder's shell edits:** the module registrations in `tests/it/main.rs` (gateway, summary, registry), the
  test module appended to `ratelimit.rs` and the assembled `lookup_cards.rs` are clean; every removed line of the
  diff is an intended replacement; the PROGRESS "Next free" line kept its whole history.
- **The 13 failing gateway tests:** this machine has only `lo` and a public IPv4 address; the tests `expect` a
  private IPv4 interface in their setup (`tests/it/common/mod.rs:68`, `tests/it/apps/self_hosted.rs:21`) and stop
  there, before any gateway code runs, and the branch changes none of the guard, upstream, route or refresh code.
  Environment, not a regression (GitHub CI has such an interface).

## Left, and why (owner decisions)

- **A one-bit oracle with `lookup_required`.** The agent can tell a quick `card_lookup_unverified` refusal from a
  hold: one bit per request (does the object exist and carry the taken values) about what a read tool of the app
  can read under the connection's scopes, even when the agent's own grant does not include that read tool.
  Bounded by 60/min per connection, each a request-log row. Options: (a) accept; (b) **recommended**: before a
  lookup, evaluate the read tool against the agent's policy and read only what the agent could read itself (also
  closes the next item); (c) hold anyway and let the card refuse. The brief said lookups are not policy-evaluated,
  so this is the owner's call.
- **A workspace rule that blocks the read tool does not stop the lookup** (brief, Q-P6-CARD-3 (a)): approvers see
  what the package declared. Option (b) above changes that.
- **Request-log attribution.** A lookup row carries the agent's identity and turn, so it shows in the agent's
  activity and can be a friction report's evidence (`operation: lookup:booking`). A dedicated `lane` needs a
  migration (partitioned table). Keep, or ask for the lane.
- **Takes beyond a read tool's response projection.** A `take` may read a member the read tool's `project` keeps
  from the agent; it is shown only to approvers and the admin now sees the pointers. Accept, or require takes
  inside the projection.
- **Pre-existing, not lookup-specific:** a card field with `source: header` shows the first of a repeated header.
  Small follow-up FIX (show no value and a warning, as for repeated query names).
- **Shared code** for steps 9 to 12 (above).
- **Not shown by a test here:** the private-address guard on a lookup (no private interface on this machine),
  a refresh failing against a real token endpoint mid-lookup, many holds at once on Postgres or Redis counters,
  the real apps (P6-CARD-2, P6-CARD-3).

## Checks

On b74f6b30, tests through `scripts/dev/test.sh p6-card-1`, builds through `heavy.sh p6-card-1`:

- `cargo fmt --all --check`: clean.
- `cargo clippy -p aurora-gateway -p aurora-registry -p aurora-summary -p aurora-core -p aurora-api --all-targets
  -- -D warnings`: clean.
- `aurora-gateway` whole crate: 563 run, 550 passed, 13 failed: all 13 are `apps::self_hosted::*` (9) and
  `refresh::*` private-host (4), panicking in setup with "this test needs a network interface with a private IPv4
  address" (the same 13 the builder saw; see above). `card_` filter: 23 passed.
- `aurora-registry` 294 passed, `aurora-summary` 45 passed, `aurora-core` 112 passed.
- `aurora-api` `a_lookup_widening_names_its_path_and_what_it_shows`: 1 passed.
- The two key fix tests fail with their fix disabled (checked by a temporary switch, removed).
- `scripts/guards/run-all.sh`: all guards passed. `python3 scripts/extract-schema.py --check`: up to date.
- `scripts/plugins/check-builtin.sh` (all packages, rebuilt binaries): all 16 ok.
- Master's parser on a lookups snapshot: refused (above).
- Not run: web tests (no web change), `scripts/e2e/*`, GitHub CI, the whole workspace.
