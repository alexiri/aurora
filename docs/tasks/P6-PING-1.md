# P6-PING-1: Issue trackers as channels — the core: `item.addressed`, linking by SSO username, silence and 🙊, context and replies, the `can_own` attach, the presence's app connection, the rotation write-back and the gateway's re-read, token expiry (phase 6, P6-PINGS, D-493..D-495, D-519, C-1180..C-1187, SEC-175, SEC-176)

## Why
The owner wants a tag of an agent's own GitLab or Jira account ("`@nightmanager` fix this please" in a comment, an
assignment, a review request) to wake the agent, and the answer to appear where the tag was
(`docs/tasks/P6-PINGS.md`). GitLab and Jira become built-in channel connectors (P6-PING-2 and P6-PING-3). This brief
builds everything they share in the core, the gateway and the fake connector, so the two connector lanes only speak
their platform. The core keeps no platform names (the `no-integration-names` guard).

Read first:
- `docs/13-channels-connectors.md`: §4 (calls and shapes), §4.1 (`item.addressed`), §4.2 (`history.read`,
  `message.post`), §4.5 (`open_spaces`, `addressed`, `threads`, `reactions`), §5.1 steps 4, 5, 7, 8, §5.2, §5.7, §5.8,
  §5.9, **§5.13 (all of it)**, §6 invariants 5 and 6, §7;
- `API_CONTRACTS` **C-1180..C-1187** (all of them), and C-34, C-38, C-39, C-504, C-957, C-1080;
- `08 §8` and **`08 §8.1`**; `04 §OIDC` (`username_claim`), the permission-matrix rows and the audit rows marked
  P6-PINGS; `03 §Planned changes` › *Issue trackers as channels*;
- `17` SEC-175, SEC-176 and the issue-tracker residual risk; `18 §Issue trackers as channels`;
- D-493, D-494, D-495, **D-519**.

## Scope

### 1. Migrations and `03`
Two migrations, `20261201000296_channel_pings.sql` and `20261201000297_connection_token_expiry.sql`, exactly as
`03 §Planned changes` › *Issue trackers as channels*. Check the next-free line in `docs/PROGRESS.md` first. If either
number was taken meanwhile, take the next free ones and update PROGRESS's line, `03` and C-1185/C-1187 in the same
commit. Move the rows into the tables above in the same commit (`user_identities`, `user_links`, `channel_presences`,
`thread_links`, `app_connections`) and regenerate the fixture (`python3 scripts/extract-schema.py`; `--check` passes).
The gateway role gets no new grant.

### 2. Protocol (`aurora-protocol::connector`)
- `InboundEvent` kind `item.addressed` (C-1180).
- Capabilities `open_spaces` and `addressed`.
- `PresenceSetup.dedicated.connection`, `setup` fields.
- `HistoryReadOp.after`, `MessagePostOp.reply_to` and `mention_speaker`.
- `Presence.connection_id` and `setup`, the `connection_id` credentials target with `expires_at`.
- `PresenceReport` (C-1187), and the `credentials.validate` result's `presence` part (C-1185).
- `speak_no_evil` in the neutral reaction names.
- The SDK gains client methods for `presence-report` and the connection write-back.
- Unknown capabilities stay ignored, and older connectors keep working unchanged.

### 3. Registration
- A self-hosted (`aun_`) `register` whose manifest declares `presence_setup.dedicated.connection` is refused as an
  invalid manifest (D-519(a)).
- The host catalogue accepts it.
- Adding `connection`, `open_spaces` or `addressed` to an approved manifest is a widening (§3).

