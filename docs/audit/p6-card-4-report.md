# P6-CARD-4 report: card lookups keep parking and grants; a proposed text is shown whole

Lane `p6-card-4` (branch `alexiri/p6-card-4`), built 2026-12-04, **not merged**, for the Opus security review
(SEC-192). Brief `docs/tasks/P6-CARD-4.md`, owner D-551. The branch first merges the finished lanes
`alexiri/p6-card-3` (b193ad05) and `alexiri/p6-card-2` (8d7bb0cf).

## 1. Parks: what is carried and what is bound

- The lookups run when the request is first received. The card with the looked-up values is the parked row's
  `summary`, as every card; nothing else of the app's answer is stored. `lookup_required` and not verified (too
  long included): refused, nothing parked.
- An identical repeat of a waiting request, or of one denied inside the cooldown, is answered **before** any lookup
  (`Holds::parked_already`).
- A consumed grant reads nothing and compares nothing. Bound as every park: agent, conversation, method,
  host:port, path, query, body digest, connection, requiring rule, tool (salted); policy is evaluated again.
- **Migration `20261201000310`**: `approvals.card_lookups bytea`, a digest of the entry's lookups, the fields that
  show them and `lookup_required`. One use: where the tool says `lookup_required`, only a grant with the current
  digest is consumed, so an approval parked before a package update required or changed a lookup is asked again.
  Without `lookup_required` the digest is not consulted. Nullable column, no backfill.
- Live hold: unchanged (read again at release, D-547). Whether a request parks is decided at receipt; a hold
  never becomes a park.

## 2. Grants and "allow for a while"

There is no time-limited "allow" button in Aurora. What the phrase covers (and the card-2 report called "allow for
a while") is the grant of an approved parked request: valid for the resume window, single use. It is now consumed
for tools with lookups as for any tool, and the parked card says so with the same `ParkedNote` and chat sentence
every parked card uses. **Always allow** (the standing grant) was already offered for these tools and is
unchanged. A request that is allowed reads nothing and shows no card (D-547). **No new kind of grant was built**; if
the owner meant a timed allow, that is a new feature.

## 3. The block value and its caps

`SummaryField.block { lines, heading?, note? }` (C-1253); `value` is then the whole text.
- A quoted looked-up value is a block when it has several lines or does not fit one 200-character row; one fitting
  line stays the quoted row it was. A comment's `suggestion` text (FIX-324) is shown the same way (it was silently
  clamped to one line before).
- Written out: invisible and bidirectional characters, a lone CR, blank gaps wider than 8 inside a line,
  indentation past 80, trailing blanks. CRLF becomes LF, noted.
- **Cap: 200 lines and 16 KiB for all blocks of one card.** 200 lines is about what a person can still read before
  deciding (a batch of four of 50); 16 KiB is that at 80 columns and bounds the row and every approvals list.
- Over the cap: the row is `not verified: too large` with a Warning; `lookup_required` refuses
  (`card_lookup_unverified`, "… Post smaller suggestions, or apply fewer at once.").
- Manifest `fields[].heading` (`{take}` placeholders, `lookup_heading_invalid`). GitLab **1.9.0** uses it.
- Hook cards cannot make blocks.

## 4. What each surface shows for a long proposal

| Surface | Shows | Allow? |
|---|---|---|
| Approvals page, chat column | heading, box of 12 lines (8 at 390 px; 4/3 each in a batch), own scroll, **Show all N lines** (up to 60 % of the window) | yes |
| Chat transcript card before the question loads | the sentence, **Read it all to decide** | no |
| Agent status rail | title, **Read it all to decide** | no |
| Delegated task's card at the origin | the notice, **Read it all to decide** | no |
| 1:1 chat platform card | whole when at most 500 characters and unchanged by the card's text handling (indented code is not), each line behind `│ `; else heading, 3 lines, the size, a link to the approval | only when whole |
| Shared-space card (D-178) | nothing of the text; says so, links the approval | no |
| `approve <code>`, a chat click, chat "Allow all once" | refused (`not_whole`) when anything cannot be shown | no |
| `aurora approvals watch` | whole up to 12 lines / 1 000 characters, else 3 lines and the size | only when whole |
| E-mail, push, browser notification | title only, as before; no actions | none |
| History, activity, audit | no summary rows | — |

Dashboard screenshots from the browser spec (not committed; `CARD4_SHOTS=<dir>` writes them again), in
`/tmp/claude-1000/-home-alex-orca-workspaces-aurora-p6-card-4/46c356de-6084-4904-af46-e345382fd12f/scratchpad/shots/`:
`one-closed-light-1280.png` (the box at 12 lines, **Show all 120 lines**, Allow once and Block under it),
`one-open-dark-390.png` (opened at phone width, scrolled to line 120, the answers still just below),
`four-light-390.png` (a batch of four, each closed to three lines under its file and line range).

A 1:1 chat card of an 81-line proposal, as the test saw it:

