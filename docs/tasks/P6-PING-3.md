# P6-PING-3: The Jira Data Center connector — mentions in the agent's projects, assignments anywhere, wiki markup with macros escaped, restricted answers (phase 6, P6-PINGS, D-493..D-495, D-519, C-1189, SEC-178)

## Why
An agent with its own Jira account should wake when someone mentions it in a comment or a description, or assigns it
an issue, and answer on the issue (`docs/tasks/P6-PINGS.md`, `P6-PINGS-JIRA.md`). Jira Data Center first, because that
is what CERN runs (D-495(b)). P6-PING-1 built the neutral side and P6-PING-2 the first tracker connector; this brief
builds the built-in connector type `jira` the same way.

Read first:
- **`docs/27-jira-connector.md` (all of it). It is normative for this brief.**
- `docs/26-gitlab-connector.md` and the `connectors/gitlab` crate P6-PING-2 merged: reuse its structure (polling task
  per presence, budget, doorbell, rotation write-back, `presence-report`, error mapping). Where code would be
  copied, move it to `aurora-connector-sdk` as a small shared helper instead; say which in the report.
- `docs/13-channels-connectors.md` §4, §4.5 (`threads` and `reactions` on `open_spaces`), **§5.13**, §7.
- `API_CONTRACTS` C-1180..C-1187, C-1189.
- `08 §8.1`.
- `17` SEC-176, **SEC-178**.
- `18 §Jira connector`.
- The Jira app's `md2jira` helper (FIX-228,
  `plugins/builtin/atlassian/skills/jira-dc/jira-dc-create-issue/scripts/md2jira`) and its cases in
  `scripts/plugins/atlassian_skills_test.sh`: the connector converts with the **same vectors**. Move those cases into
  one data file outside the package (for example `tests/fixtures/md2jira/vectors.json`, so the package itself does
  not change) that the shell test and the connector's Rust test both read.
- D-495(e) (restricted answers), D-519.

## Scope

