# 27 — Jira Data Center Connector

Phase: **6** (P6-PINGS, D-493..D-495, D-519; brief P6-PING-3; C-1180..C-1187, C-1189; SEC-175,
SEC-176, SEC-178). Built-in connector type `jira` of `aurora-connector-host` (`13 §3.1`), Rust,
crate `connectors/jira` on `aurora-connector-sdk`. Implements connector contract v1 (`13`) with the
phase-6 additions (`13 §5.13`).

An agent gets its own Jira account. When a person mentions that account in a comment or a
description, in the projects the agent listens in, or assigns it an issue anywhere, the agent gets a
turn and its answer is posted as a comment on the issue. A later tag in the same issue continues the
same conversation. Every presence is the agent's own account, and its token is the agent's Jira Data
Center app connection (D-494).

**Jira Data Center (and Server) only** (D-495(b)). Jira Cloud differs in sign-in, user ids
(`accountId`, no usernames), e-mail privacy and text format (ADF); it would be a variant of this type
later. The API facts below cite Atlassian's public Data Center docs read on 2026-11-28. **No real
check before release** (D-519(i)): Data Center needs a licence, so P6-PING-3 writes its fixtures from
Atlassian's published Data Center REST docs. Each item still marked *(verify)* is a **documented
risk with a fail-safe**, listed in §Risks below: when the server does not support a call, the
connector reports a clear `presence-report` state and does nothing unsafe. **The owner's first real
use is the live check**; what it finds is recorded here with the date and the server version
(`GET /rest/api/2/serverInfo`).

## Manifest

```json
{
  "package": { "id": "jira", "version": "1.0.0", "contract": 1, "publisher": "aurora" },
  "about": { "name": "Jira Data Center", "icon_png_b64": "…", "setup_guide_md": "…" },
  "capabilities": {
    "threads": false, "edits": true, "buttons": false, "menus": false, "text_input": false,
    "reactions": false, "ephemeral": false, "native_status": false,
    "presence_dedicated": true, "presence_shared": false, "user_tokens": false,
    "email_verified": false, "commands": false, "history": true,
    "open_spaces": true, "dm": false,
    "addressed": ["assigned"],
    "files": { "max_bytes": 10485760, "max_count": 10 }
  },
  "instance_setup": { "fields": [ "public_url", "catchup_window_secs" ] },
  "integration_setup": { "fields": [ "server_url", "poll_seconds", "rotate_days_before",
                                     "token_lifetime_days", "doorbell_secret" ] },
  "presence_setup": { "dedicated": {
      "fields": [ "token", "projects" ],
      "connection": { "app_id": "jira-dc", "method_id": "token",
                      "credential_field": "access_token", "account_metadata": "account" } } },
  "limits": { "message_max_chars": 30000, "writes_per_space_per_minute": 20 },
  "public_callbacks": ["doorbell"],
  "doorbell": { "path": "/jira/doorbell/{integration_id}/{secret}", "secret_in": "path" }
}
```

- **`doorbell`** (`13 §3`, `§5.13`): the optional webhook's path; its address holds the
  `doorbell_secret` the core makes, so the whole address is secret. It is shown once.
