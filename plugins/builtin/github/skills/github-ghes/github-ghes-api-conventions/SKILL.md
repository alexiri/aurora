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
| GraphQL | `POST /api/graphql` with `{"query": "..."}` (queries are reads, mutations are writes) |

**Nothing outside `tools.md` is sent**, whatever you were granted: when you need something it does
not list, say so. Write numbers as plain digits. A pull request is also an issue: **comment on a
pull request through the issue comment endpoint**
(`POST /api/v3/repos/<owner>/<repo>/issues/<n>/comments`, body `{"body": "..."}`). Send write bodies
as JSON so approvals can show what a change does. The writes from *Change a pull request* down take
no query string and only the fields named (removing a label and cancelling a run take no body at
all); a review cannot carry line comments, so post each one on its own. An approval shows these
writes in full, so keep texts short enough to read. Name a workflow by its file name or number; a
file name that starts with a digit cannot be approved, so use the workflow's number.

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