### 1. Crate `connectors/jira` (`aurora-connector-jira`)
- **Manifest (C-1189):** exactly as `27 §Manifest`, with the `projects` presence field (a multi-select filled from the
  presence probe's `choices.projects`). The setup guide says:
  - what to create: a Jira account for the agent with *Browse projects*, *Add comments*, *Edit own comments* and
    *Browse users*, and a personal access token with an expiry;
  - that only Data Center or Server is supported;
  - how to add the optional webhook (it needs a Jira administrator).
- **Integration validate:** `GET /rest/api/2/serverInfo` without a token. Refuse `deploymentType` Cloud with the
  sentence in `27`.
- **Presence validate:** `GET /rest/api/2/myself`, the token's expiry where it can be read (`27 §The token`).
- **Probe mode:** the same, plus `choices.projects` (`GET /rest/api/2/project`, key and name, at most 500, sorted).
- **Polling, per presence** (`27 §Receiving`):
  - the project search and the per-issue comment reads;
  - mentions in new and edited comments and in description edits (changelog);
  - the account's own name only;
  - assignments anywhere through the changelog;
  - JQL dates in the account's time zone with the two-minute margin;
  - in-memory cursors starting at `now − catchup_window_secs`;
  - the 60-request budget and the slowed report;
  - the account's own comments dropped.
- **Operations:** `27 §Posting`.
  - The "Working…" placeholder (the receipt of `13 §4.5` without reactions) edited into the answer's first part; the
    rest as new comments.
  - `[~speaker]` first.
  - **Copy a restricted tag's `visibility` verbatim** to the placeholder, the answer and the failure line. A refused
    visibility posts nothing unrestricted (SEC-178).
  - **One conversation per visibility** (`27 §Posting`; found in P6-PING-2's review): a restricted tag gets its own
    `thread_ref` (`issue:<id>#visibility:<type>:<value>`), everything posted into it carries that visibility, and no
    history of `issue:<id>` holds a restricted comment. Test: a restricted tag, then an unrestricted one on the same
    issue; the second conversation's context holds nothing of the first.
  - `maybe_sent` by body equality among the account's last comments, with the comment-property marker where it works
    (`27 §Posting`).
  - `presence.deprovision` → `ok`. Everything else `unsupported`.
- **History:** description first without `after`, comments after `after`, at most 20.
- **Rendering (SEC-178):**
  - neutral Markdown → wiki markup with the `md2jira` vectors as the test table;
  - every macro opener escaped;
  - `{code}`/`{noformat}` content that can't close the macro;
  - mentions only for known users;
  - links under D-227;
  - incoming `[~name]` → `@name` with the display name as `label` (D-460);
  - the output re-check.
  - Write the conversion table in `27 §Rendering`, one row per construct of `13 §4.3`.
- **Token and rotation** (`27 §Rotation`):
  - create first: `POST /rest/pat/latest/tokens` with the current token;
  - write back;
  - delete the old token only after the write-back is stored;
  - **Rotation order** (security review of P6-PING-1): create the new token first, and revoke the old one only after
    the write-back returns `200`; then a `503 credential_check_failed` can never leave the agent without a working
    token;
  - **A renamed account** (security review of P6-PING-1): if a rotation's write-back answers
    `422 presence_account_mismatch` (renamed after the attach), delete the **new** token, keep the old one, and
    `presence-report` `renewal: "manual"`, `reason: "failed"` with the **old** token's `expires_at`, so the expiry
    warning fires;
  - on a conflict, delete the **new** token;
  - `refused` and `no_expiry` reports;
  - the token never logged.
- **Doorbell:** `POST /jira/doorbell/<integration id>/<secret>`. Constant-time compare of the segment, body never read,
  one poll per 5 s per presence.
- **Platform URL rules** as `20 §Transport`. `server_url` keeps its base path (FIX-224).

### 2. The host
- Add `jira` to `connectors/builtin` (`TYPES`, the signed manifest, `lib.rs`).
- The chart's `connectorHost.types` default already lists it (P6-PING-2); check the hook renders it.

### 3. Docs
- Update `27` with what the docs confirmed or contradicted (with the page), keep `27 §Risks` true to the code, and
  write the "what the first real use should watch for" list.

## One real check on a throwaway container, fail-safes for the rest (D-519(i))
(Changed by the owner during the lane: first written as "no real check".) The lane checks once against a throwaway
Jira Software Data Center container (`scripts/dev/jira-dc.sh`) with Atlassian's published 3-hour testing licence,
passed at run time and committed nowhere, and removes the containers and volumes afterwards. The owner provides no
accounts, so other servers are first seen in use.
- **Write the fixtures from Atlassian's published Data Center REST docs** (the REST API reference for the version
  range the docs cover, the "Using personal access tokens" page, the comment and webhook pages). Each fixture file
  names the page it follows in a comment. Do not invent fields the docs don't show; where the docs are silent, the
  fixture is the failing case of the fail-safe.
- **Every remaining *(verify)* item is a documented risk with a fail-safe**, exactly as `27 §Risks`: when a call is
  not supported, the connector reports a clear `presence-report` state and does nothing unsafe (nothing posted
  unrestricted, no token left behind, no repeated create). Each row of `27 §Risks` gets a test that proves its
  fail-safe with the failing response.
- **The owner's first real use is the live check.** Write in `27` (and in the report) what that use should watch for:
  the expiry read, whether rotation reports `automatic` or `manual`, a restricted answer, a mention resolving.
- If you find in the docs that a fact in `27` is wrong, fix `27` and the code. If it changes a contract, stop and ask
  the Orchestrator.

## Not in this brief
Jira Cloud (a later variant, D-495(b)), any core or web change, Confluence.

## Tests that fail first
Write each test before the code, and see it fail.
- `18 §Jira connector`: mentions, assignments, posting, rendering, token and rotation, doorbell, budget, error
  mapping.
- The proof column of `17` SEC-178.
- Conformance with a wiremock Jira Data Center and the `open_spaces` scenarios, with `threads: false` and
  `reactions: false`:
  - the placeholder receipt edited into the answer;
  - silence instead of the 🙊.

## Tests move with the change
- Every test or fixture that lists the built-in types is updated in the same commit.
- The `md2jira` vectors are shared, not copied: if the connector needs a vector the app's helper lacks, add it to the
  shared file and make both pass.
- Never skip, loosen or delete a test.

## Security review (before merge)
An Opus reviewer reviews against SEC-176 and SEC-178 before the merge. The checklist:
- No macro can be formed from agent text, including inside code and after the connector's own `{code}`.
- `[~name]` is written only for the allowed people.
- A restricted question never gets an unrestricted answer, placeholder or failure line.
- Every event is read back with the agent's token, and no doorbell body or path is trusted beyond the secret.
- The old token is deleted only after the write-back is stored, and only the connector's own new token after a
  conflict.
- The token never leaves the connector except to Jira and the write-back.
- Every `27 §Risks` row fails safe as written: an unsupported call never leads to an unrestricted post, a repeated
  create, or a token left valid without a report.

## Placement
- **After P6-PING-2 merges** (it reuses its structure and shares `connectors/builtin`), size **L**. One Sonnet lane
  (`rust-developer`).
- **Owns:**
  - `connectors/jira/**` (new; the workspace members line);
  - `connectors/builtin` (the `jira` type);
  - the small SDK helpers moved from `connectors/gitlab` (tell the Orchestrator before touching that crate);
  - the shared `md2jira` vectors file and `scripts/plugins/atlassian_skills_test.sh`'s read of it (if the helper
    itself must change, the atlassian package's version moves under its release rules: ask first);
  - `docs/27-jira-connector.md`;
  - `docs/tests/security-coverage.md` (the SEC-178 row).
- **Lane gates:**
  - `scripts/dev/test.sh <lane> rust -p aurora-connector-jira`, `-p aurora-connectors-builtin`, and
    `-p aurora-connector-gitlab` if a helper moved;
  - the conformance run against the wiremock Jira;
  - the `md2jira` helper's own tests;
  - `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`;
  - `bash scripts/guards/run-all.sh`.
  - CI is the full gate.

## Numbers
- D-493, D-494, D-495, D-519.
- C-1189 (implements C-1180..C-1187 on Jira).
- SEC-178 (honours SEC-175, SEC-176).
- No migration.

## Completion report
(Lane `p6-ping-3`, Sonnet, 2026-11-28/29.)

### What was built
- `connectors/jira` (`aurora-connector-jira`) as `27` describes; `jira` in `connectors/builtin` (types, signature,
  `build.rs`) and the host tests; the chart's default `connectorHost.types` already listed it (`PLANNED_TYPES` is
  gone). A wiremock Jira Data Center (`tests/conformance/connector/src/jira_platform.rs`), a conformance driver
  (`jira_driver.rs`) and s22–s24 for Jira; the shared vectors `tests/fixtures/md2jira/vectors.json` (the shell test
  reads them now; one case added, task list items, which the unchanged helper passes). `scripts/dev/jira-dc.sh`
  and the opt-in `connectors/jira/tests/live_dc.rs`.

