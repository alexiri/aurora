# P6-PING-4: Issue trackers in the dashboard — the server stepper, connecting an agent's own GitLab or Jira account (a token or an existing account, with its app access), the renewal line and the expiry warning (phase 6, P6-PINGS, D-493..D-495, D-519, C-1182..C-1187)

## Why
People set up what P6-PING-1..3 build (`docs/tasks/P6-PINGS.md`). The owner made every policy rule the same on every
chat platform (D-519(e)), so two of these screens change for Mattermost too: giving an agent its own bot is for
workspace owners (an attach that widens who can give the agent work; the shared bot stays open to members), and the
sign-in-username switch is on every integration.

- An organization owner or admin adds a GitLab or Jira server once.
- A person who owns an agent's workspace connects the agent's own account with its token, or picks an existing
  account. They also choose, separately, what the agent may do with that account as an app.
- Afterwards everyone sees whether the token renews by itself, and is warned before it expires.

The agent never sees the token and cannot attach itself (D-493, D-494).

Read first:
- **`14 §14` (all of it). It is normative for the screens and the words.**
- `14 §Visual design` (tokens, primitives, both themes, 390 px), `§Information architecture` (vocabulary), `§1`
  (accounts list), `§3` (the connect journey and its access step), `§7` (health and the C-842 Replace dialog), and
  the Chat platforms and Chats parts (`/o/<org>/chat-platforms`, agent › Automations › Chats).
- `API_CONTRACTS` **C-1182..C-1187** and the M6 section (C-33, C-34, C-39, C-43). The generated
  `web/src/lib/api/schema.d.ts` already has P6-PING-1's DTOs after it merged.
- `13 §5.9` (the warning text of the SSO-username switch), `§5.13`.
- `26` and `27`, for the per-platform hints only (token page, `api` scope, Jira projects, the webhook).
- The existing components: `web/src/components/channels/` (`integration-stepper.tsx`, `integration-dialog.tsx`,
  `agent-channels-tab.tsx`, `agent-next-steps.tsx`, `channels-view.tsx`, `account-channels-view.tsx`) and the
  accounts list and Replace dialog.

## Scope

### 1. The server stepper (organization owners and admins; `14 §14` first bullet)
- GitLab and Jira Data Center rows on Chat platforms, from the existing readiness.
- **Connect** reuses `integration-stepper.tsx`, driven by the connector's `integration_setup` fields (no
  per-platform form code beyond the hint texts, which come from the manifest's labels and help). The steps:
  - Server, with **Check** (the probe);
  - People: the `sso_username_autolink` switch, the provider select when there are several (`GET` of the providers
    the sign-in settings list; the API refuses an unknown one), and **the warning, always visible**;
  - Polling and renewal: `advanced`, collapsed;
  - the webhook address and secret to copy, with the existing one-time-secret copy pattern (FIX-248);
  - Connect.
- The done screen as `14 §14`.
- Editing the integration later shows the same switch and warning. Turning the switch on asks first, with the
  warning in the confirmation.
- **Every chat platform, Mattermost included** (D-519(e)): the same switch (opt-in), provider select, help text
  ("Safe only when every account on <platform> is created by single sign-on.") and warning on the integration's
  settings, with Mattermost's own "without it" line (`14 §14`).

### 2. Connecting an agent's account (`14 §14`, the agent's chats)
- **On every chat platform, Mattermost included** (D-519(e)): an attach that widens who can give the agent work is
  owner-only. `PresenceOption.can_attach` lists the modes the viewer may attach:
  - the agent's **own** bot or tracker account (dedicated) is for owners; members read the owner-only message beside
    the disabled choice; Disconnect stays available to them; existing presences stay listed;
  - the **shared** bot stays available to members, as today;
  - owners get the existing attach (Mattermost) or **Connect <Agent>'s GitLab account** (trackers);
  - a 403 `presence_attach_owner_only` from a stale page shows the same message;
  - the link page and Account › Chat platforms (the agent for direct messages through the shared bot) are unchanged.
