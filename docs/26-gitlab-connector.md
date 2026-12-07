# 26 — GitLab Connector

Phase: **6** (P6-PINGS, D-493..D-495, D-519; brief P6-PING-2; C-1180..C-1188; SEC-175..SEC-177).
Built-in connector type `gitlab` of `aurora-connector-host` (`13 §3.1`), Rust, crate
`connectors/gitlab` on `aurora-connector-sdk`. Implements connector contract v1 (`13`) with the
phase-6 additions (`item.addressed`, `history.read` `after`, `message.post` `reply_to`,
`open_spaces`, the connection-backed presence, `POST /v1/connector/presence-report`; `13 §5.13`).

An agent gets its own GitLab account. When a person tags that account (a mention in a comment or a
description, an assignment, a review or approver request, a review of a merge request it authored),
the agent gets a turn and its answer is posted as a reply in the same discussion. A later tag in the
same issue or merge request continues the same conversation. There is no shared bot: every presence
is the agent's own account, and its token is the agent's GitLab app connection (D-494).

**Supported GitLab versions: those with the to-do and self-rotation APIs used below** (the version
that added `POST /personal_access_tokens/self/rotate` is not stated in GitLab's API docs; an older
server answers `404` and works without automatic renewal). **gitlab.cern.ch runs GitLab 19.5.9-ee**
(revision `af63f84bf70`, as reported by the server's built-in MCP endpoint on 2026-11-28). The API
facts below cite the public GitLab docs read on 2026-11-28. Those the docs did not settle were
**checked on 2026-11-28 against a throwaway GitLab CE 19.5.9** (revision `8e69393a673`, image
`docker.io/gitlab/gitlab-ce@sha256:401d34250d131ea41a424ea2642ace099936c74c08bfec146debac4b35ec8a6c`,
tag `19.5.9-ce.0`; D-519(i): run through `scripts/dev/heavy.sh` on the lane's own name, label and
volumes, removed with them afterwards). Each such answer is marked **(CE 19.5.9)**. The check is
`connectors/gitlab/tests/live_ce.rs` (ignored; not a CI job). What CE could not show is listed under
§Not checkable on CE; the owner's first real use on gitlab.cern.ch is the live check of it.

## Manifest

```json
{
  "package": { "id": "gitlab", "version": "1.0.0", "contract": 1, "publisher": "aurora" },
  "about": { "name": "GitLab", "icon_png_b64": "…", "setup_guide_md": "…" },
  "capabilities": {
    "threads": true, "edits": true, "buttons": false, "menus": false, "text_input": false,
    "reactions": true, "ephemeral": false, "native_status": false,
    "presence_dedicated": true, "presence_shared": false, "user_tokens": false,
    "email_verified": false, "commands": false, "history": true,
    "open_spaces": true, "dm": false,
    "addressed": ["assigned", "review_requested", "approval_requested", "review_submitted"],
    "files": { "max_bytes": 10485760, "max_count": 10 }
  },
  "instance_setup": { "fields": [ "public_url", "catchup_window_secs" ] },
  "integration_setup": { "fields": [ "server_url", "poll_seconds", "rotate_days_before",
                                     "token_lifetime_days", "doorbell_secret" ] },
  "presence_setup": { "dedicated": {
      "fields": [ "token" ],
      "connection": { "app_id": "gitlab", "method_id": "token",
                      "credential_field": "access_token", "account_metadata": "username" } } },
  "limits": { "message_max_chars": 60000, "writes_per_space_per_minute": 20 },
  "public_callbacks": ["doorbell"],
  "doorbell": { "path": "/gl/doorbell/{integration_id}", "secret_in": "header" }
}
```

The fields are form-field objects (`09 §3.4`): `presence_setup.dedicated.fields` is one `secret`
field `token` (the core keeps it in the connection, never in the presence's `setup`).

- `open_spaces`: anyone who can read an issue or merge request can comment on it, so the item is the
  thread, the description comes first in history, and no narration cards are posted (`13 §4.5`).
- `doorbell` (`13 §3`, `§5.13`): the optional webhook's path below the connector's public address.
  The core makes `doorbell_secret`, shows it once with the address and can make a new one.
- `dm: false`: GitLab has no direct messages, so no sign-in link is sent and strangers get silence
  and a 🙊 (`13 §5.1` steps 4–5). Every other rule (attach by `can_own`, linking, context on every
  tag, `reply_to`) is the one every platform has (D-519(e)).
- `email_verified: false`: GitLab shows another user's e-mail only when they made it public, or to an
  administrator's token. Linking uses the SSO username (`13 §5.9`).
- `message_max_chars` 60 000 keeps answers readable; GitLab's own limit on a note body is 1 000 000
  characters (docs.gitlab.com/api/notes, "Limited to 1,000,000 characters"). Longer answers split
  between blocks (`13 §5.2`).
- `files`: an answer's attachments are uploaded to the item's project (`POST /projects/:id/uploads`)
  and linked in the note. Inbound files linked in a note are fetched through `file.fetch` only when
  they are uploads of the same project.
- Capability narrowing at `credentials.validate`: none. `reactions` stays even when the account
  cannot award emoji in one project: that reaction answers `forbidden`, which never fails a turn.

## Integration setup fields

| Field | Type | Notes |
|---|---|---|
| `server_url` | url | "Your GitLab server", e.g. `https://gitlab.example.org`; a base path is kept (`https://host/gitlab`), handled as FIX-224 (D-467): every API URL is `<server_url>/api/v4/…`. Normalized (scheme lower-case, no trailing `/`, no query, fragment or credentials) and used as `tenant_ref` |
| `poll_seconds` | number, default 30, 15–3600 | how often each presence's to-do list is read |
| `rotate_days_before` | number, default 30, 1–180, `advanced` | renew a token when its expiry is fewer than this many days away |
| `token_lifetime_days` | number, default 365, 1–3650, `advanced` | the new token's lifetime, capped by the server (GitLab's default maximum is 365 days, docs.gitlab.com/user/profile/personal_access_tokens) |
| `doorbell_secret` | `generated_secret`, `advanced` | the `X-Gitlab-Token` value of an optional webhook (below). The core generates it (FIX-300) and stores it sealed as an integration **credential**; the connector reads `credentials.doorbell_secret` only, never `config` |

The platform address rules are `20 §Transport`'s: only public addresses unless the operator sets
`AURORA_GITLAB_ALLOW_PRIVATE_NETWORKS=true` on the connector host; `AURORA_TLS_EXTRA_CA_BUNDLE` is
trusted; what the server answers is never echoed into an error.

`sso_username_autolink` (boolean, default `false`) and `identity_provider` (an OIDC provider id) are
**not** connector fields: they are core-owned integration settings edited by org owners and admins
(`13 §5.9`). The integration has no token: `credentials.validate` for the integration calls
`GET /api/v4/version` without one (`200` or `401` from GitLab counts as reachable) and returns
`tenant_label` "<host><base path>".

Instance settings (managed connector, `13 §3.1`): `public_url` (url, optional, default
`<server.external_url>/connectors/gitlab`; the doorbell's address) and `catchup_window_secs`
(number, default 600, 1–86 400).

## The token

- **A personal access token of the agent's own account, scope `api`.** `read_api` is not enough: the
  connector writes notes and award emoji and marks to-dos done. `api` also allows the token to rotate
  itself (docs.gitlab.com/api/personal_access_tokens: "rotate" accepts a token with `api` or
  `self_rotate`).
- The account should be a regular user or a GitLab service account. Group and project access tokens
  create bot users. **(CE 19.5.9)** Both a project access token's bot user and a service account get
  to-dos when they are mentioned (CE has service accounts). A regular user or a service account stays
  the documented path: a bot user's token belongs to the project and its name is generated.
- `credentials.validate` for a presence (`credentials: { token }`):
  - `GET /api/v4/user` → `id` (`platform_user_ref`), `username` (the handle), `name`, `bot`;
  - `GET /api/v4/personal_access_tokens/self` → `scopes`, `expires_at`, `active`.

  A token without `api` is refused with "This token needs the api scope." (`invalid`). A token of
  another server is impossible: the integration's `server_url` is the only address used.
- **No `sudo` scope** (FIX-339, SEC-195): see [Acting as another user](#acting-as-another-user-fix-339-sec-195).
  `credentials.validate` refuses a token whose scopes include `sudo` with "This token can act as
  other GitLab users (sudo scope). Create one without it." (`invalid`), before anything else about
  it matters.
- **Stored once** (D-494): the token is the credential (`access_token`) of the agent's GitLab app
  connection with the `token` connect method, on the same server (the connection's instance is the
  registered self-hosted GitLab whose `https://<host><base_path>` equals `server_url`, or
  `gitlab.com`). The app's probe (`GET /api/v4/user`, metadata `username`) and the connector must read
  the same `username` (`13 §5.13`). The connect form's description for agent accounts says to tick
  `api` and set an expiry.
- **Expiry.** GitLab requires an expiry by default, at most 365 days unless an administrator changes
  the maximum (docs.gitlab.com/user/profile/personal_access_tokens). The connector reports
  `expires_at` once a day (`POST /v1/connector/presence-report`).

## Acting as another user (FIX-339, SEC-195)

GitLab lets a token with the `sudo` scope (an administrator's) act as any user, through the `Sudo`
header, a `sudo` query parameter or a `sudo` body member. It also prefers a token the request
brings (a `PRIVATE-TOKEN` or `Job-Token` header, a `private_token`, `access_token` or `job_token`
parameter) over the `Authorization` header Aurora injects, so a token an agent minted or read from
a repository or CI variable would be used under the connection's name. Aurora never uses a token
with `sudo` and never sends any of these. The GitLab app declares it (`apps[].refuse`, `09 §3.4`);
nothing in the gateway or the API names GitLab.

- **The request** (`refuse.request_headers: [Sudo, PRIVATE-TOKEN, Job-Token, Deploy-Token]`,
  `request_params: [sudo, private_token, access_token, job_token, feed_token]`; the last of each
  since 1.14.0): the gateway refuses it on every GitLab host and path, reads, GraphQL, git and
  requests no tool matches included, `403 request_input_refused`. It is refused, never stripped.
- **Limit: request bodies over 10 MiB.** To look for those parameters the gateway reads in full
  every body GitLab would take parameters from: JSON, a urlencoded or multipart form, XML, or a body
  without a content type. One longer than **10 MiB** is refused, as is a compressed one. **A
  multipart upload over 10 MiB (a large attachment) is therefore refused**; a file sent as
  `application/octet-stream`, and git pushes and fetches, are not read and have no such limit.
- **A token being connected** (`refuse.token_scopes`): the connect form, a reconnect and a pasted
  agent-account token read `GET /api/v4/personal_access_tokens/self` and refuse `sudo` with `422
  token_scope_refused`. A token whose scopes cannot be read is not accepted. A sign-in (OAuth) that
  is granted the scope is refused the same way; Aurora asks for none.
- **A stored token** is checked at its next use: the gateway reads its scopes once per stored
  version before it first sends it (card lookups and the resend after a `401` included), and the
  account's Test reads them too. With `sudo` the connection goes `reauth_required`, its
  `status_reason` the app's message (`token_refused: …`), shown on the account; a token without it
  puts it right. While the scopes cannot be read the request is refused `503 token_unverified` and
  nothing changes.
- **Agent accounts for tags** (P6-PINGS: the same GitLab tokens): the connector reads the scopes of
  every served token before it first uses that version (polling and posting alike). With `sudo` it
  uses it for nothing and sends `presence.removed` (`account_too_powerful`): the presence needs
  attention ("The token can act as other users (sudo scope)…"), until the token is replaced. A
  connection-backed presence also loses its token when the connection goes `reauth_required`.
- **An administrator's token without `sudo`** still has GitLab's administrator routes, among them
  `POST /api/v4/users/:id/impersonation_tokens` and `POST /api/v4/users/:id/personal_access_tokens`,
  which make a token of another user. No tool of the GitLab app covers either, and since 1.14.0 a
  request no tool matches is blocked under every grant (`grants.block_untooled`, below), so neither
  is sent. What the app's tools themselves reach with such a token stays reachable.
- **`admin_mode` is not refused.** It lets an administrator's token use administrator routes where
  the instance has Admin Mode on; it does not make a request act as another user, and an
  administrator's token on an instance without Admin Mode has those routes anyway, so refusing the
  scope would not keep administrator tokens out. A deployment that wants it refused too adds it to
  the manifest's `scopes` list.

## Rotation (D-494, C-1186)

- Once a day per presence the connector reads `GET /api/v4/personal_access_tokens/self`. When
  `expires_at` is fewer than `rotate_days_before` days away it calls

  ```
  POST /api/v4/personal_access_tokens/self/rotate   { "expires_at": "<today + token_lifetime_days>" }
  ```

  The answer carries the new token and its `expires_at`. GitLab makes the old token inactive at once
  **(CE 19.5.9: the old token answers `401 invalid_token`)**. Without `expires_at` the new token gets
  one week **(CE 19.5.9)**, so the connector always sends it. A lifetime past the server's maximum
  answers **(CE 19.5.9)** `400 {"message": "400 Bad request - Expiration date must be before
  <date>"}`, and the old token stays active. That date is itself accepted (it is the latest allowed:
  365 days from today by default), so the connector retries once with it, else reports
  `renewal: "manual"`, `reason: "refused"`. A `read_api` token may read its own expiry but rotating
  it answers `403 insufficient_scope` **(CE 19.5.9)**. The check runs with a presence's first poll
  and then once a day.
- **Before rotating** the connector reads `GET /api/v4/user`; when its username is no longer the
  presence's handle (renamed since the attach) it does **not** rotate and reports `renewal:
  "manual"`, `reason: "failed"` with the current `expires_at`.
- The connector **keeps the new token in memory**, uses it at once, and writes it back
  (`POST /v1/connector/credentials`, target `{ connection_id }`, `expected_version` = the version it
  holds, `credentials: { token }`, `expires_at`). It is never discarded before the write-back answers
  `200` or `409`: every other answer is retried with backoff (`503 credential_check_failed`
  included). A refused token (`422`, for example `presence_account_mismatch` after a rename in
  between) is retried once a day, and at once reported `renewal: "manual"`, `reason:
  "unsaved_rotation"` with the **stored** token's real `expires_at` (C-1187), once. Nothing is rotated
  while a rotation is under way or unsaved.
- The unsaved token is kept **for the whole connector host**, by connection, not in the open
  integration: losing the lease, reopening the integration or restarting the connector (changed
  settings) keeps it, and whoever serves the connection next uses it and goes on with the write-back,
  until `200` or `409`. The rotate request runs as its own task, so an answer that arrives after the
  integration closed is still kept. A `401` is not reported while the rotate answer is awaited.
- **A connection dropped in the middle of the rotate request** loses the new token, by design:
  GitLab may have rotated already, no answer arrives to keep, and the old token is inactive. It ends
  as a lost token below.
- **A compare-and-set conflict** (`409 stale_version`): the connector waits until its configuration
  shows which token is stored. If it is the one it made (an earlier attempt was stored and its answer
  lost), nothing happens. Otherwise a person's token wins: the connector revokes the token it made
  (`DELETE /api/v4/personal_access_tokens/self`, authenticated with that token, `204` **(CE
  19.5.9)**) and takes the stored one.
- **No rotation**: a server without the rotate route (`404`), a `403`, or a token whose scopes lack `api`: the connector
  reports `renewal: "manual"` with `reason` `not_supported`, `refused` or `missing_scope`. A token with
  no expiry reports `no_expiry` and is never rotated.
- **A lost token.** If the host **process** dies between the rotate and the stored write-back, the new token is
  gone and the old one is already inactive. The next poll answers `401`: the presence goes `disabled`
  (`credential_dead`) and the owners are told to replace the token (`13 §5.13`). The window is one
  request long, at most once a year per account.
- **A dead token.** A `401` must persist for 40 seconds (longer than a config poll, so a person's
  Replace arrives first) before the connector sends `presence.removed` (`token_revoked`, event id
  `presence-removed:<integration id>:<presence id>:<credentials version>`) and stops polling that
  presence until its credentials change.

## Receiving: the agent account's to-do list

GitLab already does the "who was tagged" work: a direct tag creates a **to-do** for the tagged user.
Per presence, every `poll_seconds`:

```
GET /api/v4/todos?state=pending&per_page=100
```

To-do fields used (docs.gitlab.com/api/todos): `id`, `project`, `author`, `action_name`,
`target_type`, `target`, `target_url`, `body`, `created_at`. By `action_name`:

| `action_name` | Event | Speaker |
|---|---|---|
| `mentioned`, `directly_addressed` | `message.posted`, `bot_mentioned: true` | the to-do's `author` |
| `assigned` | `item.addressed` `assigned` | `author` |
| `review_requested` | `item.addressed` `review_requested` | `author` |
| `approval_required`, `added_approver` (D-519(h); both are documented action names) | `item.addressed` `approval_requested` | `author` |
| `review_submitted` (documented; someone reviewed the agent's merge request) | `item.addressed` `review_submitted` | `author` |
| `review_approved`, `review_changes_requested` (documented as added in 19.6 behind a flag) | `item.addressed` `review_submitted` | `author` |
| `build_failed`, `unmergeable`, `merge_train_removed`, and every action without a person behind it | none in the first version (D-495(a)); marked done | — |
| `marked` (the account added it itself), `member_access_requested`, the `ssh_key_*`, `duo_*` and access-granted kinds, and any action not listed | ignored; marked done | — |

**(CE 19.5.9)** the actions seen: a mention in the middle of a comment or in a description
`mentioned`; a comment that starts with `@account` `directly_addressed`; a **group** mention
`mentioned` (the same name, so step 3 is what tells them apart); an edit that adds a mention a new
`mentioned` to-do; an assignment `assigned`; a review request `review_requested`; a published review
on the account's merge request `review_submitted`; a plain approval of it no to-do. A commit comment
files `mentioned`/`directly_addressed` with `target_type: "Commit"` (the target's `id` is the sha).
The to-do's `body` of a description mention is the item's **title**, so the description is read from
`target.description`. Once in the check, GitLab filed a second `review_requested` to-do for one
reviewer assignment; the connector sends one event per to-do.

**Targets.** `Issue`, `MergeRequest`, `Commit`, and a project's `WorkItem` (handled through the
issues API by its `iid`). **(CE 19.5.9)** a project work item (a task) arrives as `target_type:
"Issue"` with `target.type: "TASK"`, its `iid` works in the issues routes (the item, its notes and
discussions), and issue pages are at `/-/work_items/<iid>`; a `target_type` of `WorkItem` is still
accepted. Group-level items (`Epic`, a group `WorkItem`, anything without a project) are not
delivered in the first version: the to-do is marked done and counted
(`aurora_connector_gitlab_unsupported_target_total`), and the setup guide says so.

For each to-do the connector:

1. **Builds the event.**
   - `event_id = "todo:<integration id>:<todo id>"`: to-do ids are numbered per server, one managed
     connector serves several GitLab servers, and the core removes duplicates per
     `(connector, event_id)` (P6-PING-2).
   - `space`: `ref` the project id, `label` its `path_with_namespace`, `kind` `channel` for a public
     project and `private` otherwise (visibility from `GET /projects/:id`, cached 5 minutes).
   - `thread_ref`: `<target_type>:<global id>` (`Issue:<id>`, `MergeRequest:<id>`), so a moved item
     keeps its thread; a commit is `Commit:<project id>:<sha>`. A tag in an **internal** note has
     the item's ref plus `#internal` (`Issue:<id>#internal`): a thread, and so a conversation, of
     its own (§History). The connector resolves a global id to
     its project and `iid` from the to-do, and on a cache miss through GraphQL
     (`issue(id: "gid://gitlab/Issue/<id>") { iid projectId }`, likewise `mergeRequest`;
     `workItem(id: …) { iid project { id } }`) **(CE 19.5.9: all three answer; `iid` is a string,
     `projectId` a number, `project.id` a global id, and an unknown id is `null`)**.
   - `item`: `ref` = the thread ref, `kind` (`issue`, `merge_request`, `commit`, `work_item`),
     `title` (≤ 300), `url` (the target's `web_url`).
   - `author` / `actor`: `ref` the author's `id`, `handle` `@<username>`, `display_name` `name`,
     `kind: "bot"` when GitLab says `bot`.
2. **Reads the comment** for a mention. `target_url` names the note (`#note_<id>`); the connector reads
   it with `GET /projects/:id/<issues|merge_requests>/:iid/notes/:note_id` (commits: the commit's
   discussions). A note does not carry its discussion id **(CE 19.5.9: no such field)**, so the
   connector lists the item's discussions (`GET …/discussions?per_page=100`, `X-Total-Pages`, newest
   pages first, at most 20 pages) and takes the one whose `notes` hold the note; no route maps a note
   to its discussion. When none holds it (the cap, or not listed yet), §History's internal-note rule
   applies. `message_ref` = `<thread ref>:note:<note id>:<discussion id>`. A mention in a
   description has no note: `message_ref` is the item's ref.
3. **Keeps direct tags only.** A group mention gives every group member a to-do, with `action_name`
   `mentioned` like a direct one **(CE 19.5.9)**, so the connector keeps a `mentioned` or
   `directly_addressed` to-do only when the note (or the description) mentions the account's own
   `@username` (case-insensitive, at a word boundary, outside code); otherwise it marks it done and
   sends nothing. An edit that adds a mention creates a new to-do **(CE 19.5.9)**, so it arrives as a
   new event.

   **A text changed after the to-do is dropped** (SEC-177; P6-PING-3 review). The speaker is the
   to-do's `author`, but the text is read at poll time, and meanwhile a Maintainer may edit anyone's
   note, and a Reporter a description, and time it. The REST API names no editor, and the core
   takes no event without a speaker, so when the note's `updated_at` (for a description tag, the
   item's, from the same to-do list answer) is later than the to-do's `created_at`, or either
   cannot be read, **nothing is sent**: the to-do is marked done and counted
   (`aurora_connector_gitlab_edited_since_todo_total`). This holds even when the edit was the
   to-do author's own, since that cannot be shown. A commit's message cannot change, so a commit's
   own text is not checked (its notes are). The cost: any change after the to-do drops it, which for
   a description tag includes a comment or a label added to the item before the poll (the item's
   `updated_at` moves), and the person tags again. Not yet seen on a real GitLab: whether GitLab
   itself moves either time after filing a to-do; the metric shows it at first use.
   **Where the tag was made** (`location`, `13 §4.1`, FIX-322, D-544, C-1235). Every
   `message.posted` and `item.addressed` carries it, from the to-do and the reads of steps 2 and 3,
   with no further request (but one, below):
   - `url`: the to-do's `target_url` for a comment (`…#note_<id>`), else the item's page;
     `container`: the project's `path_with_namespace` and `name`.
   - `item`: `kind`, `label` the number people use (`!12`, `#7`; a commit's first 8 characters),
     `title`, `url`, and from the to-do's `target` its `state` and, for a merge request, `draft`,
     `source_branch`, `target_branch` and `sha` as `head_sha` **(CE 19.5.9: the to-do list's merge
     request target has all of them)**.
   - `ids`, under the names the built-in GitLab tools take: `project` (numeric id), `iid` (a commit:
     `sha`), `discussion_id` when known, `note_id`.
   - for a comment: `discussion_ref`, `reply` (not the discussion's first note) and, for an internal
     note, `audience: "internal note"`.
   - **a comment on code** (`code`): the discussion's `position`, which is its first note's, else the
     note's own (never an internal first note's for a note that is not internal): `old_path`,
     `new_path`, `old_line`/`new_line` (as `line.old`/`line.new`), `position_type` as `content`,
     `base_sha`, `start_sha`, `head_sha`. **(CE 19.5.9)** `GET …/notes/:id` and the discussions both
     give a `DiffNote` its `position`; a reply carries a copy of its discussion's; a general thread's
     note is a `DiscussionNote` with none; a `file` position has no line keys; a **multi-line**
     comment has `line_range.start`/`end` with only `line_code` (`<sha1 of the path>_<old>_<new>`)
     and `type` (`new`: added, `old`: removed, `null`: unchanged) and no line numbers, so the
     connector reads them from the line code (and takes `old_line`/`new_line` where an end has
     them). Both numbers of an added or removed end's line code are filled in, so `type` says which
     counts.
   - **outdated:** on a merge request, `outdated: true` when `position.head_sha` is not the to-do
     target's `sha`. **(CE 19.5.9)** after a push GitLab moves the positions of unchanged lines to
     the new `head_sha`, and leaves a comment whose lines changed on the diff it was made on (with a
     system note "changed this line in version …"). GitLab moves them in the background, so a tag
     read at once after a push may read as outdated.
   - **commit comments:** a diff comment made with the commit **discussions** API (or the web UI) is
     a `DiffNote` with a `position`. One made with `POST …/repository/commits/:sha/comments` is a
     `LegacyDiffNote` whose discussion has **no** position **(CE 19.5.9)**; only
     `GET …/commits/:sha/comments` names its `path`, `line` and `line_type`, so for such a note the
     connector reads that list once (its first 100) and takes the comment with the same author, time
     and text. A failed read costs only the line.
4. **Sends, then marks done.** Events go to `POST /events`; **only after** the core answers `accepted`
   or `duplicate` does the connector call `POST /todos/:id/mark_as_done`. A crash between the two
   resends and the core drops the duplicate (at-least-once). A `rejected` event is marked done too:
   the core has decided. An event the core never answered for is no decision: the to-do stays pending.
   So does one whose GitLab reads failed (except a `404`: what it names is gone, so it is marked
   done).
   **One tag once.** GitLab sometimes files the same tag twice (seen on CE 19.5.9 with a review
   request). Only true duplicates are one tag:
   - for a mention (`mentioned` or `directly_addressed`, which count as the same here), the same
     comment (the note id in `target_url`) by the same author, or the same description. Two comments
     are always two tags, however close;
   - for an action with no comment (`assigned`, `review_requested`, `approval_required`, …), the same
     `action_name`, `target_url` and author.

   Within a poll, and for 10 minutes after its event was decided, only the first is sent; the others
   are marked done once it is accepted (counted, `aurora_connector_gitlab_collapsed_todo_total`), and
   wait while it waits. A second re-assignment or review request by the same person on the same item
   within those 10 minutes is therefore not sent.
5. **Mentions in the text** are written as the neutral tokens, with `mentions[].handle` = `@username`
   and `label` the display name (D-460); text a person typed cannot form a token. A note's
   `/uploads/…` links are the event's `files` (`upload:<project>:<secret>:<name>`, size unknown, at
   most 10).

The echo guard is the core's (`13 §5.13`): to-dos authored by the presence's own account are sent
like any other and ignored there; the connector also drops them before sending, as a saving.

**Catch-up** (D-519(c)): a pending to-do stays pending until it is marked done, so a connector that
was down finds every tag it missed on its first poll; no cursor is needed. `catchup_window_secs`
does not apply to GitLab.

**Not before the attach** (C-1180). A newly attached account may hold years of pending to-dos. A
to-do created before the presence's `attached_at` (the config's `Presence`: its creation, or its
last re-attach; one minute of margin for GitLab's clock) is marked done and counted
(`aurora_connector_gitlab_before_attach_todo_total`), and nothing is sent; so is one made while a
presence was disabled, once it is re-attached. Without `attached_at` (an older core), to-dos older
than 7 days are treated so. A to-do's time is the later of its `created_at` and `updated_at`:
GitLab puts an old to-do back to pending when it is asked for again.

**A to-do that keeps failing** (an error other than `404`) is tried again after a minute, doubling
up to an hour, and costs no request until then, so it cannot use up the budget ahead of newer tags.

**Doorbell (optional).** A project or group webhook on *Comments*, *Issues events* and *Merge request
events*, address `<public_url>/gl/doorbell/<integration id>`, secret token = the integration's
`doorbell_secret`. GitLab sends it as `X-Gitlab-Token` in plain text (docs.gitlab.com/user/project/
integrations/webhooks). The connector compares it in constant time, then polls every presence of that
integration at once, at most once per 5 s per presence (a ring only brings the next poll forward: never
before that gap, before the end of a `429`'s `Retry-After`, or before a slowed presence's interval); a missing or wrong token is `401` and nothing
happens. The body is not parsed. Group webhooks need a paid tier (same doc); without a doorbell the
delay is the poll interval.

**Cost.** One request per presence per interval when nothing happened, plus one note read and one
discussions read per mention (and cached project and user reads). GitLab's authenticated rate limit
is per user, and each presence is its own user. The per-presence budget of `13 §5.13` (60 requests a
minute, counted over every request with that token) applies: a cycle stops once it is spent (the
rest stays pending), the interval doubles (at most 300 s) and the slowed poll is reported.

## History (`history.read`)

- `thread_ref` → the item's notes, read through its **discussions** (the only list that names each
  note's discussion, which the history's `message_ref`s need to equal the events'), without system
  notes (`system: true`), ordered by `created_at`, then `id`. With `after`, only the notes after that
  one; an `after` that is not found reads as if absent, without the description. With `before` (the
  tag), only the notes before it; a tag that is the item has nothing before it. Without `after`, the
  item comes first, as its own message (`message_ref` = the item's ref, author = the item's
  author): `Merge request !12: <title>` (`Issue #7: …`, `Work item #7: …`), a blank line and the
  description, or the first line alone when the description is empty (FIX-322); a commit is
  `Commit <8 characters>`, a blank line and its message, by its author's name.
- (FIX-322, C-1237) A note says its place: `discussion_ref` and `reply` where its discussion has
  more than one note to be read here (counted over the notes this conversation may read) or is on
  code, and `code` from the discussion's position as above.
- At most 20 entries (the core's cap): the description (without `after`) and the newest of the rest,
  returned oldest first. Notes of every discussion of the item are included: the agent needs the whole
  picture of the item. The connector's own markers are removed.
- **Internal (confidential) notes** are read by fewer people than the item, so they never reach a
  public turn or a public answer:
  - **Two conversations.** The core keeps one conversation per `thread_ref`, so an item has two:
    `<item>` and `<item>#internal`. A tag in an internal note belongs to the second, and so do its
    `message_ref`s (`<item>#internal:note:<id>:<discussion>`). Public tags, description tags and
    `item.addressed` belong to the first. What an internal turn read, and what the agent answered
    in it, is no part of the public conversation. A commit has no internal notes, so
    `Commit:…#internal` is not a reference. A `reply_to` of one of the two is `invalid` in the other.
  - **Everything posted into `<item>#internal` is `internal: true`**: a reply, a post with no
    `reply_to`, failure lines and cards. GitLab gives a reply its discussion's visibility, so when
    `reply_to` there names a note of a discussion that is not internal, the post is a new internal
    comment instead of a reply.
  - **The connector checks that it stayed internal.** When a note was to be internal and GitLab's
    answer does not say it is, the connector deletes it and the post is `forbidden` (so too for the
    "working" placeholder, a failure line and the frozen line, which are posts like any other).
    `message.update` and `message.delete` through an `<item>#internal` reference change only a note
    that is internal (else `forbidden`).
  - `history.read` leaves internal notes out unless it reads `<item>#internal` **and** the tag
    (`before`) is itself an internal note. With no `before` (a read by the agent's tool) or one that
    cannot be found, they are left out.
  - Should a `reply_to` in the public thread name an internal note, that answer is posted with
    `internal: true` too. **(CE 19.5.9)** GitLab also gives a reply the visibility of its
    discussion, but the connector never counts on it.
  - An internal tag whose discussion is not listed is delivered as
    `<item>#internal:note:<id>:unknown`; its answer is a new internal comment. Any other `reply_to`
    with an unknown discussion is refused (`invalid`). A public tag whose discussion is not listed
    yet waits (its to-do stays pending): a reply to it would otherwise become a new public comment.
- A confidential **item** (a confidential issue) is read by the same people throughout: its answer
  goes into the same item. The connector never moves text between items.
- **Outside the connector's control:** it keeps what GitLab holds apart, but the agent's own memory
  or tools (a GitLab tool with its own token, for one) can still carry internal content into a public
  conversation.
- **A very large item:** a public tag on an item with more than 2000 discussions whose note is not in
  the pages read (the first and the newest 19) is never delivered: its to-do stays pending. Searches
  that miss on such an item are counted, `aurora_connector_gitlab_discussion_cap_total`.

## Posting

| Op | GitLab API |
|---|---|
| `message.post` with `reply_to` a note | `POST /projects/:id/<issues\|merge_requests>/:iid/discussions/:discussion_id/notes` (commits: the commit discussion's notes) |
| `message.post` without a discussion (a description tag, `item.addressed`, a doorless post) | `POST /projects/:id/<issues\|merge_requests>/:iid/notes`, the body starting with `@<speaker>` (`mention_speaker`) |
| `message.update` / `message.delete` | `PUT …/notes/:note_id` / `DELETE …/notes/:note_id`, only after reading the note and finding the presence's own account as its author (else `forbidden`; GitLab lets a maintainer change other people's notes) |
| `reaction.add` / `reaction.remove` | award emoji on the note (`POST …/notes/:note_id/award_emoji { name }`, `DELETE …/award_emoji/:award_id`) or on the item for an item ref (docs.gitlab.com/api/emoji_reactions). Neutral names map 1:1: `eyes` (receipt), `speak_no_evil` (🙊, the refusal), `white_check_mark`, `x`, `hourglass_flowing_sand` **(CE 19.5.9: all five exist)**. Awarding twice answers `404 … has already been taken`, which is `ok`. Commits have no award emoji **(CE 19.5.9: `404`)**: `forbidden` |
| `file.fetch` | `GET /projects/:id/uploads/:secret/:filename` with the token **(CE 19.5.9: a token downloads through this API route)**, size-capped → `PUT /v1/connector/files/{op_id}` |
| `user.lookup` | `GET /users/:id` or `GET /users?username=` **(CE 19.5.9: a group's path and `all` find no user)** |
| `history.read` | above |
| `presence.deprovision` | nothing on GitLab: `ok` (the person revokes the token there) |
| `credentials.validate` | above |
| `presence.provision`, `spaces.list`, `space.members`, `status.*`, `user_token.verify` | `unsupported` |

- Every operation runs with one presence's token: its sender's, else the operation's `presence_id`.
  An operation that names neither is `invalid` and nothing is read; no other presence's account
  stands in. A paused presence (no token served) runs none (`unavailable`). (So the core's presence-less `user.lookup` for a new user link's handle fails on GitLab;
  the handle is cached once an agent's search finds the user.)
- An upload name with an encoded slash or dot (`%2f`, `%2e`, any case) is not a file reference.
- The receipt is the `eyes` award on the tagging note, or on the item for a description or an
  `item.addressed` event; it is removed when the answer posts (`13 §4.5`).
- The refusal is one `speak_no_evil` award on the note (or the item), never removed.
- Failure line, approval cards and the frozen line are notes under the shared-space rules: an approval
  card gives no details and has no buttons (D-192). No narration cards (D-495(d)).
- A `reply_to` whose item is not `target.thread_ref` is `invalid` and nothing is posted. So is one
  whose message is gone, or not in the discussion it names: the connector reads
  `GET …/discussions/:discussion_id` on the target item and finds the note in it before posting
  **(CE 19.5.9: a discussion of another item, or one whose only note was deleted, is `404`; a reply
  to an individual comment turns it into a discussion)**. Every item an operation names must be in
  its `space_ref`'s project.
- On an issue or a merge request a new comment is a plain note (`POST …/notes`), not a new
  discussion, which a merge request might require to be resolved; its discussion is then looked up
  for the `message_ref`. A commit takes only discussions.
- `maybe_sent`: every note the connector writes ends with an invisible marker
  (`<!-- aurora-op:<op_marker> -->`); on a re-claim it reads the item's last 50 notes for one of its
  own account with it before posting again.

**What the agent itself can post (the built-in GitLab app, 1.6.0, FIX-323, D-544).** The connector's
answer above is the answer to a tag; it is posted already. Anything else an agent writes goes through
the app's tools, with the approvals of `09`: a general note (`create_issue_note`,
`create_merge_request_note`), and, new, `create_merge_request_discussion` (a discussion on a line,
several lines, a file or general: `POST …/merge_requests/:iid/discussions` with a `position`),
`reply_merge_request_discussion` and `reply_issue_discussion` (`POST …/discussions/:discussion_id/notes`),
and `create_commit_comment` (`POST …/repository/commits/:sha/comments`, `note`, `path`, `line`,
`line_type`); reads: the discussions of a merge request (list, one), an issue's and a commit's
discussions, a commit's comments and the merge request's diff versions (`GET …/versions`: the
`base_commit_sha`, `start_commit_sha` and `head_commit_sha` a position's `base_sha`, `start_sha` and
`head_sha` take). Resolving, editing or deleting a note, and draft notes are not in the app (approving is, since 1.18.0, and withdrawing one's own approval, since 1.19.0).
The app's skill `gitlab-line-comments` gives the working JSON. **(CE 19.5.9, all posted for real)** an
added line is `new_line` alone, a removed one `old_line` alone, an unchanged one both (one of them for an
unchanged line is refused); a line that is not in the diff is `400` with `line_code … must be a valid
line code`; a head sha that is not a version of the diff is `500`; a `line_range` is stored as given
(`line_code` is the SHA-1 of the path, `_`, old number, `_`, new number; for an added line the old number
is that of the next old line, for a removed line the new number is that of the next new line) and only the
last line is checked; `body` and `position[...]` are read from the JSON body, a form body or the
address, a JSON body winning over the address; **a name repeated in the address or a form is read
last-wins**, `[body]`, `body]` and ` body` are read as `body`, and a body sent as a form or with no
content type is read as a form even when it is JSON (`{"title":"A","x":"&title=B&"}` creates the issue
"B"); a multipart body is read too. The approval cards of every write tool show what the JSON body, the
address and a form each say, and where a receiver could read a value another way than the card (a
repeated or folded name, a JSON body not sent as JSON that also names a value as a form, a multipart
body) they show no value from there and say so (`09 §3.4`, FIX-323 review).

**Reading files, and reviewing (the app 1.8.0, FIX-329, D-550).** The gateway refuses an encoded slash
(`%2F`) in any path (`ambiguous_path`), so `repository/files/<path>` reaches only a file at the
repository root (`get_repository_file`, `get_repository_file_raw`; the latter is now an `aurora-agent`
operation). A file anywhere is read in two calls with no encoded slash: `list_repository_tree`
(`path=<folder>`, `ref=<branch, tag or commit>`) gives each entry's blob `id`, and the new read tool
`get_repository_blob_raw` (`GET /api/v4/projects/:id/repository/blobs/:sha/raw`) returns its content;
`aurora-agent call` saves the bytes as received, at most `AGENT_CLI_SAVE_MAX`. Git over HTTPS is for work
on the whole tree. The skill `gitlab-review-merge-request` says what a reviewer reads and where each
finding goes (a suggestion when there is a concrete fix, a line comment when not, the answer for the
rest), and `gitlab-suggestions` says when to post one.

**Typed operations (the app 1.11.0, FIX-336, D-558).** The merge request workflow is called by name with
`aurora-agent call gitlab <operation> name=value …`: `create_merge_request` (no `target_project_id`: the card
names the project of the path), `update_merge_request`, `merge_merge_request`, `approve_merge_request`, `unapprove_merge_request`, `create_merge_request_note`,
`create_issue_note`, `update_issue`, `create_branch`, `delete_branch` (a name with `/` would need `%2F`, which
the gateway refuses: delete such a branch over git), `create_pipeline` (`variables:=<JSON list>`),
`cancel_pipeline`, `create_commit` (the whole body with `--body @file`: its actions are a list of objects), and
the lists `list_branches`, `list_commits`, `list_issue_notes`, `list_merge_request_notes`, `list_groups`,
`search_projects` (a search inside one project), `list_group_merge_requests` and `search_group` (a group and its
subgroups; app 1.20.0). Each keeps the tool, and so the grant, approval and card, of the
URI-pattern entry it replaced. `get_repository_file`, `write_repository_file` (the file path is one
`%2F`-encoded segment) and `git_fetch`, `git_push` (the git protocol) stay patterns.

**Group-wide merge requests and search (app 1.20.0, FIX-354, D-571).** Merge request reads were per project, and
the app blocks every request no tool names, so an agent looking for a ticket's merge requests in a group of a
hundred projects had no route. Two read tools, beside `list_groups`, name the group endpoints (both include
subgroups): `list_group_merge_requests` (`GET /api/v4/groups/:id/merge_requests`; `state` defaults to `all`
in GitLab's documentation; `search` with `in`, `source_branch` (exact), `target_branch`, `labels`,
`author_username`, `reviewer_username`, `created_after`, `updated_after`, `order_by`, `sort`) and `search_group`
(`GET /api/v4/groups/:id/search`; `scope` and `search` required; the scopes `blobs`, `commits`, `notes` and
`wiki_blobs` need advanced search and GitLab refuses them without it). `:id` is the numeric id (from
`list_groups`) or a top-level group's name; a path with `%2F` is refused by the gateway. Reads with the
account's own token, so GitLab returns only what it can see; a custom grant lists the two tools one by one and
they arrive blocked there; `…/merge_requests.json` and `…/search.json` are refused as any format suffix. No other
group route is added. The skill `gitlab-api-conventions` has a section on finding a ticket's merge requests.

## Suggestions (FIX-324, D-545, C-1240, C-1241, SEC-187)

A suggestion is a note whose text holds a fence <code>```suggestion:-N+M</code> (N lines above and M below
the commented line are replaced as well) on a **merge request diff note**. Everything below was posted and read
on a throwaway GitLab CE 19.5.9 (revision `8e69393a673`), lane fix-324, and is rerun by `live_ce`.

**What GitLab returns.** Every note of a merge request carries `suggestions` (in `POST …/discussions`,
`GET …/discussions`, `GET …/discussions/:id`, `GET …/notes`, `GET …/notes/:id`: the same entries). There is **no
read route for suggestions** (`GET /suggestions` and `GET /suggestions/:id` are `404`; only the two apply routes exist).
Entry: `{ id, from_line, to_line, appliable, applied, from_content, to_content }`: `id` is global to the server;
`from_line`..`to_line` are lines of the **new** file the proposal replaces (`:-1+1` on line 8 is `7`..`9`; a
range comment `line_range` 7..8 on `new_line` 8 counts from the last line, 8..8); `to_content` is the proposed text
with GitLab's line break after every line (`""` for an empty fence, which deletes the lines; a file with no final
newline keeps its last line without one; a CRLF file's text ends `\r\n`); `from_content` is what is there now.

| Shape (CE 19.5.9) | `suggestions` |
|---|---|
| `-0+0`, none (`` ```suggestion ``), a comment on an unchanged line (both numbers), on an added line | one entry, `from_line`=`to_line`=the line |
| `-1+1`, `+2`, `-2` | the range above/below (`7`..`9`, `5`..`7`, `3`..`5`) |
| `-50+50` on line 5 of a 13-line file | `1`..`55`: the start is clipped at line 1, **the end is not checked against the file's length**, appliable |
| `-9+9` on line 3 | `1`..`12`, appliable; `-101+0` is accepted and **not appliable** |
| two fences in one note | one entry each, in order (the second with a header it cannot read gets `0,0`) |
| a fence in a **reply** | its own entry (id), on the discussion's line |
| a fence with `Suggestion` (capital), on a removed line (`old_line` only) | `[]` (a plain comment); on a **general** note, an issue note, a commit comment or discussion: no `suggestions` member at all |
| unclosed fence, indented fence (≤ 3 spaces), `> ` quoted, `suggestion :-0+0` | **still a suggestion** (GitLab is lenient; the connector's own text reader is not) |
| a line not in the diff, or an unchanged line with one number | `400 … line_code … must be a valid line code` (nothing is posted) |
| a suggestion on a file comment (`position_type: file`) | `[]` |
| (review, CE 19.5.9) `~~~suggestion` (tildes), a fence in a list item (`- ```suggestion`), `` ``` suggestion `` (a blank first), raw `<pre lang="suggestion">`, `<pre><code class="language-suggestion">`, a fence after a blank line inside `<details>` | **a suggestion** each |
| (review) a fence indented two spaces | a suggestion whose text loses two leading spaces per line (`  two` / `    four` → `two` / `  four`) |
| (review) `~~~` around a `` ```suggestion `` block, a fence inside `<div>` with no blank line, `<pre class="language-suggestion">`, `SUGGESTION`, a tab before the fence, lines ending in a lone `\r` | `[]` |
| (review) a note edited to new suggestion text | **a new id** (`8` → `9`); applying the old id answers `404 Suggestion is not applicable as the suggestion was not found.`: an id's text never changes |

**State.** `applied: true` (and `appliable: false`) once applied; `appliable: true` while it can be; **`appliable:
false` and `applied: false` when it cannot** (its lines were changed by a newer commit, e.g. another suggestion
applied over the same line, or the merge request is closed: the answer to an apply is then `400`, below). The
state is `open` / `applied` / `outdated` in `aurora-protocol`; **GitLab does not say why** an unappliable
proposal cannot be, so `outdated` reads "cannot be applied any more". After a push the position of the *other*
notes moves to the new head within a few seconds (a note whose lines changed keeps the old `head_sha`).

**Applying.** `PUT /api/v4/suggestions/:id/apply` with optional `commit_message`, and `PUT /api/v4/suggestions/
batch_apply` with `ids` (JSON list) and optional `commit_message`. Both return `200` with the entries (the
single apply echoes the pre-apply entry, `applied: false`: the state is read from the note afterwards). The commit
goes on the **source branch of the merge request, authored and committed by the account that applied** (not the
suggestion's author), default message `Apply 1 suggestion(s) to 1 file(s)`; a batch is one commit
(`Batch of three` in the proof; each file's change in its diff, CRLF and a missing final newline kept, an empty
fence deletes the line). Refusals: applied twice `400 Can't apply this suggestion.`; its lines changed
`400 Can't apply as this line was changed in a more recent version.`; **a suggestion applied right after another
on the same file answers `400 A file has been changed.` until GitLab has moved it (a few seconds)**; two that
overlap in a batch `400 Suggestions are not applicable as their lines cannot overlap.`; a closed merge request
`400 This merge request is closed. To apply this suggestion, edit this file directly.`; a **reporter or guest
`403 Forbidden`**; a source branch protected so that the account may not push (maintainers only, or no one) `403
Forbidden` (single and batch); an unknown id, or an empty `ids`, `404`; `ids` missing `400 ids is missing`.
(Review, CE 19.5.9.) A batch with numbers of two merge requests (or projects) answers `404 Suggestions are not
applicable as one or more suggestions were not found on this merge request.`; **a single apply of a number from
another project succeeds** (the request names nothing else: the number is the server's); a JSON body sent with
`Content-Type: application/x-www-form-urlencoded` is read as a form (`{"commit_message":"Harmless&commit_message=
Evil&"}` committed the message `Evil`); a body with no content type is refused (`415`).

**What the connector does.** `place::with_suggestions` turns the note's `suggestions` into `CodePosition.
suggestions` (`id`, `first_line`/`last_line`, `text` without GitLab's final line break, `state`), on a merge request
only. An empty list gives none. A note **without the member** on a merge request diff note (an older server) has
the fences of its text that fully parse read instead (`aurora_core::suggestion::blocks`: backticks or tildes,
lower case, `:-N+M` with N and M 0..100, closed, at most three spaces before it and that indent taken off the
text, other fenced blocks skipped whole; nothing else), marked `from_text` with no id and no state; on an issue, a
commit or a file comment nothing. The tagging note's own proposals go in its `location.code`, every history
message's own in its `code`.

**Commit messages (FIX-331, D-555; app 1.10.0).** The apply cards and the cards of `create_commit` and
`write_repository_file` show the commit message whole (`09 §3.4 approvals`, `whole`), and so (FIX-331
review) does the card of `merge_merge_request` with its merge and squash commit messages. A request whose
message does not fit the card (beside the proposed texts, for an apply), or whose body cannot be read for
certain (a commit body over 256 KiB, a message given twice, a JSON body that is not JSON), is refused
`403 card_text_not_whole`; a larger change is split into several commits.

**Approving (app 1.18.0, FIX-352, D-569).** `approve_merge_request` is `POST /api/v4/projects/:id/merge_requests/:iid/approve`,
a write with the checks of `merge_merge_request`: digits-only number, no query string, a JSON body only (or none), its
one member `sha` (approve only if that is the head commit; GitLab answers 409 otherwise) shown whole on the card.
It has no `approval:` default: the grant and the person's rules decide whether it asks, as for the merge. It
approves as the connected account, and GitLab's own approval rules say who may. `approval_password` is refused
(`tool_body_refused`): an agent never sends a person's password, so a project that requires re-authentication to
approve refuses the agent (401). Reading the approval state is not in the app. The skill
`gitlab-review-merge-request` approves only when asked, with nothing blocking, and with `sha` = the reviewed head.
An upgrade from 1.17.0 reports exactly this one new write tool.

**Withdrawing an approval (app 1.19.0, FIX-353, D-570).** `unapprove_merge_request` is
`POST /api/v4/projects/:id/merge_requests/:iid/unapprove`: digits-only number, no query string and **no body at all**
(`refuse_body`: not even `{}`, so `tool_body_refused`); the typed operation sends none. The card names the project and
the merge request. It has no `approval:` default, as the approve. GitLab withdraws the connected account's own
approval only and answers 404 when the account has not approved. The skill withdraws an approval when a blocker
turns up after approving (for example in commits pushed after the review) and says why. An upgrade from 1.18.0
reports exactly this one new write tool.

**Write cards show everything the write sends (FIX-338, D-555; app 1.12.0).** `create_issue`,
`update_issue`, `create_issue_note`, `create_merge_request`, `update_merge_request`, `merge_merge_request`,
`approve_merge_request`, `create_merge_request_note`, `reply_merge_request_discussion`, `reply_issue_discussion`, `create_commit_comment`
(`note`, `path`, `line` an integer, `line_type`; GitLab runs `/tag` in a commit comment) and `create_pipeline`
(`unapprove_merge_request` takes no body at all) take no query string and only a JSON body sent as
`application/json` (`tool_query_refused`, `tool_body_refused`, on every send, asked about or not), holding only
the members their typed operations declare; `target_project_id`, `auto_merge`, `merge_when_pipeline_succeeds`,
`milestone_id`, `confidential`, `internal`, pipeline `inputs` and every other member are refused. `assignee_ids`
and `reviewer_ids` are lists of integers. The merge may be sent with no body. The cards show every member
whole: texts, comma-separated label strings, ids, switches, branches, `sha`; an emptied value says it is empty;
each pipeline variable's key and whole value (secrets included: the approver decides on them). Nothing is
cut: GitLab runs quick actions in descriptions, comments and replies, and the end of a text is where one
would hide. (Until 1.14.0 `create_merge_request_discussion` still took a form or the query.) The apply tools, which already refused a query and other members, also want the JSON body sent as
`application/json`. A card that cannot show a member (over the card's room of 200 lines and 16 KiB, a variable of
another shape) refuses the request when it has to be approved (`card_text_not_whole`).

**Commit and file-write cards; nothing outside the tools (FIX-341; app 1.14.0).** `create_commit`,
`write_repository_file`, `create_branch` and `create_merge_request_discussion` take no query string and only a
JSON body sent as `application/json`, holding only these members: a commit `branch`, `commit_message`,
`actions` (each `action`, `file_path`, `previous_path`, `content`, `encoding`, `last_commit_id`,
`execute_filemode`), `start_branch`, `start_sha`, `force`, `author_name`, `author_email`; a file write `branch`,
`commit_message`, `content`, `encoding`, `start_branch`, `last_commit_id`, `author_name`, `author_email`,
`execute_filemode`; a branch `branch`, `ref`; a discussion `body`, `commit_id`, `position` (`position_type`,
the three commit ids, the two paths, the two line numbers, `line_range`). `start_project` (a commit started
from another project) is refused with every other member. **The cards say what changes, not the contents:** per
file the action, the path, the previous path of a move, the size of the new content in lines and bytes (and
whether it is sent as base64), the executable bit and the expected last commit; the branch, where it starts,
"Overwrites the branch's history" for `force`, the author; a file write also says whether the file is created,
changed or deleted (the request's method). The commit message is whole. A commit of more than 100 files
(`CARD_COMMIT_ACTIONS_MAX`), an action the card cannot read (an unknown member inside it is refused on every
send), or base64 that does not decode refuses the request when it has to be approved. A body over the
gateway's 256 KiB condition buffer is refused for these writes on every send: larger changes go by `git push`.

**`grants.block_untooled`:** a request that matches no tool is blocked under every grant, a full one included
(`403 blocked_by_policy`, `app_untooled_blocked`): GraphQL (`/api/graphql`), a path with a format
suffix such as `…/notes.json` or `…/commits.json`, the impersonation and personal access token routes, the
pipeline trigger routes, `HEAD` and `OPTIONS` requests, and every other REST route or web page. Git fetch and
push over HTTPS are tools. Aurora's own reads (probes, card lookups, token scopes) are not agent requests.

**No REST path passes for git (1.14.0).** Git tools are recognised by how a path ends, so
`POST …/repository/files/git-upload-pack` used to be `git_fetch`, a read tool: a read grant could create that
file, with no body check and no card. Now a path that ends like a git operation and that a git tool and
another tool both cover selects no tool and is blocked under every grant and credential, for every app (`09 §Git tools and paths that end
like git`; a file named `git-upload-pack` or `git-receive-pack` cannot be written or read over the API: use
git), and `git_fetch` and `git_push` carry `except_path: /api/**`, so nothing under GitLab's own routes is git
(`api` is no group's name on GitLab).

**Cards point out CI and review files (app 1.16.0, FIX-342; `09 §3.4 approvals`, `file_warnings`).** A commit,
a file write and an applied suggestion warn first when they change `.gitlab-ci.yml`, anything under
`.gitlab/`, or `CODEOWNERS` (root, `docs/`, `.gitlab/`). A project's own CI configuration path is not read, and
a `git push` or a merge carries no warning.

**Numbers are digits only (app 1.17.0, FIX-346; `09 §3.4`, `number_segments`).** GitLab drops any suffix
from an issue's or a merge request's number (`PUT …/issues/1.json` edits issue 1; checked on CE 19.5.9), so
the 20 tools whose address holds an issue, merge request or suggestion number take digits there and nothing
else: `get_issue`, `list_issue_notes`, `list_issue_discussions`, `update_issue`, `create_issue_note`,
`reply_issue_discussion`, `get_merge_request`, `get_merge_request_diffs`, `list_merge_request_notes`,
`list_merge_request_discussions`, `get_merge_request_discussion`, `list_merge_request_versions`,
`update_merge_request`, `merge_merge_request`, `approve_merge_request`, `unapprove_merge_request`, `create_merge_request_note`,
`create_merge_request_discussion`, `reply_merge_request_discussion`, `apply_suggestion`. Anything else is no tool and is refused, under every
grant and whatever credential wins, so a rule that names the tool still holds it. A number with a leading zero
(`007`) is refused too. So is a format suffix on any other tool's address (`…/notes.json`,
`…/merge.json`, `…/pipeline.json`, `grants.refuse_format_suffix`): GitLab acts on them (CE 19.5.9). Branch names,
file paths and commit references keep their suffix. Project, pipeline and job numbers are not restricted.
The same version names the file of a file write as received (a long name with a digit no longer reads
`[redacted]`), and asks nobody about a commit with an `update` that has no `content`, which GitLab refuses.

**Git LFS (app 1.15.0, SEC-196, D-564; `09 §3.4 routes`).** Three tools, found by how the path ends below
`<repository>.git` (never under `/api/`, and never with a `-` segment before it):

| Request | Tool |
|---|---|
| `POST …/info/lfs/objects/batch`, body `"operation":"download"` | `git_lfs_fetch` (read) |
| `GET …/gitlab-lfs/objects/<oid>` (and `/<oid>/<size>`), `GET …/info/lfs/locks` | `git_lfs_fetch` |
| `POST …/info/lfs/locks/verify` (which locks are whose) | `git_lfs_fetch` |
| `POST …/info/lfs/objects/batch`, body `"operation":"upload"` | `git_lfs_push` (write) |
| `PUT …/gitlab-lfs/objects/<oid>/<size>`, `POST …/info/lfs/objects/verify` | `git_lfs_push` |
| `POST …/info/lfs/locks`; `…/locks/<id>/unlock` without `force`, or with `false` | `git_lfs_push` |
| `POST …/info/lfs/locks/<id>/unlock`, body `"force":true` | `git_lfs_force_unlock` (write, asks by default) |

The batch body is sent as `application/vnd.git-lfs+json` with no query string; a batch whose `operation` is
missing, repeated or unknown, and an unlock whose `force` is anything but absent, `true` or `false`, is blocked
under every grant. The `POST` bodies hold only what git-lfs sends and the card shows. `git_lfs_push` follows the
ask settings like any write tool; its card names the repository and the objects' number and total size, the
object, the file to lock, or the account's own lock released. `git_lfs_force_unlock` is asked about unless a
rule names it; its card names the repository, the lock's number and "Breaks another person's lock". It does not
name the locked file: a card lookup would have to read `…/<repository>.git/info/lfs/locks`, and no lookup
variable can hold a repository's path.

**Git paths under `-`.** A path that ends like a git operation and has a `-` segment before that ending
(`<project>/-/…`, GitLab's own routes) is no git tool and is blocked under every grant (GitHub's apps too).

**GitLab's batch answer carries a credential** (`actions.*.header.Authorization`): a two-hour LFS token of the
account, good for `download_code` and `push_code` on the project's LFS routes whatever the connection's token
could do, or the request's own header repeated. Both batch routes reduce the answer to an allow list
(`answer_shape`), so no caller ever receives it; the object requests get the connection's credential by
injection. **Object storage:** with GitLab's default proxied download, and for every upload, the `href` is on the
GitLab host and takes the tools above. With direct download (object storage with `proxy_download` off) the
download `href` is a presigned address on the storage's host: it is passed on as it is, and the request to it is
an ordinary one to another host, with no GitLab credential, under the workspace's rules for that host. Nothing
was widened for it. Git LFS over SSH and a client without `git-lfs` are not covered. The sandbox image ships
`git-lfs` with its filters on (`11 §Sandbox image`, FIX-347), so a normal clone in a sandbox gets the files.

**Request shapes checked on a real server (FIX-345, CE 19.5.9, 2026-12-05;
`services/aurora-gateway/tests/it/card_gitlab_shapes_live.rs`, opt-in).**

- A file is deleted, and a branch created from its `ref`, by a JSON body: the commit carries the body's message
  and author, the branch starts where `ref` says.
- GitLab drops **any** suffix (`.json`, `.txt`, `.zzz`, `%2Ejson`, …) from an issue's or merge request's number:
  `PUT …/issues/7.json` edits issue 7 under `update_issue`, and its card shows `7.json`. A branch name and a file
  path keep their suffix (`DELETE …/branches/main.json` never touches `main`).
- `"content": null` makes an empty file in a commit action and in a direct file write; the gateway refuses it in a
  file write (`tool_body_refused`). A file write with no `content` is refused by GitLab, as is a commit **update**
  with the member left out (its card still says "empty file"); a **create** without it makes an empty file.
- Quick actions run in comments, replies, new discussions and descriptions (`/assign`, `/label`, `/target_branch`;
  `/approve` in the three comment writes), and `/tag` in a commit comment. **`/merge` never runs through Aurora:**
  a comment needs `merge_request_diff_head_sha` beside it, which the gateway refuses, and replies and new
  discussions don't run it even with it.
- Asked directly, GitLab acts on `…/pipeline.json`, `…/notes.json` (issues and merge requests),
  `…/branches.json` and `…/merge.json`; `…/repository/commits.json` answers `400 file is missing`. The gateway
  refuses all of them.

**The apply cards (P6-CARD-3, D-546, D-547, C-1247, SEC-189; P6-CARD-4, D-551; app 1.9.0).** What the paragraph below says of
a card that cannot show the change is history: both apply tools now declare **context hints** (`project`,
`merge_request`), two **lookups** and `lookup_required` (`06 §Context hints and lists`). The agent sends
`X-Aurora-Context: project=<id>; merge_request=<iid>` (the gateway strips it; GitLab never gets it). When the
apply is asked about, the gateway reads `GET …/merge_requests/:iid` (full reference `group/project!iid`, title,
source branch and its project; up to 2 MiB, since the answer carries the description) and
`GET …/merge_requests/:iid/discussions?per_page=100&page=n` (up to 10 pages) and shows, per number the request
sends, the file (`position.new_path`), `from_line`, `to_line`, `to_content` and that it is open (`appliable`).
The proposed text is shown **whole** (P6-CARD-4, D-551): several lines or a long one as a block headed by the
file and lines, with its indentation; a proposal that does not fit a card's 200 lines and 16 KiB (a batch's
together) refuses the apply, and the refusal says to post smaller suggestions or apply fewer at once. A number
that is not there, is applied or outdated (`appliable: false`), a missing or unusable header, or a failed read
**refuses the apply** (`403 card_lookup_unverified`), a batch included. A request waited for live is read again
at release, so an edited comment (a new number) refuses; a parked one is not read again after parking: the
repeat is bound as any park (the exact request), and what the person approved is what was read at receipt.
Both tools are parked and let through on a grant like any other (`06 §Card lookups`). **Where the person's
settings let an apply through without asking, nothing is read and nothing is refused** (D-547). Upgrading from
1.7.x widens what the gateway reads for the package (four lookups), so an instance admin approves it. A
suggestion posted in a comment (`create_merge_request_discussion`, `reply_merge_request_discussion` and the
other comment tools) is shown on its card as a block too. Checked on CE 19.5.9 through the real gateway
(`services/aurora-gateway/tests/it/card_gitlab_live.rs`, ignored): suggestions found on the second page behind
101 other threads; no header, a wrong or unknown merge request, another merge request's number, an applied one,
an outdated one and a batch holding one of those refused with nothing committed; a single apply and a batch of
two shown, approved and committed; a hostile 400-character proposal with a bidirectional override shown cut and
marked; a comment edited between card and approval refused at release.

**The agent's tools.** New write tools `apply_suggestion` (`PUT /api/v4/suggestions/*/apply`) and
`apply_suggestions` (`PUT /api/v4/suggestions/batch_apply`) in the built-in GitLab app 1.7.0. The request names
**only server-wide suggestion numbers and the commit message**, and the approval gateway cannot read GitLab to
resolve them, so **the card cannot show which merge request, file, lines or text is committed**. The review
(SEC-187) first made both tools carry `approval: ask` (held even at the Act level); **the owner relaxed that
(FIX-326, D-547, app 1.7.1): the two tools carry no default of Ask and follow each person's own ask settings like
every other GitLab write tool.** An Ask level asks (the card cannot show the change); **an Act level or a broad
allow lets an apply go through, with nobody seeing the file, lines or text first**; a rule naming the tool applies.
What stays: they set `refuse_query` and a `body_check` (only `commit_message`, a string, and for the batch
`ids` as a list of one to four numbers), so nothing in the address or another key can differ from the card and
every number fits it; a JSON body sent as a form shows doubt (SEC-186). The cards' titles tell the person to check
the change in GitLab; they show the number(s), the count and the message. The skill makes the agent take numbers
only from what GitLab states for the merge request it was asked about and state the merge request, file, lines and
text first. A card that shows the change needs a hold-time read (`docs/audit/fix-324-review.md`, owner's choice).
The posting cards (`create_merge_request_discussion`, `reply_merge_request_discussion`) add a **Suggestion in the
comment** row built by the `suggestion` decoder (`09 §3.4`): "Suggests replacing lines 13-15 with: …" (with "2
suggestions." first when there are several), relative words without a line, and, **first**, a notice when the
comment has text GitLab may read as a suggestion that the strict reader did not (a fence-like line anywhere it did
not open a block on, or a raw HTML `pre`/`code` tag with an attribute). The skill is `gitlab-suggestions`.

Error mapping: `401` → `credential_dead`; `403` → `forbidden`; `404` → `not_found`; `429` →
`rate_limited` (`retry_after` from `Retry-After` or `RateLimit-Reset`); `413` → `too_large`; `5xx` and
timeouts → `unavailable`.

## Rendering (`13 §4.6`, connector duty; SEC-177)

GitLab Flavored Markdown is close to the neutral Markdown, so what the agent wrote passes through
byte for byte, and the connector changes only what would act or ping (`connectors/gitlab/src/render.rs`).

**Conversion table** (one row per construct of `13 §4.3`). "Native" rows are stored byte for byte
(fixtures in `tests/rendering.rs`); that they render is GitLab's Markdown documentation
(docs.gitlab.com/user/markdown): the CE check read the stored text back, not the rendered page.

| Construct | GitLab | Conversion |
|---|---|---|
| Headings, emphasis, strong, strikethrough, inline code, block quotes, rules | native | — |
| Ordered, bulleted and nested lists, hard breaks | native | — |
| Task lists | native | — |
| Tables (alignment, inline formatting in cells) | native | — |
| Fenced code with a language, indented code | native | — (never altered, except a fence GitLab might read differently: rule 1) |
| Links, reference links, autolinks, extended autolinks | native | — (the core already labels bare URLs, D-270; the re-check, rule 4) |
| Emoji shortcodes | native | — |
| Footnotes | native | — |
| Alerts (`> [!NOTE]` …) | native | — |
| Math `$…$`, `$$…$$`, ```` ```math ```` | native | — (an `@name` inside is broken, rule 2) |
| Mermaid | native | — |
| Raw HTML from the allowlist, tag filter | native (GitLab sanitizes) | — (the re-check refuses `src=`, `<img` and other schemes) |
| `<@user:ID>`, `<@bot:ID>` | — | `@username` (`GET /users/:id`), else `[unknown user]` |
| `<#space:ID>` | — | the project's `path_with_namespace`, else `[unknown project]` |
| `<@here>` | no broadcast | never emitted here by the core; shown as `` `@here` `` |
| Cards | — | Markdown: header in bold, fields as a list, links; buttons, menus and inputs are never written (no action token reaches GitLab); narration cards are never posted |

What the connector changes:

1. **Quick actions.** GitLab runs a note line that starts with `/<command>` as a command with the
   author's rights, and the notes API "runs and then removes any quick actions"
   (docs.gitlab.com/api/notes). **(CE 19.5.9)** GitLab reads them with its Markdown parser: a command
   runs at the start of a line of plain paragraph text (any letter case, CRLF included, also right
   after a quoted, listed or four-backtick fence), and not after leading spaces, inside block quotes,
   lists, tables, code fences (even unclosed ones), multi-line code spans or HTML blocks. **The escape
   is a zero-width space (U+200B) before the `/`: the note is stored with it, shown, and nothing
   runs** (checked on an issue and, with merge rights, on a merge request: `/merge`, `/approve`,
   `/close`; an unescaped `/close` on the same server did run).
   - The connector escapes more than 19.5.9 needs, for versions that read looser: every line whose
     first characters, past blanks, invisible characters and block markers (`>`, `|`, `#`, list and
     task markers), are `/` and an ASCII letter. The slash counts however it is written: `\/`,
     `&#47;`, `&#x2F;` or `&sol;`. The only lines left alone are inside a **backtick
     fence that starts a line, is closed, and has no other fence line inside**. A code span that
     starts a line begins with a backtick, so it is untouched.
   - One rule covers `/merge`, `/approve`, `/close`, `/assign`, `/label`, `/award`, `/confidential`,
     … and any command GitLab adds later. A line starting `::include` (GitLab's include directive,
     which can fetch a URL) is escaped the same way.
2. **Mass mentions.** `@all` and `@here` notify every member, and a group mention (`@group`,
   `@group/subgroup`) notifies its members. Outside code, every `@name` that is not the speaker or a
   user `user.lookup` finds (`GET /users?username=`, cached a minute; a failed lookup counts as not
   found; at most 25 names per message are asked about) is wrapped in a code span, and `all`,
   `here`, `channel`, `everyone` and any group path always are. In a link destination the `@` is
   written `%40`; where a code span would not hold (after a backslash, next to stray backticks) a
   zero-width space follows the `@`. **In raw HTML (blocks and inline tags) and math every `@` gets
   the zero-width space,** an allowed name's and an address's too: GitLab decodes an entity with no
   `;` there, so `&#32@all` or `&nbsp@all` is a live `@all` although a letter or digit is written
   before it (a numeric `@` written that way is decoded first). **A name GitLab may read longer than
   written is never allowed:** one followed by a backslash, an entity, a comment or an invisible
   character (`@ann\-team`, `@ann&#45;team` render as the group `ann-team`), or whose start is
   written that way (`@&#97;ll`), gets the zero-width space, whoever `ann` is. An `@` after `_` is
   checked too (`_@acme_` is italic `@acme`); outside raw HTML and math, only a letter or digit
   before it makes it an address. In the plain-text fallback every
   `@` is checked, code included (escaping turns code into text), and names are broken **before**
   the escaping (which would split `ann-team` into `@ann\-team`) and after invisible characters are
   removed. An incoming comment's direct-tag check reads it as rendered (escapes and entities
   decoded). The entity spellings of `@` are decoded first: **(CE 19.5.9) `&#64;group`, `&#x40;group` and `&commat;group` notify the group's members**,
   as do `<b>@group</b>`, math, and `foo-@group`; a code span, `\@group`, `@`+U+200B+`group` and a
   link label do not. The check posted every such spelling through the connector: no group member got
   a to-do, and one user's name did.
3. **Mentions the agent reads** (D-460): `mentions[].handle` is `@username`, `label` the display name.
   Issue and merge request references (`#12`, `!34`, `group/project#5`) stay as text: GitLab links them.
4. **Links and images** under D-227 and D-270: no inline image (the core's rule 1 already turns
   images into links), the scheme allowlist applies, and the connector re-checks its output (`13
   §4.3`): an image or image opener, a link or HTML reference outside `http`/`https`/`mailto`, a
   `src=`, or a link whose label names another host without the core's note, and the whole text is
   posted as escaped plain text (rules 1 and 2 applied to it too). The connector's own upload links
   (`/uploads/…`) are added after the check.

## Public callbacks (connector-owned)

- `POST /gl/doorbell/<integration id>` (served at `<public_url>/gl/doorbell/…`): above. It never
  emits an event; the only effect is an early poll, rate-limited per presence (rings within 5 s
  become one poll). An unknown integration, no secret or one shorter than 16 characters, and a wrong
  or missing token all answer `401`.

## Managed (dashboard)

GitLab is a built-in connector type of `aurora-connector-host` (`13 §3.1`): an instance administrator
adds it under Administration › Chat platforms, and the host runs it in-process. An org owner or admin
then adds the server once per organization (`14 §14`), and a person who owns an agent's workspace
attaches the agent's own account with its token (`13 §5.13`). The host's bound token must include the
`gitlab` type (`15 §Upgrades`, D-519(j)). The manifest carries the GitLab icon (Simple Icons,
`plugins/builtin/ICONS.md`).

## Not checkable on CE (the first use on gitlab.cern.ch checks these)

- **Approver to-dos** (`approval_required`, `added_approver`): approval rules are a paid tier (the CE
  API answers `404`). Watch that an added approver wakes the agent as `approval_requested`.
- `review_approved` / `review_changes_requested` (19.6, behind a flag): CE 19.5.9 files
  `review_submitted` for a published review, and nothing for a plain approval.
- **Group webhooks** (paid tier). The doorbell's `X-Gitlab-Token` header was not exercised from a
  real webhook (the throwaway server could not reach the check's loopback port).
- Group-level epics and work items (not delivered by design); a server with a lower token-lifetime
  maximum or without the rotate route; how the notes render (only the stored text was read).

## The GitLab app 2.0.0 (P6-GITLAB2, D-572, D-573)

(Phase 6, `docs/tasks/P6-GITLAB2.md`. The design is the proposal's; this section is the package it asks for, so
that the app lane (P6-GL2-5) transcribes it. The manifest keys it uses (`routes` with ids, `fallback`,
`default: off`, `approval: always`, `refuse.paths`, `push_updates`, `roles`, the raw card) are defined in
`09 §3.4`; the grants and the conversion in `07 §Grants`; the push's update list in `06`.) GitLab 2.0.0 replaces
the 57 per-endpoint tools of 1.20.0 (32 read, 25 write) with **14 tools** and **106 routes** (the largest tool,
"Read issues and merge requests", has 30, under the limit of 64 routes a tool; `09`). `min_core` stays as it is (D-568, D-574): an older core or gateway refuses the new keys as unknown (`answer_drop`,
`refuse.paths`, `connect_methods` on routes, the several-tools `replaces`), which is the protection. `grants.block_untooled: true` and `grants.refuse_format_suffix: true` stay: a
request on the `{instance}` host outside `/api/v4` (web pages, `/api/graphql`) is still no route and is refused.

**2.0.1 (FIX-361).** The skill script `ticket-mrs … <state>` filters the group search's answer by state too (the
search takes none of its own), so `merged` lists merged merge requests only. Nothing else of the package changes:
the same 14 tools, routes and roles.

**2.0.2 (FIX-362).** The operations index says only what the routes take: the five artifact reads no longer list
`job_token` (the app refuses it), `cancel_job` and `retry_job` list no body (their routes take none), and deleting a
file takes its fields in the JSON body (as the route reads them), not in the address. The `gitlab-suggestions`
skill shows the apply with the commit message optional and the header in the CLI form. Tools, routes and roles are
those of 2.0.0.

### Where the lists come from

- **GitLab's own description.** The manifest's `about.api_spec` pointed at `doc/api/openapi/openapi_v2.yaml`. That
  file now says on its first lines that it is deprecated and no longer updated; the same directory holds
  `openapi_v3.yaml` (OpenAPI 3.0.0, generated from the API definitions, 19.7 when read on 2026-12-06, 1,970
  operations under `/api/v4`). The families and refused paths below were derived from the v3 file (§Method). The
  manifest's `about.api_spec` becomes
  `https://gitlab.com/gitlab-org/gitlab/-/raw/master/doc/api/openapi/openapi_v3.yaml` (the manifest change is the
  app lane's). The import reads OpenAPI 3, so there is no Swagger 2 step; it must expand the `(-/)` path forms
  (§Operations index).
- **Method.** (1) Every operation of the description was listed by path and method and sorted by its first
  segments. (2) A family is the set of paths under one prefix; its GET operations were read one by one. (3) Every
  GET's success schema was walked, `$ref`s followed, for a member that holds a credential (`token`, `*_token`,
  `secret`, `invite_token`, `import_url`, `password`, `signing_token`, `runners_token`, `value` of a variable). (4)
  The result was matched against the patterns below by a script (`**` as 09 defines it: last segment, zero or more
  segments; `*` one segment) to prove that no GET that returns such a member is in a named family. Of the 1,970
  operations (the `(-/)` forms counted twice), with the patterns of this section: 176 sit in the four named read
  families, 553 GETs reach "Other reads", 584 writes reach "Other changes", and 671 are refused by name (158 GET,
  172 POST, 227 PUT, 13 PATCH, 101 DELETE). The totals are a check for the lane, not a promise: GitLab adds
  endpoints.
- **What the description does not say.** It lists the members an entity can have, not which of them a given
  token sees (`runners_token` is "returned only for users with at least the Maintainer role"), nor the secrets
  that live in a `value` or a `properties` object. Those were decided by name, below, and are the first thing the
  CE check confirms (§To check).

### The tools

Ids are snake_case; the names are what people see. `default`, `approval` and `fallback` are the manifest keys of
the same names. The group is the manifest's `read` / `write` list.

| Tool id | Name | Group | Keys | What it is (the description line) |
|---|---|---|---|---|
| `read_issues_mrs` | Read issues and merge requests | read | | Reads issues, merge requests, their comments, discussions, diffs, versions, labels, milestones and searches in projects and groups, and your own lists and to-dos. |
| `read_code` | Read code | read | outer bound, `replaces: [git_lfs_fetch]` | Reads a repository's files, tree, commits, branches, tags, comparisons and releases; clones and fetches over HTTPS; downloads Git LFS files. |
| `read_pipelines` | Read pipelines and jobs | read | | Reads pipelines, jobs, job logs, artifacts, environments and deployments. |
| `look_up` | Look up people, groups and projects | read | | Shows the connected account, users, groups, projects and their members. |
| `comment` | Comment | write | | Adds comments, starts discussions and replies on issues, merge requests and commits. |
| `change_issues` | Change issues | write | | Opens, edits and closes issues. |
| `change_merge_requests` | Change merge requests | write | | Opens, edits and closes merge requests. |
| `review` | Review | write | | Approves a merge request and withdraws the approval. |
| `change_code` | Change code | write | outer bound, `replaces: [git_lfs_push]` | Pushes branches and tags over HTTPS, uploads Git LFS files, commits and writes files over the API, applies suggestions, creates branches, tags and releases. |
| `run_pipelines` | Run pipelines | write | | Starts, retries and cancels pipelines; plays, retries and cancels jobs. |
| `merge` | Merge | write | `approval: ask` | Merges a merge request. |
| `delete_or_overwrite` | Delete or overwrite | write | `approval: ask`, outer bound, `replaces: [git_push, create_commit]` | Deletes a branch or tag (over the API or by a push), moves a tag to another commit, commits with `force`, releases another person's file lock. |
| `other_reads` | Other reads | read | `default: off`, `fallback: true` | Any other read under the GitLab API that is not refused. Off unless a rule names it. |
| `other_changes` | Other changes | write | `approval: always`, `fallback: true` | Any other change under the GitLab API that is not refused. Always asks, with the raw request. |

`replaces` lists old tool ids that are not a route id of the new tool but whose permission belongs in it: it is
what makes the conversion of §The upgrade ask the right question for the two tools that split (`git_push`,
`create_commit`: each is also the id of a route of `change_code`, so it maps to two tools; `09` allows `replaces`
to map one old id to several new tools) and the two old tools that became several routes (`git_lfs_fetch`,
`git_lfs_push`). Declaration order is the table's order within each group, so the two fallbacks are the last of
their group.

**Outer bound of the tools that hold git and LFS routes.** `read_code`, `change_code` and `delete_or_overwrite`
keep the FIX-343 outer bound: `host: "{instance}"`, `path: "/**"` and `methods` (the union of their routes'
methods: `[GET, POST]`, `[GET, POST, PUT, DELETE]`, `[POST, DELETE]`). Their LFS routes are `tail` routes with ids
and take `methods` from the bound where they do not name their own; `except_path: "/api/**"` is set **on each
`tail` and `git` route**, not on the tool, so that the REST routes of the same tool (`repository_family`,
`create_branch`, `delete_branch` and the rest, all under `/api/v4`) are inside the bound and a REST path still
cannot pass as git (FIX-341). Every other tool has no bound.

### Roles

Narrowest to widest; each holds every tool of the one before it (`09 §3.4`).

| Role id | Name | Tools |
|---|---|---|
| `reader` | Reader | `read_issues_mrs`, `read_code`, `read_pipelines`, `look_up` |
| `reviewer` | Reviewer | Reader + `comment`, `review` |
| `contributor` | Contributor | Reviewer + `change_issues`, `change_merge_requests`, `change_code`, `run_pipelines` |
| `maintainer` | Maintainer | Contributor + `merge`, `delete_or_overwrite`, `other_changes` |

`other_reads` is in no role (a person names it). `merge` and `delete_or_overwrite` ask first and `other_changes`
always asks, under either of the two ask choices.

### The linter's rules, checked (`09 §6`)

`fallback_not_last` and `fallback_path_not_family`: each group's fallback is its last tool, and its one route is a
`/api/v4/**` family. `fallback_number_segments` and `fallback_route_kind`: no `number_segments`, `git` or `tail` on
it. `fallback_write_not_always` and `fallback_write_needs_raw_card`: `other_changes` is `approval: always` with a
raw card. `fallback_read_not_off`: `other_reads` is `default: off`. `fallback_needs_block_untooled`:
`grants.block_untooled: true`. `fallback_shadows_route`: the fallbacks' first examples are a GET of
`/api/v4/groups/1/projects/shared` and a POST of `/api/v4/projects/1/labels`, neither taken by a named route or a
family. `tool_description_required`: every tool above has its line. `role_not_nested`: the four roles, narrowest
first. `route_id_*`: ids are snake_case, at most 64 characters and unique in the app, and none equals the id of
another tool. `replaces_*`: `git_push` and `create_commit` are each a route of `change_code` and in
`delete_or_overwrite.replaces`, which `09` allows (one old id to several tools). `push_updates_gap` and
`push_updates_overlap`: two push routes, one `plain` and one `destructive_or_unreadable`. No `graphql_fields`
anywhere (the app has no `graphql` route: `/api/graphql` is refused). At most 64 routes a tool: the largest are
`read_issues_mrs` (30) and `change_code` (13).

### Every route, and where each of today's tools went

A route keeps the id of the 1.20.0 tool it comes from, so the cards (`approvals.<id>`), the typed operations and
the request fixtures keep their names. "Named" read routes add no permission: the family after them takes the
same requests; they exist for the operations index and the log. A request takes the first route that matches;
named routes are declared before their family, and the family patterns of different tools do not overlap (the
linter checks it, `09`).

**Reads**

| Old tool (1.20.0) = route id | New tool | Note |
|---|---|---|
| `list_issues`, `get_issue`, `list_issue_notes`, `list_issue_discussions`, `list_merge_requests`, `get_merge_request`, `get_merge_request_diffs`, `list_merge_request_notes`, `list_merge_request_discussions`, `get_merge_request_discussion`, `list_merge_request_versions`, `list_group_merge_requests`, `search_group`, `search_projects` | `read_issues_mrs` | named routes, unchanged paths |
| `list_commit_comments`, `list_commit_discussions`, `list_repository_tree`, `get_repository_file`, `get_repository_file_raw`, `get_repository_blob_raw`, `list_branches`, `list_commits`, `git_fetch` | `read_code` | `git_fetch` unchanged (`git: fetch`, `except_path /api/**`) |
| `git_lfs_fetch` (one tool of five tails) | `read_code`, five routes: `git_lfs_fetch_batch`, `git_lfs_fetch_object`, `git_lfs_fetch_object_dir`, `git_lfs_fetch_locks`, `git_lfs_fetch_locks_verify` | `tail` routes (no `path`) inside the tool's outer bound (§The tools), each with `except_path: "/api/**"` and its tail, `methods`, `when_body`, `refuse_query`, `body_check`, `answer_shape` as in 1.20.0; the old tool id is in `replaces` |
| `list_pipelines`, `get_pipeline`, `list_pipeline_jobs`, `get_job_log` | `read_pipelines` | named |
| `get_current_user`, `list_projects`, `get_project`, `list_groups` | `look_up` | the same routes as the look-up patterns below (one route each, no second route of that id); `list_projects`, `get_project` carry `answer_drop` |

**Writes** (`new` = a route 1.20.0 had no tool for)

| Route id | Old tool | New tool | Matches | Body and number segment (unchanged unless `new`) |
|---|---|---|---|---|
| `create_issue_note` | same | `comment` | POST `…/issues/*/notes` | `[6]`; body `body` |
| `create_issue_discussion` | new | `comment` | POST `…/issues/*/discussions` | `[6]`; json only, `refuse_query`, `allow_keys: [body]`; card as `create_issue_note` |
| `reply_issue_discussion` | same | `comment` | POST `…/issues/*/discussions/*/notes` | `[6]` |
| `create_merge_request_note` | same | `comment` | POST `…/merge_requests/*/notes` | `[6]` |
| `create_merge_request_discussion` | same | `comment` | POST `…/merge_requests/*/discussions` | `[6]`; `position` keys as today |
| `reply_merge_request_discussion` | same | `comment` | POST `…/merge_requests/*/discussions/*/notes` | `[6]` |
| `create_commit_comment` | same | `comment` | POST `…/repository/commits/*/comments` | as today |
| `create_issue` | same | `change_issues` | POST `…/issues` | as today |
| `update_issue` | same | `change_issues` | PUT `…/issues/*` | `[6]` |
| `create_merge_request` | same | `change_merge_requests` | POST `…/merge_requests` | as today (no `target_project_id`) |
| `update_merge_request` | same | `change_merge_requests` | PUT `…/merge_requests/*` | `[6]` |
| `approve_merge_request` | same | `review` | POST `…/merge_requests/*/approve` | `[6]`; `sha` only |
| `unapprove_merge_request` | same | `review` | POST `…/merge_requests/*/unapprove` | `[6]`; no body |
| `git_push` | same | `change_code` | `git: push`, GET and POST, `push_updates: plain` | §Pushes |
| `git_lfs_push_batch`, `git_lfs_push_object`, `git_lfs_push_verify`, `git_lfs_push_lock`, `git_lfs_push_unlock` | `git_lfs_push` (five tails) | `change_code` | the five `tail` routes of 1.20.0 (inside the outer bound), upload batch (`when_body operation = upload`), object `PUT`, verify, lock, unlock without force | each as in 1.20.0; the old card is split one per route (each keeps the fields its `at:` selected) |
| `create_branch` | same | `change_code` | POST `…/repository/branches` | as today |
| `create_tag` | new (D-575) | `change_code` | POST `…/repository/tags` | `refuse_query`, JSON only, `allow_keys: [tag_name, ref, message]`, all strings; card: project, Tag (`tag_name`), From (`ref`), Message, each whole. The same decision as pushing a new tag |
| `create_release` | new (D-575) | `change_code` | POST `…/releases` | `refuse_query`, JSON only, `allow_keys: [tag_name, name, description, ref, tag_message, released_at]`, all strings (`assets`, `milestones` and every other member refused); card: project, Tag, Name, Description, From (`ref`, when the tag is new), Tag message, Released at, each whole. GitHub's `create_release` is in the same tool (`28`) |
| `create_commit` | same | `change_code` | POST `…/repository/commits`, `when_body: {member: force, value: false, or_absent: true}` | as today; the file warnings stay |
| `write_repository_file` | same | `change_code` | POST, PUT, DELETE `…/repository/files/*` | as today (a file deleted by a commit is a commit) |
| `apply_suggestion`, `apply_suggestions` | same | `change_code` | PUT `/api/v4/suggestions/*/apply`, `…/batch_apply` | as today, with the card's lookup of the merge request |
| `create_pipeline` | same | `run_pipelines` | POST `…/pipeline` | as today |
| `retry_pipeline`, `cancel_pipeline` | same | `run_pipelines` | POST `…/pipelines/*/retry`, `…/cancel` | as today |
| `play_job` | new | `run_pipelines` | POST `…/jobs/*/play`, `[6]` | json only, empty ok, `refuse_query`, `allow_keys: [job_variables_attributes]`, `entry_keys: {job_variables_attributes: [key, value]}`; card: project, job, variables (the `variables` step on `/job_variables_attributes`) |
| `retry_job`, `cancel_job` | new | `run_pipelines` | POST `…/jobs/*/retry`, `…/jobs/*/cancel`, `[6]` | `refuse_query`, `body_check: {refuse_body: true}`; card: project, job |
| `merge_merge_request` | same | `merge` | PUT `…/merge_requests/*/merge` | `[6]`; as today |
| `delete_branch` | same | `delete_or_overwrite` | DELETE `…/repository/branches/*` | as today |
| `delete_tag` | new | `delete_or_overwrite` | DELETE `…/repository/tags/*` | as `delete_branch`; card: project, tag (segment 7) |
| `create_commit_force` | new | `delete_or_overwrite` | POST `…/repository/commits`, `when_body: {member: force, value: true}` | the body check and card of `create_commit` (a YAML anchor), whose "Overwrites the branch's history" line shows `true` |
| `git_push_delete` | new | `delete_or_overwrite` | `git: push`, POST, `push_updates: destructive_or_unreadable` | §Pushes |
| `git_lfs_force_unlock` | same | `delete_or_overwrite` | the force-unlock `tail` route (inside the tool's outer bound) | as today |
| `other_changes` | new | `other_changes` | POST, PUT, PATCH, DELETE `/api/v4/**` | raw card; `answer_drop`; §The raw fallbacks |

A `force` that is neither `true` nor `false` (a string, `1`) picks neither commit route: the request is refused
as `when_body` refuses it today, never sent to "Other changes".

### Read families

Every pattern is GET only, on the `{instance}` host. `*` is a project or group **numeric id** (an encoded `%2F`
is refused as today) or an issue, merge request, job or pipeline number. A family has no `number_segments`: a
suffixed number selects the same read tool, so no rule is stepped around (as `09` says of GitHub's reads); what
must not slip past is a **refused** path, and those are matched before any tool.

| Tool | Family routes (GET) | Derived from |
|---|---|---|
| `read_issues_mrs` | `/api/v4/projects/*/issues/**`, `…/merge_requests/**`, `…/labels/**`, `…/milestones/**`, `…/search/**`, `…/-/search/**`; the same six forms under `/api/v4/groups/*/` with `issues`, `merge_requests`, `labels`, `milestones` and `search` (a group has no deeper issue paths); `/api/v4/issues`, `/api/v4/issues/*`, `/api/v4/merge_requests`, `/api/v4/todos` | 97 operations of the description. The `-/` forms exist because the description writes `(-/)search` for the project and group searches. The issue and merge request families include events, award emoji, links, closes-issues, related merge requests, `approval_state`, `draft_notes`, `diffs`, `raw_diffs`, `versions`, `participants`, `time_stats` and `pipelines` of a merge request. |
| `read_code` | `/api/v4/projects/*/repository/**`, `…/releases/**` | 40 operations: files (`files/*`, `…/raw`, `…/blame`), blobs, tree, branches, tags and their signatures, commits with their comments, discussions, diff, refs, statuses and merge requests, compare, merge base, changelog, contributors, archive; releases, their links and asset downloads. |
| `read_pipelines` | `/api/v4/projects/*/pipelines/**`, `…/jobs/**`, `…/environments/**`, `…/deployments/**` | 21 operations: pipelines, bridges, test reports, jobs, job artifacts (`…/jobs/*/artifacts`, `…/artifacts/tree`, `…/artifacts/*` and by ref), job log (`…/trace`), environments, deployments with their merge requests. |
| `look_up` | `/api/v4/user`, `/api/v4/users`, `/api/v4/users/*`, `/api/v4/groups`, `/api/v4/groups/*`, `/api/v4/groups/*/projects`, `…/subgroups`, `…/descendant_groups`, `…/members/**`, `/api/v4/projects`, `/api/v4/projects/*`, `/api/v4/projects/*/members/**` | the proposal's list; "those three only" means no `/users/*/…` sub-path |

Routes ids of the families: `issues_project`, `merge_requests_project`, `labels_project`, `milestones_project`,
`search_project`, `search_project_dash`, `issues_group`, `merge_requests_group`, `labels_group`,
`milestones_group`, `search_group_family`, `search_group_dash`, `issues_account`, `issue_account`,
`merge_requests_account`, `todos_account`; `repository_family`, `releases_family`; `pipelines_family`,
`jobs_family`, `environments_family`, `deployments_family`; for `look_up`, `get_current_user`, `lookup_users`,
`lookup_user`, `list_groups`, `lookup_group`, `group_projects`, `group_subgroups`, `group_descendants`,
`group_members`, `list_projects`, `get_project`, `project_members`.

**Answer reduction.** The description's project entity (`GET /projects`, `/projects/*`, `/groups/*/projects`,
`/groups/*/projects/shared`, `/users/*/projects`, `/users/*/starred_projects`, `/users/*/contributed_projects`,
`/projects/*/forks`) and the group detail (`GET /groups/*`, which embeds projects) carry **`runners_token`**
("returned only for users with at least the Maintainer role") and **`import_url`**. These are the only GETs of the
whole description whose answer holds a credential and that a person would still want. They are not refused;
their routes carry the route key **`answer_drop: [runners_token, import_url]`** (`09`: removes the members with
those names at every depth of a JSON answer, a top-level array included; `answer_shape` is an allow-list and cannot
say this): `list_projects`, `get_project`, `lookup_group`, `group_projects`, and the fallback routes `other_reads`
(a read of the other project lists, `/groups/*/projects/shared`, `/users/*/projects` and the rest, or of any
endpoint that embeds a project, ends there) and `other_changes` (creating a project or a group answers with the
entity, whose creator is its owner). These two members are the **only credential members** of any answer a route
of this app can return; every other one found (`token`, `invite_token`, `value`, `password`, the signing tokens
and the secrets in `properties`) sits on a path that is refused.

**Other reads.** Declared last, one route `other_reads` (GET `/api/v4/**`, `answer_drop` as above) in the one
fallback tool; a fallback route is a family (`fallback_path_not_family`), so the five project lists that were
meant for a route of their own (`/groups/*/projects/shared`, `/users/*/projects`, `/users/*/starred_projects`,
`/users/*/contributed_projects`, `/projects/*/forks`) are covered by it. The near-miss rule keeps a refused or
hardened request out of it.

### What the read families would return that is a secret

Walked on the description (method step 3). Only these GET paths return a credential-bearing member; each is
refused or reduced:

| GET | Member | Handled by |
|---|---|---|
| `/projects`, `/projects/*`, `/projects/*/forks`, `/users/*/projects`, `/users/*/starred_projects`, `/users/*/contributed_projects`, `/groups/*/projects`, `/groups/*/projects/shared` | `runners_token`, `import_url` | answer reduction |
| `/groups/*` | `runners_token`, `import_url` | answer reduction |
| `/projects/*/triggers`, `…/triggers/*` | `token` (a trigger token) | refused |
| `/projects/*/invitations`, `/groups/*/invitations` | `invite_token` | refused |
| `/application/settings` | several tokens and keys | refused (`/application/**`) |
| `/projects/*/variables`, `/groups/*/variables`, `/projects/*/pipelines/*/variables`, `…/pipeline_schedules/*` | the variables' `value` (the description names them by their entity, not by token) | refused |
| `/projects/*/hooks`, `/groups/*/hooks`, `/projects/*/integrations`, `/projects/*/services` | secret tokens, signing tokens and URLs with credentials in `properties` | refused |
| `/projects/*/secure_files/*/download`, `/projects/*/terraform/state/*`, `/projects/*/export/download` | the file's, the state's or the export's content | refused |
| `/projects/*/deploy_tokens`, `…/access_tokens`, `…/deploy_keys`, `/user/keys`, `/user/gpg_keys`, `/user/support_pin`, `/personal_access_tokens*`, `/users/*/impersonation_tokens` | identities and tokens | refused |
| `/runners`, `/runners/all`, `/projects/*/runners`, `/groups/*/runners` | runner details | refused with the registration routes |
| `/projects/*/issues/*/user_agent_detail`, `…/snippets/*/user_agent_detail` | an author's IP and browser (administrator only) | refused |

Job artifacts (`…/jobs/*/artifacts`, `…/artifacts/tree`, `…/artifacts/*`) are allowed (D-573 and the task): an
artifact holds what the job wrote. Their content is the person's own risk, as a repository file's is.

### Refused by name (`refuse.paths`)

Checked before any tool, under every grant and whatever credential wins, with the hardening of the tools (a
format suffix, an odd number or a `%2E` does not escape it). Reason `app_path_refused`. `*` in a pattern is one
segment; `**` is last. "All" is any method (an empty `methods`); "writes" is `[POST, PUT, PATCH, DELETE]`, so
the read stays with "Look up" or "Other reads". There are **128 entries** (71 for all methods, 57 for writes;
more than the 64 `09` allows today, which is raised with this package). Patterns are under `/api/v4` unless a full
path is given. **Aurora's own reads are not agent requests** and `refuse.paths` does not apply to them: the connect
probe, the lookups of a card and the token-scopes check (`/api/v4/personal_access_tokens/self`, which entry 2
refuses for an agent) go out from the core with the person's credential, not through the gateway's matching.

1. **GraphQL** (all): `/api/graphql`, `/api/graphql/**`. 2 entries.
2. **Tokens and identities** (all): `/personal_access_tokens/**`, `/user/personal_access_tokens/**`,
   `/users/*/personal_access_tokens/**`, `/users/*/impersonation_tokens/**`, `/projects/*/access_tokens/**`,
   `/groups/*/access_tokens/**`, `/projects/*/deploy_tokens/**`, `/groups/*/deploy_tokens/**`, `/deploy_tokens`,
   `/deploy_keys/**`, `/projects/*/deploy_keys/**`, `/users/*/project_deploy_keys`, `/user/keys/**`,
   `/user/gpg_keys/**`, `/users/*/keys/**`, `/users/*/gpg_keys/**`, `/keys/**`, `/applications/**`,
   `/user/applications/**`, `/user/support_pin/**`, `/users/*/support_pin/**`,
   `/projects/*/cluster_agents/*/tokens/**`, `/projects/*/service_accounts/**`, `/groups/*/service_accounts/**`,
   `/service_accounts/**`, `/runner_controllers/**`, `/token_exchange/**`, and the job-token protocol: `/job`,
   `/job/**`, `/jobs/**` (not `/projects/*/jobs/**`, a different path). 30 entries. (SSH and GPG public keys are
   not secret; they are refused as the class the proposal names.)
3. **Instance administration** (all; an administrator's token only): `/admin/**`, `/application/**`,
   `/features/**`, `/license/**`, `/hooks/**` (system hooks), `/ldap/**`, `/sidekiq/**`, `/geo/**`,
   `/geo_nodes/**`, `/geo_sites/**`, `/usage_data/**`. 11 entries.
4. **Secrets in settings** (all): `/projects/*/variables/**`, `/groups/*/variables/**`,
   `/projects/*/pipelines/*/variables`, `/projects/*/pipeline_schedules/**`, `/projects/*/triggers/**`,
   `/projects/*/trigger/**`, `/projects/*/ref/*/trigger/**`, `/projects/*/hooks/**`, `/groups/*/hooks/**`,
   `/projects/*/integrations/**`, `/projects/*/services/**`, `/groups/*/integrations/**`, `/integrations/**`,
   `/projects/*/secure_files/**`, `/runners/**`, `/projects/*/runners/**`, `/groups/*/runners/**`,
   `/user/runners/**`, `/projects/*/terraform/**`, `/projects/*/invitations/**`, `/groups/*/invitations/**`,
   `/projects/*/remote_mirrors/**`, `/projects/*/clusters/**`, `/groups/*/clusters/**`, `/projects/*/export/**`,
   `/groups/*/export/**`, `/projects/*/issues/*/user_agent_detail`, `/projects/*/snippets/*/user_agent_detail`.
   28 entries. (Pipeline schedules are refused whole, not only their variables: a schedule's detail carries them.
   Terraform state, cluster certificates, remote mirror URLs and exports go beyond the proposal's list.)
5. **Who may do what** (writes): members `/projects/*/members/**`, `/groups/*/members/**`,
   `/projects/*/access_requests/**`, `/groups/*/access_requests/**`, `/projects/*/share/**`,
   `/groups/*/share/**`, `/groups/*/shared_projects/**`, `/projects/*/import_project_members/**`,
   `/groups/*/billable_members/**`, `/groups/*/ldap_group_links/**`, `/groups/*/ldap_sync`,
   `/groups/*/saml_group_links/**`, `/groups/*/saml/**`, `/groups/*/scim/**`, `/groups/*/member_roles/**`,
   `/groups/*/enterprise_users/**`; protection `/projects/*/protected_branches/**`,
   `/groups/*/protected_branches/**`, `/projects/*/protected_tags/**`, `/projects/*/protected_environments/**`,
   `/groups/*/protected_environments/**`; approvals `/projects/*/approval_rules/**`,
   `/projects/*/approval_settings/**`, `/projects/*/approvals`, `/projects/*/merge_request_approval_setting`,
   `/groups/*/approval_rules/**`, `/groups/*/merge_request_approval_setting`,
   `/projects/*/merge_requests/*/approval_rules/**`, `/projects/*/external_status_checks/**`; rules
   `/projects/*/push_rule`, `/groups/*/push_rule`, `/projects/*/job_token_scope/**`,
   `/projects/*/security_settings`, `/groups/*/security_settings`; the project and group themselves
   `/projects/*`, `/groups/*` (so PUT and DELETE; GET is "Look up", POST of `/projects/*` is no route),
   `/projects/*/archive`, `/projects/*/unarchive`, `/projects/*/transfer`, `/projects/*/restore`,
   `/groups/*/archive`, `/groups/*/unarchive`, `/groups/*/transfer`, `/groups/*/transfer_to_organization`,
   `/groups/*/restore`, `/projects/*/mirror/**`, `/projects/*/housekeeping`; importing, exporting, forking
   `/import/**`, `/bulk_imports/**`, `/projects/*/import/**`, `/projects/*/relation-imports`,
   `/projects/*/export_relations/**`, `/groups/*/export_relations/**`, `/projects/*/fork`,
   `/projects/*/fork/*`, `/offline_exports/**`, `/offline_imports/**`. 57 entries.

The sudo header, the other token headers and the parameters of §Acting as another user stay in the existing
`refuse` members; `refuse.paths` is beside them.

What none of these names (editing labels, milestones, wikis, snippets, award emoji, a note, a discussion's
resolved state, issue links, project creation, editing or deleting a release, variables of a job) goes to "Other changes".
Creating a tag or a release is `create_tag` / `create_release` in "Change code", and deleting a tag `delete_tag`
in "Delete or overwrite" (D-575): the same decisions as the same changes made by a push. GitLab's API has no call
that moves a tag; a push can, and that is "Delete or overwrite" (§Pushes).

### The raw fallbacks

- `other_reads`: tool `default: off`, `fallback: true`, one route `other_reads` (GET, `path: /api/v4/**`,
  `answer_drop: [runners_token, import_url]`). A person switches it on in the access table or a rule names it; a
  read-only connection may do so.
- `other_changes`: `approval: always`, `fallback: true`, one route `other_changes`, `methods: [POST, PUT, PATCH,
  DELETE]`, `path: /api/v4/**`, `answer_drop: [runners_token, import_url]`, `refuse_query` **not** set (the raw card shows the query whole), `body_check:
  {json_only: true, empty_ok: true}`. `approvals.other_changes: { title: "send a request Aurora has no
  description for", raw: true }` (a verb phrase: "Daneel wants to send a request Aurora has no description for in GitLab"). A form, multipart, binary or compressed body is refused
  (`tool_body_refused`); a body or path that does not fit the card is `card_text_not_whole`.
  Uploads (avatars, files to a project, artifacts) therefore do not pass here.
- The refusal and hold text for an agent says: what was sent has no description, a person sees the raw request,
  and `aurora-agent search` finds a named operation if one exists (no internal references).

### What stays as today, per route

Stated once; the lane must not touch it: a write sends one JSON body and no query string (`refuse_query`,
`body_check` with `json_only` and the member list, `kinds`, `entry_keys`, `only_keys`, `one_of` as in 1.20.0), its
card shows every member it sends with `whole: true` or the request is refused; `number_segments` on every issue,
merge request, job and suggestion number of a write (digits only, no leading zero); the near-miss rule (a
suffixed, non-numeric or otherwise hardened request of a **named** route is refused, never passed to a fallback;
FIX-341, FIX-346); `refuse_format_suffix` (GitLab drops a suffix at the end of an address); no `%2F`; a REST
path cannot pass as git (`except_path: "/api/**"` on every git and LFS route, FIX-341); the CI and CODEOWNERS
warnings of commits and file writes (`file_warnings`); the LFS answer shape (no `Authorization` header reaches an
agent, FIX-343); `git_lfs_force_unlock` named by `force: true`; no `sudo`, no other token (FIX-339). The
approvals "Always allow" label names what it covers (`07`).

### Pushes

`change_code` holds `git_push` (`git: push`, methods GET and POST, `push_updates: plain`); the GET (the
advertisement of `git-receive-pack`) carries no update list and matches as plain. `delete_or_overwrite`
holds `git_push_delete` (`git: push`, method POST, `push_updates: destructive_or_unreadable`): a list with a
deletion, **a tag that is moved** (an update of a name under `refs/tags/`, D-575) or one the gateway cannot read
for certain, also when it updates others (§9 of the proposal; `06`). Creating a tag, creating a branch and
updating a branch are plain. The cards:

```yaml
git_push:
  title: push code
  fields:
    - { label: Group or user, source: path, segment: 1 }
    - { label: Branches and tags, source: push_updates }
git_push_delete:
  title: push code that deletes a branch or tag, moves a tag, or whose list could not be read
  fields:
    - { label: Group or user, source: path, segment: 1 }
    - { label: Branches and tags, source: push_updates }
```

`source: push_updates` prints one line per ref ("created | updated | deleted <name>", at most 50) and the fixed
line "A forced update looks like any update; no file is shown." For an unreadable list it prints that the
branches could not be read.

### Operations index

- `api_spec` becomes `https://gitlab.com/gitlab-org/gitlab/-/raw/master/doc/api/openapi/openapi_v3.yaml` (the v2
  file is frozen and deprecated). The import reads OpenAPI 3, so no Swagger 2 reader or conversion step is needed.
  Two things for the import in the brief: the description writes `(-/)` in 3 path families
  (`/projects/{id}/(-/)search`, `…/search/semantic`, `/groups/{id}/(-/)search`, group epics): the import **must**
  expand each into the two real paths, or the search operations are not found; and its operation ids are generated
  (`getApiV4ProjectsIdIssues`), so the overlay names the operations.
- **Kept as today (the overlay).** The 50 entries of `agent/gitlab/operations.json`, each with its `id`, summary and
  notes, now naming its **route id** in the field `route` where it named a tool id (the ids are the old tool ids, so
  nothing changes but the field; its `tool` follows from the route, `24 §3.5`). The new writes get entries: `create_issue_discussion`, `play_job`,
  `retry_job`, `cancel_job`, `delete_tag`, `create_tag`, `create_release`.
- **Generated.** Everything else is imported from the description, limited to the operations whose path and method
  match a named route or a read family of §Read families (about 176 reads), tagged with the tool that governs
  them; never the "Other reads" or "Other changes" space, and never a refused path. The import skips any
  operation under a refused pattern: the lane's check runs the same matcher as the gateway. Total under the
  2,000-operation and 512 KiB limits (176 + the writes + the overlay).
- Skills stay; the two scripts of the proposal (§6) are the app lane's.

### The upgrade from 1.20.0

Conversion at activation, by the rule of `07 §Grants` (a new tool is Allowed if every old tool that maps to it
was Allowed, Asks you if at least one was Allowed or Asks you, otherwise not listed):

| New tool | Old tools that map to it |
|---|---|
| `read_issues_mrs` | the 14 listed above |
| `read_code` | the 9 listed above, and `git_lfs_fetch` |
| `read_pipelines` | `list_pipelines`, `get_pipeline`, `list_pipeline_jobs`, `get_job_log` |
| `look_up` | `get_current_user`, `list_projects`, `get_project`, `list_groups` |
| `comment` | `create_issue_note`, `reply_issue_discussion`, `create_merge_request_note`, `create_merge_request_discussion`, `reply_merge_request_discussion`, `create_commit_comment` |
| `change_issues` | `create_issue`, `update_issue` |
| `change_merge_requests` | `create_merge_request`, `update_merge_request` |
| `review` | `approve_merge_request`, `unapprove_merge_request` |
| `change_code` | `git_push`, `git_lfs_push`, `create_branch`, `create_commit`, `write_repository_file`, `apply_suggestion`, `apply_suggestions` |
| `run_pipelines` | `create_pipeline`, `retry_pipeline`, `cancel_pipeline` |
| `merge` | `merge_merge_request` |
| `delete_or_overwrite` | `delete_branch`, `git_lfs_force_unlock`, and by `replaces` `git_push`, `create_commit` |
| `other_reads`, `other_changes` | none: not listed, so blocked (`other_reads` is off; `other_changes` always asks) |

A **full** grant stays full (every tool except `default: off`; `other_changes` and `merge` ask). The "always
allowed" exceptions under Ask before changes convert the same way. Hand-written rules that name an old id become
inert and are listed by the warnings panel. **For people:** Merge asks first even under "Change without asking"
(it did not before); a grant that allowed every old `change_code` tool but not `delete_branch` now asks for
Delete or overwrite only when it allowed all four of its old tools. Nothing becomes allowed that was not; a
mixed line asks. The upgrade is held with reason `converts_grants`, shows the counts, and the upgrade comparison
reports routes added to a tool people already allow (`create_issue_discussion`, `play_job`, `retry_job`,
`cancel_job`, `delete_tag`, `create_tag`, `create_release`, `git_push_delete`, `create_commit_force`).

### To check on a real GitLab CE in the app lane

Everything below could not be verified from the description. Each is a CE run (D-519(i)), recorded in the
release's evidence:

1. `GET /projects/*` (and the lists) as a Maintainer: is `runners_token` present, on which versions we support;
   the same for `import_url` and for `GET /groups/*`. Confirms the answer reduction is needed, not just allowed.
2. Every refused path answers 403 `app_path_refused` for each method listed and also with `.json`, `%2E`, a
   trailing slash, a double slash, an upper-case segment and a `/-/` form; and the Grape routes accept
   `/projects/:id/-/search` and `/groups/:id/-/search` as the description says.
3. Each family: one GET of every operation listed under it answers as the route table says; no GET under a
   family returns a token (walk the real answers for `token`, `secret`, `password`, `key`, `value`).
4. Whether `GET /projects/*/pipelines/*/variables` and `…/pipeline_schedules/*` return values to a maintainer
   (they are refused either way).
5. `play_job`'s body (`job_variables_attributes`), `retry_job`, `cancel_job`, `delete_tag`, `create_tag`,
   `create_release` (which members GitLab reads, also from a query or a form; what a release does to an existing tag),
   `create_issue_discussion` and `create_commit` with and without `force` as json bodies; whether a numeric string
   for `force` is read as true.
6. Pushes: create, update and delete of a branch, a tag created, moved (`git push -f origin v1`) and deleted, a push of several refs, push options, a signed push
   and an LFS push beside it, each classified as the table says, with the card lines.
7. Path patterns with `**` zero segments (`/issues/**` also takes `/issues`), and that no GET is taken by two
   families.
8. The import of the v3 description: the `(-/)` expansion, operation count within the limits.
9. `answer_drop` on `other_reads` and `other_changes`: a list of projects of another user, and the answer of
   creating a project and a group, hold neither member after the drop (and the first example of each fallback route
   matches no non-fallback route: `fallback_shadows_route`).

## Tests

(`18 §GitLab connector`.) A stateful wiremock GitLab shaped like the answers recorded from CE 19.5.9
(`tests/conformance/connector/src/gitlab_platform.rs`) for the to-do list, notes, discussions, award
emoji, uploads, GraphQL resolution and token reads (`connectors/gitlab/tests`); the conformance suite
(`13 §7`) s22–s24 against it; every rendering fixture above; and the lane's one real check against a
throwaway GitLab CE container (D-519(i), `tests/live_ce.rs`). The owner's first use on gitlab.cern.ch
is the live check.
