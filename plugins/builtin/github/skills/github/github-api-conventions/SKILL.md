---
name: github-api-conventions
description: "How the GitHub REST API is reached, addressed, paginated and rate-limited, and its errors; read before the first request"
---

# GitHub REST API conventions

Requests go to `https://api.github.com` through the proxy with no token and no `-k`. Several
accounts: add the header `x-aurora-connection-id: <connection id>` (see `app.md`).

## What this connection can reach

- A personal or OAuth connection acts as the person, limited by the token's own scopes (a
  fine-grained token only sees the repositories the person picked). `403` or `404` on a repository
  you expect to exist means the connection has no access to it; say so.
- A GitHub App installation connection reaches only the repositories the app is installed on and
  only the permissions it was granted. Endpoints that act as a user (`/user`, `/user/repos`) are
  not available to it: list repositories with `GET /installation/repositories`.

## Requests the catalogue covers (`tools.md` shows your access to each)

| Task | Request |
|---|---|
| A repository | `GET /repos/<owner>/<repo>` |
| Issues, one issue, comments | `GET /repos/<owner>/<repo>/issues`, `/issues/<n>`, `/issues/<n>/comments` |
| Pull requests, one, its files | `GET /repos/<owner>/<repo>/pulls`, `/pulls/<n>`, `/pulls/<n>/files` |
| File contents | `GET /repos/<owner>/<repo>/contents/<path>?ref=<branch>` |
| Commits | `GET /repos/<owner>/<repo>/commits?sha=<branch>` |
| Search | `GET /search/issues?q=<query>`, `/search/code`, `/search/repositories`, `/search/commits`, `/search/users` |
| Users and organizations | `GET /users/<login>`, `/users/<login>/repos`, `/orgs/<org>`, `/orgs/<org>/repos`, `/rate_limit` |
| One commit, its checks; compare | `GET /repos/<owner>/<repo>/commits/<ref>`, `/commits/<ref>/check-runs`, `/commits/<ref>/status`, `/compare/<base>...<head>` |
| Branches, tags, Git data, checks | `GET /repos/<owner>/<repo>/branches`, `/tags`, `/git/ref/heads/<branch>` (also `git/commits`, `git/trees`, `git/blobs`), `/check-runs/<id>`, `/check-suites/<id>` |
| README, labels, milestones, releases | `GET /repos/<owner>/<repo>/readme`, `/labels`, `/milestones`, `/releases`, `/releases/latest`, `/releases/assets/<id>` |
| Issue history and labels; one comment | `GET /repos/<owner>/<repo>/issues/<n>/events`, `/timeline`, `/labels`; `/issues/comments/<id>` |
| Pull request reviews, line comments, commits | `GET /repos/<owner>/<repo>/pulls/<n>/reviews`, `/comments`, `/commits`, `/requested_reviewers`, `/merge`; `/pulls/comments/<id>` |
| Actions | `GET /repos/<owner>/<repo>/actions/workflows`, `/actions/runs`, `/actions/runs/<id>/jobs`, `/actions/jobs/<id>/logs`, `/actions/runs/<id>/artifacts` |
| Change a pull request | `PATCH /repos/<owner>/<repo>/pulls/<n>` (`title`, `body`, `state`, `base`, `maintainer_can_modify`) |
| Review a pull request | `POST …/pulls/<n>/reviews` (`event`, `body`, `commit_id`); `POST …/pulls/<n>/reviews/<id>/events` |
| Comment on a line; reply | `POST …/pulls/<n>/comments` (`body`, `commit_id`, `path`, `line`, `side`, …); `POST …/pulls/<n>/comments/<id>/replies` |
| Labels and reviewers | `POST …/issues/<n>/labels` with `{"labels": ["bug"]}`; `DELETE …/issues/<n>/labels/<name>`; `POST …/pulls/<n>/requested_reviewers` |
| Actions runs | `POST …/actions/runs/<id>/rerun`, `/rerun-failed-jobs`, `/cancel` (no body) |
| Start a workflow | `POST …/actions/workflows/<file or id>/dispatches` (`ref`, `inputs`) |
| Create a release | `POST …/releases` (`tag_name`, `target_commitish`, `name`, `body`, `draft`, `prerelease`, `make_latest`, `generate_release_notes`, `discussion_category_name`) |
| Set a commit status | `POST …/statuses/<sha>` (`state`, `context`, `description`, `target_url`) |
| GraphQL | `POST /graphql` with `{"query": "..."}` (queries are reads, mutations are writes) |

**Nothing outside `tools.md` is sent**, whatever you were granted: when you need something it does
not list, say so. Write numbers as plain digits. A pull request is also an issue: **comment on a
pull request through the issue comment endpoint** (`POST /repos/<owner>/<repo>/issues/<n>/comments`,
body `{"body": "..."}`). Send write bodies as JSON (`-H 'content-type: application/json'`) so
approvals can show what a change does. The writes from *Change a pull request* down take no query
string and only the fields named (removing a label and cancelling a run take no body at all); a
review cannot carry line comments, so post each one on its own. An approval shows these writes in
full, so keep texts short enough to read. Name a workflow by its file name or number; a file name
that starts with a digit cannot be approved, so use the workflow's number.

## Git LFS

A repository that stores large files with Git LFS works with a normal `git clone` and `git pull`:
where `git-lfs` is installed, as it is in Aurora's sandbox, LFS files come down with the clone, so
don't write the LFS requests yourself. If an LFS download is refused or fails, the clone ends in a
failed checkout; `GIT_LFS_SKIP_SMUDGE=1 git clone …` gets the repository with pointer files instead.
**Pushing a new file through Git LFS to GitHub does not work**: its upload needs a credential you are
not given, and the push fails saying the object cannot be uploaded. Don't try such a push (it still
asks for approval first); tell the person. `git lfs lock` and `git lfs unlock` work;
releasing another person's lock (`git lfs unlock --force`) is asked about on its own, so do it only
when the person asks.

## Pagination

Lists return 30 items. Use `per_page=100` and `page=<n>`; the `link` response header carries
`rel="next"` and `rel="last"` URLs: follow `next` until it is absent. Search results are capped by
GitHub at 1000 items.

## Errors

`401` bad or missing credential; `403` forbidden, or a rate limit (see the `retry-after` and
`x-ratelimit-reset` headers; wait, do not loop); `404` missing **or not visible**; `422` validation,
with `errors[]` naming the field. A refusal by Aurora (policy or approval) has a JSON body with
`error.code`: read it and tell the person.