- **The dialog** (one dialog, steps), as `14 §14`:
  - **Account:**
    - **Paste a token** (a password input, never echoed back, cleared on close) or **Use an existing account**
      (`PresenceOption.connection.candidates`);
    - **Check** calls `POST …/presences:probe` and shows the account. For Jira it fills the project choices.
  - **Projects** (Jira only): a searchable multi-select, at most 50.
  - **Access:** the connect journey's access choice, with **Only answer tags** (no grant) as the default and the
    sentence that answering needs no app access. Reuse the journey's component; do not fork it.
  - **Connect:** one `POST …/presences` with `connection`, `grant?` and `setup?`. Map every 422 of C-1185 to its
    sentence in `14 §14`. A 403 shows the owner-only message. A 503 shows the existing connector-unavailable line.
- After success: the presence row and the "Tag @handle on <host> to talk to <Agent>." line. No Mattermost
  next-steps panel (no DMs or channels here).

### 3. The presence row
- States from `Presence.status`, `status_reason` and `poll` (`14 §14`).
- **Projects…** (Jira, `PATCH /v1/presences/{id}`).
- **Replace token** (the C-842 dialog for `Presence.connection.id`), then **Re-attach** by itself
  (`POST /v1/presences/{id}/reattach`).
- **Disconnect**, with the confirmation text.

### 4. The renewal line and the account
- On the accounts list row (§1) and the presence row: the renewal line from `Connection.token`, with its second line
  for `manual` reasons (`14 §14`), and "Used by <Agent> to answer tags on <host>" from `backs_presences`.
- **Remove** is disabled with the reason while `backs_presences` is not empty. A 409 `connection_in_use` from a stale
  page shows the same sentence.

### 5. The expiry warning
- `account_expiring` and `org_account_expiring` attention items render in Needs you and the level feeds with
  **Replace token**. The topic badges (`accounts` / `apps`) count them through the existing counts.
- They need no new client code beyond the action, if the feed renders items generically. Check `lib/attention*`, and
  add only what is missing.
- The agent header's "accounts need attention" count includes them (from the same source the header already reads;
  if it reads health only, add the expiring state).

### 6. Linked chat accounts
- The method label "Signed-in username" for `sso_username`.

### 7. Words
- Every string is the one in `14 §14`. Vocabulary: account, token, server, tag.
- No internal ids, no "presence", no "integration", no "connector" in any visible text.

## Not in this brief
- Any API change (P6-PING-1 owns them; if a field is missing, ask).
- Mattermost's screens, which stay unchanged.
- The connectors (P6-PING-2, P6-PING-3).

## Tests that fail first
Write each test before the code, and see it fail.
- `18 §Issue trackers as channels` › Dashboard:
  - vitest: `web/tests/tracker-integration.test.tsx`, `tracker-attach.test.tsx`, `tracker-presence-row.test.tsx`,
    `account-renewal-line.test.tsx`;
  - Playwright (mocked): `web/e2e/tracker-pings.spec.ts`.
- The cases:
  - the stepper's steps, the warning always visible, the confirmation on enabling;
  - the dialog: paste and existing account, Jira projects, the access default "Only answer tags" sends no `grant`,
    each 422 and the 403 in words;
  - the token input is cleared on close and never appears in a request other than the attach and probe bodies;
  - the presence row states and actions;
  - Replace then Re-attach;
  - every renewal-line wording;
  - Remove disabled with its reason;
  - the two attention items with their action;
  - the member's owner-only message for a dedicated attach, on a tracker **and on Mattermost** (the existing tests of
    a member's dedicated Mattermost attach change to an owner, in the same commit), and a member's shared-bot attach
    still offered;
  - the SSO-username switch, its help text ("Safe only when every account on <platform> is created by single
    sign-on.") and the warning on a Mattermost integration.
- 390 px and both themes for each new screen. The axe run covers the new test ids of `14 §14`.

## Tests move with the UI (owner, 2026-11-20 — binding)
- In every commit, find every test that sees what you change, and update it in the same commit: `web/tests/**`,
  `web/e2e/**` (the mocked **and** the `production` projects), `scripts/e2e/*.sh`, fixtures and mocks.
- At least run `rg -n "<old text>|<old selector>" web/tests web/e2e scripts/e2e services crates` per change.
- Never loosen, `.skip`, `test.fixme` or delete a test to get green.
- Run, through `scripts/dev/test.sh <lane> web vitest [files]` and
  `scripts/dev/test.sh <lane> web playwright <spec> --project=mocked`:
  - every vitest file you changed, and every one that renders a component you changed;
  - every mocked Playwright spec that visits a page you changed.
- The connect journey's access step, the integration stepper, the accounts list row and the attention feed are
  shared UI. A change to them runs the **whole** vitest suite once.
- Production specs are updated by reading, and listed in the completion report.

## Placement
- **After P6-PING-1 merges, beside P6-PING-2**, size **M**. One Sonnet lane (`nextjs-developer`).
- Screens for Jira can be built against the mocks before P6-PING-3 merges. The contract is C-1185..C-1189.
- **Owns:**
  - `web/src/components/channels/**` (the tracker parts, and the owner-only attach and the switch for every
    platform);
  - the accounts list row's renewal line;
  - the attention renderers it touches;
  - `web/src/lib/channels*` and its tests;
  - the mocked API fixtures for the new DTOs.
- Other lanes don't edit these files while it runs. Tell the Orchestrator if a shared component (the access step,
  the stepper) must change.