```
Approval needed
bot wants to Send **mail**
Proposed text   src/a.rs
                │ line
                │ line
                │ line
                … only the start is shown here: 81 lines, 404 characters in all.
Not everything is shown here: the proposed text is longer than a chat message shows. To allow it, read all of it
on its approval page in Aurora and decide there.
Open the approval  (…/approvals?focus=<id>)
Agent: bot · Expires … · Needs an approver
[Block]
```

Tightened on the way (both flagged by the P6-CARD-3 review): `approve <code>` and chat batch allows now also refuse
an approval whose rows do not all fit a card. A chat card with buttons that withholds Allow now carries a link
(before it only named the approval page).

## 5. Checks

Tests through `scripts/dev/test.sh p6-card-4`, builds through `heavy.sh p6-card-4`.

| Check | Result |
|---|---|
| `rust --crates aurora-core,aurora-summary,aurora-registry,aurora-cli,aurora-client` | 112, 59, 302, 70, 6 passed |
| `rust -p aurora-gateway card_ approval_ hold check_snapshot params_matching hygiene` | 108 passed |
| `rust -p aurora-api channels_cards approve_by_code openapi_matches approval` | 161 run: 158 passed, 3 failed (two new tests and the OpenAPI drift); after the fixes `channels_cards approve_by_code openapi_matches`: 50 passed |
| `rust -p aurora-api plugins_ peer_ builtin one_sentry` | 164 passed |
| `web vitest` (whole suite) | 317 files, 4555 tests passed |
| `web playwright e2e/p6-card-4.spec.ts --project=mocked` | 8 passed (one long suggestion and a batch of four; 1280 and 390 px; light and dark; axe; no horizontal scroll) |
| `pnpm typecheck`, `lint` (0 errors, 7 warnings in files this branch does not touch), `build` | passed |
| `scripts/plugins/check-builtin.sh` (run with `bash`, through `heavy.sh`) | all 16 ok |
| `cargo fmt --all --check`; `cargo clippy -D warnings --all-targets` on core, gateway, api, hookhost, client, cli, summary, registry, db | clean |
| `scripts/guards/run-all.sh`; `extract-schema.py --check` | passed; up to date |
| Generated | `web/openapi.json`, `web/src/lib/api/schema.d.ts` |

## 6. Not run, and open

- **Found, older than this task: the least-privilege gateway role cannot look up grants or park.**
  `aurora-db/src/grants.rs` gives the role `SELECT (id, status, gateway_instance_id)` on `approvals`;
  `ready_grants` and `insert_parked` read more, and a role granted by `apply_gateway_grants` is refused
  `SELECT id, fp_salt, fingerprint, …` (SQLSTATE 42501, checked with a temporary statement in
  `gateway_grants`). `docs/03 §approvals` says the role gains those columns. By the code, such a gateway answers
  `503 approval_store_unavailable` to ask-level requests of hosted conversations (not run end to end). This
  branch makes tools with lookups do the grant lookup too, so under such a role the GitLab apply tools, held
  and working before, would be refused like every other asked tool. It fails closed.
  **Not fixed here (the lane's choice):** the question went to the coordinator, which had stopped; adding the
  grants widens a database role, which D-551 does not cover. **Recommended before this branch ships to such a
  deployment: a small FIX** adding to `grants.rs` the columns `docs/03` lists plus those the park statements
  read (`id`, `fp_salt`, `fingerprint`, `card_lookups`, `status`, `parked`, `deadline`, `decided_at`,
  `created_at`, `workspace_id`, `agent_id`, `conversation_id`, `resume_state`, `resume_expires_at`; never
  `summary`), with `gateway_grants` running the real statements.

- `card_gitlab_live` and `live_ce` against a real GitLab: not run (expectations of the ignored `card_gitlab_live`
  were updated by hand and have **not** been executed).
- No real chat platform: how Mattermost renders a multi-line field value is not shown by a test.
- The whole gateway, API and supervisor crates and the workspace; `scripts/e2e/*`; GitHub CI.
- **Master has moved** (FIX-329 with GitLab 1.8.0, P6-XORG-3). A trial merge conflicts in `docs/17-security.md`,
  `docs/90-decisions.md`, `docs/PROGRESS.md`, `docs/tests/security-coverage.md`, GitLab `plugin.yaml` (take 1.9.0
  and FIX-329's new tool) and the suggestions skill. Migration number 000310 is free on master.
- For the reviewer: request headers are not part of a park's fingerprint, so a card field or lookup variable read
  from a header is as of receipt (true of every parked card; no built-in package has a header lookup variable;
  CalDAV shows two header fields).
- Other values still cut as before, outside D-551: ordinary one-line card rows (a commit message over 200
  characters) and outgoing-webhook slot values (500, with the full length).
- A suggestion in a comment (a tool without `lookup_required`) over the cap is approvable with
  `not verified: too large`, as the brief says; none of its text is shown.
- An older API replica reading a block shows the value as plain text; upgrade the API with the gateway.
- While testing, `scripts/dev/test-pg.sh up` found the shared test Postgres unresponsive after a run of mine was
  stopped at a time limit, and recreated it (its own behaviour).
