# P6-DETAILS: see what the agent did — full tool calls, subagents and thinking in the web chat (2026-12-23)

## Owner (2026-12-23)

"I'm not sure I like not being able to see the full tool call and output, or follow the subagent chats. I can see all of
those details with Orca.dev, and it's good to see what the agent actually did and its internal monologue. … what's the
actual privacy problem, when the user can already talk to the agent and see its output?"

Asked to confirm showing full tool input and output, subagent threads and thinking to **everyone who can see the
conversation, including workspace owners in members' direct chats**, with thinking stored, the owner answered: "yes, I
confirm". This is the explicit confirmation that widening a restriction needs (D-539). It covers those readers and the
web chat, nothing else.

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
   The owner's confirmation didn't name them (Q-P6-DET-1). Test the plain predicate against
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

## Completion report (lane `p6-details`, 2026-12-23; the real run is still to do)

**Commits.** Step 1: `a721b3c1` (supervisor), `b6e1962d` (API), `75b3ed0b` (web). Stricter item 4: `fb9f347d`.
Step 2: `a691ccf5` (supervisor, API), `3af0a1be` (web). Step 3: `7b773bb0` (supervisor, API), `6a10c0d4` (web).

**Every place a detail is created, read, stored, logged or sent.**

| Place | What happens | Covered by |
|---|---|---|
| Supervisor adapters (`detail.rs`, the five `stream.rs`, `claude_code/subagent.rs`) | created; masked, then cut to 64 KiB | `detail` tests (every adapter; thinking), `sanitize` tests, the Claude parallel/nested fixture |
| Supervisor queue and unacknowledged buffer (`channel.rs`), memory only | held until acknowledged; dropped under pressure; only a count is logged; none after the turn (`number_idle`) | `detail_tests` |
| Supervisor → runner → API (`turn.events` reports), memory only | relayed; no log statement on the way prints an event's data (read, not tested) | — |
| `hosted/reports.rs` → `conversations/details.rs::store` → `turn_details` | masked and cut again, capped, withheld/removed refused | `turn_details`: stored/listed/read, masked again and capped, 2,000 rows, withheld (same turn and later turns) |
| `GET …/turns/{turn}/details` and `…/{detail_id}` | read by the transcript's readers without the emergency reader | reader matrix, `permission_matrix` (exempt, pointing to it) |
| Conversation export (`details[]`) | for who may export; not the emergency reader | reader matrix test |
| SSE `details.changed` | turn id only; not sent to the emergency reader, nor is `thinking.delta` | `turn_details`: `an_emergency_readers_stream_has_no_thinking_and_no_details_ping` (`routes.rs::own_reader`; checked to fail with the filter switched off) |
| Redaction, deletion, retention | rows deleted | redaction and deletion test (retention: the same cascade, no test of its own) |
| Browser (`tool-call-details.tsx`, `tool-call-group.tsx`, react-query cache in memory) | shown as plain text; subagent text and thinking as Markdown without images | `tool-call-details` (vitest), `tool-details.spec.ts` |
| Database backups | as every table | — |

No other table, channel operation, timeline, search answer or audit row: the canary test (tool input, output,
subagent text, thinking).

**Where less than the whole is shown.** `codex`: a file change has paths, not diffs; web search has no detail;
its `collab_tool_call` items are not mapped. `goose`, `opencode`, `codex` print nothing from inside a subagent;
Claude Code prints nothing from a subagent's own subagent (`12`).

**For the reviewer.**
- `thinking.delta` is not masked: it was already sent to the browser, which now shows it until the stored,
  masked block replaces it (or the turn ends).
- A claude-code background subagent's lines after the turn's `result` are lost, and may end the next turn early:
  FIX-390, another lane. The nested thread is tested with fixtures and a mock only until that is merged.
- A redaction while the chat is open leaves already loaded bodies in the browser until it re-reads the list.
- Each answer that comes on screen asks for its turn's details once, thinking or not.
- Found, not changed: `lifecycle::redact` with a turn target and no event in this conversation accepts a turn of
  another conversation and scrubs its text.
- `turns.details_capped_at` is a third column beyond the brief's two.

**Fail first.** New routes, table, `detail` kind and components do not exist on the old code; 8 of the 9 first web
tests failed with the old components; `sanitize::reason` did not mask a quoted JSON `"password": "…"`; the later-turns
test and the subagent-thread test failed before their changes.

**Gates** (targeted): `test.sh p6-details rust` — `aurora-core` sanitize (58), `aurora-supervisor`
claude_code/detail/adapters (208), `aurora-db` schema/migrations, `aurora-api` `turn_details` (11),
`permission_matrix`, and related redact/export/stream/tool tests; web vitest of every file that renders the chat
(359); Playwright `tool-details.spec.ts` mocked (4); `extract-schema.py --check`, `cargo fmt --all --check`,
`clippy -D warnings` on the touched crates, `tsc --noEmit`, eslint on the changed folders, `guards/run-all.sh`.

**Left.** The real run on a throwaway stack with screenshots, after FIX-390 is merged. For CI: the full test and
build runs.

## Question for the owner (doesn't block)

- **Q-P6-DET-1:** may an organization owner with open emergency access (D-478: "reads what an owner reads") see details
  too? Built as **no** until answered.