### Moved to `aurora-connector-sdk` (commit `37daaf83`, no behaviour change; every GitLab assertion unchanged)
- `secret.rs`: `Token`, `lock`, `constant_time_eq` (GitLab's `Token`, `lock`, doorbell `same`).
- `net.rs`: `Meter`, `NetPolicy` (`from_env` is now `from_env_var(name)`), `is_public`, the public-only resolver,
  `check_host`, `normalize_server`, `server_label`, `guarded_client` (the body of `Gl::new`), `map_status` and
  `map_transport` (the platform name a parameter), `retry_after`, the extra CA bundle (GitLab's `tls.rs`, deleted,
  its test moved with it).
- `cache.rs`: `Cache`, `CACHE_MAX`.
- `unsaved.rs`: `UnsavedTokens<P: Unsaved>`, `Reservation`, `End` (GitLab keeps `Pending` and `pending()`, now a
  type alias over the generic store).
- GitLab's mention and Markdown code stayed where it is. The poll loop's pacing was not shared: Jira's loop differs.

### Fixtures: the pages followed
The REST reference 9.17 (docs.atlassian.com/software/jira/docs/api/REST/9.17.0/: serverInfo, myself, project,
search, issue, comment and its `visibility` schema, comment properties, user, attachment) and "Using Personal Access
Tokens" (confluence.atlassian.com/enterprise/using-personal-access-tokens-1026032365.html). Where they are silent
(token list and delete, `rawToken`, `expiringAt`, refusal bodies, `expand=properties`), the shapes 10.3.28 answered.

### What changed in `27` (found in the docs or on 10.3.28; no C- contract changed)
- Token names are at most 40 characters: `aurora-<12 hex of the presence id>-<date>` (the old name failed every
  create).
- A token creates, lists and deletes tokens; `DELETE` is `204` even for an unknown id; an eternal token lists as
  year **9999**; the list does not name the asking token (so the setup guide asks for one token only); a lifetime
  over the maximum is refused with the maximum (asked once more); the 11th token is `403`.
- Group restrictions exist in the documented schema but are **off by default**; a refused restriction is `400
  commentLevel` (→ `forbidden`); a `PUT` without `visibility` keeps it, `"visibility": null` **removes** it.
- A restricted comment's `message_ref` carries `#visibility:…`, so an edit after a restart still knows what the
  comment must be.
- Comment properties are at `/rest/api/2/comment/{id}/properties`; `expand=properties` on the list works.
- Search is `GET` (the documented `expand`); one unbrowsable project fails the whole JQL; search `updated` is to
  the second; the assignee changelog's `to` is the user **key**; webhooks register at
  `/rest/jira-webhook/1.0/webhooks`.
- Rendering: `[~x]` is live inside `{{monospace}}`; `{quote}` inside code inside a quote ends the quote; `\\` is a
  line break that revives an escaped macro.
- New (Orchestrator's answer): a new issue's description mention and creation-time assignment (`…:created`).
- A poll or operation straddling the old token's delete retries with the new one (found by a test failing every
  time once the suite ran alongside other crates; it would have sent `credential_dead` for a healthy account).
- Answers' files are not attached (an attachment is shown to everyone who sees the issue); the comment says so.
- D-519(i), this brief, `17` and `18` now say there was one real check.

### `27 §Risks` rows and their tests
The table in `27 §Risks` names each row's tests (all in `connectors/jira/tests/`).

### The conversion table
As shipped, in `27 §Rendering`.

### The real check
`27 §The real check`: Jira Software DC 10.3.28 (image pinned by digest, Postgres 15, Atlassian's 3-hour testing
licence from their page, kept only in the lane's scratch directory and deleted; no file or commit contains it).
Run twice, the second time on a server built from scratch by `scripts/dev/jira-dc.sh`; both passed all 18 steps
(webhook included). Containers, volumes and network removed (images stay cached). **What the owner's first real use
should watch for:** `27 §The real check`, last paragraph.

### Verification (targeted; the full pipeline is left to CI)
- `scripts/dev/test.sh p6-ping-3 rust -p aurora-connector-jira`: 93 passed, 1 skipped (the live check), three runs
  in a row, and once more on the final tree.
- Conformance `-E 'test(/s22|s23|s24|gitlab/)'`: 9 passed (fake, GitLab, Jira).
- On the final tree, `--crates aurora-connector-gitlab,aurora-connector-sdk,aurora-connectors-builtin,aurora-connector-host`
  (whole, since the helpers moved): GitLab 86 passed, 1 skipped; SDK 11 passed; builtin has no tests; host 15 passed.
  (The move's own commit message and my note to the Orchestrator said "86 SDK and GitLab tests"; 86 was GitLab's.)
- `bash scripts/plugins/atlassian_skills_test.sh`, shellcheck (podman) on both scripts, `cargo clippy
  --all-targets -D warnings` on the six touched crates, `cargo fmt --all --check` (exit 0),
  `extract-schema.py --check`, `scripts/guards/run-all.sh`: all passed. No web, route, DTO or protocol change, so
  no vitest drift guards, OpenAPI or schema regeneration.

### Fail-first evidence
- Rendering: with a stub renderer 11 of 14 tests failed (the 3 others passed only because the stub's re-check
  accepted everything).
- Guards, each broken alone in one run, then restored (`git checkout`, nothing committed): restriction check after
  posting, `reply_to` visibility, restricted history, `[` escaping in code spans, new-issue tags, the doorbell
  secret, deleting the old token before the store → 14 tests failed, each guard's own among them.
- The budget test failed on the first memo (it never got past the first issues), then passed with the `Date` rule.
- The rotation race: `an_operation_in_flight_during_a_rotation_uses_the_new_token` and
  `the_daily_check_runs_with_the_first_poll` failed before the fix.
- Other behaviour tests were written after the code they cover.

### Security notes (the checklist)
- **Macros:** the output is built from a parse tree, every text escaped, code spans escape `{}[]!`, backslashes can't
  pair, block macros can't be written inside blocks; an independent re-check; 22³ fragment sweep and 168 texts on
  real Jira.
- **Mentions:** `[~name]` only for the speaker or a user the lookup finds; names read from the parsed view and
  refused when anything could join them.
- **Restrictions:** one conversation per group or role; thread and message refs parsed strictly (round trip);
  `reply_to` read back; every stored or returned comment compared and deleted on mismatch; edits refuse a comment
  whose restriction changed; `visibility` never sent as `null`; history never crosses; unknown restrictions never
  delivered.
- **Events** are read with the agent's token (a token of another account reads nothing); the doorbell reads no body
  and no path beyond id and secret, constant-time, secret ≥ 16, never shortens a backoff.
- **Rotation:** create first; delete only after `200`; on `409` or mismatch only the connector's new token; refusals
  never retried; deletes give up after three and stop rotation; state kept host-wide per connection.
- **The token** goes to the configured server (attachment downloads take only the path of Jira's URL) and the
  write-back; it is `Token`-redacted and never logged.
- **Residuals:** a host restart forgets an owed delete or an unsaved new token (that token lives until its expiry;
  the expiry then reads as unavailable, which is reported); an edit to a comment older than an issue's newest 100 is
  missed; after a restart an edit to an older comment that already named the agent may wake it again unless it was
  answered.

### Security review round 1 (Opus): one MUST, five SHOULDs, three notes — all done
Each its own commit, each test seen failing first (the live rows ran on a second fresh server).

| Finding | Fix | Test that failed first | Commit |
|---|---|---|---|
| MUST 1: an edited comment spoke for its writer | the speaker is `updateAuthor` whenever `updated` ≠ `created` or `updateAuthor` ≠ `author`; none → dropped; the agent → skipped; history names the same writer | `receiving.rs::{an_edited_comments_speaker_is_whoever_edited_it, an_edit_without_a_named_editor_or_by_the_agent_wakes_nobody}` + live row | `ab94d7cd` |
| S1: `\|` in a link label | written `¦`; the re-check refuses any `\|` in a label. **Confirmed live: `[a\|~x\|url]` mentioned `x`** | `rendering.rs::a_link_label_never_holds_a_pipe` + live rows | `1df1c089` |
| S2: restricted threads mentioned others | only the speaker (posts, and edits from the comment's opening); others are words. Mail check: 10.3.28 mailed a non-member nothing for a restricted mention, a public one yes | `operations.rs::a_restricted_answer_mentions_only_the_speaker` + live row | `f11fdabb` |
| S3: the re-claim's text match crossed conversations | the text match needs the post's restriction; the op mark is now written **before** the restriction check, so a lost open try is still found (the old test that deleted an *unmarked* public copy now expects it left alone) | `operations.rs::{a_reclaim_never_matches_the_other_conversations_comment_by_its_text, a_comment_stored_without_its_restriction_is_deleted}` | `7fada753` |
| S4: history's description author | the creator, never the reporter (`unknown` without one) | `operations.rs::the_description_is_its_creators_never_the_reporters` | `494bffbd` |
| S5: a failed delete left the comment | retried with the current token, then queued host-wide (its own task) until gone | `operations.rs::a_comment_that_cannot_be_deleted_at_once_is_deleted_later` | `cb93f9b2` |
| Note: caches shared by presences | places and user lookups are per account | `operations.rs::one_presences_lookups_never_answer_anothers` | `22e034b5` |
| Note: `conflict()` could wait for ever | 10 minutes, then neither token deleted, rotation blocked for the version, `manual`/`failed` | `tokens.rs::a_conflict_that_never_resolves_ends_and_is_reported` | `0ac88895` |
| Note: no back-off on 5xx | doubling, held against rings | `receiving.rs::rings_do_not_hurry_a_poll_while_jira_errs` (94 searches in 2 s before) | `24280444` |

**GitLab, the same class of bug (checked, not changed):** the speaker is the to-do's `author` (who caused the
to-do), not the note's author (`connectors/gitlab/src/poll.rs`: `handle` reads `todo.author` and `mention` passes
it to `person`), so an edit that adds a mention is its editor's. One narrower window stays: the note (or
description) body is read at poll time, so if someone else edits it between GitLab making the to-do and the poll,
their words arrive under the to-do author's name; REST notes do not name the last editor (GraphQL `lastEditedBy`
would).

