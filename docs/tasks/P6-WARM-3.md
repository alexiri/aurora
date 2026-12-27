# P6-WARM-3: start the computer when a person starts typing — dashboard (2026-12-26)

Part 2 of `P6-WARMPOOL.md` (D-379, D-608). Contract **C-1289**. Next.js only. Built beside P6-WARM-1, against the
contract; **merged after P6-WARM-2**, whose OpenAPI regeneration it takes. Do not edit `web/openapi.json` or `schema.d.ts`, and
do not touch `web/src/components/admin/runners-view.tsx` (P6-WARM-1 owns them).

## Change

1. **`web/src/lib/api/conversations.ts`**: `warm(agent)` → `POST /v1/agents/{agent}/sandbox/warm`, 204.
2. **The composer** (`web/src/components/chat/composer.tsx`): when the person changes the text (typing, paste, dictation, an
   emoji or format button), call `warm` once, then at most once every 60 s while they keep changing it. The logic is a small hook of
   its own (`web/src/components/chat/composer/use-warm.ts`).
   - **Not** on opening the chat, focusing the box, a restored draft, a `?draft=` text, a reply target or an unsent text
     that just sits there. Only a change made by the person counts.
   - Only for a hosted agent. Find what the chat already knows of the agent's kind and use that; no extra request for it.
   - Fire and forget: no spinner, no toast, no console error, no retry. A failure of any kind, a 404 from an older API included,
     changes nothing the person sees and never delays typing or Send. The 60 s are per agent and tab, and a failed call counts.
   - No call after Send until the next change.
3. **No new control.** After a call that was answered, refresh the agent's sandbox query once, a few seconds later, so the status
   shows "Starting" without waiting for its next poll. See how the Wake button refreshes it.
4. **`web/src/components/agents/computer-tab.tsx`**: the keep-awake reason `warm` reads "someone is typing".
5. **Settings** (`web/src/components/admin/settings/operational-settings-views.tsx`, section Agents & sandboxes): the switch
   `hosted.warm_on_intent`. Label "Start the computer when someone starts typing". Help: "The agent's computer is started at the first
   keystroke, so it is ready sooner. If nothing is sent, it stops again after about two minutes."

## Tests

- vitest for the hook with fake timers: first change calls, more changes within 60 s do not, a change after 60 s does; a
  restored draft, `?draft=`, focus and mount do not; not for a BYO agent; a rejected call has no effect on typing and Send.
- The settings view and the computer tab: every test file that renders them.
- Playwright (`e2e/`, mocked): typing in the chat of a sleeping agent sends exactly one `warm` call; loading the page with a saved
  draft sends none. Every mock that lists the API's routes learns the new one, so that no other spec sees an unknown request.

## Docs (same commit)

`14` (composer; Computer tab reason; settings field).

## Gates

`scripts/dev/test.sh p6-warm-3 web vitest <files>` for every file that renders the composer, the computer tab or the settings
view; `… web playwright <the chat specs you touched> --project=mocked`; tsc and eslint through `scripts/dev/heavy.sh`;
`bash scripts/guards/run-all.sh`. Restore `web/AGENTS.md` if a dev server changed it.

## Completion report

### What changed

- `conversations.ts`: `chatApi.warm(agent)`.
- `composer/use-warm.ts` (new): at most one call per agent and tab in 60 s; a failure is swallowed; 3 s after an answered
  call the agent's sandbox query is refreshed.
- `composer.tsx`: calls it from the text field's `onChange` and from `edit()` (format buttons, emoji, smart paste, list
  continuation). New `hosted` prop, off unless given; `chat-tab.tsx` hands the agent's kind to `chat-thread.tsx`, which sets it.
- `computer-tab.tsx`: the reason `warm` reads "Someone is typing" (in the Admin only fold, as the other reasons).
- `operational-settings-views.tsx`: `hosted.warm_on_intent` under Hosted agents.
- `14`: composer, Computer tab reason, settings switch.
- Tests: `composer-warm.test.tsx` and `e2e/chat-warm.spec.ts` (new); cases added to `chat-v2`, `computer-page` and
  `admin-settings-operational`; the shared Playwright mock answers the new route with 204.

### Differences from the brief

- **The switch's label and help are not in the web code.** The settings form takes them from the server's field registry
  (`crates/aurora-config/src/fields.rs`), so the web side only places the key, and the switch appears when the server sends it.
  The registry entry (the API part of this work) has to use the label and help given in point 5; that brief does not quote them.
- The first-answer card's suggested message, put in the box by a click, does not count as typing (like `?draft=`).
- The status is refreshed after a successful answer only, not after a 404 or another error.
- `warm` uses the hand-written fetch wrapper, as `wake` does: the route is not in `schema.d.ts`.

### Checks (on commit 7672a5ad; only this report changed after it)

- vitest, 43 files (those rendering the composer, chat tab, agent page, computer tab or settings views, plus the design and
  person-name guards): 528 passed.
- Playwright `--project=mocked`, `chat-warm`, `chat-composer`, `chat-reply`, `chat-queued`, `chat-v2`: 103 passed. The dev
  server logs refused connections for attachment content, which the mock does not serve through the server.
- `tsc --noEmit`: passed. `eslint .`: 0 errors, 7 warnings, all in files not touched here.
- `scripts/guards/run-all.sh`: all guards passed.
- Not run by the lane: `pnpm build` (the live check below used the production image).

### Live check (2026-12-27, throwaway kind cluster, with P6-WARM-2, FIX-400 and FIX-402)

One browser run per case, on an idle machine with a stub model, so these are not production numbers.

- A message to a sleeping computer, nothing typed first: answered after 3.5 s.
- Typing first: ready 2.5 s after the first key, answered 0.3 s after Send, on the computer the typing started.
- Typing and sending nothing: the Computer tab said "sleeps in 2 minutes when idle"; the computer stopped 130 s after the last key
  and did not start again. `sandbox_starts` counted one used and one unused warm start.
