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
