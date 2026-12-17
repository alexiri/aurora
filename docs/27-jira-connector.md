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
later. The API facts below come from Atlassian's published Data Center docs (the REST reference for
9.17, docs.atlassian.com/software/jira/docs/api/REST/9.17.0/, and "Using Personal Access Tokens",
confluence.atlassian.com/enterprise/using-personal-access-tokens-1026032365.html) and from one **real
check** against a throwaway **Jira Software Data Center 10.3.28** on 2026-11-28/29 (§The real check;
D-519(i)). What another server (an older or newer one, other settings, other apps) may not share
keeps a **fail-safe**, listed in §Risks: when a call is not supported, the connector reports a clear
`presence-report` state and does nothing unsafe. **The owner's first real use is the live check** of
the owner's server; what it finds is recorded here with the date and the server version
(`GET /rest/api/2/serverInfo`).

## Manifest

```json
{
  "package": { "id": "jira", "version": "<the build's>", "contract": 1, "publisher": "aurora" },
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
  // presence fields: only form-field keys. The core reads the non-secret ones strictly, so one
  // extra key (such as "help") would lose all of them and "projects" could not be set.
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
  comment edited into the answer (`13 §4.5`), and the 🙊 refusal becomes plain silence. (FIX-381, D-601,
  C-1282) When the issue is assigned to the agent's account and has not started, the receipt is instead the
  issue moving to In Progress, with no comment (§Posting *The receipt as a status change*); on any other issue,
  or when it cannot be moved, it is the "Working…" comment as above.
- **`addressed: ["assigned"]`**: Jira has no review or approver requests; assignment is the only tag
  besides a mention.
- **`dm: false`**: Jira has no direct messages, so no sign-in link is sent and strangers get silence
  (`13 §5.1` steps 4–5). Every other rule (attach by `can_own`, linking, context on every tag,
  `reply_to`) is the one every platform has (D-519(e)).
- `message_max_chars` 30 000: below Jira's default text field limit of 32 767 characters
  (`jira.text.field.character.limit`, which also applies to comments; Atlassian KB "configuring
  advanced settings"). A longer comment answers `400 {"errors":{"comment":"The entered text is too
  long. It exceeds the allowed limit of 32767 characters."}}` (10.3.28); any `400` on a comment
  that does not name the restriction is `invalid` (§Risks).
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
(a Cloud site is refused: "This is Jira Cloud. Only Jira Data Center is supported for now.";
10.3.28 says `Server`). A private server may answer a stranger `401` there (10.3.28 in private
mode does): that is accepted, and the same check runs with the agent's token at every presence
validation.

Presence setup: `token` (the connection, `13 §5.13`) and **`projects`**: the project keys the agent
listens in for mentions, at most 50, chosen in the attach dialog from the projects the token can
browse (returned as `choices.projects` by the presence probe, C-1185), stored in the presence's
`setup` and editable later (`PATCH /v1/presences/{id}`, `can_own`). The 50 is the number **listened
in** (mentions are searched per project list on every poll), not the number offered.

### The projects offered (FIX-321)

- **One call, the whole list.** `GET /rest/api/2/project` with the presence's own token. On 10.3.28 it
  answers **every** project that account can browse in one reply and does not page: with 600 projects,
  `startAt` and `maxResults` change nothing; an account kept out of 3 of them got 597; a caller
  without a token got `[]`. Data Center 10.3.28 has no `/rest/api/2/project/search` (that is Cloud's;
  here `404 No project could be found with key 'search'.`).
- **Every key is offered**, sorted by key, up to a safety ceiling of **5 000**
  (`MAX_PROJECT_CHOICES`). A key that is not letters, digits and `_` is dropped (it would go into
  JQL). A name is cut at 100 characters so that a full list fits in one operation result.
- **Never a quiet cut.** Past the ceiling the probe answers the first 5 000 and
  `choices_truncated: { "projects": true }` (C-710).
- **Search.** `choices_query: { "projects": "<text>" }` in the probe (C-1185) keeps the projects whose
  key or name contains the text (any case, surrounding blanks ignored), from the same full list, with
  the same ceiling and flag. The connector does **not** use `GET /rest/api/2/projects/picker?query=`:
  on 10.3.28 it answers at most 100 matches (`maxResults=1000` gives 100 of 598) and matches only the
  start of a word (`Oper` finds "Alpha Network Operations"; `twork` and the middle of a key find
  nothing).
- **Not checked:** another Jira version, and the time the list takes with many thousands of projects
  (600 took 0.25 to 0.6 s, 341 kB). The core waits 10 s for a probe; a slower list answers
  `connector_unavailable`.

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
  `GET /rest/pat/latest/tokens`, which a token may call for its own account (10.3.28): a list of
  `{ id, name, createdAt, expiringAt }`. **A token that never expires has
  `expiringAt: "9999-12-31T00:00:00.000+00:00"`**, not `null` (10.3.28); the year 9999 (or `null`)
  is "never". **The list does not say which token is asking** (no flag, no last-use time), so the
  connector takes the one whose id it learned when it created it, else the account's only unexpired
  token. With several and none known, or no `expiringAt`, nothing is readable: the connector reports
  `token: { expires_at: null, renewal: "manual", reason: "not_supported" }` and relies on
  `credential_dead`. The setup guide therefore asks for **one token only** on the agent's account.

## Rotation (D-494, C-1186)

Jira Data Center manages personal access tokens with `/rest/pat/latest/tokens`: `POST` creates one
(`{ "name", "expirationDuration": <days> }`) and answers with the new token. On 10.3.28 a token
creates its own successor (`201 { id, name, createdAt, expiringAt, rawToken }`), lists the account's
tokens and deletes any of them by id, itself included (`204`, also for an id that does not exist).
Rotation has no lost-token window, because the old token stays valid until the new one is stored:

0. **Check.** The account's `name` (`GET /rest/api/2/myself`) must still be the presence's: a renamed
   account is not rotated (`manual`/`failed`).
1. **Create.** When the expiry is fewer than `rotate_days_before` days away, the connector calls
   `POST /rest/pat/latest/tokens { "name": "aurora-<first 12 hex of the presence id>-<yyyymmdd>",
   "expirationDuration": <token_lifetime_days> }` with the current token. **Token names are at most
   40 characters** (`atlassian.pats.token.name.length`; a 41-character name answers `400`), so the
   whole presence id does not fit. A lifetime above the server's maximum answers `400
   {"error":"Token expiry length cannot exceed 365 days"}`; the create is asked once more with that
   maximum.
2. **Write back.** `POST /v1/connector/credentials`, target `{ connection_id }`, compare-and-set on
   the connection's `credentials_version`, with the new `expires_at`. The new token is kept in the
   host process until the core answers, across lost leases; the old one stays in use. After a `409`
   the connector waits at most 10 minutes for its configuration to show which token was stored;
   if it never does, it deletes neither (the new one may be the stored one), reports `manual`/
   `failed` with the old token's `expires_at`, and creates nothing until the stored version moves.
3. **Delete the old token**, only after the write-back answered `200`: `DELETE
   /rest/pat/latest/tokens/<old id>`, with the new token. On `409 stale_version` the connector
   deletes the **new** token instead and takes the stored one from its next config. On `422
   presence_account_mismatch` it deletes the **new** token, keeps the old one and reports
   `renewal: "manual"`, `reason: "failed"` with the old token's `expires_at`. Any other refusal or
   failure of the write-back (`503 credential_check_failed` among them) is retried; the old token
   works meanwhile.

A poll or operation that began with the old token and gets `401` because step 3 deleted it is no
dead token: it goes on with the new one (an operation once more, a post first looking for what it
may have made, §Posting; the poll at once), so the core never hears `credential_dead` for it.

A token that never expires is not rotated (`reason: "no_expiry"`). When the server refuses
token-authenticated creation (any `400`–`428` but `408`, the lifetime case and `429`; an account
that already has its 10 tokens answers `403`), nothing changes on the platform, the connector
reports `renewal: "manual"`, `reason: "refused"` and **creates nothing until a person stores another
token**; the expiry warning (`13 §5.13`) is the fallback. A success that cannot be read is not
repeated either (`manual`/`failed`; a token it named is deleted), and after three creates with no
answer at all (`5xx`, timeouts) rotation stops the same way, so tokens never pile up. What the
connector knows about each connection's token (its id, a block, deletes still owed) is kept for the
whole host process, so a lost lease repeats nothing.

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
GET /rest/api/2/search
  jql=project in ("<keys>") AND updated >= "<cursor − 2 min>" ORDER BY updated ASC
  fields=summary,assignee,updated,created,creator,reporter,description,project,issuetype,status,attachment
  expand=changelog   maxResults=50
```

(`GET`, whose `expand` the reference documents; the `POST` body schema has none.) A project the
account cannot browse fails the **whole** query (`400 "The value 'X' does not exist for the field
'project'."`, 10.3.28): the connector then reads `GET /rest/api/2/project` and searches the keys it
can browse. Only keys of letters, digits and `_` are ever written into a query.

- For each issue, its newest 100 comments:
  `GET /rest/api/2/issue/<id>/comment?orderBy=-created&maxResults=100` (an edit to an older comment of
  a longer issue is missed). An issue whose `updated` is unchanged since a read that came at least 2 s
  after it by Jira's own clock (`Date`) is not read again: search results give `updated` **to the
  second** (10.3.28).
- A comment is a tag when it mentions the account **as Jira would notify it**: `[~<name>]` or
  `[words|~<name>]` with the account's own `name`, case-insensitive, outside `{code}` and
  `{noformat}` blocks and not escaped (`\[~name]`); in monospace, tables, quotes and colour it
  counts (as Jira renders it, 10.3.28). Nothing after a block that never ends is read. Group
  mentions do not exist on Jira; a user picker that adds many users is many single mentions, of
  which only the account's own counts.
- **The speaker is whoever wrote the words** (SEC-178): people with *Edit all comments* (project
  administrators by default) can rewrite anyone's comment, so when `updated` differs from
  `created`, or `updateAuthor` is not the `author`, the event's `author` is `updateAuthor`, never
  the original writer (whose identity and approvals the turn would otherwise carry). With no
  `updateAuthor` such a tag is dropped; an edit by the account itself wakes nobody. History
  entries name the same writer (`unknown` when Jira names none).
- An **edited** comment (`updated` after its `created`) that now mentions the account and did not
  before is a tag too: `event_id = "comment:<integration id>:<id>:<updated epoch>"`. What each
  comment said is remembered in memory; for an older comment this process never read, the edit is
  delivered unless the account already answered that comment's author after it, to the same
  readers.
- A description edited to add the mention is found in the issue's changelog
  (`expand=changelog`, the `description` item whose `toString` holds the mention and whose
  `fromString` did not): `event_id = "desc:<integration id>:<issue id>:<changelog id>"`,
  `message_ref` = the item.
- **A new issue has no changelog** (Orchestrator, P6-PING-3), so for an issue **created** after the
  cursor and after `attached_at`: a mention in the description it was created with (the oldest
  description edit's `fromString`, else the current description) is `message.posted`,
  `event_id = "desc:<integration id>:<issue id>:created"`, `message_ref = "issue:<id>"`; the author is
  `fields.creator` (never the reporter, which anyone may edit), and with no creator, or the account
  as creator, nothing.
- A new comment is `message.posted` with `bot_mentioned: true`,
  `event_id = "comment:<integration id>:<id>"`,
  `message_ref = "comment:<issue id>:<comment id>"` (with `#visibility:…` when the comment is
  restricted, §Posting), `space` the project (`ref` its id, `label` its key, `kind` `private`:
  Jira project permissions are not public by default, and the connector does not read permission
  schemes), `author` from the comment's `author` (`name`, `displayName`).
- A tag in a comment restricted in a way the connector cannot keep an answer to (a type other than
  `group` or `role`, an empty or over-long value) is never delivered.
- An issue's **security level** needs nothing more: everything the agent posts is a comment of that
  issue, which only those who see the issue see, and its history is that issue's own.
- Files: the attachments a tag's text shows (`[^name]`, `!name!`) go with the event as
  `attachment:<id>` (at most 10).
- Comments the account wrote itself are dropped before sending (and the core's echo guard ignores
  them anyway).

**Assignments: anywhere.** This one does not need the project list:

```
jql = assignee = currentUser() AND updated >= "<cursor − 2 min>" ORDER BY updated ASC   (expand=changelog)
```

An `assignee` changelog item whose `to` is the account's **user key** (`myself.key`, such as
`JIRAUSER10100`; 10.3.28 writes keys there, not names), made by a person (the history's `author`),
becomes `item.addressed` `assigned` with
`event_id = "assign:<integration id>:<issue id>:<changelog id>"`; a change made by the account
itself is ignored. An issue created already assigned to the account, with no assignee change in its
changelog, is `assign:<integration id>:<issue id>:created`, the actor `fields.creator` (nothing
without one, or when the account created it), under the same rules as a new description.

**Cursors and catch-up** (D-519(c)). A side's cursor moves forward only when the core has decided
every event found; when the budget runs out first it stops at the last issue done. The cursors, what
each comment said and the events already decided live in memory. When the connector opens an integration (start or takeover) every cursor starts at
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
A poll that fails otherwise (`5xx`, unreachable) is tried again after the interval, doubling with
every failure in a row up to 300 s; no ring shortens that wait.

**Doorbell (optional, needs a Jira administrator).** A webhook (Administration › System › WebHooks)
on *comment created*, *comment updated* and *issue updated*, optionally filtered by JQL to the
presences' projects, with the URL `<public_url>/jira/doorbell/<integration id>/<doorbell_secret>`
(on 10.3.28 the REST route is `/rest/jira-webhook/1.0/webhooks`; one registered there rang the
doorbell in the real check). The secret travels in the path because Data Center's webhook form has
no custom header (Atlassian's "Managing webhooks" page documents a signature, `X-Hub-Signature:
sha256=…`, only for webhooks created through the REST API with a secret; the connector does not use
it). The connector compares the segment in constant time and polls the presences of that
integration at once, at most once per 5 s each. A ring never shortens a wait Jira's rate limit or
the budget asked for. The body is never read.

## Where a tag was made (`location`, FIX-322, D-544, C-1235)

Every `message.posted` and `item.addressed` carries a `location` (`13 §4.1`), from the search
answer that found the tag (both searches ask for `issuetype` and `status`; no other request):
`url` the comment's address
(`<server>/browse/<KEY>?focusedCommentId=<id>&page=com.atlassian.jira.plugin.system.issuetabpanels:comment-tabpanel#comment-<id>`),
else the issue's page; `container` the project's key and name; `item` with `kind: "issue"`,
`label` the issue key, `title`, `type_name` (the issue type), `state` (the status name) and the
issue's page; `ids` under the names the Jira tools take: `issueIdOrKey`, `projectIdOrKey` and, for
a comment, `comment_id`; for a restricted comment `audience: "restricted to <group|role> <name>"`.
Jira DC's comments are flat: no discussion and no reply. A restricted comment's location, like its
text, belongs to its own conversation.

## History (`history.read`)

- Without `after`: the issue first, as the item's own message: `<KEY>: <summary>`, a blank
  line and the description, or the first line alone when there is no description (FIX-322); then
  its comments, oldest first; with `after`, only the comments after that one. At most
  20 (the newest 20, oldest first).
- **The description's author** (SEC-178): anyone who may edit the issue may rewrite it, so it
  is read with `expand=changelog` (the same request) and attributed by its `description`
  entries. None: the **creator** (never the reporter, which anyone who may edit the issue can
  set). The last one by somebody else: that editor. `unknown` when that editor is not named,
  when the creator edited after somebody else did (whose words may still be in it), when the
  changelog is missing or answers fewer entries than its `total`, or without a creator.
- **Restricted comments** are returned only in the conversation of their own visibility (§Posting,
  one conversation per visibility): `history.read` of `issue:<id>` leaves out every comment that has a
  `visibility`; of `issue:<id>#visibility:…` it returns the unrestricted comments and those whose
  `visibility` is exactly the thread's, and those only when the tag (`before`) is itself such a
  comment. And in either case only what the account may see (Jira decides).

## Posting

| Op | Jira API |
|---|---|
| `message.post` (answer) | `POST /rest/api/2/issue/<id>/comment { body, visibility? }`, the body starting with `[~<speaker>]` on a line of its own (when the core sends `mention_speaker`); when a "Working…" placeholder exists for the turn, `PUT /rest/api/2/issue/<id>/comment/<placeholder id>` instead (the first part of the answer; further parts are new comments). The issue must be in the `space_ref` project |
| `message.post` with `receipt: true` (the "Working…" placeholder, C-1282) | when the issue is assigned to the agent's account and has not started: `GET /rest/api/2/issue/<id>?fields=assignee,status`, `GET /rest/api/2/issue/<id>/transitions?expand=transitions.fields`, `POST /rest/api/2/issue/<id>/transitions { "transition": { "id": "<id Jira offered>" } }` and the answer `{ message_ref: "", thread_ref, shown_as: "status" }`; on a retry first `GET /rest/api/2/issue/<id>?fields=status&expand=changelog`. Otherwise, and on any failure, the comment above |
| `message.update` / `message.delete` | `PUT …/comment/<id>` / `DELETE …/comment/<id>`, only on the agent's own comments; an edit keeps the comment's opening `[~name]` line |
| `reaction.add` / `reaction.remove` | `unsupported` (the core never sends them: no `reactions`) |
| `file.fetch` | `GET /rest/api/2/attachment/<id>`, then its `content` URL **path** on the configured server (never another host) with the token (size-capped) |
| files of an answer | not attached: a Jira attachment is shown to everyone who sees the issue, restricted answers included, so the comment says the file is not attached and to open the conversation in Aurora |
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
- **The receipt as a status change** (FIX-381, D-601, C-1282, SEC-209). The core marks the placeholder
  post `receipt: true` (no other post). The connector first checks the issue is in the `space_ref` project,
  then, with the presence's own token: reads the issue's assignee and status; it goes on only when the
  assignee is this account (by key, as elsewhere) and the status category is `new` (an issue already under
  way, or done, is never touched, and a done issue is never reopened). From the transitions Jira offers it
  keeps those whose target status category is `indeterminate` and whose screen has no field that is
  `required` without a default (a screen that asks for something is not the agent's to fill); it takes the
  one whose target is named "In Progress" (case-insensitive), else the one named "Start Progress", else the
  first. The request body is exactly `{"transition":{"id":"<id>"}}`: nothing from the message, the person or
  the thread. `204` is the answer `shown_as: "status"` with an empty `message_ref`; **any** other outcome (an
  error status, a timeout, an unreadable answer, no usable step) posts the "Working…" comment as before,
  with the thread's visibility. A restricted thread moves the same way: a status change is seen by everyone
  who sees the issue, the answer stays restricted. On a retry (`maybe_sent`) the connector first reads the
  issue's changelog: when the latest status change is this account's and the issue is under way, it answers
  `shown_as: "status"` without a second move. The core then has no placeholder to edit or delete: the
  answer is a new comment. The move counts as one write of the space's `writes_per_space_per_minute`. One
  `info` line per receipt names the outcome (`moved`, `not_assigned`, `already_started`, `done`,
  `no_transition`, `needs_fields`, `refused <status>`), never the issue's text. At the end of the turn the
  status is left as it is. Moving an issue runs whatever its workflow attaches to the step (§Risks).
  **For administrators:** this move is made by the platform, not by the agent's tools, so the agent's
  tool grants and approvals for issue transitions do not apply to it: an administrator who denies the agent
  transitions still sees it move issues assigned to it from not started to In Progress when it begins work.
  Only Jira itself (the account's permission to transition, the workflow) can stop it, and then the
  "Working…" comment is posted instead. Round 2 (SEC-209): a retried receipt first looks for the comment an
  earlier try made (by its mark) and never also moves the issue; a move whose answer was lost is checked in
  the issue's history (a status change by this account made since the operation began) and, when that cannot
  be told, the operation is tried again instead of commenting; any `2xx` counts as the move; accounts are
  compared by key when both sides have one.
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
    public thread;
  - a restricted comment's **`message_ref` carries its visibility too**
    (`comment:<issue>:<comment>#visibility:<type>:<value>`), in events, history and post results. The
    core hands the placeholder's reference back in the edit, so the connector knows what the comment
    must be restricted to even after a restart: a comment whose restriction is not the reference's
    (an administrator changed it) takes no edit (`forbidden`).
- **Restricted comments** (D-495(e)). When the tagging comment has a `visibility` (a group or a project
  role), the placeholder and the answer copy it **verbatim** (`{ "type", "value" }`), so an answer never
  shows more people than the question did. Both types are in the documented comment schema. On
  10.3.28 **group restrictions are off by default** (`400 {"errors":{"commentLevel":"Group level
  visibility has been disabled."}}`); a role the account is not in or that does not exist is also a
  `400` naming `commentLevel`. Such a refusal of a restricted comment is `forbidden`, and the
  answer is **not** posted unrestricted: the failure line (itself restricted the same way, or, when
  that also fails, nothing) says the answer is on the dashboard. **An edit without `visibility`
  keeps the restriction, but `"visibility": null` removes it** (10.3.28), so the key is left out
  unless there is a restriction, and an edit of a restricted comment sends it. After every post
  and edit **the comment Jira returned must be restricted exactly as asked, or it is deleted** and
  the operation is `forbidden`. A delete that fails is tried again at once with the account's
  current token (a rotation may just have deleted the one in hand), then queued for the whole host
  and retried (1 s, doubling to a minute) until the comment is gone; a host restart forgets the
  queue (logged as an error each time it fails). Otherwise the answer has no restriction. An `item.addressed` or
  description tag has none.
- Failure line, approval cards and the frozen line are comments under the shared-space rules: an
  approval card gives no details and has no buttons (D-192). No narration cards (D-495(d)).
- `maybe_sent`: on a re-claim the connector reads the issue's last 50 comments
  (`orderBy=-created&expand=properties`). A comment of the account whose `aurora-op` property names
  this operation is the post; else one of the account with exactly the body it would write, no
  other operation's mark and **exactly the post's restriction** (the same words in the other
  conversation are never taken, so never deleted). A marked copy stored open is deleted, by the
  restriction check above. The mark is written after each post, before that check (`PUT /rest/api/2/comment/<id>/properties/aurora-op`:
  10.3.28 serves comment properties at `/rest/api/2/comment/…`, not under the issue); when that call
  fails it is skipped silently.

Error mapping: `401` → `credential_dead`; `403` → `forbidden`; `404` → `not_found`; `429`, and `503`
with `Retry-After`, → `rate_limited`; `413` → `too_large`; a `400` on a restricted comment that
names `commentLevel` → `forbidden`; any other `400` → `invalid`; other `5xx` and timeouts →
`unavailable`. A paused presence (served without credentials) and an operation naming no presence
run nothing.

## Rendering (`13 §4.6`, connector duty; SEC-178)

Jira Data Center stores comments as **wiki markup**, not Markdown. The connector parses the neutral
Markdown (CommonMark with GFM tables and strikethrough) and writes it again as wiki markup, so the
only markup in a comment is what the connector writes. The text rules are the Jira app's `md2jira`
helper's (FIX-228), and both pass the shared vectors in `tests/fixtures/md2jira/vectors.json`.

| Construct (`13 §4.3`) | Written as |
|---|---|
| heading | `h1.` … `h6.` |
| bold, italic, strikethrough | `*b*`, `_i_`, `-s-` |
| inline code | `{{code}}`, with `{ } [ ] ~` and `!` escaped (and `\|` in a table) |
| fenced code | `{code:<language>}` for a language Jira knows, else `{noformat}`; indented code `{noformat}` |
| lists, nested, mixed | `*` / `#` markers per level |
| task list items | their text, `[x]` escaped |
| tables | `\|\|head\|\|` and `\|cell\|` rows |
| quotes | `bq.` for one line, else `{quote}`; an inner quote is part of the outer one |
| rule | `----` |
| links, autolinks, bare URLs | `[label\|url]`, `[url]`, or the URL as written; characters that could end a link, open a macro or an image are percent-encoded. A `\|` in a label is written `¦`: **10.3.28 splits a link at an escaped `\\|` too** (`[a\\|~x\|https://…]` mentioned `x`), so what followed would be its target; the re-check refuses any `\|` in a label. Only `http`, `https`, `mailto`: any other is `label (url)` as text. A label naming another host than its address gets ` (→ host)` if the core did not add it |
| Jira-style link `[label\|address]` in text (D-585) | written exactly as the Markdown link `[label](address)`, under the row above, when the label is not empty, holds no `[ ] \|` and does not start with `~`, and the address has no whitespace, `[` or `\|` and an allowed scheme; not in code, table cells or a link label, not after `\[` or `!`; the connector also leaves raw HTML as text, and `md2jira`, which has no indented code blocks, treats an indented line as text. Any other bracket form (`[~name]`, `[label\|~name]`, `[label\|ABC-1]`, another scheme) stays escaped text |
| images | `\!alt (url)`: never an image |
| raw HTML, footnotes, math, alerts, emoji shortcodes | as text, escaped |
| `<@user:REF>`, `<@bot:REF>` | `[~name]` when Jira knows the user, else `[unknown user]` |
| `<#space:REF>`, `<@here>` | the project's key; `@here` as words (Jira has no broadcast) |
| `@name` | `[~name]` only for the speaker or a user the lookup finds (see below); else words |
| other text | `{ } [ ] \|` escaped, `* _ - + ^ ~ ??` where they could pair, `!` before a non-space, emoticons such as `(x)`, `h1.`/`bq.` at a line's start |

What Jira Data Center 10.3.28 does with wiki text (read from `renderedBody`) and what the connector
does about it, beyond the helper:

0. **Restricted conversations mention only the speaker.** Jira may mail whoever is mentioned, with
   the comment's text, so in a group or role thread the only `[~name]` written is the speaker's
   (tokens and `@name` of anyone else are words), in posts, edits and cards alike. (10.3.28 sent a
   non-member **no** mail for a mention in a role-restricted comment, while the same mention in a
   public one was mailed; other versions, schemes or apps may differ, so the rule stays.)
1. **Mentions.** `[~name]` and `[words|~name]` notify, **in `{{monospace}}` and tables too**; only a
   backslash before `[`, or a `{code}`/`{noformat}` block, makes them words. So code spans escape
   `[` and `]`, and `~` too (`{{a ~b~ c}}` renders a subscript; `\~` shows a plain `~`). An agent's `@name` becomes `[~name]` only for the speaker or a user
   `GET /rest/api/2/user` finds (a person already mentioned in the issue is such a user); a name that
   cannot be read surely (a backslash, entity, `<`, invisible character or other formatting joined to
   it, or a place inside a link label) stays words. A stray `[~x]` the agent typed is escaped.
2. **No macros.** Every `{` of agent text is escaped (`{html}`, disabled by default, `{include}`,
   `{jira}`, `{panel:…}`, `{color:…}`, `{anchor}`, any `{name…}`). Only the connector's own `{code}`,
   `{noformat}`, `{quote}` and `{{…}}` are written.
3. **Blocks end early.** A `{code}` or `{noformat}` block ends at the first of either, and **a
   `{quote}` ends at the first `{quote}`, even inside a code block** (the mention after it was live).
   Inside code, `{code`, `{noformat` and `{quote` get a zero-width space after `{`.
4. **`\\` is a line break**, so `\\{color:red}` runs the macro. A backslash of the agent's own is
   followed by a zero-width space, and never meets one the connector writes.
5. Entities (`&#91;`) are not read as markup. `!url!` loads an outside image; a `!` before a
   non-space is escaped, in code spans also before the closing braces.
6. **The re-check** (independent of the writer): outside `{code}`/`{noformat}` blocks every `{ } [ ]`
   and image `!` is escaped unless it is monospace, the `{quote}` line, a link under the rules or a
   mention of an allowed user; no `\\`; and no block can be ended from inside. A text that fails is
   posted as escaped plain text.
7. **Mentions the agent reads** (D-460): `[~name]` of a user Jira knows becomes a neutral token with
   the handle `@name` and the display name as `label` (history shows `@name`); a typed `<@…>` is
   broken. Issue keys (`OPS-123`) stay as text.

Two quirks of the shared rules are harmless and kept, so both write the same text: `{{a\{b\}}}`
shows the closing brace outside the monospace, and `h1\.` shows its backslash.

## Public callbacks (connector-owned)

- `POST /jira/doorbell/<integration id>/<secret>`: above; never an event.

## Managed (dashboard)

`jira` is a built-in connector type of `aurora-connector-host`, added by an instance administrator;
the host's bound token must include it (`15 §Upgrades`, D-519(j)). The integration and attach flows
are those of `26` (`14 §14`), plus the project picker.

## Tests

(`18 §Jira connector`.) A fake Jira Data Center
(`tests/conformance/connector/src/jira_platform.rs`: search with changelog, comments with and
without visibility and with properties, `myself`, `serverInfo`, users, attachments, the token list,
creation and delete); the conformance suite with the Jira capabilities (s22–s24, the deleted comment
and the placeholder included); the wiki-markup conversion against the shared vectors and every live
form Jira rendered; and one test per risk below proving its fail-safe. The fixtures follow
Atlassian's published Data Center REST docs and, where those are silent, what 10.3.28 answered.

## The real check (D-519(i))

`connectors/jira/tests/live_dc.rs` against a throwaway **Jira Software Data Center 10.3.28**
(`docker.io/atlassian/jira-software@sha256:25e5085c…4ac1`, `scripts/dev/jira-dc.sh`, a throwaway
Postgres 15, Atlassian's published 3-hour testing licence passed at run time and committed nowhere;
containers and volumes removed afterwards), 2026-11-28/29:

```
scripts/dev/heavy.sh <lane> scripts/dev/jira-dc.sh up <lane>
JIRA_LICENSE_FILE=<file> scripts/dev/jira-dc.sh setup <lane>
JIRA_LIVE_URL=http://127.0.0.1:18480 JIRA_LIVE_ADMIN_PASSWORD=throwaway-admin-1 \
  JIRA_LIVE_WEBHOOK_HOST=host.containers.internal \
  scripts/dev/test.sh <lane> rust -p aurora-connector-jira --run-ignored only -E 'binary(live_dc)'
scripts/dev/jira-dc.sh down <lane>
```

It passed: validation and the probe (account, expiry, projects); a comment mention (with an
unbrowsable project in the list), an edit adding one, a description edit, a new issue with a
description mention, an issue created assigned and an assignment; role- and group-restricted tags,
whose placeholder and edit stayed restricted (a non-member could not read them) and whose text never
reached the public history; refused restrictions posting nothing; an over-long comment; a re-claimed
post found through comment properties; (after the security review, on 2026-11-29, on a second fresh
server) an administrator's rewrite of a person's comment arriving as the administrator's, and
restricted answers that name a stranger mentioning only the speaker; 172 hostile texts, the
`[a|~x](url)` forms among them, rendered by Jira with nobody mentioned but the allowed person, no outside image and no macro (the same check sees `{{[~x]}}` and `!url!` as
live); an attachment fetched; a rotation (new token made with the old one, written back, old one
deleted) and the new expiry reported; and a webhook ringing the doorbell. A one-off mail check
(an SMTP sink set in the `mailserver` table): the connector's restricted answers and a direct
mention of a non-member in a role-restricted comment mailed that user nothing; a public mention did.
Seen while probing: `[a\|~x|url]` mentions `x`; token
names over 40 characters and lifetimes over 365 days are refused, an eternal token lists as year
9999, the 11th token is refused `403`, and the search's `updated` is to the second. Not checked:
another version, a Jira below a base path (tested against the fake), `429`/`503` from Jira, and
tokens with administrator-required expiry.

FIX-321 added the project list (2026-12-01, 600 projects): the probe offered every project the
agent's account browsed, and a search found one by its key (§The projects offered).

**What the owner's first real use should watch for:** the account row's expiry (a date, not "a
person renews the token": that appears when the account has more than one token or the list is
refused); whether rotation reports `automatic` and, at the first renewal, that one token remains
(or `manual`, with its reason); that a question in a restricted comment is answered with the same
restriction (and, for a group, that the server allows group restrictions at all); that a mention in
the answer resolves to a person (the account needs *Browse users*); that a tag in a project the
agent listens in is answered within a poll interval, and that a webhook, if added, makes it faster.

## Risks

Each behaviour another server may not share, and what the connector does when it does not behave
as 10.3.28 did. None of them can post more than the question allowed, write an unrestricted answer, or
leave the agent's token anywhere new.

| Behaviour (as 10.3.28) | Fail-safe | Proved by (`connectors/jira/tests/`) |
|---|---|---|
| The token lists its account's tokens, and `expiringAt` | no readable expiry (the list refused or unreadable, no `expiringAt`, several tokens and none known) → `presence-report { token: { expires_at: null, renewal: "manual", reason: "not_supported" } }`, nothing created; `credential_dead` after a real expiry | `tokens.rs::an_expiry_that_cannot_be_read_is_reported_and_nothing_is_created` |
| An eternal token lists as year 9999 | read as never: `manual`/`no_expiry`, not rotated | `tokens.rs::a_token_that_never_expires_is_not_rotated` |
| The token creates its successor | any `400`–`428` (but the lifetime case, `408`, `429`) → `manual`/`refused`; nothing changed on Jira; never asked again until a person replaces the token, across lost leases. An unreadable success, or three unanswered creates → `manual`/`failed`, the same way; a token it named is deleted | `tokens.rs::{a_refused_create_changes_nothing_and_is_not_repeated, a_full_token_list_refuses_the_create_and_is_reported, an_unreadable_create_is_deleted_and_not_repeated, unanswered_creates_stop_after_three}` |
| The token deletes a token by id (`204` always) | the new token is already stored; a refused delete leaves the old one valid until its own expiry; the delete is retried once a day, also with the stored token; after three failures `manual`/`failed` and no further rotation, so tokens never pile up. A `404` counts as done only when a readable list no longer holds the id | `tokens.rs::{a_delete_that_keeps_failing_is_reported_and_stops_rotation, a_404_on_delete_is_not_taken_for_done}` |
| A restriction copied verbatim is accepted (`group` needs a server setting) | a refused restriction is `forbidden`: nothing is posted unrestricted, and the failure line goes with the same restriction or not at all | `operations.rs::a_refused_restriction_never_posts_unrestricted` |
| A restricted comment is stored restricted | one stored or returned otherwise is deleted, `forbidden` (post, re-claim, edit); a comment whose restriction changed takes no edit and no reply | `operations.rs::{a_comment_stored_without_its_restriction_is_deleted, a_comment_whose_restriction_changed_takes_no_edit, reply_to_must_be_of_the_conversation_still_there_and_restricted_as_it_is}` |
| The text-limit error's shape | any other `400` on a comment is `invalid` (the op fails, the failure line follows); never retried with less restriction or as plain text | `operations.rs::a_400_on_a_comment_is_invalid_and_never_retried` |
| Comment properties | the body-equality check is enough for `maybe_sent` | `operations.rs::{a_reclaimed_post_is_not_posted_twice, another_operations_comment_is_not_taken_for_this_one}` |
| Webhook signing | not used: the doorbell's secret is in its path | `receiving.rs::{the_doorbell_takes_only_its_secret_and_never_reads_the_body, a_doorbell_without_a_long_enough_secret_refuses_everything}` |
| `[~name]` resolution | a name that cannot be looked up is not mentioned: nobody is notified who was not named | `operations.rs::a_name_jira_cannot_resolve_stays_words` |
| A workflow step has side effects (FIX-381) | the move to In Progress runs the step's post-functions, as any person's move would (notifications, an assignee change, a resolution cleared). Only an issue assigned to the agent's account and not started is moved, only through a step that asks for no fields, never to or from a done status; any refusal posts the "Working…" comment | `operations.rs::{an_assigned_issue_that_has_not_started_is_moved_to_in_progress, an_issue_of_someone_else_or_nobody_gets_the_working_comment, an_issue_already_started_or_done_is_never_moved, no_usable_step_gets_the_working_comment, a_refused_move_gets_the_working_comment, the_step_into_in_progress_is_chosen_among_several}` |
| A retried receipt (FIX-381) | the move is not made twice: the latest status change must be this account's and the issue under way; another account's change falls through | `operations.rs::{a_reclaimed_receipt_does_not_move_the_issue_twice, a_status_change_of_another_account_is_not_taken_for_ours}` |

One residual: a host restart before an owed delete forgets it; that token stays valid until its own
expiry, and the account then has two tokens (so the expiry is no longer readable, which is reported).