- **`threads: false`**: Jira comments are flat. The thread is the issue: `thread_ref = "issue:<id>"`
  (the numeric id, so a moved issue keeps its thread; the key, such as `OPS-123`, is the label; a
  restricted comment's tag has a thread of its own, §Posting). The answer is a new comment that
  starts with `[~<speaker>]` (`13 §4.5`).
- **`reactions: false`**: Data Center has no reactions on comments. The seen-receipt is a "Working…"
  comment edited into the answer (`13 §4.5`), and the 🙊 refusal becomes plain silence.
- **`addressed: ["assigned"]`**: Jira has no review or approver requests; assignment is the only tag
  besides a mention.
- **`dm: false`**: Jira has no direct messages, so no sign-in link is sent and strangers get silence
  (`13 §5.1` steps 4–5). Every other rule (attach by `can_own`, linking, context on every tag,
  `reply_to`) is the one every platform has (D-519(e)).
- `message_max_chars` 30 000: below Jira's default text field limit of 32 767 characters
  (`jira.text.field.character.limit`, which also applies to comments; Atlassian KB "configuring
  advanced settings"). A server with a lower limit answers `400` on a long comment *(verify the error
  shape)*; any `400` on a comment is `invalid` (§Risks).
- `email_verified: false`: Data Center often shows addresses, but linking uses the SSO username,
  which on Data Center is the Jira `name` (`13 §5.9`).

## Integration setup fields

| Field | Type | Notes |
|---|---|---|
| `server_url` | url | "Your Jira server" including its base path, e.g. `https://jira.example.org/jira`; handled as FIX-224 (D-467): every API URL is `<server_url>/rest/…`. Normalized as in `26` and used as `tenant_ref` |
| `poll_seconds` | number, default 30, 15–3600 | how often each presence's projects and assignments are searched |
| `rotate_days_before` | number, default 30, 1–180, `advanced` | as `26` |
| `token_lifetime_days` | number, default 365, 1–3650, `advanced` | the new token's lifetime; Jira's default maximum is 365 days (`atlassian.pats.max.tokens.expiry.days`, confluence.atlassian.com/enterprise/using-personal-access-tokens-1026032365.html) |
| `doorbell_secret` | `generated_secret`, `advanced` | the secret path segment of an optional webhook (below) |

`sso_username_autolink` and `identity_provider` are core-owned (`13 §5.9`). The integration has no
token: `credentials.validate` calls `GET /rest/api/2/serverInfo` without one and returns
`tenant_label` "<host><base path>"; the server's `deploymentType` must be `Server` or `DataCenter`
(a Cloud site is refused: "This is Jira Cloud. Only Jira Data Center is supported for now.").

Presence setup: `token` (the connection, `13 §5.13`) and **`projects`**: the project keys the agent
listens in for mentions, at most 50, chosen in the attach dialog from the projects the token can
browse (`GET /rest/api/2/project`, returned as `choices.projects` by the presence probe, C-1185),
stored in the presence's `setup` and editable later (`PATCH /v1/presences/{id}`, `can_own`).

## The token

- **A personal access token of the agent's own account** (Profile › Personal Access Tokens), sent as
  `Authorization: Bearer <token>`. The account needs *Browse projects*, *Add comments* and *Edit own
  comments* in the projects it works in, and *Browse users* for mentions to resolve
  (support.atlassian.com, "user mentions are not working as expected").
- `credentials.validate` for a presence: `GET /rest/api/2/myself` → `name` (the handle and
  `platform_user_ref`), `key`, `displayName`, `timeZone` (kept for JQL dates, below).
- **Stored once** (D-494): the token is the credential (`access_token`) of the agent's `jira-dc` app
  connection with the `token` connect method on the same registered instance (its
  `https://<host><base_path>` equals `server_url`). The app's probe (`GET /rest/api/2/myself`,
  metadata `account` = `name`) and the connector must read the same `name`.