### 4. Inbox (`13 §5.1`, `§5.13`)
- Ingest validates `item.addressed` (declared reason, title ≤ 300, `https` URL on the integration's `tenant_ref`).
- Processing follows §5.1 with the actor as the speaker. The platform-voice line is built with `sanitize::label`
  (C-1180).
- **On `open_spaces` only:**
  - no sign-in link;
  - SSO-username auto-link (C-1183: exactly one active org member at the provider, else none);
  - unlinked → one `speak_no_evil` reaction where `reactions` exists, nothing stored;
  - linked without access → the same reaction, the `pending` person reach grant, owners told by dashboard, e-mail and
    push, no platform post;
  - the thread link keyed by the item;
  - context on every tag through `history_after` (C-1181);
  - no narration card;
  - `reply_to` and `mention_speaker` on the answer, the failure line and the frozen line.
- **Mattermost's behaviour is unchanged.** Every rule above checks the capability. It is never a platform test.

### 5. Linking by SSO username
- `username_claim` on the OIDC provider settings (static config and the `sign_in` instance-settings section, with the
  dashboard field's validation), default `preferred_username`.
- `user_identities.username` is written at every sign-in.
- The integration config keys `sso_username_autolink` and `identity_provider`, with their validation and critical
  audit rows (`channel_integration.username_autolink_enable|disable`).
- `user_link.create` with `via: "sso_username"` is critical.

### 6. Presences backed by an app connection (C-1182, C-1185)
- **Attach rule:** `can_own` (own right) on an `open_spaces` integration, for attach, re-attach and the
  `PATCH …/presences/{id}` `setup`. Detach stays `can_use`. Add the permission-matrix rows.
- **`POST /v1/agents/{agent}/presences:probe`** (`can_own`, rate class `check`).
- **Attach with `connection: { token } | { connection_id }`, `grant?`, `setup?`.**
  - **Network checks before the transaction:**
    - `credentials.validate` with `{ token }`;
    - the app method's probe for a pasted token;
    - the account comparison and the server comparison;
    - sealing the new connection's credential.
  - **Then one transaction through the existing writers:**
    - the app's token connect writer (scope `workspace`);
    - the one grant writer, when `grant` is set;
    - the presence insert;
    - the audit rows.
  - Where a writer opens its own transaction, refactor it to take one without changing its behaviour (its tests stay
    green). Say which ones in the report.
- **Host access:** `GET /v1/connector/config` delivers `credentials = { token }` (from the manifest's
  `credential_field`), the connection's `credentials_version` and `connection_id`, only under every condition of
  `13 §5.13` *Host access*. Otherwise there are no credentials, and the status is `needs_attention` /
  `connection_unavailable`. The config etag covers the connection's version.
- **`DELETE /v1/connections/{id}`** → 409 `connection_in_use` while a presence points at it.
- **`presence.deprovision`** for such a presence carries no credential copy.
- **DTOs:** `Presence`, `PresenceOption` and `Connection` gain the C-1182/C-1185/C-1187 fields. Regenerate OpenAPI and
  `web/src/lib/api/schema.d.ts`. P6-PING-4 builds the screens.
- **`05`:** the probe and `PATCH /v1/presences/{id}` rows are written as "not built yet" so the `docs-routes` guard
  passes before they exist. Once they are in the OpenAPI document, make them normal catalogue rows (method and path
  first).

### 7. Rotation write-back and the gateway (C-1186, `08 §8.1`)
- **`POST /v1/connector/credentials` with `target: { connection_id }`:**
  - authorize (the owning replica, an active presence, a managed connector of a bound type), else 403
    `credential_target_forbidden`;
  - take the connection's credential lock (reuse the OAuth refresh lock helper; do not write a second one);
  - re-read the row, compare-and-set;
  - replace only `credential_field`;
  - set `token_expires_at`, `token_renewal = automatic`;
  - write `connection.credential_rotate` through `audit::commit_critical` in the same transaction (add it to
    `SECURITY_CRITICAL_ACTIONS`);
  - after commit: `aurora_gateway_invalidate { scope: "connection", id }`, discard the old ref.
- **Gateway:** on an upstream `401` for a credential from a `fields` connection, re-read `credentials_version`. When it
  moved since the value was cached, reload the credential and retry once, only when the request body is held in full.
  Otherwise return the `401` as today.

### 8. Token state and expiry (C-1187)
- `POST /v1/connector/presence-report` writes the connection's `token_*` columns and the presence's poll state, only
  on a change.
- The attention kinds `account_expiring` (workspace) and `org_account_expiring` (organization):
  - computed on read in the existing feeds and counts (C-1080, C-1082);
  - sentences in `domains/attention/text.rs`.
- The once-per-expiry e-mail through the existing mailer, from the due-work engine or the daily pass, whichever the
  attention mail already uses. Dedup with `token_expiry_notified_for`, safe across replicas.
- `POST /v1/presences/{id}/reattach` re-validates a connection-backed presence with the connection's current token.

### 9. Agent-facing text
- The "where you talk" fragment line and the turn-context line, exactly as `13 §5.7`.
- Built from the integration's host, the presence handle and the declared reasons.
- They must not cite docs, §, FIX, D, C or SEC ids (D-483). Add a test that greps the rendered fragment for
  `D-`, `C-`, `SEC-`, `FIX-` and `§`.

### 10. Fake connector `open_spaces` mode (`connectors/fake`, test profile only)
- Items, comments, assignments, a description, the agent account's own comments, and tokens with an expiry.
- A control to tag, assign and edit.
- The `presence-report` and write-back calls.
- Conformance scenarios of `13 §7` for `open_spaces`, run against it.

## Not in this brief
The GitLab and Jira connectors themselves (P6-PING-2, P6-PING-3), any web screen (P6-PING-4), the chart's
`connectorHost.types` (P6-PING-2).

## Tests that fail first
Write each test before the code, and see it fail.
- `18 §Issue trackers as channels`: Contract, Inbox, Linking, Presence connection, Expiry.
- The proofs listed in `17` SEC-175 and SEC-176.
- Permission-matrix rows: `can_use` attach to an `open_spaces` integration is 403, and `can_own` is 201; detach stays
  `can_use`.
- `audit` coverage: `connection.credential_rotate`, `channel_integration.username_autolink_*` and
  `user_link.create` (`sso_username`) are critical.
- Gateway: retried once after a version move; no retry without a move; no retry for a streamed body; a second `401`
  stands.
- Run the existing `channels.rs`, `connectors_managed.rs` and `user_tokens.rs` tests **untouched**. They must stay
  green: Mattermost is unchanged.

## Tests move with the change
- Every test, fixture or snapshot that sees a changed DTO, the OpenAPI document, `schema.d.ts`, the permission matrix,
  the audit list or the config shape is updated in the same commit.
- Grep the IT JSON pins when a DTO changes (`rg -n '"presence|"connection' services/aurora-api/tests`).
- Never skip, loosen or delete a test.

## Security review (before merge)
An Opus reviewer reviews against SEC-175 and SEC-176 before the merge. The checklist:
- No path reaches an agent for an unlinked or unauthorized author.
- The auto-link cannot match a non-member or several users.
- No sign-in link is ever sent on `open_spaces`.
- `reply_to` is never taken from text.
- The token is delivered only under every host-access condition, and never to a self-hosted connector.
- The write-back is a compare-and-set under the lock, with the critical audit in its transaction.
- The token is absent from responses, logs, op payloads and audit rows (canary).
- The attach is all-or-nothing, and no network IO runs inside its transaction.
- The gateway retry cannot replay a request the platform acted on.

## Placement
- **First of the four**, size **L**. One Sonnet lane (`rust-developer`).
- **Owns:**
  - the two migrations and `03`;
  - `aurora-protocol::connector` and `aurora-connector-sdk` additions;
  - `services/aurora-api` `domains/channels/**` (inbox, linking, presences), the connector plane handlers,
    `domains/attention`, the OIDC sign-in's identity write;
  - `crates/aurora-gateway` (the re-read);
  - `connectors/fake`, `tests/conformance/connector`;
  - OpenAPI and `schema.d.ts` (regenerated);
  - the `04` matrix and audit rows if they need correcting as built;
  - `docs/tests/security-coverage.md` rows for SEC-175 and SEC-176.
- P6-PING-2 and P6-PING-4 start after it merges.
- **Lane gates** (D-491, owner 2026-11-27):
  - `scripts/dev/test.sh <lane> rust -p aurora-api` filtered to the new and touched tests, `-p aurora-gateway`
    filtered, `-p aurora-protocol`, `-p aurora-connector-fake`;
  - `cargo fmt --check` and crate clippy through `scripts/dev/heavy.sh`;
  - `python3 scripts/extract-schema.py --check`, `bash scripts/guards/run-all.sh`, the OpenAPI check.
  - CI is the full gate. Each lane uses its own test Postgres through `test.sh`: never `:55432`, never the
    `aurora-dev` stack.

## Numbers
- D-493, D-494, D-495, D-519.
- C-1180..C-1187.
- SEC-175, SEC-176.
- Migrations `20261201000296`, `20261201000297`.

## Completion report
(lane: the migration numbers as placed; the writers refactored to take a transaction; the protocol additions; the
test names proving each SEC-175 and SEC-176 clause; the gateway retry's body limit as built; the fragment text as
shipped; anything in C-1180..C-1187 that differs as built, amended in place under "As built".)
