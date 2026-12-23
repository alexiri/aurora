# Connect Jira and Confluence

This package has four apps. Aurora adds the credentials to requests your agents send; agents never
see a token.

- **Jira Cloud** and **Confluence Cloud** connect an Atlassian Cloud site (`*.atlassian.net`)
  through `api.atlassian.com`. Both use the **same** Atlassian OAuth 2.0 (3LO) client.
- **Jira Data Center** and **Confluence Data Center** connect a self-hosted instance that an
  administrator has registered, with a personal access token.

## Atlassian Cloud (Jira Cloud and Confluence Cloud)

### Register the OAuth app (admins, once for both apps)

1. In the [Atlassian developer console](https://developer.atlassian.com/console/myapps/) create an
   **OAuth 2.0 (3LO)** app.
2. Under *Authorization* set the callback URL to {{aurora.callback_url}}
3. Under *Permissions* add the Jira API and the Confluence API and, for each, only the scopes you
   want to offer (see below).
4. Under *Settings* copy the Client ID and the Secret and enter them in Aurora under
   {{aurora.page:oauth_clients}}. A workspace owner can register a client for their own workspace
   on the app's setup page, {{aurora.app_setup}}, instead. The client is shared: Jira Cloud and
   Confluence Cloud both use it.
5. To let people other than you sign in, set the app's distribution to *Sharing* in the console.

### Permissions (scopes)

Read access is offered by default; each write scope is a separate, clearly marked choice.

| App | Read (default) | Write |
|---|---|---|
| Jira Cloud | `read:jira-user`, `read:jira-work`, `offline_access` | `write:jira-work` |
| Confluence Cloud | `read:space:confluence`, `read:page:confluence`, `read:comment:confluence`, `search:confluence`, `offline_access` | `write:page:confluence`, `write:comment:confluence` |

Jira uses Atlassian's classic scopes (the ones Atlassian recommends; its granular Jira scopes are
beta). Confluence's v2 API only documents granular scopes, and its search endpoint uses the classic
`search:confluence`. `offline_access` lets Aurora refresh the sign-in; Atlassian rotates refresh
tokens, so Aurora stores the new one every time. Aurora holds every changing request for approval.

### Which site is connected

Atlassian's `accessible-resources` endpoint lists every site a sign-in can reach. When you connect,
Aurora records the **first site in that list** (its name labels the connection; its id and URL are
stored as `cloud_id` and `site_url`). Limitations:

- If you authorize several sites, the connection is **not pinned** to one of them. The gateway
  can only match `api.atlassian.com/ex/jira/<cloudid>/...` by path prefix, so an agent can use any
  cloud id that `GET /oauth/token/accessible-resources` returns, and the connection's token is valid
  for all of them (the user's own permissions still apply). Choose the site on Atlassian's consent
  screen if you want to restrict it.
- Agents are told to look the cloud id up themselves; the *List the Atlassian sites* tool is a read
  tool of both apps.

## Data Center (Jira Data Center and Confluence Data Center)

1. An administrator registers the host once: open {{aurora.page:self_hosted}} (organization owners and
   admins for one organization, instance admins for all), choose Jira Data Center or Confluence Data Center and
   enter the host name, for example `example.com` (no `https://` or port). If the server lives under a
   path, fill **Path** too: for `https://example.com/jira`, Host is `example.com` and Path is `/jira`
   (pasting the full address fills both). Aurora checks `/rest/api/2/serverInfo` (Jira, here
   `/jira/rest/api/2/serverInfo`) or `/rest/api/server-information` (Confluence) first. Registering
   decides where the credentials may be sent, so only register hosts you trust.
2. Each person creates a **personal access token** in their own profile (Jira 8.14+, Confluence
   7.9+; *Profile, Personal Access Tokens*) and pastes it when connecting. The token acts as that
   user with that user's permissions; create it with a short expiry.
3. If the server has a private address, the operator must allow it with `gateway.allowed_private`
   before registration and requests can reach it.

Limits: the host must be a DNS name without a port. A context path (`https://example.com/jira`) is
supported: register it as the **Path** (`/jira`), and Aurora sends requests only to addresses under it.
Jira Data Center is addressed through REST API v2, Confluence Data Center through its `/rest/api`
resources.

## What agents can do

Reading is allowed by default:

- **Jira** (cloud REST v3, Data Center REST v2): the connected user, projects, issues, JQL search,
  comments and the transitions available for an issue. On Data Center also what the connected
  account may do in a project (for example create issues) and the fields of a create screen, so an
  agent can tell a missing permission from a bad request, and an issue's web links (the GitLab
  commits and merge requests linked to it, with their addresses), and the data stored on a comment.
- **Confluence** (cloud REST v2 plus the v1 search endpoint, Data Center `/rest/api`): spaces, pages
  and their child pages, comments, and CQL search.

Changing things is a separate permission and is held for approval:

