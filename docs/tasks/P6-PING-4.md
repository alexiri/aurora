# P6-PING-4: Issue trackers in the dashboard — the server stepper, connecting an agent's own GitLab or Jira account (a token or an existing account, with its app access), the renewal line and the expiry warning (phase 6, P6-PINGS, D-493..D-495, D-519, C-1182..C-1187)

## Why
People set up what P6-PING-1..3 build (`docs/tasks/P6-PINGS.md`):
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

### 2. Connecting an agent's account (`14 §14`, the agent's chats)
- For an integration whose `PresenceOption.requires_owner` is true:
  - the owner-only message for members;
  - for owners, **Connect <Agent>'s GitLab account**.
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
  - the member's owner-only message.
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
  - `web/src/components/channels/**` (the tracker parts);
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
