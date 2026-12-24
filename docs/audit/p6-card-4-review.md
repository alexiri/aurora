# P6-CARD-4 security review (Opus, 2026-12-04, lane p6-card-4)

Reviewed: `git diff master...HEAD` on `alexiri/p6-card-4` (build up to 9a55033e, which carries P6-CARD-3 and
P6-CARD-2), read in full, concentrating on what P6-CARD-4 added; the builder's report
(`docs/audit/p6-card-4-report.md`) was checked, not taken on trust. The P6-CARD-1 and P6-CARD-3 reviews hold.
Owner decision D-551 (lookups keep parking and grants; looked up once at receipt; a live hold reads again at release;
a long proposal is shown whole, never approvable when any of it cannot be seen). SEC-192 in `17-security.md` and
`tests/security-coverage.md`.

Local master (FIX-329, P6-XORG-3, FIX-330's brief) was merged in first (a8dab8d9): GitLab app 1.9.0 with FIX-329's
blob read tool and the card lookups; the suggestions skill keeps FIX-329's "when to post" description and the
hint instructions; decisions D-550..D-553, SEC-191 and SEC-192, counts recomputed as column sums.

## Findings and changes

| # | Severity | Finding | Change |
|---|---|---|---|
| 1 | **Medium** | **"Allow all once" in a shared space allowed a proposed text nobody there could see.** A chat click was judged as if its card were a 1:1 card (`chat_rows(summary, false)`). A shared space (D-178) shows no row and no proposed text, but a batch member without a proposed text still gets "Allow all once" there. When another member of the batch proposes a short text that a 1:1 card would show whole, the click passed the check and allowed it, though no card in that space ever showed it. The same held for an Allow token of such a member clicked there. | A click is judged by the space it came from: the thread link the approval's cards go to (`fanout::card_link`, the peer task's card home included); a click from that link's 1:1 space by what its card shows, from its shared space by D-178 (no proposed text is allowable), from any other or unsaid space by both. Test `channels_cards::a_shared_space_allows_no_proposed_text_by_batch_or_token` (shared: batch and token refused, nothing used up; 1:1: the same batch is allowed). 40d059d2 |
| 2 | **Owner decision, now granted** (older than this task) | **The least-privilege gateway role could not park or look up grants.** Verified as the role (`apply_gateway_grants`, then the real statements): `ready_grants` (master's and this branch's), `consume_grant`, `parked_answers` and every statement of `insert_parked` failed with 42501; the live hold's insert and the status read worked. | On the owner's word (D-554: the column grants are added in this branch before merging): column `SELECT` on exactly what those statements read (below); `03` matches the grant. Test `gateway_grants::the_role_parks_and_consumes_grants_and_reads_no_card` (a park, its repeat, approval by the owner, the grant found and consumed once, the deny cooldown, the live hold, all as the role; `summary`, the request line, `rule_logical_id`, the decider and `*` still 42501). 37fe3564 |

### The gateway role, precisely (finding 2)