- **Lane gates:**
  - the vitest files and mocked Playwright specs above through `scripts/dev/test.sh`;
  - `pnpm exec tsc --noEmit`, lint and format through `scripts/dev/heavy.sh`;
  - `bash scripts/guards/run-all.sh`.
  - CI is the full gate, including the production build.
- **Security review with an Opus reviewer before merge** (short; this lane touches a token input). It checks that:
  - the token is never stored (no `localStorage`, no state after close, no log, no URL);
  - it is sent only in the probe and attach bodies;
  - no path lets a member reach the owner-only actions;
  - the SSO-username warning is always shown before the switch can be turned on.
  P6-PING-1's Opus review covers the server side.

## Numbers
- D-493, D-494, D-495, D-519.
- C-1182..C-1187 (the screens of).
- No SEC of its own (the server-side invariants are SEC-175 and SEC-176).
- No migration.

## Completion report
(lane: screens built with their test ids; the strings as shipped where they differ from `14 §14`, with `14` amended;
the shared components changed; the vitest and mocked Playwright runs; the production specs updated by reading;
screenshots at 390 px in both themes.)

**Built** (test ids of `14 §14`).
- Server stepper (`tracker-connect-server`): Server with Check, People, Polling and renewal (folded), Connected.
  Driven by `integration_setup`; the generated webhook secret is never a form field.
- The sign-in-username switch with its help text, always-visible warning and confirmation (`sso-settings.tsx`), in the
  stepper and on every connected platform. A tracker's row has no shared bot and no Update credentials; it has
  **Generate a new secret**.
- Connect dialog (`tracker-attach`, `-account`, `-projects`, `-access`), the tracker row (`tracker-presence-row`) with
  Projects…, Replace token (then re-attach by itself) and Disconnect.
- Owner-only dedicated attach on trackers and Mattermost. Also the existing row's **Re-attach** of a dedicated bot,
  which a member could still press: now disabled with the reason (C-1182).
- Renewal line (`account-renewal-line`), "Used by …", Remove disabled with its reason, the 409 in the same words;
  replacing a token from the accounts list re-attaches every presence it backs, and names an agent that could not.
- The two expiry items open that account's Replace dialog (the server's href is the list; the web adds
  `?reconnect=<id from the item id>`). The agent header counts an expiring token; the banner above the message box
  does not. "Signed-in username" on both link lists. The Automations chat row of a tracker says Disconnect, its
  state in words, and "Open settings".

