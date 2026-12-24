# P6-DETAILS: see what the agent did — full tool calls, subagents and thinking in the web chat (2026-12-23)

## Owner (2026-12-23)

The owner objected to not being able to see the full tool call and output, or to follow the subagent chats: other tools
such as Orca.dev show all of these, and it is good to see what the agent actually did and its internal monologue. The
owner saw no actual privacy problem in this, since the person can already talk to the agent and see its output.

Asked to confirm showing full tool input and output, subagent threads and thinking to **everyone who can see the
conversation, including workspace owners in members' direct chats**, with thinking stored, the owner confirmed it. This
is the explicit confirmation that widening a restriction needs (D-539). It covers those readers and the web chat,
nothing else.

Decision D-605, contract C-1286, SEC-213, migration `20261201000320`.

## Today (read at master 98474b84)

- `docs/10` §Transcript events: `tool.started.summary` is "sanitized ≤200; never raw arguments", since the first spec
  commit (5e3a19b4), with no reason recorded.
- Adapters (`services/aurora-supervisor/src/adapters/*/stream.rs`) cut tool input and output to `SUMMARY_MAX` = 120
  before they leave the sandbox. The rest never reaches the API.
- `claude_code/stream.rs` `map_line` drops every line with a non-null `parent_tool_use_id`; `opencode/stream.rs` ignores
  events of a session other than the turn's.
- `thinking.delta` reaches the browser over SSE. `web/src/lib/chat/transcript.ts` `applyEvent` ignores it. Never stored.
- `web/src/components/chat/tool-call-group.tsx` shows one line per call; it can't be opened.

## The rule that shapes everything

Details are a **separate stream and a separate table**. They never become transcript events. `tool.started`,
`tool.finished`, `text` and their summaries stay byte for byte as they are, so chat platforms, trackers, email, peer
reports, evals, the timeline, notifications, search and the agents' own tools can't pick details up by accident.

## Build, in three commits (each green on its own)

### Step 1 — Tool calls

**Supervisor.** A new `HarnessEvent` with wire kind `detail`, beside the existing events:

| `part` | Fields |
|---|---|
| `tool_input` | `call_id`, `parent_call_id?`, `name`, `body` (the input as pretty JSON; a shell command as its text), `cut?` |
| `tool_output` | `call_id`, `parent_call_id?`, `ok`, `body`, `cut?` |
| `text` | `parent_call_id`, `message_id`, `body`, `cut?` (step 2) |
| `prompt` | `parent_call_id`, `body`, `cut?` (step 2) |
| `thinking` | `parent_call_id?`, `body`, `cut?` (step 3) |

- An older API ignores an unknown kind (`one_event`, `_ => {}`), so a newer supervisor is safe. Test it.
- `body` is at most `DETAIL_BODY_MAX` = 64 KiB **as serialized JSON** (a frame is 256 KiB and control characters grow
  when escaped). Longer bodies keep the start and the end; `cut` is the number of bytes left out.
- Details must not cost a turn anything: they stay inside the 4 MiB unacknowledged limit, are bounded in the queue, and
  under pressure the detail is dropped (counted), never a normal event and never the turn.
- Binary or image content becomes a line such as "[image, 48 KB]".
- All five adapters send `tool_input` and `tool_output`. Say in the report where a harness gives less than the whole.

**API.** `one_event` in `domains/hosted/reports.rs` stores details; they never touch `buf` (the answer buffer), so a
detail is not a structural break.

