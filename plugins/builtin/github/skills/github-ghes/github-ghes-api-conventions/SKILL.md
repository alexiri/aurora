---
name: github-ghes-api-conventions
description: "How the GitHub Enterprise Server REST API is reached, addressed, paginated and rate-limited, and its errors; read before the first request"
---

# GitHub Enterprise Server REST API conventions

`$H` is the Enterprise Server address shown with the account in `app.md`. The REST API is at
`https://$H/api/v3`, GraphQL at `https://$H/api/graphql`. Requests go through the proxy with no
token and no `-k`; never send them to another host. Several accounts: add the header
`x-aurora-connection-id: <connection id>`.

## What this connection can reach

- A personal or OAuth connection acts as the person, limited by the token's own scopes. `403` or
  `404` on a repository you expect to exist means the connection has no access to it; say so.
- A GitHub App installation connection reaches only the repositories the app is installed on and
  only the permissions it was granted. Endpoints that act as a user (`/api/v3/user`,
  `/api/v3/user/repos`) are not available to it: list repositories with
  `GET /api/v3/installation/repositories`.

## Requests the catalogue covers (`tools.md` shows your access to each)

| Task | Request |
|---|---|
| A repository | `GET /api/v3/repos/<owner>/<repo>` |
| Issues, one issue, comments | `GET /api/v3/repos/<owner>/<repo>/issues`, `/issues/<n>`, `/issues/<n>/comments` |
| Pull requests, one, its files | `GET /api/v3/repos/<owner>/<repo>/pulls`, `/pulls/<n>`, `/pulls/<n>/files` |
| File contents | `GET /api/v3/repos/<owner>/<repo>/contents/<path>?ref=<branch>` |
| Commits | `GET /api/v3/repos/<owner>/<repo>/commits?sha=<branch>` |
| Search | `GET /api/v3/search/issues?q=<query>`, `…/search/code`, `/search/repositories`, `/search/commits`, `/search/users` |
| Users and organizations | `GET /api/v3/users/<login>`, `…/users/<login>/repos`, `/api/v3/orgs/<org>`, `…/orgs/<org>/repos`, `/api/v3/rate_limit` |
| One commit, its checks; compare | `GET /api/v3/repos/<owner>/<repo>/commits/<ref>`, `…/check-runs`, `…/status`, `/compare/<base>...<head>` |
| Branches, tags, Git data, checks | `GET /api/v3/repos/<owner>/<repo>/branches`, `/tags`, `/git/ref/heads/<branch>` (also `git/commits`, `git/trees`, `git/blobs`), `/check-runs/<id>`, `/check-suites/<id>` |
| README, labels, milestones, releases | `GET /api/v3/repos/<owner>/<repo>/readme`, `/labels`, `/milestones`, `/releases`, `/releases/latest`, `/releases/assets/<id>` |
| Issue history and labels; one comment | `GET /api/v3/repos/<owner>/<repo>/issues/<n>/events`, `/timeline`, `/labels`; `/issues/comments/<id>` |
| Pull request reviews, line comments, commits | `GET /api/v3/repos/<owner>/<repo>/pulls/<n>/reviews`, `/comments`, `/commits`, `/requested_reviewers`, `/merge`; `/pulls/comments/<id>` |
| Actions | `GET /api/v3/repos/<owner>/<repo>/actions/workflows`, `/actions/runs`, `/actions/runs/<id>/jobs`, `/actions/jobs/<id>/logs`, `/actions/runs/<id>/artifacts` |
| Change a pull request | `PATCH /api/v3/repos/<owner>/<repo>/pulls/<n>` (`title`, `body`, `state`, `base`, `maintainer_can_modify`) |
| Review a pull request | `POST …/pulls/<n>/reviews` (`event`, `body`, `commit_id`); `POST …/pulls/<n>/reviews/<id>/events` |
| Comment on a line; reply | `POST …/pulls/<n>/comments` (`body`, `commit_id`, `path`, `line`, `side`, …); `POST …/pulls/<n>/comments/<id>/replies` |
| Labels and reviewers | `POST …/issues/<n>/labels` with `{"labels": ["bug"]}`; `DELETE …/issues/<n>/labels/<name>`; `POST …/pulls/<n>/requested_reviewers` |
| Actions runs | `POST …/actions/runs/<id>/rerun`, `/rerun-failed-jobs`, `/cancel` (no body) |
| Start a workflow | `POST …/actions/workflows/<file or id>/dispatches` (`ref`, `inputs`) |
| Create a release | `POST …/releases` (`tag_name`, `target_commitish`, `name`, `body`, `draft`, `prerelease`, `make_latest`, `generate_release_notes`, `discussion_category_name`) |
| Set a commit status | `POST …/statuses/<sha>` (`state`, `context`, `description`, `target_url`) |
| GraphQL | `POST /api/graphql` with `{"query": "..."}`: one query, or one change that is a single mutation field |
| Delete or move a branch | `DELETE` or `PATCH /api/v3/repos/<owner>/<repo>/git/refs/heads/<branch>` (`sha`, and `force` only with a person's approval) |

Access, tokens, secrets, hooks, settings and administration are refused whatever you were
granted. A change `tools.md` does not list is not refused: it is **Other changes** and a person
decides on it every time (see *What a person is asked*). Write numbers as plain digits. A pull request is also an issue: **comment on a
pull request through the issue comment endpoint**
(`POST /api/v3/repos/<owner>/<repo>/issues/<n>/comments`, body `{"body": "..."}`). Send write bodies
as JSON so approvals can show what a change does. The writes from *Change a pull request* down take
no query string and only the fields named (removing a label and cancelling a run take no body at
all); a review cannot carry line comments, so post each one on its own. An approval shows these
writes in full, so keep texts short enough to read. Name a workflow by its file name or number; a
file name that starts with a digit cannot be approved, so use the workflow's number.

## What a person is asked

People allow GitHub by what an agent may do, not by request, and these are the words they see when a
request waits for them:

- **Merge** merges a pull request or sets it to merge when its checks pass (`gh pr merge`, also with
  `--auto`). It asks first.
- **Delete or overwrite** deletes a branch or a tag, moves a tag, moves a branch by force, deletes an
  issue or a comment, and releases another person's file lock. A push that deletes a branch, or moves
  a tag, belongs here too. It asks first.
- **Read anything the account can read** lets you ask the server's query API for anything the account
  can see. While a person allows it, the read lines (issues and pull requests, code, workflows, people
  and repositories) no longer limit what you can read; `gh` needs it.
- **Other reads** is off unless a person turned it on: reading something no other line covers.
- **Other changes** is any other write, including a GraphQL change that is not exactly one named
  mutation field. A person is shown the raw request (method, address and body, or the whole GraphQL
  document and its variables) and decides on that, every time; give a short reason with the request.

`aurora-agent search github-ghes <words>` finds the operation that does something GitHub can do;
`aurora-agent describe github-ghes <operation>` shows its parameters.

### The `gh` command

`gh` works with `GH_HOST` set to the server address from `app.md`: Aurora adds the credential, so never
run `gh auth login`. What it does is the same as the request it sends:

- Runs without asking when the connection allows the line: `gh repo view`, `gh issue list`, `gh issue
  view`, `gh pr list`, `gh pr view`, `gh pr checks`, `gh run list`, `gh run view`, `gh api repos/...`
  and `gh api graphql` with a query (needs *Read anything the account can read*).
- Allowed by the lines Comment, Change issues, Change pull requests and Review: `gh issue create`,
  `gh issue comment`, `gh issue close`, `gh pr create`, `gh pr comment`, `gh pr review`,
  `gh pr update-branch`.
- Asks first: `gh pr merge` and `gh pr merge --auto` (Merge); deleting a branch or tag (Delete or
  overwrite).
- Asks every time, with the raw request: anything `gh` sends that no named operation describes, such
  as `gh project ...`, `gh repo create`, and `gh api graphql` with a mutation that is not exactly one
  named field (two fields, an alias, a fragment or `__typename` beside it).

If a command is refused, read the refusal: it says which line to ask a person for. Do not retry it in
another spelling.

### A preview shows part of a list

`aurora-agent call` prints a short preview of an answer and saves the whole answer to a file; the
preview of a list shows only its first entries. Read the saved file (its path is printed with the
preview) or add `--raw` to get the whole answer. A request without `per_page` returns 30 entries;
`--all` reads every page. A person's approval of a change shows long lists whole or refuses the
request, so keep lists short.

A branch name goes into an operation as one segment: a name with a slash, and a tag, are sent with
`aurora-agent call github-ghes --method <METHOD> --path /api/v3/repos/<owner>/<repo>/git/refs/tags/<tag>`.

## Pushing with git

A `git push` may wait for a person to approve it: git prints `remote:` lines saying it is waiting, and nothing has
been sent yet. If the push ends without approval (a person said no, or nobody answered in time), git prints why and
stops: tell the person, ask them to approve it, and push again once they have. Do not retry in a loop.

## Git LFS

A repository that stores large files with Git LFS works with a normal `git clone` and `git pull`:
where `git-lfs` is installed, as it is in Aurora's sandbox, LFS files come down with the clone, so
don't write the LFS requests yourself. If an LFS download is refused or fails, the clone ends in a
failed checkout; `GIT_LFS_SKIP_SMUDGE=1 git clone …` gets the repository with pointer files instead.
The batch answer carries no credential header; a new file whose upload needs one cannot be pushed
through Git LFS, and the push fails saying so: tell the person instead of retrying. `git lfs lock` and `git lfs unlock` work; releasing another person's lock
(`git lfs unlock --force`) is asked about on its own, so do it only when the person asks.

## Pagination and errors

Lists return 30 items. Use `per_page=100` and `page=<n>`; follow the `rel="next"` URL of the `link`
response header until it is absent. `401` bad credential; `403` forbidden or rate limited (wait, do
not loop); `404` missing **or not visible**; `422` validation, with `errors[]`. A refusal by Aurora
has a JSON body with `error.code`: read it and tell the person. The features of an Enterprise Server
depend on its version: on a `404` for an endpoint the catalogue lists, say that this server may be
too old for it.
