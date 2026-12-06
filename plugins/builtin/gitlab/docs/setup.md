# Connect GitLab

This package connects **gitlab.com**. Aurora adds the credentials to requests your agents send
to GitLab; agents never see the token.

## Which connection method

- **Personal access token** (simplest). In GitLab open *User settings, Access tokens* and create a personal
  access token, or a project or group access token to limit the reach to one project or group.
  Choose the narrowest scopes you need and paste the token when connecting. The connect window lists
  the scopes to tick for the access you chose: **Read only** `read_api` and `read_repository`;
  **Read and write** `api` and `write_repository`. Source: GitLab's
  [access token scopes](https://docs.gitlab.com/security/tokens/access_token_scopes/).
  - `read_api` and `read_repository` let agents read projects, issues, merge requests,
    pipelines and files, search a group and find merge requests across all of its projects, and clone
    over HTTPS.
  - `api` additionally lets them create and change things. `write_repository` lets them push code.
  - **Don't tick `sudo`.** It lets a token act as any other user, and Aurora refuses such a token,
    when you connect it and later. Aurora also refuses any request to GitLab that carries a `Sudo`
    header or a `sudo` parameter, or a token of its own (a `PRIVATE-TOKEN`, `Job-Token` or
    `Deploy-Token` header, a `private_token`, `access_token`, `job_token` or `feed_token`
    parameter): requests use the connected account only.
  - To check for these, Aurora reads form and JSON request bodies in full: a body over 10 MiB,
    including a multipart upload, is refused.
- **Sign in with GitLab** (OAuth). An administrator registers a GitLab application once (see
  below), then people connect with *Sign in with GitLab*. Aurora offers read access by default; write access is a
  separate, clearly marked choice. Tokens refresh automatically.

## Register the OAuth application (admins)

1. In GitLab open *User settings, Applications* (or the group or instance application list) and add an application.
2. Set the redirect URI to {{aurora.callback_url}}
3. Mark it **Confidential** and tick only the scopes you want to offer: `read_user`, `read_api`,
   `read_repository`, and optionally `api` and `write_repository`.
4. Enter the Application ID and Secret in Aurora under {{aurora.page:oauth_clients}}. A workspace
   owner can register a client for their own workspace on the app's setup page,
   {{aurora.app_setup}}, instead.

Aurora uses the authorization code flow with PKCE.

## Roles and what people allow

What an agent may do is chosen from four **roles**, or line by line from fourteen things GitLab can do:

- **Reader** reads issues, merge requests, code, pipelines, people and projects, and changes nothing.
- **Reviewer** is a Reader that also comments, starts discussions and approves merge requests.
- **Contributor** is a Reviewer that also opens and edits issues and merge requests, pushes code and runs pipelines.
- **Maintainer** is a Contributor that also merges, deletes or overwrites, and makes any other change. Merging,
  deleting or overwriting (a branch, a tag, a file, a push that deletes or moves one) and every other change ask a
  person first.

The lines are: Read issues and merge requests, Read code, Read pipelines and jobs, Look up people, groups and
projects, Comment, Change issues, Change merge requests, Review, Change code, Run pipelines, Merge, Delete or
overwrite, and two catch-alls: **Other reads** (any read that is not refused; off until someone turns it on) and
**Other changes** (any other write; always asks and shows the raw request).

The token's **`api` scope** is what lets an agent change anything; with `read_api` the agent can only read, whatever
the role says. A token's own GitLab role (Reporter, Developer, Maintainer) still limits it on top of Aurora's.

## What agents can do

Reading is allowed by default: your profile, projects and groups, issues and comments, merge
requests, diffs, comments and discussions (including the ones on a line of code), diff versions,
commit comments, pipelines, jobs and job logs, branches, commits, repository files, and
`git clone` / `git fetch` with the Git LFS downloads that go with them (file locks listed).

Changing things is a separate permission and follows your approval settings (Merge, Delete or overwrite and
Other changes ask by default): creating or updating issues and
merge requests, commenting, starting a discussion on a merge request (on a line, several lines or a
file), replying in an issue or merge request discussion, commenting on a commit, merging, approving a merge request or withdrawing your approval, running,
retrying or cancelling pipelines, creating or deleting branches, committing and changing files, and
`git push`. These writes send one JSON body, and the approval shows what is in it; for a line comment it
shows the file and the line or lines. For a commit or a file write it lists each file, what happens to it
and the size of its new content (not the content), the branch and where it starts, whether it overwrites
the branch's history, the author and the whole commit message; a commit of more than 100 files, or one that
updates a file without sending its content (GitLab refuses that), is refused when it has to be approved. The approval of a commit, a file write or an applied suggestion warns first
when it changes CI configuration (`.gitlab-ci.yml` or anything under `.gitlab/`; a project that keeps its CI
configuration elsewhere gets no warning for that file) or who must review (`CODEOWNERS` at the root, in
`docs/` or in `.gitlab/`). A `git push` shows no files, so it carries no such warning, and neither does a
merge. A commit cannot start from another project. Resolving discussions, editing or
deleting comments and other changes with no line of their own go through Other changes, which shows the raw
request. An approval, and its withdrawal, is made as the connected
account (it can withdraw only its own); a project that asks for a password to approve refuses the agent.

Uploading Git LFS files, locking files and releasing the account's own locks is its own permission beside
`git push`, held for approval the same way. The approval shows the repository, the number of objects and their
total size, or the file being locked; no approval shows a file's content. One push with large files can ask
several times (the list of uploads, each object, the push); the lock check before a push is a read.

**Releasing a lock by force** (`git lfs unlock --force`) breaks a lock another person may hold. It is a
permission of its own that asks first, even with full access, unless a rule names it. The approval shows the
repository and the lock's number (not the locked file: look it up in GitLab). Aurora's sandbox image ships
`git-lfs`; a custom image or an agent you run yourself needs it installed.

GitLab answers the list of objects with a credential of its own for transferring them. Aurora removes it from
the answer for every caller and adds the connection's credential to the object requests instead. A GitLab that
serves objects from separate object storage (direct download) gives addresses on that storage's host: those are
ordinary requests to another host, sent without any GitLab credential and only if your egress rules allow the
host.

**Some requests are never sent, even with full access:** GraphQL, tokens and keys (personal, project, group,
deploy, impersonation, trigger and runner tokens), CI variables and schedules, webhooks and integrations,
project and group settings, members and who may approve, protected branches, imports and exports, instance
administration, web pages and `HEAD` requests. Paths ending in `.json`, with a trailing or double slash or an
encoded dot are refused as the same request (`…/merge.json` would merge, so no rule lets it through either). A
request that matches none of the listed operations is a read (**Other reads**, off unless allowed) or a change
(**Other changes**, always asked about), never something that goes through unseen. What GitLab sends back about
runners and imports (`runners_token`, `import_url`) is removed from every answer. An issue, merge
request or suggestion number in an address is digits only, with no leading zero: GitLab would read
`issues/1.json`, `issues/1.txt` or `issues/01` as issue 1, so such an address is refused. Branch and file
names may end however they like.

## Self-managed GitLab

gitlab.com works out of the box. For your own GitLab, an administrator registers it once:

1. Open {{aurora.page:self_hosted}} (organization owners and admins for one organization, instance
   admins for all), choose GitLab, enter the host, for example `gitlab.example.com` (no `https://` or port; if the server
   lives under a path, fill **Path** too, and pasting the full address fills both), and register it. Aurora checks `GET /api/v4/version` first. Registering decides
   where GitLab credentials may be sent, so only register hosts you trust.
2. Create the OAuth application **on that GitLab** (see above) and add it under *Credentials,
   OAuth clients*, choosing the instance. Every instance has its own application.
3. People then pick the instance when they connect (access token or OAuth).

If the GitLab has a private address, the operator must allow it with `gateway.allowed_private`
(and the gateway's network policy) before registration and requests can reach it.
Deleting an instance disables its connections and removes its OAuth clients.

## Skill libraries

This package can serve a **skill library**: an organization owner or admin connects a project
(Skills, Skill libraries) through an **organization-level** connection, and people add skills from it
to an agent, a workspace or the organization. Aurora reads the project's files from the GitLab REST
API with `GET` requests only. Use a token with the `read_repository` scope. A push never changes what
agents are told: a person reviews and approves the change.

## Limits

- Requests to other GitLab hosts, such as `registry.gitlab.com`, are not covered.
- GitLab's GraphQL API is not offered; use the REST API.