- **On master** under the role, every request asked about in a conversation (a hosted agent's) was refused
  `503 approval_store_unavailable`: the grant lookup runs on every `needs_approval` verdict and fails. Only a tool with
  card lookups skipped it, and on master no built-in package declares lookups, so no built-in tool asked about there
  worked. Requests without a conversation (held live, never parked) were unaffected.
- **On this branch before the fix**, the ten tools that now declare lookups (GitLab `apply_suggestion`,
  `apply_suggestions`; Indico `create_booking`, `cancel_booking`, `cancel_booking_occurrence`, `add_favorite_room`,
  `remove_favorite_room`; Atlassian `update_content`; Grafana `delete_alert_rule`; Sentry `update_issue`) would have
  joined them, since they now look up grants too. Against master no tool that worked stops working; against the
  P6-CARD-2/-3 state, these ten would have.
- **Granted now**: `SELECT (id, status, gateway_instance_id, workspace_id, agent_id, conversation_id, parked, fp_salt,
  fingerprint, card_lookups, deadline, decided_at, created_at, resume_state, resume_expires_at)` on `approvals`.
  `03` used to list `method, host, path, rule_logical_id` too: no statement reads them (the fingerprint is compared in
  the gateway, not in SQL), so they are not granted and `03` no longer lists them. `consumed_at` and `updated_at` are
  only written. The table-level `INSERT, UPDATE` already covered the park's insert and the consume; no other table is
  short (the advisory lock functions are granted; the role's test runs every statement).
- **Existing installs**: `aurora-api migrate` re-applies the grants (idempotent) after the migrations, and the Helm
  migrate Job runs on `pre-install,pre-upgrade`, so an upgrade needs nothing else. The bundled Postgres creates the
  role by default (`aurora.gatewayRoleAuto`), so default Helm installs were affected.

## Reviewed, sound, unchanged

- **What binds a parked approval to the request released.** The park fingerprint (agent, conversation, method,
  host:port, path, query, body digest, connection or secret, requiring rule, tool; salted) is the same for tools with
  lookups as for any; policy is evaluated again before the grant lookup. A grant for one body, path, query or
  connection consumes nothing for another. Request headers are not bound, as for every park; the context hint is
  stripped and never forwarded, so a grant used with another hint (another merge request) sends the very request that
  was approved (GitLab suggestion numbers are server-wide, and the apply tools refuse a query and any body but their
  JSON). No built-in lookup reads a request header (`hdr0`); CalDAV shows two header fields on cards, as before.
- **App or manifest change between park and release.** `card_digest` (lookup declarations, `lookup_required`, the
  fields that show them; `BTreeMap`/`BTreeSet`, so stable) is stored in `approvals.card_lookups`. Where the tool now
  says `lookup_required`, only a grant with the current digest is consumed: a park made before a package required or
  changed its lookups, or by a tool without lookups (NULL), is asked again. Without `lookup_required` nothing is
  compared, as for any tool (a package update is not bound for other tools either).
- **`lookup_required` bypass.** Unverifiable at receipt, too long included, is refused and parks nothing (every
  parked row of such a tool had a fully verified card). A grant, standing "Always allow" or the Act level lets a
  request through without a card, as D-547 decided for allowed requests.
- **A live hold** is read again at release and compared (P6-CARD-1); parking is decided at receipt (`park_on`), so a
  hold never becomes a park. A hold that cannot buffer the body or depends on the speaker stays a live hold.
- **The stored card for another request.** `parked_already` and `insert_parked` match only the same fingerprint, in
  the same workspace, agent and conversation; a repeat gets the existing row's id and its own card, never another's.
  The repeat check runs before any lookup.
- **Migration `20261201000310`** adds one nullable `bytea` column: no rewrite, no backfill, safe on a populated
  table. Rolling upgrade: an old gateway names its columns, ignores the new one, never parks or consumes for a tool
  with lookups (holds it live and reads again), so it is stricter; a new gateway beside it consumes only digests it
  wrote. An older API replica shows a block's value as one plain row (the builder's note), and an older API's
  transcript event has no `read_whole`, so the web chat card would offer Allow once without the text during the
  roll: upgrade the API with the gateway, as the report says.
- **The block value.** Built only by the template from looked-up or proposed (body) texts; hooks get
  `SummaryField::line`. Written out: invisible and bidirectional characters, lone CR, wide gaps, deep indentation,
  trailing blanks; `block_text` is idempotent, so `clamp` keeps it. The dashboard renders it as one React text node in
  a `<pre>`; chat puts `│ ` before every line and shows it whole only when the card's own text handling leaves it
  unchanged; the terminal prints `| ` before every line and strips control characters. No markup, row or button can be
  forged.
- **Every surface.** Dashboard: the closed box holds the whole text with its own scroll and "Show all N lines", so
  Allow is pressed on a card that shows all of it; the batch of four each closed to 3–4 lines. Chat: Allow only when
  whole (and, finding 1, in the space clicked); `approve <code>` is typed in a space where the conversation has a
  link and judged by that space's kind. Terminal: no approve unless printed whole. Status rail, delegated-task card,
  chat loading card: "Read it all to decide". E-mail, push: title only, no actions. History and activity: no rows.
- **The cap.** 200 lines and 16 KiB for all blocks of a card, counted after writing out; a block that does not fit is
  "not verified: too large" and refuses for `lookup_required` with a sentence asking for less; the template's budget
  and `clamp`'s agree.

## Left, and for the owner

- **Dashboard "Allow all N once"** (older than this task) decides every pending member of the batch, including one
  that arrived after the page loaded or that the truncated list did not render. With D-551 that can allow a proposed
  text not yet on screen. A fix would send the ids the person saw; not done here (outside D-551's scope, changes the
  batch API).
- A long **commit message** on the apply cards is an ordinary row and is still cut at 200 characters (the builder's
  note); it is what the commit says, not what it changes.
- The refusal for a too-long text says "Post smaller suggestions, or apply fewer at once" for every tool with
  `lookup_required`; only GitLab's tools have such texts today.
- Not run: `card_gitlab_live`, `live_ce` (no GitLab CE was started for this review: nothing in the GitLab requests
  changed since the P6-CARD-3 review's probes); a real Mattermost rendering of a multi-line field.

## Checks

Run after the merge and the fixes. Tests through `scripts/dev/test.sh p6-card-4`, builds through `heavy.sh p6-card-4`.

| Check | Result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy --all-targets -D warnings` on api, db, gateway, summary, registry, cli, client, core, hookhost, supervisor | clean |
| `rust --crates aurora-gateway,aurora-summary,aurora-registry,aurora-cli,aurora-client,aurora-core` | gateway 572 of 573 (below), summary 59, registry 302, cli 70, client 6, core 112 passed |
| `rust -p aurora-api channels_ approval approve_by_code openapi_matches plugins_ peer_ builtin` | 573 passed |
| `rust -p aurora-db gateway_grants schema` | 10 passed (after cc3d2806; before it `schema_matches_spec::migrated_schema_matches_03` failed: the build had added `approvals.card_lookups` without its row in `03`) |
| `web vitest` (whole suite) | 317 files, 4558 tests passed |
| `pnpm typecheck` | passed |
| `web playwright e2e/p6-card-4.spec.ts --project=mocked` | 8 passed (390 px and 1280 px, both themes, axe, buttons reachable, no horizontal scroll) |
| `scripts/guards/run-all.sh`; `extract-schema.py --check` | passed; up to date |
| `scripts/plugins/check-builtin.sh` (after the merge and at the end) | all 16 ok |

The one gateway failure, `governance::llm_bedrock::llm_bedrock_large_body_from_a_full_client_socket_is_answered`,
fails every time on this machine with "no attempt found the client socket full: nothing was exercised" (its
precondition, a full socket buffer, does not occur here). The branch changes nothing in the LLM lane or that test;
CI decides.
