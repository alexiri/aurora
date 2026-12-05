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
    pipelines and files, and clone over HTTPS.
  - `api` additionally lets them create and change things. `write_repository` lets them push code.
  - **Don't tick `sudo`.** It lets a token act as any other user, and Aurora refuses such a token,
    when you connect it and later. Aurora also refuses any request to GitLab that carries a `Sudo`
    header or a `sudo` parameter, or a token of its own (a `PRIVATE-TOKEN` or `Job-Token` header, a
    `private_token`, `access_token` or `job_token` parameter): requests use the connected account
    only.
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

## What agents can do

Reading is allowed by default: your profile, projects and groups, issues and comments, merge
requests, diffs, comments and discussions (including the ones on a line of code), diff versions,
commit comments, pipelines, jobs and job logs, branches, commits, repository files, and
`git clone` / `git fetch`.

Changing things is a separate permission and is held for approval: creating or updating issues and
merge requests, commenting, starting a discussion on a merge request (on a line, several lines or a
file), replying in an issue or merge request discussion, commenting on a commit, merging, running,
retrying or cancelling pipelines, creating or deleting branches, committing and changing files, and
`git push`. The approval shows the project, the item and, for JSON requests, the title or message; for a
line comment it shows the file and the line or lines, and whatever else of the comment is sent in the
address or in a form. Resolving discussions, editing or deleting comments and approving merge requests
are not available.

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
