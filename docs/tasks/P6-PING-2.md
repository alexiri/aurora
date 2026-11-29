# P6-PING-2: The GitLab connector — to-dos polled per presence, replies in the discussion, quick actions neutralised, the token rotated (phase 6, P6-PINGS, D-493..D-495, D-519, C-1188, SEC-177)

## Why
An agent with its own GitLab account should wake when someone tags that account, and answer there
(`docs/tasks/P6-PINGS.md`, `P6-PINGS-GITLAB.md`). P6-PING-1 built the neutral side: `item.addressed`, `open_spaces`,
`reply_to`, `history.read` `after`, the connection-backed presence, the rotation write-back and `presence-report`. This
brief builds the built-in connector type `gitlab` that speaks GitLab's REST API v4 for it.

Read first:
- **`docs/26-gitlab-connector.md` (all of it). It is normative for this brief.**
- `docs/13-channels-connectors.md` §3.1 (built-in types, the host), §4 (the contract), §4.5, **§5.13**, §7
  (conformance), §8 (the SDK).
- `docs/20-mattermost-connector.md`: the existing built-in connector. Copy its structure: `managed.rs`, rendering,
  error mapping, `from_assignment`, tests with wiremock. Copy its `render::defuse` approach for mentions.
- `API_CONTRACTS` C-1180..C-1188.
- `08 §8.1`.
- `17` SEC-176, **SEC-177**.
- `18 §GitLab connector`.
- `15 §Production` (connector host) and `§Upgrades` (the new types).
- D-519.

## Scope

### 1. Crate `connectors/gitlab` (`aurora-connector-gitlab`)
- **Manifest (C-1188):** exactly as `26 §Manifest`. Field labels and help come from `26 §Integration setup fields`;
  `rotate_days_before`, `token_lifetime_days`, `doorbell_secret` are `advanced`. The setup guide (Markdown) says, in
  plain words:
  - what to create: a GitLab account for the agent and a token with `api` and an expiry;
  - that group-level items are not handled yet;
  - how to add the optional webhook.
- **Integration validate:** `GET /api/v4/version` without a token.
- **Presence validate** (`credentials: { token }`): `GET /user` and `GET /personal_access_tokens/self`. Require `api`.
  Answer `presence: { platform_user_ref, handle, display_name, token_expires_at }`.
- **Probe mode:** the same reads, no effect.
- **Polling, per presence** (`26 §Receiving`): the to-do list, the action table, the targets.
  - The note read and the discussion lookup.
  - The own-`@username` check for mentions.
  - Mark done only after `accepted`, `duplicate` or `rejected`.
  - The per-presence budget, and the slowed report.
  - One task per presence. A presence removed from the config stops its task.
  - The lease rule of `20 §Transport`: an integration not confirmed for `lease_secs` is closed.
- **Global ids:** resolve them through the to-do and, on a cache miss, GraphQL.
- **Operations:** the table of `26 §Posting`.
  - `reply_to` into the discussion.
  - `mention_speaker` for new notes.
  - Award emoji for the receipt and `speak_no_evil`.
  - The op marker and `maybe_sent`.
  - Uploads for files.
  - `presence.deprovision` → `ok`.
  - Everything else `unsupported`.
- **History:** `26 §History`, with and without `after`, the description first, at most 20.
- **Rendering (SEC-177):**
  - neutral Markdown passes through;
  - the quick-action escape (one function, `render::quick_actions`);
  - mass mentions defused through `user.lookup`, fail closed;
  - the output re-check of `13 §4.3`.
  - Write the conversion table in `26 §Rendering` as one row per construct of `13 §4.3`: native, or its conversion.