- **Expiry.** A token may have an expiry, set when it is created; the administrator's maximum
  defaults to 365 days, and tokens that never expire are allowed by default
  (`atlassian.pats.eternal.tokens.enabled`, same Atlassian page). The expiry is read from
  `GET /rest/pat/latest/tokens` (the list of the account's tokens, matched by the id the connector
  learns at creation, or by the one token in use) *(verify that a token may list its own account's
  tokens and the expiry field's name, e.g. `expiringAt`)*. When none can be read the connector reports
  `token: { expires_at: null, renewal: "manual", reason: "not_supported" }` and relies on
  `credential_dead`.

## Rotation (D-494, C-1186)

Jira Data Center manages personal access tokens with `/rest/pat/latest/tokens`: `POST` creates one
(`{ "name", "expirationDuration": <days> }`) and answers with the new token. Atlassian's page says the
REST calls accept basic authentication or a personal access token; **whether a token may create its
own successor and delete a token by id is the open point** *(verify)*. Where it may, rotation has no
lost-token window, because the old token stays valid until the new one is stored:

1. **Create.** When the expiry is fewer than `rotate_days_before` days away, the connector calls
   `POST /rest/pat/latest/tokens { "name": "aurora-<presence id>-<yyyymmdd>", "expirationDuration":
   <token_lifetime_days> }` with the current token. The answer carries the new token and its id.
2. **Write back.** `POST /v1/connector/credentials`, target `{ connection_id }`, compare-and-set on
   the connection's `credentials_version`, with the new `expires_at`.
3. **Delete the old token**, only after the write-back was stored: `DELETE /rest/pat/latest/tokens/<old
   id>`, called with the new token *(verify)*. On a compare-and-set conflict the connector deletes the
   **new** token instead and takes the stored one from its next config.

A token that never expires is not rotated (`reason: "no_expiry"`). When the server refuses
token-authenticated creation (`401`/`403` on step 1), nothing changes on the platform and the
connector reports `renewal: "manual"`, `reason: "refused"`; the expiry warning (`13 §5.13`) is the
fallback, and the account's row says a person renews the token.

## Receiving

Jira has no to-do list like GitLab's. The connector finds tags itself, per presence. Jira Data
Center has no JQL function for "mentions me" (Atlassian's JQL function reference has none), and a
text search for the mention markup is unreliable, so mentions are read from the presence's projects.

**JQL dates.** `updated >= "yyyy/MM/dd HH:mm"` is read in the searching account's time zone with
minute precision, so the connector formats its cursor in the account's `timeZone` and subtracts a
two-minute margin; the core's duplicate check makes the overlap harmless.

**Event ids carry the integration.** The core removes duplicate events per `(connector, event_id)`,
one managed connector serves several Jira servers, and issue, comment and changelog ids are numbered
per server. So every `event_id` below, `presence.removed` included, has the integration id after its
first part: `comment:<integration id>:<id>`, `comment:<integration id>:<id>:<updated epoch>`,
`desc:<integration id>:<issue id>:<changelog id>`,
`assign:<integration id>:<issue id>:<changelog id>` (as GitLab's, `26`).

**Mentions: the presence's projects.** Every `poll_seconds`:

```
POST /rest/api/2/search
{ "jql": "project in (<keys>) AND updated >= \"<cursor − 2 min>\" ORDER BY updated ASC",
  "fields": ["summary", "assignee", "updated", "description", "reporter"], "maxResults": 50 }
```

- For each issue, the comments newer than the issue's comment cursor:
  `GET /rest/api/2/issue/<id>/comment?orderBy=created&startAt=…`.
- A comment is a tag when its body mentions the account: `[~<name>]` with the account's own `name`,
  case-insensitive (also `[~accountid:…]` is never produced on Data Center). Group mentions do not
  exist on Jira; a user picker that adds many users is many single mentions, of which only the
  account's own counts.
- An **edited** comment (`updated` after its `created`) that now mentions the account and did not
  before is a tag too: `event_id = "comment:<integration id>:<id>:<updated epoch>"`.
- A description edited to add the mention is found in the issue's changelog
  (`expand=changelog`, the `description` item whose `toString` holds the mention and whose
  `fromString` did not): `event_id = "desc:<integration id>:<issue id>:<changelog id>"`,
  `message_ref` = the item.
- A new comment is `message.posted` with `bot_mentioned: true`,
  `event_id = "comment:<integration id>:<id>"`,
  `message_ref = "comment:<issue id>:<comment id>"`, `space` the project (`ref` its id, `label` its key,
  `kind` `private`: Jira project permissions are not public by default, and the connector does not
  read permission schemes), `author` from the comment's `author` (`name`, `displayName`).
- Comments the account wrote itself are dropped before sending (and the core's echo guard ignores
  them anyway).

**Assignments: anywhere.** This one does not need the project list:

```
jql = assignee = currentUser() AND updated >= "<cursor − 2 min>"     (expand=changelog)
```

An `assignee` changelog item whose `to` is the account, made by a person (the history's `author`),
becomes `item.addressed` `assigned` with
`event_id = "assign:<integration id>:<issue id>:<changelog id>"`; a change made by the account
itself is ignored.

**Cursors and catch-up** (D-519(c)). The search cursor and the per-issue comment cursors live in
memory. When the connector opens an integration (start or takeover) every cursor starts at
`now − catchup_window_secs` (default 600 s, at most 86 400). A tag older than the window, made while
every replica was down for longer, is missed (`17` residual).

**Not before the attach** (C-1180). No event is sent for a tag made before the presence's
`attached_at` (the config's `Presence`: its creation, or last re-attach), less a minute for the
server's clock; without it (an older core), none older than 7 days. This also bounds the catch-up of
a newly attached account (as GitLab, `26`).

**Budget** (D-519(d)). Per presence per interval: one search per side (projects, assignments), plus
one comment read per updated issue. At most 60 requests per presence per minute; past it the
interval doubles (at most 300 s), the connector reports `poll: { state: "slowed" }`, and the presence
shows `needs_attention` (`poll_slowed`) until a cycle fits again. The 50-project cap bounds it.

**Doorbell (optional, needs a Jira administrator).** A webhook (Administration › System › WebHooks)
on *comment created*, *comment updated* and *issue updated*, optionally filtered by JQL to the
presences' projects, with the URL `<public_url>/jira/doorbell/<integration id>/<doorbell_secret>`. The
secret travels in the path because Data Center's webhook form has no custom header (Atlassian's
"Managing webhooks" page documents a signature, `X-Hub-Signature: sha256=…`, only for webhooks
created through the REST API with a secret, from a version it does not name *(verify)*). The connector
compares the segment in constant time and polls the presences of that integration at once, at most
once per 5 s each. The body is never read.

## History (`history.read`)

- Without `after`: the issue's description first (as the item's own message, author = the
  reporter), then its comments, oldest first; with `after`, only the comments after that one. At most
  20 (the newest 20, oldest first).
- **Restricted comments** are returned only in the conversation of their own visibility (§Posting,
  one conversation per visibility): `history.read` of `issue:<id>` leaves out every comment that has a
  `visibility`; of `issue:<id>#visibility:…` it returns the unrestricted comments and those whose
  `visibility` is exactly the thread's, and those only when the tag (`before`) is itself such a
  comment. And in either case only what the account may see (Jira decides).

## Posting

| Op | Jira API |
|---|---|
| `message.post` (answer) | `POST /rest/api/2/issue/<id>/comment { body, visibility? }`, the body starting with `[~<speaker>]`; when a "Working…" placeholder exists for the turn, `PUT /rest/api/2/issue/<id>/comment/<placeholder id>` instead (the first part of the answer; further parts are new comments) |
| `message.update` / `message.delete` | `PUT …/comment/<id>` / `DELETE …/comment/<id>` |
| `reaction.add` / `reaction.remove` | `unsupported` (the core never sends them: no `reactions`) |
| `file.fetch` | the attachment's `content` URL with the token (size-capped) |
| `user.lookup` | `GET /rest/api/2/user?username=` or `GET /rest/api/2/user/search?username=` |
| `history.read` | above |
| `presence.deprovision` | nothing on Jira: `ok` |
| `presence.provision`, `spaces.list`, `space.members`, `status.*`, `user_token.verify` | `unsupported` |

- **What the core sends** (C-1181, as built; this lane relies on it). The "Working…" placeholder is a
  `message.post` with the same `reply_to` (and `mention_speaker`) as the answer to come, so the connector
  takes the placeholder's visibility from that comment. The answer's first part, or the failure line, then
  arrives as a `message.update` of the placeholder, with no `reply_to`: the connector **keeps the
  visibility the placeholder was created with** when it edits it (a `PUT` sends the stored `visibility`
  again, read from the comment if it does not hold it). When that edit fails (the placeholder was deleted),
  the core posts the same content anew with the same `reply_to`: the connector reads the visibility from that
  comment again, and when the comment is gone it answers `invalid` and posts nothing.
- **One conversation per visibility** (as GitLab's internal notes, `26 §History`; P6-PING-3). The core
  keeps one conversation per `thread_ref`, so restricted context and the agent's restricted answer
  must never share one with a public tag:
  - a tag in a comment with a `visibility` has
    `thread_ref = "issue:<id>#visibility:<type>:<value>"` (`type` is `group` or `role`; `value`
    percent-encoded, every byte outside `A–Z a–z 0–9 - . _ ~`). Each group or role has its own
    conversation. Unrestricted comments, description tags and `item.addressed` stay on `issue:<id>`;
  - **every comment posted into such a thread carries exactly that `visibility`**, with or without a
    `reply_to`: answers, further parts, the "Working…" placeholder, failure lines and cards. When
    the `reply_to` comment's visibility is not the thread's (it was changed, or it is another
    comment), the post is `invalid` and nothing is posted;
  - a thread reference whose marker cannot be read back exactly is `invalid`, never treated as the
    public thread.
- **Restricted comments** (D-495(e)). When the tagging comment has a `visibility` (a group or a project
  role), the placeholder and the answer copy it **verbatim** (`{ "type", "value" }`), so an answer never
  shows more people than the question did. The REST docs show `type: "role"`; `type: "group"` is not
  confirmed on Data Center *(verify)*. A copied visibility the server refuses is `forbidden` and the
  answer is **not** posted unrestricted: the failure line (itself restricted the same way, or, when
  that also fails, nothing) says the answer is on the dashboard. Otherwise the answer has no
  restriction. An `item.addressed` or description tag has none.
- Failure line, approval cards and the frozen line are comments under the shared-space rules: an
  approval card gives no details and has no buttons (D-192). No narration cards (D-495(d)).
- `maybe_sent`: on a re-claim the connector reads the issue's last 50 comments and treats the post as
  sent when one written by the account has exactly the body it would write (no marker is needed in
  the text). Where comment properties work (`PUT …/comment/<cid>/properties/aurora-op`, *(verify)*) it
  also writes the op marker there and prefers it; when that call fails it is skipped silently.

Error mapping: `401` → `credential_dead`; `403` → `forbidden`; `404` → `not_found`; `429` and `503`
with `Retry-After` → `rate_limited`; `413` → `too_large`; any other `400` → `invalid`; other `5xx` and
timeouts → `unavailable`.

## Rendering (`13 §4.6`, connector duty; SEC-178)

Jira Data Center stores comments as **wiki markup**, not Markdown. The connector converts the neutral
Markdown into it in Rust, using the same test vectors as the Jira app's `md2jira` helper (FIX-228),
so both write Jira text the same way. The conversion table (one row per construct of `13 §4.3`) is
written by P6-PING-3 with its fixtures; nothing is dropped (tables become `||h||` / `|c|` rows, task
lists `(/)` / `(x)`… as the vectors say). What the connector must also guarantee:

1. **Mentions.** An agent's `@name` becomes `[~name]` only for the speaker, a person mentioned in the
   issue's thread, or a user `user.lookup` finds; anything else stays plain text (a stray `[~x]` the
   agent typed is escaped `\[~x]`).
2. **No macros.** Every `{` that could open a macro in agent text is escaped (`\{`): `{html}` (off by
   default, but a server may enable it; support.atlassian.com, "enable HTML tag usage"), `{include}`,
   `{jira}`, `{panel:…}`, `{color:…}`, `{anchor}` and any `{name…}`. Only the connector's own
   `{code}` / `{noformat}` for fenced code are written, with their content escaped so it cannot close
   the macro early (`{code}` inside code becomes `\{code}`).
3. **Mentions the agent reads** (D-460): `[~name]` in incoming text becomes `@name` with the display
   name as `label`. Issue keys (`OPS-123`) stay as text.
4. **Links**: `[label|url]` under D-227's link rules and D-270; no images from outside the server
   (`!url!` is never written for an external URL; the core's rule 1 already turned images into links).
   The connector re-checks its output and posts escaped plain text if a macro opener, an image or a
   link outside `http`/`https`/`mailto` remains (`13 §4.3`).

## Public callbacks (connector-owned)

- `POST /jira/doorbell/<integration id>/<secret>`: above; never an event.

## Managed (dashboard)

`jira` is a built-in connector type of `aurora-connector-host`, added by an instance administrator;
the host's bound token must include it (`15 §Upgrades`, D-519(j)). The integration and attach flows
are those of `26` (`14 §14`), plus the project picker.

## Tests

(`18 §Jira connector`.) A fake Jira Data Center (recorded fixtures) for search with changelog,
comments with and without visibility, `myself`, `serverInfo`, the token list and creation; the
conformance suite with the Jira capabilities; the wiki-markup conversion against the shared vectors
and every macro-escaping fixture; and one fixture per risk below proving its fail-safe. The fixtures
are written from Atlassian's published Data Center REST docs, not recorded from a server (D-519(i));
the owner's first real use is the live check, and what it finds replaces the *(verify)* marks.

## Risks (no real check before release, D-519(i))

Each unconfirmed behaviour, and what the connector does when the server does not behave as the docs
suggest. None of them can post more than the question allowed, write an unrestricted answer, or
leave the agent's token anywhere new.

| Unconfirmed | Fail-safe |
|---|---|
| The token can list its own account's tokens, and the expiry field's name | no readable expiry → `presence-report { token: { expires_at: null, renewal: "manual", reason: "not_supported" } }`; the account row says a person renews the token; `credential_dead` after a real expiry |
| The token can create its successor | any `401`/`403`/`404`/`405` on create → `renewal: "manual"`, `reason: "refused"`; nothing changed on Jira; never retried until a person replaces the token |
| The token can delete a token by id | the new token is already stored; a refused delete leaves the old one valid until its own expiry; the connector retries the delete once a day, and after three failures reports `renewal: "manual"`, `reason: "failed"` and stops rotating, so tokens never pile up; the row says "An old token could not be removed in Jira" |
| `visibility` with `type: "group"` | a refused visibility is `forbidden`: nothing is posted unrestricted, and the failure line is posted with the same visibility or not at all |
| The text-limit error's shape | any `400` on a comment is `invalid` (the op fails, the failure line follows); the connector never retries it with less restriction or as plain text |
| Comment properties | the body-equality check above is enough for `maybe_sent` |
| Webhook signing | not used: the doorbell's secret is in its path |
| `[~name]` resolution | an unresolved mention renders as plain text in Jira; nobody is notified who was not named |