**FIX-300 (C-1190)** was first built against with mocked data (Orchestrator's answer 2026-11-28, "both A"). After
its merge, master is merged here (no conflicts; `openapi.json`, `schema.d.ts`, `labels.ts` and the audit fixture are
master's) and the web uses the generated `ConnectionToken.renews_at`, `CreatedChannelIntegration`, `Doorbell` and the
typed `POST …/doorbell-secret`; no local type or cast is left. The generated `Doorbell.secret` may also be left out,
which the dialog first read as a separate secret: it now treats that as null (test seen failing first). New words for
422 `doorbell_unsupported` ("This server has no webhook to make a secret for.") and `identity_provider_unknown`.
**Generate a new secret** shows when `integration_setup` has the generated `doorbell_secret` field; the web cannot
see the manifest's `doorbell`, so a connector without one answers the sentence above.
Rerun after the merge: 56 vitest files, 735 passed; `tracker-pings` 12 and `fix-127-mattermost` 45 passed; tsc, lint
(0 errors), schema check, guards and `cargo fmt --check` clean.

**After the Opus review** (safe to merge; three changes, each test seen failing first).
- An organization's shared account: Replace token is for organization admins (the reconnect needs one); anyone else
  reads "An admin of the organization replaces this token." A workspace's own account stays with its owners.
- Re-attach after a replaced token: only `presence_attach_owner_only` names the owner; other failures read "The new
  token is saved, but <Agent> didn't start listening again: <the error's words>", one notice per agent.
- `useAttachPresence` (the chat dedicated-bot form sends the bot's credentials) has `gcTime: 0`, and the form calls
  `reset()` after success, without which the request stays cached while the form is open
  (`tracker-bot-credentials.test.tsx`). After a refused attach it stays until the form goes.
Rerun after merging master (docs only): 57 vitest files, 742 passed. The first run had one timeout, the 50-project
case (a role query per click over 60 rows); it now reads the checkboxes once, with the same assertions. tsc, lint
(0 errors), schema check, guards and `cargo fmt --check` clean. Playwright was not rerun in this round.

**Strings that differ from `14 §14`** (`14` amended): the webhook moved after Connect; the refusal sentences,
including the account-mismatch fallback (the 422 carries no account names); the done screen's picker. Strings `14`
did not give: the states Setting up / Turned off / Needs attention; "The new token is saved, but <Agent> didn't start
listening again. …".

**Not changed.** The Chats group still says "Presences", "Where this agent is present on chat platforms." and, for
chat platforms, "Integration" / "Attach": older text outside this brief, shown above the tracker row.

**Shared components changed** (for the Orchestrator): `AccessChoice` gained an optional first card (`none`, used for
"Only answer tags"; no change for other callers); `ConnectDialog` gained `onReconnected`. `integration-stepper.tsx`
itself is unchanged: the tracker flow is `tracker-stepper.tsx`, from the same parts (Dialog, Stepper, DynamicForm,
the probe and create hooks), because its steps differ.

**Tests.** Failing first: the four new files, 35 of 35 failing plus the renewal-line file not loading;
`tracker-expiry.test.tsx` 5 of 6 failing; the member's Re-attach case failing. After: 53 affected vitest files, 708
passed (with the audit-action, arbitrary-value, UI-text and label guards), then the 12 files touched by the last fix,
168 passed. Mocked Playwright: `tracker-pings` 12 passed, `fix-127-mattermost` 45 passed. `tsc --noEmit` clean, lint
0 errors (7 older warnings), `extract-schema --check`, `guards/run-all.sh`, `cargo fmt --all --check` (no Rust
changed). **Not run, left to CI** (the lane gate of 2026-11-27 over this brief's wider list): the whole vitest suite,
the other mocked specs (`agent-tabs` has a changed mock), the production build.

**Existing tests changed:** `can_attach` added to the presence-option mocks (`channels`, `agent-next-steps`,
`narration-switch`, `automations-page`, `e2e/agent-tabs`, `e2e/support/mattermost-flow`). `person-name-guard` has one
new allowed line with its reason (a tracker account's own name, not an Aurora person). No older test attached a
dedicated Mattermost bot as a member, so none moved to an owner. **Production specs:** read (`*.prod.spec.ts`, the
real-stack specs, `scripts/e2e`); none sees these screens.

**Security notes** (for the Opus review).
- The pasted token is React state of `TrackerAttachDialog` only. Probe and attach are plain requests
  (`probePresence`, `attachTrackerPresence`), not mutations, so it is not in the query cache. Nothing writes it to
  storage, the URL or a log. It is dropped on attach, on switching the account source, and with the dialog.
  Projects… probes with `connection_id`. Replace token is the existing C-842 form. The input is `SecretInput`, whose
  Show button reveals only what was typed.
- The webhook secret: create and regenerate use `gcTime: 0` and `reset()`; the value is component state until the
  one-time dialog closes.
- Members: tracker attach and the dedicated option are disabled (submit too), Projects… and Replace token are not
  rendered, a dedicated Re-attach is disabled. The API stays authoritative; its 403 shows the owner-only sentence.
- The sign-in-username warning is always rendered beside the switch, and turning it on goes through a confirmation
  that repeats it.

**Screenshots** (390 px, both themes): looked at, no horizontal scroll, tokens only. Regenerate with
`TRACKER_SHOTS=<dir> scripts/dev/test.sh <lane> web playwright tracker-pings --project=mocked`.
