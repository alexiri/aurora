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
    `expires_at`, so the expiry warning fires while the old token still works. If the write-back **still** answers
    `422 presence_account_mismatch` (renamed in between), the stored token is already dead: keep the new one in
    memory and in use (retry the write-back once a day only; a rename back lets it through), and **report that a
    person must paste a new token, at once**: `renewal: "manual"`, `reason: "failed"`, `expires_at` = **24 hours
    from now**, sent again with each daily read until the stored version moves. The report has no text of its own
    and the core shows `account_expiring` only for a **future** expiry within 14 days (a past, empty or month-away
    date shows nothing): this is what puts "Paste a new token before it expires." in front of the owners now (with
    its e-mail, one per reported date, so one a day until someone acts). The core still refuses that write-back,
    so after a host restart the agent gets `credential_dead` unless a person has pasted a new token.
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