- **Token and rotation** (`26 §Rotation`):
  - a daily expiry read and `presence-report`;
  - rotate at the threshold with `expires_at`;
  - keep the new token in memory and use it;
  - write it back with retries;
  - on `409 stale_version`, revoke the new token with `DELETE /personal_access_tokens/self` and take the stored one;
  - report `manual` with the reason when rotation is impossible.
  - **Rotation order** (security review of P6-PING-1): GitLab makes the old token inactive when it rotates, so the
    new one is the only working token and is **never discarded** before the write-back answers `200` or `409`: keep
    it in memory and in use, and retry the write-back until then, `503 credential_check_failed` included.
  - **A renamed account** (`presence_account_mismatch`; security review of P6-PING-1). **Before rotating**, read
    `GET /user` with the current token: if its username is no longer the presence's handle (renamed after the
    attach), do **not** rotate; `presence-report` `renewal: "manual"`, `reason: "failed"` with the current
    `expires_at`, so the expiry warning fires while the old token still works.
  - **A refused write-back** (`422 presence_account_mismatch`, a rename in between; or any other `422` for the new
    token). The stored token is already dead: keep the new one in memory and in use (retry the write-back once a
    day only; a rename back lets it through), and at once `presence-report` `renewal: "manual"`, `reason:
    "unsaved_rotation"` (C-1187) with the **real** `expires_at` of the stored token, the one read before
    rotating, never an invented date. The core then asks the owners for a new token now ("The <Account> token must
    be replaced"), with one e-mail, until a token is stored: a person's Replace, or a retry that gets through.
    Nothing needs repeating; the core ignores a later report's `renewal` and `reason` until then. After a host
    restart the agent gets `credential_dead` unless a person has pasted a new token.
  - The token is never logged, never put in an error, a metric label or a status message. It is `Secret` in memory,
    redacted in `Debug`.
- **Doorbell:** `POST /gl/doorbell/<integration id>`. Constant-time `X-Gitlab-Token` check; never parse the body;
  rate-limit to one poll per 5 s per presence; `401` otherwise.
- **Platform URL rules:** as `20 §Transport` (public addresses only unless the operator allows private networks,
  `AURORA_TLS_EXTRA_CA_BUNDLE`, never echo the target's answer into validation errors).

### 2. The host and the chart (D-519(j))
- Add `gitlab` to `connectors/builtin` (`TYPES` in `build.rs`, the signed manifest, `lib.rs`).
- `connector_host.types` (default every built-in type): the host announces only those. An unknown name fails startup.
  Add the config key with its validation in `aurora-config`.
- The chart:
  - `connectorHost.types` (default `[mattermost, gitlab, jira]`; `jira` is accepted now and announced once P6-PING-3
    adds it);
  - render the setting;
  - make the `secrets` hook's bound token list the same types (`deploy/helm/aurora/templates/hooks.yaml`, which
    hard-codes `["mattermost"]` today);
  - the values comment, `helm-values-docs` and `settings-chart` guards, and `15`.
- Check that an upgrade keeps Mattermost running with the chart's hook: the upsert by name already updates `type_ids`
  (`crates/aurora-db/src/repo/connector_hosts.rs`). Prove it with a test.

### 3. Docs
- Update `26` with every *(verify)* you confirmed (date, how) or found different.
- Add the GitLab icon to `plugins/builtin/ICONS.md` if the connector's icon is new there.

## The real check: a throwaway GitLab CE container (D-519(i))
The owner does not provide accounts on a real GitLab. Check once against a **throwaway GitLab CE container**:
- `podman run` the `gitlab/gitlab-ce` image **pinned by digest** (write the digest and version in `26`), on the lane's
  own name and label (`--name <lane>-gitlab-ce --label aurora.lane=<lane>`), with anonymous or lane-named volumes only,
  on a loopback port that no other service uses.
- It is heavy (several GB of memory, minutes to boot): start it and every command that loads it through
  `scripts/dev/heavy.sh <lane> …`, never beside another heavy job, and never on the `aurora-dev` stack or its ports.
- Seed it with the admin token through the API: two people, a group, a project, the agent's account (a regular user),
  a project access token's bot user and, if CE has them, a service account.
- **Remove it afterwards**: `podman rm -f` the container and `podman volume rm` its own volumes (only the ones it
  created, by name or label; never a prune). Say in the report that it is gone.
- Never commit the container's tokens or passwords. The check is a script or an `#[ignore]` env-gated test kept in
  `connectors/gitlab/tests/live_ce.rs`, not a CI job.
- What CE cannot do (a paid-tier feature, such as group webhooks or service accounts if CE lacks them) is recorded
  in `26` as "not checkable on CE", and its fixture stays as written from the docs.

Record each answer in `26`, with the date and the CE version:
- the GitLab version (`GET /api/v4/version`);
- the to-do `action_name` for a mention, a group mention, an edit that adds a mention, an assignment, a review
  request, being made an approver, and a review of the account's merge request;
- whether a bot user (project access token) and a service account get to-dos;
- work items through the issues API (a project work item's `iid` in the issues routes);
- that a note starting with the escaped `/close` (and `/merge` on a test merge request) is shown and **not run**;
  pick another escape if the zero-width space is stripped;
- the award emoji names `eyes` and `speak_no_evil`;
- the discussion lookup;
- the GraphQL global-id resolution;
- `POST /personal_access_tokens/self/rotate` with `expires_at`: the old token is inactive, and the error when the
  lifetime exceeds the server's maximum.

If a fact differs from `26`, fix `26`, the code and the fixtures (re-record them from the container). If it changes a
contract, stop and ask the Orchestrator. The owner's first real use on gitlab.cern.ch is the live check of everything
CE cannot show; say in the report what that use should watch for.

## Not in this brief
Any core change (P6-PING-1; if you need one, ask), Jira (P6-PING-3), web screens (P6-PING-4), group-level epics and
work items.

## Tests that fail first
Write each test before the code, and see it fail.
- `18 §GitLab connector`: to-dos, notes, rendering, token and rotation, doorbell, error mapping, budget.
- The proof column of `17` SEC-177.
- Conformance: `tests/conformance/connector` runs against this connector with a wiremock GitLab, with the
  `open_spaces` scenarios P6-PING-1 added.
- Host: `connector_host.types` limits what is announced. A host token bound to `[mattermost]` with
  `types = [mattermost]` still registers after the upgrade, and the chart-rendered token covers `gitlab`.

## Tests move with the change
- Every test or fixture that lists the built-in types or the chart's values is updated in the same commit:
  `connectors/builtin` tests, `aurora-config` tests, Helm snapshots, the `edge-routes` and `settings-chart` guards.
- Never skip, loosen or delete a test.

## Security review (before merge)
An Opus reviewer reviews against SEC-176 and SEC-177 before the merge. The checklist:
- Quick actions can't run from agent text in any position, and code stays untouched.
- No mass mention notifies, including when the lookup fails.
- Every event is read back with the agent's token, and no doorbell body becomes an event.
- Mark-done happens only after the core accepted the event.
- The token never leaves the connector except to GitLab and the write-back.
- A conflict revokes only the connector's own new token.
- `reply_to` can't post into another item.

## Placement
- **After P6-PING-1 merges, beside P6-PING-4**, size **L**. One Sonnet lane (`rust-developer`).
- **Owns:**
  - `connectors/gitlab/**` (new; the workspace `Cargo.toml` members line);
  - `connectors/builtin` (the `gitlab` type);
  - `services/aurora-connector-host` (the `types` setting);
  - `crates/aurora-config` (the key);
  - `deploy/helm/aurora` (`connectorHost.types`, the hook);
  - `docs/26-gitlab-connector.md`, `15`, `plugins/builtin/ICONS.md`;
  - `docs/tests/security-coverage.md` (the SEC-177 row).
- `Cargo.lock` changes only by the new member. Ask before adding an external crate (`wiremock`, `reqwest` and
  `pulldown-cmark` are already in the workspace).
- **Lane gates:**
  - `scripts/dev/test.sh <lane> rust -p aurora-connector-gitlab`, `-p aurora-connectors-builtin`, `-p aurora-config`
    filtered;
  - the conformance run against the wiremock GitLab;
  - `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`;
  - `helm lint` and the chart guards;
  - `bash scripts/guards/run-all.sh`;
  - the CE container check once, through `scripts/dev/heavy.sh`, then removed.
  - CI is the full gate.

## Numbers
- D-493, D-494, D-495, D-519.
- C-1188 (implements C-1180..C-1187 on GitLab).
- SEC-177 (honours SEC-175, SEC-176).
- No migration.

## Completion report
(lane: the CE image digest and version, every *(verify)* answer from the container check with the date, what CE could
not show, and confirmation that the container and its volumes are removed; the quick-action escape that works; the rendering table as shipped; the rotation as built; the chart change and the upgrade test; anything in `26`
that changed.)

**Lane `p6-ping-2`, 2026-11-28, branch `alexiri/p6-ping-2`.**

### What was built
- `connectors/gitlab` (`aurora-connector-gitlab`): manifest (C-1188), validate, to-do polling per presence with the
  budget, mentions read back with the account's token, operations (§Posting), history, rendering, rotation and
  write-back, doorbell, managed entry.
- `connectors/builtin`: the `gitlab` type; `select()` for `connector_host.types` (unknown name fails startup; `jira`
  accepted, not yet announced; `fake` only under `test_types`). `connectors/builtin` holds the name check: the
  platform-name guard keeps it out of `aurora-config`, which checks only the list's shape.
- `aurora-config` `connector_host.types`; host `main.rs`.
- Chart: `connectorHost.types` (default `[mattermost, gitlab, jira]`), helper `aurora.connectorHostTypes` (shape
  check, empty fails), rendered into `connector_host.types` and into the `secrets` hook's bound token (`fake` added
  with `testTypes`); `23` documents it. Upgrade proof:
  `api/it/connectors_host_tokens.rs::an_upgrade_widens_the_charts_bound_token_and_keeps_the_old_type_served` (a
  `[mattermost]` token keeps registering; a host announcing more is `type_not_bound`; the same token upserted with
  the new list registers `gitlab`).
- Conformance: s22–s24 run for both the fake tracker and GitLab (`s22_gitlab`…`s24_gitlab`, the deleted-comment
  case in s23) against a stateful wiremock GitLab (`gitlab_platform.rs`, `gitlab_driver.rs`). The fake core gained
  `reject_next_events` and `fail_next_credential_writes`.

### Decisions (coordinator, 2026-11-28)
- `event_id` is `todo:<integration id>:<todo id>` (and `presence-removed:<integration id>:…`): the core dedupes per
  `(connector, event_id)` and to-do ids are per server. `26` fixed, and `27` for Jira.
- The doorbell secret is read from `integration.credentials.doorbell_secret` only (FIX-300 generates it); missing or
  under 16 characters: `401`.
- After FIX-300 merged (master merged into this branch), the manifest declares
  `doorbell: { path: "/gl/doorbell/{integration_id}", secret_in: "header" }`. New:
  `api/it/connectors_host_tokens.rs::the_core_accepts_every_built_in_manifest` registers every built-in manifest
  with the core's own checks (a test-only dependency of `aurora-api` on `aurora-connectors-builtin`).

### The real check (D-519(i))
- Image `docker.io/gitlab/gitlab-ce@sha256:401d34250d131ea41a424ea2642ace099936c74c08bfec146debac4b35ec8a6c`
  (`19.5.9-ce.0`), `GET /api/v4/version` → `19.5.9` (revision `8e69393a673`). Container
  `p6-ping-2-gitlab-ce` (label `aurora.lane=p6-ping-2`), loopback port 4630, started and loaded through
  `heavy.sh`/`test.sh`. **Removed with its three volumes** (`p6-ping-2-gitlab-{config,logs,data}`; it had no other
  mounts); nothing pruned; its tokens deleted from the scratchpad. The pulled image stays in the image cache.
- `connectors/gitlab/tests/live_ce.rs` passed (the real connector, a fake core): rotation and write-back with the old
  token `401`; mention, group mention dropped, assignment, description, review request, commit and task tags; replies
  into the tag's discussion; a reply to an internal note stays internal; award emoji; GraphQL; upload and API
  download; a deleted comment refused; every escaped quick-action spelling shown and not run (issue and, with merge
  rights, merge request) while an unescaped `/close` ran; no group, `@all` or entity spelling notified; one user's
  name did; a revoked token → `presence.removed`.
- Every *(verify)* answer is in `26` (marked **(CE 19.5.9)**). Where it differed or added to `26`: a group mention
  is `mentioned`; project work items arrive as `Issue`; the entity spellings of `@` notify (now decoded and
  defused); GitLab reads quick actions with its Markdown parser; history reads discussions (the only list with each
  note's discussion id, which the core needs to match the tag), not the notes list; uploads download through
  `GET /projects/:id/uploads/:secret/:filename`; commits have no award emoji; a token over the maximum gets
  `400 … must be before <date>` and that date is accepted. Once, GitLab filed a second `review_requested` to-do for
  one reviewer assignment (not reproduced); the connector sends one event per to-do.
- **Quick-action escape that works:** U+200B before the `/`.
- **Not checkable on CE** (watch on gitlab.cern.ch's first use): approver to-dos (approval rules are paid, `404`),
  `review_approved`/`review_changes_requested`, group webhooks, a real webhook's `X-Gitlab-Token` at the doorbell,
  how notes render (only stored text read). Also watch: a newly attached account's old pending to-dos all arrive at
  once (GitLab keeps them; no catch-up window); duplicate `review_requested` to-dos.

### Rendering and rotation as shipped
`26 §Rendering` (table, one row per construct) and `26 §Rotation`. Beyond the brief: `::include` lines are escaped
like commands; `@name` in math or an HTML block gets U+200B after `@`; a `409` waits for the config to show which
token is stored before revoking, so a stored write-back whose answer was lost never gets the stored token revoked.

### Tests (this lane; the full pipeline is left to CI)
- `scripts/dev/test.sh p6-ping-2 rust -p aurora-connector-gitlab`: all pass (rendering 11, receiving 14,
  operations 11, tokens 12, unit 13); `live_ce` ignored by default, run once against CE: pass.
- `-p aurora-conformance-connector -E 'test(/s2[234]_/)'`: 6 passed (fake and GitLab).
- `-p aurora-connector-host` (type/catalogue/signing/gitlab filters): pass; `-p aurora-config` filtered: pass;
  `-p aurora-api` the upgrade test: pass.
- `helm lint`, chart renders (default, `{mattermost}` + testTypes, empty and bad lists fail), guards.
- Final, after merging master (FIX-300): gitlab 61 passed (`live_ce` ignored), conformance 6, host 10 and config
  37 (filtered), `aurora-api` 9 (manifest acceptance, the upgrade test, `channel_doorbell`); `cargo fmt --check`,
  clippy `-D warnings` on the six touched crates, `extract-schema.py --check`, `run-all.sh`: all pass. No web
  change. `live_ce` ran before the merge; the merge changed no connector behaviour (the manifest gained
  `doorbell`).

### Fail-first evidence
- Rendering: run against placeholder functions: 8 of 11 failed (the 3 pass-through cases passed).
- Host: against a `select()` that ignored the list and without the `gitlab` type: 5 failed. Config: did not compile
  without the key.
- The behaviour tests were written after the code. Their sensitivity was checked by breaking five guards at once
  (reply-target membership, group-mention filter, doorbell comparison, the `409` wait, and a made-up `unavailable`
  rejection): the tests for the first four failed (5 tests, both `409` cases). The fifth did not: no test reaches
  the SDK's synthesized `unavailable` (the core answering a batch without naming an event). Sources restored and
  compared byte for byte; nothing sabotaged was committed.

### Security notes (SEC-177, SEC-176; for the review)
- **Quick actions:** the one function `render::quick_actions`, applied last to every body (post and edit), and to the
  plain-text fallback. Only a closed backtick fence at column 0 without inner fence lines is left alone.
- **Mentions:** fail closed (lookup error → defused); reserved words and group paths always defused.
- **Read-back:** events come only from the account's own to-do list and API reads; the doorbell never reads a body.
- **Mark-done** only after `accepted`/`duplicate`/`rejected`; the SDK reports a whole batch the core refused with a
  `4xx` as `rejected invalid`, which is therefore treated as a decision (an SDK limit, not changed here).
- **`reply_to`:** must parse as this thread's, and the note must be in the discussion read under the target item;
  every operation's item must be in its `space_ref` project.
- **Token:** `Secret` in memory, `Token([redacted])` in `Debug`, only in the `private-token` header and the
  write-back; GitLab's answer text never reaches an error. A conflict revokes only the connector's new token.
- **Network:** public addresses only unless `AURORA_GITLAB_ALLOW_PRIVATE_NETWORKS`; no redirects.

### Security review fixes (Opus review of the branch; each test seen failing first)
- **M1** (`ba5ecdf7`): a name GitLab may render longer than written (escape, entity, comment) is never allowed;
  `_@group` and the plain-text fallback are checked too.
- **M2** (`22fac36b`): internal notes never reach a public answer. Their replies ask to be internal; history keeps
  them to internal tags; with an unknown discussion only an internal tag posts (internally), and a public tag waits.
- **S1** (`805bafbc`): a rotated token is held by the connector host until the core stores it or answers `409`,
  across a lost lease and a late rotation answer.
- **S2, S4** (`8fcb1ede`): duplicate to-dos are one tag; a doorbell never beats `Retry-After` or a slowed interval.
- **S3** (`bc898687`, C-1180 amended, migration 000298): to-dos from before the presence's `attached_at` are marked
  done and not sent (7 days when there is none).
- **Notes** (the last commit): a quick action's slash is escaped however it is written; an operation naming no
  presence is refused (including the core's presence-less handle lookup for a new user link, which now fails on
  GitLab); `%2e` in an upload name is refused; a failing to-do backs off (1 minute, doubling to 1 hour); edit and
  delete first check the note is the agent's own.
- The CE live check was last run before these fixes. `live_ce.rs` gained rows for M1 and M2 which have not been run
  against CE.

After that review's side effects (each test seen failing first, except as said):
- **Two conversations:** an internal note's tag has `thread_ref` `<item>#internal`; everything posted there is
  internal (never a reply in a public discussion), and no read of the public thread returns an internal note.
  `27` and the P6-PING-3 brief ask the same of Jira, per visibility group or role.
- **Collapse narrowed:** a mention is one tag per comment (`mentioned` and `directly_addressed` alike). Two comments
  already gave two events before the change (`target_url` names the note), so that test passed from the start; the
  one that failed first is the same comment filed under both actions.
- Accepted: the core's presence-less handle lookup fails on GitLab, so a new user link's handle is cached only after
  an agent's search finds the user.

Opus re-check (no MUST), each test seen failing first:
- Every `@` in raw HTML and math is broken (an entity without `;` is decoded there); an invisible character after a
  name keeps it from being allowed.
- A note that was to be internal and is not is deleted and the post fails; a public note is not changed through an
  `#internal` reference.
- A to-do counts from the later of `created_at` and `updated_at`; a paused account runs no operation; a counter for a
  tag not found beyond the discussion cap (no test); doc `26` names three limits.