- **Jira**: create an issue, edit an issue, comment, move an issue through a transition; on Data Center
  also change or delete a comment the connected account wrote. The
  approval shows the project, type and summary, or the issue key and the comment or transition.
  (1.9.1: on Data Center, the helper that turns an agent's Markdown into Jira markup also makes a link
  from Jira's own `[text|https://…]` form.)
  (1.9.2: the notes agents get say how to link to an issue or a page. No tool or approval changes.)
  (1.9.3: the Jira skill says a JSON body file goes with `--body @file`, and `aurora-agent` refuses a file that is a
  whole request body when it is given as one field. No tool or approval changes.)
  (1.10.0: on Data Center, a new read lists an issue's web links. A read grant gets it; a custom grant has it
  blocked until someone allows it. Nothing else widens.)
  (1.11.0: on Data Center, two new reads list and read the data stored on a Jira comment (comment properties), and
  two new writes store and remove it. A read grant gets the reads; a write grant gets the writes with the approvals
  you set; a custom grant has all four blocked until someone allows them. The approval of a stored value shows the
  comment, the key and the whole value, and a comment sent with data shows that data beside its text; a value too
  large for the card cannot be approved. Nothing else widens.)
  (1.12.0: the approval cards for creating, editing and moving an issue also show a comment, issue properties and
  other changes sent with them; a request whose extra part is too long for the card is refused, and so is a request
  with a part Jira does not act on (including history attribution) or with a query string. No tool or grant changes.)
  (1.13.0: the approval cards for creating and editing an issue show every field the request sets (assignee, labels,
  custom fields) in an Other fields row; on a new issue that includes the project and the issue type as sent, and on
  an edit a summary or description that is cleared. A request whose other fields are too long for the card is
  refused. Custom fields appear by their id, such as `customfield_10010`. No tool or grant changes.)
  (1.14.0: on Data Center, two new writes change or delete a comment, and **only a comment the connected account
  wrote**: before each request Aurora reads the comment's author and the account itself from Jira with the
  connection, and refuses the request, sending nothing, unless they are the same account, under every grant (a full
  grant and "Change without asking" included) and again when an approval is released. A write grant gets both
  writes with the approvals you set; a custom grant has them blocked until someone allows them. The approval shows
  the issue, the comment, its current text and, for an edit, the new text, who may read it and any data sent with
  it; a deleted comment cannot be restored. The card of a comment being added now also shows who may read it. Jira
  itself would let an account with the permission to edit or delete all comments change anyone's; the extra check
  is Aurora's. On Data Center, every write through the newer `latest` form of the address, and every write with a `;`
  parameter in its path, is refused. On Jira Cloud nothing is added and comments are not covered by this rule; the only change
  there is that the issue edit and the transition can no longer change or delete a comment through their `update` (adding
  one stays allowed), and on Data Center the same.
  Install review: the two new write tools and the reads of the check and of the cards (the comment and the
  account, for each tool).)
  (1.15.0: **on both Jira apps, under every grant, a full one included, Jira is changed only through the listed
  actions.** A request that matches no listed action is sent only when it is a read (`GET`, `HEAD`, `OPTIONS`); a
  `POST`, `PUT`, `PATCH` or `DELETE` of any other address is refused and nothing is sent. A full grant still
  reads anything the connected account can read. This closes what a full grant allowed before: on Jira Cloud,
  changing or deleting another account's comment, and on both, every change no action covers (an assignee, a
  watcher, a link, a board). Jira also offers a few reads that exist only as a `POST`; they are changes to
  Aurora and are refused under every grant: on Jira Cloud `POST /issue/bulkfetch` (read several issues at once),
  `POST /expression/eval`, `POST /jql/parse` and `POST /jql/match`, `POST /comment/list` (comments by id),
  `POST /issue/{issue}/changelog/list` and `POST /changelog/bulkfetch` (change history), `POST /worklog/list`,
  `POST /search/approximate-count` and the old `POST /search`; on Jira Data Center `POST /search` and
  `POST /expression/eval`. (The list is of what the Jira documentation shows; any other `POST` is refused the
  same way.) Use instead: `GET /search/jql` (Cloud) or `GET /search` (Data Center) with the `jql` query parameter,
  and `GET` of one issue, one comment, `…/comment` for all the comments of an issue, and the change history with
  `expand=changelog` on the issue read; for several issues, search with `key in (A-1, A-2)`. The rest (parsing or
  evaluating JQL, counting results, worklog lists) has no `GET` form and is not available to agents. Needs Aurora 0.3.1; an older Aurora does not take this version. The package's actions and cards
  do not change (the two Jira skills say so in one line), and no grant widens.)
  (1.15.1: on Data Center, the search skill and `search_issues` say that search can be behind the issue itself and
  that a written time is in the connected account's time zone. No tool or approval changes.)
- **Confluence**: create a page, update a page, comment on a page. The approval shows the space,
  title and version, or the page and the comment.
  On **Confluence Data Center** the card of a page update also shows the page's **current title**,
  read from the server when the change is held (since 1.7.0): one `GET` of that page with the
  connection's own token. The package that comes with an Aurora release takes effect with the
  release; a copy installed from elsewhere waits for an instance administrator, who sees the read.
  Grants and connections are unaffected. A page the account may not read, a slow server or a very large answer shows "not
  verified" with a warning and never blocks you. Because the card is checked again when you approve,
  a held page update is waited for while the agent runs (not set aside to resume later), and an
  earlier "allow for a while" answer does not cover it. Confluence Cloud and Jira cards show the
  ids as before.

Deleting issues, pages or comments (except, on Data Center, the connected account's own comments, above), administration, attachments, webhooks and Jira Service
Management / Jira Software (boards, sprints) endpoints are not offered. The Jira JQL search via
`POST /search/jql` is not offered either (it is a read over POST); long queries go in the `jql`
query parameter of the GET form.
