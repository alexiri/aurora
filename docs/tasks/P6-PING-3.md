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

## No real check: fixtures from the docs, fail-safes for the rest (D-519(i))
There is no Jira to check against before release: Data Center needs a licence, and the owner provides no accounts.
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
(lane: the Atlassian pages each fixture follows; each `27 §Risks` row and the test proving its fail-safe; what the
owner's first real use should watch for; the conversion table as shipped; the helpers moved to the SDK; anything in
`27` that changed.)