**Left for the re-check:** both windows above. They are closed in the next section.

**Live check:** on a second fresh server, 22 steps passed (new rows included). One earlier run on that server
stopped at an admin call right after the `[a\|~x|url]` probe, and its message wasn't captured; the two full runs
after it passed. Containers, volumes and network removed; the licence was fetched again into the scratch directory
only, and deleted.

### Re-check: the two open points
- **GitLab: the tag is dropped**, not delivered speakerless, because the core's `MessagePosted.author` is
  required and its inbox keys on it. When the note's (description tag: the issue's) `updated_at` is later than the
  to-do's `created_at`, or either time is unreadable, the to-do is marked done and counted
  (`aurora_connector_gitlab_edited_since_todo_total`), whoever made the change (REST does not say). For a
  description tag any later change to the issue drops it. Not seen on a real GitLab, including whether GitLab
  itself moves either time after filing a to-do. Doc 26 §Receiving; `receiving.rs::
  {a_tag_whose_text_changed_after_the_to_do_is_dropped, a_tag_made_by_an_edit_is_delivered}`; `80deb642`.
- **Jira history:** the description's author is its last changelog editor (doc 27 §History), from the same
  request (`expand=changelog`); `unknown` when the changelog is missing or short, or the editor unnamed. Stricter
  than asked in one case: the creator editing **after** somebody else is `unknown` too, as the other's words may
  remain. Checked against the fake only (no new Jira server).
  `operations.rs::an_edited_description_is_never_shown_as_its_creators_words`.

### For the Orchestrator (not changed here)
- **The Jira app's `md2jira` helper has two live holes** (seen on 10.3.28): `` `[~ann]` `` becomes `{{[~ann]}}`,
  which notifies; a code span holding `\{color:red\}…` becomes `\\{…`, a line break and a live macro. The connector
  blocks both; fixing the helper moves the atlassian package's version, so it needs its own task.
- The core reads a manifest's presence fields strictly: GitLab's token field carries `help`, so GitLab's whole
  presence-field list reads as empty today (harmless: its only field is the secret).
- GitLab may have the same kind of rotation race for an operation in flight (not checked).