Table `turn_details` (write it under `03 §Planned changes`, then as built): `id` uuid pk; `conversation_id` and
`turn_id`, both FK on delete cascade; `n` (the event's number, for order); `part`; `call_id`, `parent_call_id`, `name`
null; `ok` null; `body` text; `cut` bigint null; `at`. Unique `(turn_id, n)`; index `(conversation_id, turn_id, n)`.
Per turn at most 2,000 rows and 8 MiB of bodies; then nothing more is stored and the API reports `capped: true`.

Routes (C-1286; OpenAPI and `docs/05` first):

- `GET /v1/conversations/{id}/turns/{turn}/details?parent=<call_id>&after=<n>&limit=` → `{ items, next_after, capped,
  removed, withheld }`. Items carry everything except `body`: a `preview` (≤ 200 characters), `size`, `cut`, and
  `children` (the number of rows under a call).
- `GET /v1/conversations/{id}/turns/{turn}/details/{detail_id}` → the item with its `body`.
- SSE: an ephemeral `details.changed { turn_id }`, at most one per second per turn, no content. An open view re-reads.

**Dashboard.** Each step in `ToolCallGroup` gets a disclosure button. Open, it shows **Input** and **Output** in the
shared code block (add the primitive to the shared set if there is none), with Copy, "Show all" past about 20 lines, and "N KB left out" when cut. Bodies load when opened.
Calls made before this feature get no disclosure, not an empty one (D-470).

### Step 2 — Subagents

- `claude_code`: lines with a `parent_tool_use_id` become **only** `detail` events: the prompt, the subagent's text, its
  tool calls, its thinking. Never `text.delta`, `tool.started`, `usage` or a terminal event: a subagent's words must not
  become the turn's answer or end the turn. `fixtures/subagent_turn.jsonl` is the starting point. Probe the pinned CLI
  for parallel subagents, nesting, and whether subagent text streams.
- `opencode`, `goose`, `codex`: probe the pinned version. Map what it prints; don't read the harness's own database or
  session files. If it prints nothing, the call's input and output (step 1) are all there is; record it in `docs/12`.
  Pi has no subagents.
- Dashboard: the call that started a subagent opens into a nested thread (prompt, text, tool calls that open the same
  way), updating while it runs. Indent once only; a deeper level opens with a "Back" line, so 390 px works.

### Step 3 — Thinking

- The supervisor sends one `thinking` detail per finished block, beside the unchanged `thinking.delta`. Empty,
  signed-only or redacted blocks send nothing.
- Dashboard: a collapsed **Thinking** row where it happened, between the steps, live from `thinking.delta`, then from the
  stored detail. Show it without a jump or a duplicate when one replaces the other. No row when there is no thinking
  (`goose` and `opencode` declare `thinking_deltas = false`). It is what the provider returns, often a summary.

## Security (SEC-213)

1. **Readers.** Both routes use `can_see_conversation`, evaluated as `…/events` does, with the same 404. The turn must
   belong to the conversation and the detail to the turn. An agent credential is refused.
2. **Emergency readers get no stored details** (org owners with D-478 access): 403 with a sentence, and no control in
   the dashboard. Their stream carries neither `details.changed` nor `thinking.delta` (which it carries today, unshown).
   The owner confirmed it on 2026-12-24 (Q-P6-DET-1). Test the plain predicate against
   `can_see_conversation_id_emergency`.
3. **No other surface.** Details appear in no channel op, tracker reply, email, push, peer report, eval, judge input,
   timeline row, tool-problem evidence, search row, `conversation_read` result, log or audit row.
4. **Private chats stay private.** `conversation_search` and `conversation_read` may return the speaker's own *direct*
   chat while the agent is answering in a channel (D-230). Raw output there would show it to the whole workspace. When
   either tool returns anything from a direct conversation other than the current one, the API marks the turn
   (`turns.details_withheld_at`) in that call, before it answers. From then on the turn stores no details and publishes
   no `thinking.delta`; the list says `withheld: true`. Marking server-side also covers calls through `aurora-agent` in
   a shell. Don't match tool names in the supervisor. The mark holds for **every later turn of the same conversation**
   too (Orchestrator, 2026-12-23, stricter than first written): the harness session keeps what it read, so a later
   turn's thinking, a saved file or a background command could show it to the channel. The server decides it from the
   marks, both when storing and when publishing.
5. **Credentials.** `sanitize::reason` masks but flattens to one line. Extract its masking into a function that keeps
   line breaks and use it for bodies: in the supervisor **before** cutting (a cut must not halve a token out of
   recognition) and again in the API before storing. It is defence in depth: SEC-01 already keeps Aurora's credentials
   out of the sandbox. Test JSON (`"password": "…"`), `.env` text, `Authorization` headers and a private-key block.
6. **Lifecycle.** Deleting a conversation and retention delete details through the cascade. Redacting **any** event of a
   turn, or the turn, deletes **all** its details in the same transaction and sets `turns.details_removed_at`; later
   reports for it store nothing. (A secret someone redacts is likely to be in the tool calls too.)
7. **Export** includes `details[]` for those who may export, counted in `EXPORT_MAX`; an emergency reader's export
   leaves them out.
8. **Rendering.** Tool bodies are plain text in the code block: no Markdown, links, HTML or ANSI. Subagent text and
   thinking use the interim messages' Markdown renderer, with no images loaded.

## Not in this task

Chat platforms and trackers; work after the turn (`after_turn.*`, unchanged); BYO agents beyond what they already
report; search over details; a setting to turn it off; filling in past turns.

## Docs

`03` (table, two `turns` columns), `05` (routes, SSE), `10` (§Details beside §Transcript events; redaction, retention,
export), `12` (per harness), `14` §Agent chat, `16` (`detail`), `17` SEC-213, `tests/security-coverage.md`, C-1286 as
built. The "never raw arguments" line stays true for `summary`: add a pointer to §Details.

## Tests (fail first)

- Each adapter: a fixture with input and output over 120 characters gives the whole body in `detail` and the unchanged
  `tool.started`/`tool.finished`. Cut at the limit, with multi-byte text and control characters.
- Claude Code: two parallel subagents and a nested one keep their parents; the turn's answer, usage and end are as before.
- API through the real report path, no hand-inserted rows: stored, listed, read; caps; a resent batch stores nothing
  twice; the reader matrix (direct user, other member, workspace owner, org admin, emergency reader, API key of each,
  agent credential, another conversation's turn id).
- SEC-213 (3): a canary in a tool input, an output, a subagent text and a thinking block appears in none of the listed
  surfaces. (4): a channel turn that reads the speaker's direct chat, by tool and through `aurora-agent`. (5), (6), (7).
- Web: opening a step, cut and capped notes, `removed` and `withheld` lines, live update, thinking hand-over, keyboard
  and screen-reader names, both themes, 390 px without horizontal page scroll. Tests that render `ToolCallGroup` or the
  transcript move in the same commit; find them by import.
- One real run on a throwaway stack (never `aurora-dev`): Claude Code reads a file, runs a failing command and starts a
  subagent. Screenshots of each view, live and after reload.

## Gates

`scripts/dev/test.sh p6-details rust` for the touched tests of `aurora-supervisor`, `aurora-protocol`, `aurora-core`,
`aurora-db` and `aurora-api`; `… web vitest` and one mocked Playwright spec; schema and OpenAPI regeneration,
`extract-schema.py --check`, `cargo fmt --all --check`, clippy through `scripts/dev/heavy.sh`, web type check and lint,
`bash scripts/guards/run-all.sh`.

## Placement

One Sonnet lane, `p6-details`, the steps in order; then an Opus security review of the whole (SEC-213) before merge.
Tell the reviewer to flag every reader or surface beyond the owner's confirmation. Not beside a lane that edits the
adapters' `stream.rs`, `hosted/reports.rs` or the chat transcript components.

## Completion report (lane `p6-details`, 2026-12-23)

**Commits.** Step 1: `a721b3c1` (supervisor), `b6e1962d` (API), `75b3ed0b` (web). Stricter item 4: `fb9f347d`.
Step 2: `a691ccf5` (supervisor, API), `3af0a1be` (web). Step 3: `7b773bb0` (supervisor, API), `6a10c0d4` (web).
Emergency stream test: `ec4450de`. Merge of master 607ac0d2 (FIX-389/390/391, 0.3.3): `cedc88f7`. Security review
fixes: `1a237482`. The real run: `74b3c294`. Second security review's fixes: one code commit, then one docs
commit.

**Every place a detail is created, read, stored, logged or sent.**

| Place | What happens | Covered by |
|---|---|---|
| Supervisor adapters (`detail.rs`, the five `stream.rs`, `claude_code/subagent.rs`) | created; masked, then cut to 64 KiB | `detail` tests (every adapter; thinking), `sanitize` tests, the Claude parallel/nested fixture |
| Claude Code turn hold (`claude_code/turn.rs`), memory only | held until the turn's own echo; follows its step; gives way to steps | `claude_code_what_is_held_of_details_follows_its_step`, `claude_code_details_give_way_and_push_nothing_else_out_of_the_hold` |
| Supervisor turn loop (`detail::SharedFolders`) | output of a call that names a folder that is not this conversation's is replaced | `output_from_folders_with_other_conversations_is_not_sent` |
| `turn_reads` (written by `conversation_search` and `conversation_read`; read by redaction and deletion) | ids only; never served | the three tests of the second review below |
| Supervisor queue and unacknowledged buffer (`channel.rs`), memory only | held until acknowledged; dropped under pressure; only a count is logged; none after the turn (`number_idle`) | `detail_tests` |
| Supervisor → runner → API (`turn.events` reports), memory only | relayed; no log statement on the way prints an event's data (read, not tested) | — |
| `hosted/reports.rs` → `conversations/details.rs::store` → `turn_details` | body over the limit refused before masking; masked and cut again; ids cleaned; capped; withheld/removed refused | `turn_details` |
| `GET …/turns/{turn}/details` and `…/{detail_id}` | read by the transcript's readers without the emergency reader | reader matrix, `permission_matrix` (exempt, pointing to it) |
| Conversation export (`details[]`) | for who may export; not the emergency reader | reader matrix test |
| SSE `details.changed` | turn id only, after the report committed; not sent to the emergency reader, nor is `thinking.delta` | `an_emergency_readers_stream_has_no_thinking_and_no_details_ping`, `details_changed_is_not_sent_for_a_report_that_did_not_commit` |
| Redaction, deletion, retention | rows deleted, also those of turns that read the conversation, and of the turn a redacted follow-up was used by | redaction and deletion test, `redaction_takes_only_the_turns_that_read_this_conversation`, `redacting_a_follow_up_takes_the_details_of_the_turn_that_used_it`, `deleting_a_conversation_takes_the_details_of_the_turns_that_read_it` (retention calls the same function; no test of its own) |
| Browser (`tool-call-details.tsx`, `tool-call-group.tsx`, react-query cache in memory) | plain text; subagent text and thinking as Markdown without images; dropped on a redaction | `tool-call-details` (vitest), `use-transcript-live` "useTranscript redaction", `tool-details.spec.ts` |
| Database backups | as every table | — |

No other table, channel operation, timeline, search answer or audit row: the canary test (tool input, output,
subagent text, thinking).

**Security review fixes (each new test failed on the code before it).**

| Test | What it proves |
|---|---|
| `a_hostile_body_costs_in_step_with_its_size` | masking cost grows with the body's size (old code: 160 ms to 2.1 s for four times the body) |
| `a_body_masks_every_pair_of_compact_json`, `a_body_masks_tokens_that_stand_alone`, `a_body_masks_the_later_lines_of_a_quoted_value` | the three masking gaps are closed |
| `a_body_keeps_the_names_of_things_that_are_no_secrets` | `issue_key` and the like are shown |
| `a_body_over_the_limit_is_not_stored`, `ids_and_names_lose_control_characters` | the core's own limit and id cleaning |
| `the_marks_are_found_by_an_index` | the mark lookup uses the new index (that the marks are read once per batch has no test) |
| `output_from_folders_with_other_conversations_is_not_sent` | session and inbox folders are not shown |
| `redaction_removes_the_details_of_later_turns_that_read_conversations` | copies taken by later turns go with the redaction |
| `details_changed_is_not_sent_for_a_report_that_did_not_commit` | no ping before commit |
| "useTranscript redaction" | an open chat drops what it loaded |
| the two `turn.rs` hold tests | held details follow their step and never push a step out |

`claude_code_a_subagents_lines_after_the_first_result_are_stored_under_their_call` passes with FIX-390 merged; it
was not run against the code before the merge.

**Second security review (of `74b3c294`).** Each new test failed on the code before it.

| Test | What it proves |
|---|---|
| `redaction_takes_only_the_turns_that_read_this_conversation` | another person's turn that read something else keeps its details; one that searched or read this conversation loses them; the audit row counts them, a repeat too |
| `a_read_cannot_slip_between_a_redaction_and_its_record` | a read while a redaction is under way answers with the redacted message |
| `redacting_a_follow_up_takes_the_details_of_the_turn_that_used_it` | through the real steer and promote paths: handed over, joined, promoted |
| `deleting_a_conversation_takes_the_details_of_the_turns_that_read_it` | deletion reaches readers |
| `a_hostile_body_costs_in_step_with_its_size` (new input `"token":***`) | the scan is linear (old code: 7.8 s to 135 s) |
| `a_body_masks_a_value_past_its_escaped_quotes` | an escaped quote does not end a mask |
| `a_body_masks_a_pair_whose_name_looks_like_a_token` | `xapp-my-secret-token=abc` is masked again |
| `output_from_folders_with_other_conversations_is_not_sent` (18 calls) | the current session and this conversation's inboxes are shown; other sessions, globs, variables, a missing session part and `..` are not |
| `folders_are_looked_for_in_step_with_the_text` | the folder search is linear |

**How a read cannot be missed.** The tool first finds what it would return, then in one transaction locks those
conversations' rows (`FOR SHARE`) and writes `turn_reads`, commits, and only then reads the words it answers with.
A redaction holds the conversation's lock while it looks for readers and until it commits. So a redaction under way
is committed before the second read, which sees it, and a later one finds the record. (The new table's foreign key
alone would also make the insert wait; the race test fails when the second read is removed.) A search therefore runs
twice, and drops hits from conversations that first appear in the second run. A conversation can be recorded and then
not be in the answer (its hit redacted in between).

Choices to check:
- A redaction takes every turn that read the conversation, also reads made before the redacted message was written.
- A follow-up that was handed to the turn and not yet confirmed counts as joined.
- A repeated redaction is audited when it removes details or reaches readers; one that changes nothing and reaches
  nobody writes no row, as before.
- Inbox folders of earlier turns are known only for turns this supervisor process delivered (the latest 256 per
  conversation); after a restart they are hidden.
- `.codex`, `.aurora/harness` and `.claude/history.jsonl` stay hidden whatever the session.

**The real run** (throwaway kind cluster `aurora-p6d`, now deleted; the real Claude Code in the sandbox against a
scripted Anthropic model, not a real model). Claude Code wrote and read a file, ran a failing command and started a
subagent that ran a 75 s command. Seen: the thread fills while the subagent works and is complete afterwards (task,
thinking, text, command with output, last answer); the turn ends after the subagent; the next message gets its own
answer. Views: live, after the turn, reloaded at 1280 px light and 390 px dark, no horizontal scroll. Screenshots in
`/tmp/p6-real.d/shots/` (18 files, gone after a reboot). Not seen there: thinking streaming word by word (the
scripted model sends each block at once).

**Where less than the whole is shown.** `codex`: a file change has paths, not diffs; web search has no detail;
its `collab_tool_call` items are not mapped. `goose`, `opencode`, `codex` print nothing from inside a subagent;
Claude Code prints nothing from a subagent's own subagent (`12`).

**For the reviewer.**
- Seen in the real run, not changed: the transcript's one-line tool summary (older than this task) shows
  `token=hunter2-very-secret`, which the details mask as `token=***`.
- Seen in the race test, not changed (on master too): a conversation's automatic title is its first message, and
  redacting that message leaves the title; `conversation_read` returns it.
- Seen while writing the follow-up test, not changed (on master too): redacting a follow-up after it was promoted
  leaves the text in the promoted turn's own `turn.queued` event and `turns.text`.
- Not in this task, planned separately: the one-line summary's masking, and the lock order of `dispatch.rs`
  against reports.
- A subagent's prompt held before the turn's echo is dropped when the echo arrives, although it is filed under its
  call; the call's input still shows the task.
- `thinking.delta` is not masked: it was already sent to the browser, which now shows it until the stored,
  masked block replaces it (or the turn ends).
- Migration `…320` is older than master's `…321`: on a 0.3.3 database it applies out of order, which sqlx allows.
- Each answer that comes on screen asks for its turn's details once, thinking or not.
- Found, not changed: `lifecycle::redact` with a turn target and no event in this conversation accepts a turn of
  another conversation and scrubs its text.
- `turns.details_capped_at` is a third column beyond the brief's two.

**Fail first (the three steps).** New routes, table, `detail` kind and components do not exist on the old code; 8 of
the 9 first web tests failed with the old components; `sanitize::reason` did not mask a quoted JSON
`"password": "…"`; the later-turns test and the subagent-thread test failed before their changes.

**Gates** (targeted, on the last code): `test.sh p6-details rust` — `aurora-core` (127), `aurora-db` (100),
`aurora-supervisor` (833), `aurora-api`
`turn_details|redact|conversation_tools|export|permission_matrix|retention|delete|hosted|followups::|conversation_lifecycle`
(328); web vitest of every test file that names the chat components (581); Playwright `tool-details.spec.ts`
mocked (4); `cargo fmt --all --check`, `clippy -D warnings --all-targets` (core, db, api, supervisor),
`extract-schema.py --check`, `tsc --noEmit`, eslint on `src/lib/chat` and the new test, `guards/run-all.sh`. All
passed. No new real run: no harness mapping changed.

**Left for CI:** the full test and build runs.

## Question for the owner (answered)

- **Q-P6-DET-1:** may an organization owner with open emergency access (D-478: "reads what an owner reads") see details
  too? **No** (owner, 2026-12-24), as built.
