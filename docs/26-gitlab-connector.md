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
that added `POST /personal_access_tokens/self/rotate` is not stated in GitLab's API docs *(verify)*;
an older server works without automatic renewal). **gitlab.cern.ch runs GitLab 19.5.9-ee** (revision
`af63f84bf70`, as reported by the server's built-in MCP endpoint on 2026-11-28). The API facts below
cite the public GitLab docs read on 2026-11-28. Items marked *(verify)* were not confirmed there.
**P6-PING-2 checks them once against a throwaway GitLab CE container** (D-519(i): pinned by digest,
run through `scripts/dev/heavy.sh` on the lane's own label, removed with its volumes afterwards) and
records each answer here with the date and the CE version. What CE cannot answer (a paid-tier
feature such as group webhooks) is recorded as such. The owner's first real use on gitlab.cern.ch is
the live check of everything else.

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
| `doorbell_secret` | `generated_secret`, `advanced` | the `X-Gitlab-Token` value of an optional webhook (below) |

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
  create bot users; whether a bot user or a service account gets to-dos when it is mentioned is not
  in GitLab's docs *(verify)*, so they are not the documented path.
- `credentials.validate` for a presence (`credentials: { token }`):
  - `GET /api/v4/user` → `id` (`platform_user_ref`), `username` (the handle), `name`, `bot`;
  - `GET /api/v4/personal_access_tokens/self` → `scopes`, `expires_at`, `active`.

  A token without `api` is refused with "This token needs the api scope." (`invalid`). A token of
  another server is impossible: the integration's `server_url` is the only address used.
- **Stored once** (D-494): the token is the credential (`access_token`) of the agent's GitLab app
  connection with the `token` connect method, on the same server (the connection's instance is the
  registered self-hosted GitLab whose `https://<host><base_path>` equals `server_url`, or
  `gitlab.com`). The app's probe (`GET /api/v4/user`, metadata `username`) and the connector must read
  the same `username` (`13 §5.13`). The connect form's description for agent accounts says to tick
  `api` and set an expiry.
- **Expiry.** GitLab requires an expiry by default, at most 365 days unless an administrator changes
  the maximum (docs.gitlab.com/user/profile/personal_access_tokens). The connector reports
  `expires_at` once a day (`POST /v1/connector/presence-report`).

## Rotation (D-494, C-1186)

- Once a day per presence the connector reads `GET /api/v4/personal_access_tokens/self`. When
  `expires_at` is fewer than `rotate_days_before` days away it calls

  ```
  POST /api/v4/personal_access_tokens/self/rotate   { "expires_at": "<today + token_lifetime_days>" }
  ```

  The answer carries the new token and its `expires_at`. GitLab makes the old token inactive at once
  (docs.gitlab.com/api/personal_access_tokens). Without `expires_at` the new token gets one week when
  the server requires an expiry, so the connector always sends it. A server that caps the lifetime
  answers `400`; the connector then retries once with the server's maximum read from the error
  *(verify the error shape)*, else reports `renewal: "manual"`, `reason: "refused"`.
- The connector **keeps the new token in memory**, uses it at once, and writes it back
  (`POST /v1/connector/credentials`, target `{ connection_id }`, `expected_version` = the version it
  holds, `credentials: { token }`, `expires_at`). It retries `unavailable` with backoff until the
  write-back is stored.
- **A compare-and-set conflict** (`409 stale_version`: a person replaced the token meanwhile): the
  connector revokes the token it made (`DELETE /api/v4/personal_access_tokens/self`, authenticated
  with that token) and takes the stored one from its next config.
- **No rotation**: a server without the rotate route (`404`), a `403`, or a token whose scopes lack `api`: the connector
  reports `renewal: "manual"` with `reason` `not_supported`, `refused` or `missing_scope`. A token with
  no expiry reports `no_expiry` and is never rotated.
- **A lost token.** If the host dies between the rotate and the stored write-back, the new token is
  gone and the old one is already inactive. The next poll answers `401`: the presence goes `disabled`
  (`credential_dead`) and the owners are told to replace the token (`13 §5.13`). The window is one
  request long, at most once a year per account.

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
| `review_approved`, `review_changes_requested` (documented as added in 19.6 behind a flag *(verify)*) | `item.addressed` `review_submitted` | `author` |
| `build_failed`, `unmergeable`, `merge_train_removed`, and every action without a person behind it | none in the first version (D-495(a)); marked done | — |
| `marked` (the account added it itself), `member_access_requested`, the `ssh_key_*`, `duo_*` and access-granted kinds, and any action not listed | ignored; marked done | — |

**Targets.** `Issue`, `MergeRequest`, `Commit`, and a project's `WorkItem` (handled through the
issues API by its `iid`, *(verify)*). Group-level items (`Epic`, a group `WorkItem`) are not
delivered in the first version: the to-do is marked done and counted
(`aurora_connector_gitlab_unsupported_target_total`), and the setup guide says so.

For each to-do the connector:

1. **Builds the event.**
   - `event_id = "todo:<todo id>"`.
   - `space`: `ref` the project id, `label` its `path_with_namespace`, `kind` `channel` for a public
     project and `private` otherwise (visibility from `GET /projects/:id`, cached 5 minutes).
   - `thread_ref`: `<target_type>:<global id>` (`Issue:<id>`, `MergeRequest:<id>`), so a moved item
     keeps its thread; a commit is `Commit:<project id>:<sha>`. The connector resolves a global id to
     its project and `iid` from the to-do, and on a cache miss through GraphQL
     (`issue(id: "gid://gitlab/Issue/<id>") { iid projectId }`, likewise `mergeRequest`) *(verify)*.
   - `item`: `ref` = the thread ref, `kind` (`issue`, `merge_request`, `commit`, `work_item`),
     `title` (≤ 300), `url` (the target's `web_url`).
   - `author` / `actor`: `ref` the author's `id`, `handle` `@<username>`, `display_name` `name`,
     `kind: "bot"` when GitLab says `bot`.
2. **Reads the comment** for a mention. `target_url` names the note (`#note_<id>`); the connector reads
   it with `GET /projects/:id/<issues|merge_requests>/:iid/notes/:note_id` (commits: the commit's
   discussions). A note does not carry its discussion id (docs.gitlab.com/api/notes), so the
   connector lists the item's discussions (`GET …/discussions?per_page=100`, newest pages first) and
   takes the one whose `notes` hold the note *(verify that this is the cheapest call)*. `message_ref`
   = `<thread ref>:note:<note id>:<discussion id>`. A mention in a description has no note:
   `message_ref` is the item's ref.
3. **Keeps direct tags only.** A group mention gives every group member a to-do (docs.gitlab.com/user/
   discussions). Which `action_name` it carries is not documented *(verify)*, so the connector keeps
   a `mentioned` or `directly_addressed` to-do only when the note (or the description) mentions the
   account's own `@username` (case-insensitive, at a word boundary, outside code); otherwise it marks
   it done and sends nothing. An edit that adds a mention creates a new to-do (docs.gitlab.com/user/
   discussions), so it arrives as a new event.
4. **Sends, then marks done.** Events go to `POST /events`; **only after** the core answers `accepted`
   or `duplicate` does the connector call `POST /todos/:id/mark_as_done`. A crash between the two
   resends and the core drops the duplicate (at-least-once). A `rejected` event is marked done too:
   the core has decided.

The echo guard is the core's (`13 §5.13`): to-dos authored by the presence's own account are sent
like any other and ignored there; the connector also drops them before sending, as a saving.

**Catch-up** (D-519(c)): a pending to-do stays pending until it is marked done, so a connector that
was down finds every tag it missed on its first poll; no cursor is needed. `catchup_window_secs`
does not apply to GitLab.

**Doorbell (optional).** A project or group webhook on *Comments*, *Issues events* and *Merge request
events*, address `<public_url>/gl/doorbell/<integration id>`, secret token = the integration's
`doorbell_secret`. GitLab sends it as `X-Gitlab-Token` in plain text (docs.gitlab.com/user/project/
integrations/webhooks). The connector compares it in constant time, then polls every presence of that
integration at once, at most once per 5 s per presence; a missing or wrong token is `401` and nothing
happens. The body is not parsed. Group webhooks need a paid tier (same doc); without a doorbell the
delay is the poll interval.

**Cost.** One request per presence per interval when nothing happened, plus one note read and one
discussions read per mention. GitLab's authenticated rate limit is per user, and each presence is its
own user. The per-presence budget of `13 §5.13` (60 requests a minute) applies.

## History (`history.read`)

- `thread_ref` → the item's notes: `GET …/notes?sort=asc&order_by=created_at&per_page=100`, without
  system notes (`system: true`). With `after`, only the notes after that one (by `created_at`, then
  `id`). Without `after`, the description comes first, as the item's own message (`message_ref` = the
  item's ref, author = the item's author).
- At most 20 entries (the core's cap): the newest 20 after `after`, returned oldest first. Notes of
  every discussion of the item are included: the agent needs the whole picture of the item.
- Confidential notes and items: the account reads them only if GitLab lets it. The answer goes into
  the same item, where the same people can read it. The connector never moves text between items.

## Posting

| Op | GitLab API |
|---|---|
| `message.post` with `reply_to` a note | `POST /projects/:id/<issues\|merge_requests>/:iid/discussions/:discussion_id/notes` (commits: the commit discussion's notes) |
| `message.post` without a discussion (a description tag, `item.addressed`, a doorless post) | `POST /projects/:id/<issues\|merge_requests>/:iid/notes`, the body starting with `@<speaker>` (`mention_speaker`) |
| `message.update` / `message.delete` | `PUT …/notes/:note_id` / `DELETE …/notes/:note_id` |
| `reaction.add` / `reaction.remove` | award emoji on the note (`POST …/notes/:note_id/award_emoji { name }`, `DELETE …/award_emoji/:award_id`) or on the item for an item ref (docs.gitlab.com/api/emoji_reactions). Neutral names map 1:1: `eyes` (receipt), `speak_no_evil` (🙊, the refusal) *(verify both names on the server's emoji list)* |
| `file.fetch` | `GET` of a `/uploads/…` URL of the item's project with the token (size-capped) → `PUT /v1/connector/files/{op_id}` |
| `user.lookup` | `GET /users/:id` or `GET /users?username=` |
| `history.read` | above |
| `presence.deprovision` | nothing on GitLab: `ok` (the person revokes the token there) |
| `credentials.validate` | above |
| `presence.provision`, `spaces.list`, `space.members`, `status.*`, `user_token.verify` | `unsupported` |

- The receipt is the `eyes` award on the tagging note, or on the item for a description or an
  `item.addressed` event; it is removed when the answer posts (`13 §4.5`).
- The refusal is one `speak_no_evil` award on the note (or the item), never removed.
- Failure line, approval cards and the frozen line are notes under the shared-space rules: an approval
  card gives no details and has no buttons (D-192). No narration cards (D-495(d)).
- A `reply_to` whose item is not `target.thread_ref` is `invalid` and nothing is posted.
- `maybe_sent`: every note the connector writes ends with an invisible marker
  (`<!-- aurora-op:<op_marker> -->`); on a re-claim it reads the item's last 50 notes for it before
  posting again.

Error mapping: `401` → `credential_dead`; `403` → `forbidden`; `404` → `not_found`; `429` →
`rate_limited` (`retry_after` from `Retry-After` or `RateLimit-Reset`); `413` → `too_large`; `5xx` and
timeouts → `unavailable`.

## Rendering (`13 §4.6`, connector duty; SEC-177)

GitLab Flavored Markdown is close to the neutral Markdown: headings, emphasis, lists, task lists,
tables, fenced code, footnotes, math, Mermaid and alerts render natively and pass through byte for
byte. The conversion table (one row per construct of `13 §4.3`, as `20 §Rendering`) is written by
P6-PING-2 from its real check; allowlisted HTML is native in GitLab, so it passes through. What the
connector must change:

1. **Quick actions.** GitLab runs a note line that starts with `/<command>` as a command with the
   author's rights, and the notes API "runs and then removes any quick actions" in notes on issues,
   merge requests, epics and commits (docs.gitlab.com/api/notes). Outside code blocks and code spans,
   the connector prefixes every line whose first non-blank characters are `/` followed by an ASCII
   letter with a zero-width space (U+200B). GitLab documents no escape *(verify on the CE container
   that the escaped line is shown and not run; if the zero-width space is stripped, use a
   backslash, then a non-breaking space, and record which one works)*.
   - One rule covers `/merge`, `/approve`, `/close`, `/assign`, `/label`, `/award`, `/confidential`,
     … and any command GitLab adds later.
   - Fixtures: every command in GitLab's quick-action list at the start of a line, after leading
     spaces and tabs, after list markers (`- `, `1. `), inside block quotes (`> /merge`), in a table
     cell, inside fenced code and code spans (unchanged), in mixed case (`/MERGE`), and after a
     zero-width character the agent wrote.
2. **Mass mentions.** `@all` and `@here` notify every member, and a group mention (`@group`,
   `@group/subgroup`) notifies its members. Outside code, every `@name` the agent writes that is not
   the speaker, a person mentioned in the thread, or a user `user.lookup` finds (`GET /users?username=`,
   cached a minute; a failed lookup counts as not found) is defused by wrapping it in a code span —
   fail closed, as `20 §Rendering`. The core's `<@here>` is never emitted on these platforms.
3. **Mentions the agent reads** (D-460): `mentions[].handle` is `@username`, `label` the display name.
   Issue and merge request references (`#12`, `!34`, `group/project#5`) stay as text: GitLab links them.
4. **Links and images** under D-227 and D-270: no inline image from outside the server (the core's
   rule 1 already turns images into links), the scheme allowlist applies, and the connector re-checks
   its output (`13 §4.3`).

## Public callbacks (connector-owned)

- `POST /gl/doorbell/<integration id>` (served at `<public_url>/gl/doorbell/…`): above. It never
  emits an event; the only effect is an early poll, rate-limited per presence.

## Managed (dashboard)

GitLab is a built-in connector type of `aurora-connector-host` (`13 §3.1`): an instance administrator
adds it under Administration › Chat platforms, and the host runs it in-process. An org owner or admin
then adds the server once per organization (`14 §14`), and a person who owns an agent's workspace
attaches the agent's own account with its token (`13 §5.13`). The host's bound token must include the
`gitlab` type (`15 §Upgrades`, D-519(j)). The manifest carries the GitLab icon (Simple Icons,
`plugins/builtin/ICONS.md`).

## Tests

(`18 §GitLab connector`.) A fake GitLab (recorded fixtures, wiremock) for the to-do list, notes,
discussions, award emoji, uploads, GraphQL resolution and token reads; the conformance suite
(`13 §7`) with the GitLab capabilities; every rendering fixture above; and the lane's one real check
against a throwaway GitLab CE container (D-519(i)), whose results replace the *(verify)* marks here
(the fixtures are then re-recorded from the container where they differ). The owner's first use on
gitlab.cern.ch is the live check.
