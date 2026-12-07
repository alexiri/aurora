# 28 — The GitHub app (github and github-ghes)

Phase: **6** (P6-GITLAB2, D-572, D-573; brief P6-GL2-6). Built-in packages `github` (apps `github` on github.com
and `github-ghes` on a registered GitHub Enterprise Server), `plugins/builtin/github/plugin.yaml`. This file is the
design of version **3.0.0**, so that the app lane transcribes it; the GitLab counterpart is `26 §The GitLab app
2.0.0`, which this file mirrors and which explains the method once (the manifest keys: `09 §3.4`; grants and
conversion: `07 §Grants`; the push's update list: `06`). Everything below applies to **both** apps unless it says
otherwise. On Enterprise Server every REST path is under `/api/v3`, GraphQL is `/api/graphql`, the host is
`{instance}`, and a number segment sits two places later (`number_segments: [7]` where github.com has `[5]`); the
manifests keep their own numbers as 2.9.0 does.

GitHub 3.0.0 replaces the 75 per-endpoint tools of 2.9.0 (50 read, 25 write; the two apps have the same ids) with
**15 tools** and **139 routes** in each app. `grants.block_untooled: true` stays (it is required of an app with a
fallback tool): a request outside the REST and GraphQL paths of the API host, GitHub's web pages and dumb-HTTP git
included, is still no route and is refused. GitHub does not drop format suffixes, so `refuse_format_suffix` stays
unset (`09`). The package uses keys that need a `min_core` of the release that brings them: `answer_drop`,
`refuse.paths` with `host` and a limit above 64 entries, `connect_methods` on routes, `whole: true` on a JSON
object, and `replaces` that maps one old id to several tools. The most routes a tool has is 24
(`read_issues_pulls`; `change_issues` has 22), under the limit of 64.

## Where the lists come from

- **GitHub's own description:** `github/rest-api-description`, `descriptions/api.github.com/api.github.com.json`
  (OpenAPI 3.0.3, 1,288 operations when read on 2026-12-06) for github.com, and `descriptions/ghes-3.23/ghes-3.23.json`
  (1,134 operations) for Enterprise Server. The two differ by 433 operations that exist only on github.com and
  279 only on Enterprise Server (administration, pre-receive hooks, management console, SCIM). The manifest's
  `api_spec` for `github` is the `.yaml` file of the same directory, which the import reads as it is;
  `github-ghes` has no `api_spec` today: it sets the file of the **oldest supported** `ghes-3.x` description (the
  lane picks it with the registered servers' versions), so an operation a server may lack is not advertised.
- **Method.** As in `26 §Where the lists come from`: every operation listed by path and method; each family's GETs
  read; every GET's success schema walked for a member that holds a credential; the result matched against the
  patterns below by script (`**` last segment, zero or more segments; `*` one segment) so that no credential-bearing
  GET sits in a named family. With these patterns, of the 1,288 operations of github.com: 131 sit in the named read
  families, 420 GETs reach "Other reads", 369 writes reach "Other changes", 368 are refused by name (118 GET, 56
  POST, 77 PUT, 29 PATCH, 88 DELETE); of the 1,134 of Enterprise Server: 121, 275, 226 and 512 (179 GET, 93 POST, 86
  PUT, 49 PATCH, 105 DELETE). The totals are a check for the lane, not a promise.
- **What the description does not say:** which members an answer really holds for a given token; the CLI's
  GraphQL (not in the REST description). Those are in §To check and §The GraphQL mutations (read from the source of
  the `gh` command, `github.com/cli/cli`, trunk on 2026-12-06).

## The tools

| Tool id | Name | Group | Keys | What it is |
|---|---|---|---|---|
| `read_issues_pulls` | Read issues and pull requests | read | | Reads issues, pull requests, their comments, reviews, files, labels, milestones and issue searches, and your own lists. |
| `read_code` | Read code | read | `replaces: [git_lfs_fetch]` | Reads a repository's files, README, commits, Git data, branches, tags, releases and comparisons; searches code and commits; clones and fetches over HTTPS; downloads Git LFS files. |
| `read_workflows` | Read workflows and checks | read | | Reads Actions workflows, runs, jobs, logs and artifacts, and check runs and suites. |
| `look_up` | Look up people, organizations and repositories | read | | Shows the connected account, users, organizations, repositories and their lists, repository and user searches, and the rate limit. |
| `graphql_queries` | Read anything the account can read | read | | Lets the agent ask GitHub's query API (GraphQL) for anything the connected account can read, in one request. The `gh` command needs it. While this is allowed, the read lines above do not limit what the agent reads. |
| `comment` | Comment | write | `replaces: [graphql_mutation]` | Comments on issues and pull requests, on lines of a pull request, and replies. |
| `change_issues` | Change issues | write | `replaces: [graphql_mutation]` | Opens, edits and closes issues; adds and removes labels. |
| `change_pull_requests` | Change pull requests | write | `replaces: [graphql_mutation]` | Opens, edits and closes pull requests; asks people to review. |
| `review` | Review | write | `replaces: [graphql_mutation]` | Reviews a pull request: approves, asks for changes or comments; submits a pending review. |
| `change_code` | Change code | write | `replaces: [git_lfs_push, graphql_mutation]` | Pushes branches and tags over HTTPS, uploads Git LFS files, writes files over the API, creates and moves refs, creates releases, sets commit statuses. |
| `run_workflows` | Run workflows | write | | Starts an Actions workflow; re-runs and cancels runs. |
| `merge` | Merge | write | `approval: ask`, `replaces: [graphql_mutation]` | Merges a pull request or sets it to merge when its checks pass. |
| `delete_or_overwrite` | Delete or overwrite | write | `approval: ask`, `replaces: [git_push, graphql_mutation]` | Deletes a branch or tag (over the API or by a push), moves a tag, moves a ref by force, deletes an issue or a comment, releases another person's file lock. |
| `other_reads` | Other reads | read | `default: off`, `fallback: true` | Any other read under the GitHub API that is not refused. Off unless a rule names it. |
| `other_changes` | Other changes | write | `approval: always`, `fallback: true` | Any other change, by REST or by a GraphQL mutation the package does not map. Always asks, with the raw request. |

The old tool `graphql_query` is the route of that name in `graphql_queries`, so it needs no `replaces`. Declaration
order is the table's order within each group; the fallbacks are last. `git_push` and `graphql_mutation` are also
route ids (of `change_code`, and of none: the 41 mutation routes are `gql_…`), so `replaces` on `delete_or_overwrite`
and on the seven tools that take the mutations maps one old id to several tools, as `26` does.

**Git and LFS routes and the outer bound.** `read_code`, `change_code` and `delete_or_overwrite` hold `tail` routes
(LFS) and `git` routes beside REST routes. On Enterprise Server all of them are on `{instance}`, and the tool has the
outer bound of `26 §The tools` (`host: "{instance}"`, `path: "/**"`, the union of the routes' `methods`), with
`except_path: "/api/**"` on each `tail` and `git` route. On github.com the git and LFS routes are on `github.com`
and the REST routes on `api.github.com`, so there is no single host for a bound: each `tail` and `git` route names
`host: github.com` itself and its `methods`, and the tool has no outer bound. A `tail` route of a tool without a
bound is taken as `path: "/**"` on its own `host`; `09 §3.4` has to say so (a `tail` route with no tool bound), or the
LFS routes of github.com cannot be written.

### Roles

Narrowest to widest; each holds every tool of the one before it.

| Role id | Name | Tools |
|---|---|---|
| `reader` | Reader | `read_issues_pulls`, `read_code`, `read_workflows`, `look_up`, `graphql_queries` |
| `reviewer` | Reviewer | Reader + `comment`, `review` |
| `contributor` | Contributor | Reviewer + `change_issues`, `change_pull_requests`, `change_code`, `run_workflows` |
| `maintainer` | Maintainer | Contributor + `merge`, `delete_or_overwrite`, `other_changes` |

`other_reads` is in no role.

## Every route, and where each of today's tools went

A route keeps the id of the 2.9.0 tool it comes from. Named read routes add no permission (the family after them
takes the same requests); they stay for the operations index and the log.

**Reads** (route id = old tool id; `host` and `path` as in 2.9.0, with `/api/v3` on Enterprise Server)

| Tool | Old tools kept as named routes | Family routes added (GET) |
|---|---|---|
| `read_issues_pulls` | `list_issues`, `get_issue`, `list_issue_comments`, `list_pulls`, `get_pull`, `list_pull_files`, `search_issues`, `list_labels`, `list_milestones`, `list_issue_events`, `get_issue_timeline`, `list_issue_labels`, `list_repo_issue_comments`, `list_pull_reviews`, `list_pull_review_comments`, `list_repo_review_comments`, `list_pull_commits`, `list_requested_reviewers`, `get_pull_merge_status` (19) | `issues_family` `/repos/*/*/issues/**`, `pulls_family` `/repos/*/*/pulls/**`, `issues_account` `/issues`, `issues_user` `/user/issues`, `issues_org` `/orgs/*/issues` |
| `read_code` | `get_contents`, `list_commits`, `search_code`, `search_commits`, `git_fetch`, `list_branches`, `list_tags`, `get_commit`, `compare_commits`, `get_git_objects`, `get_readme`, `list_releases` (12), and `git_lfs_fetch` as three routes `git_lfs_fetch_batch`, `git_lfs_fetch_locks`, `git_lfs_fetch_locks_verify` | `comments_family` `/repos/*/*/comments/**` (commit comments), `tarball_family` `/repos/*/*/tarball/**`, `zipball_family` `/repos/*/*/zipball/**` |
| `read_workflows` | `get_check_runs`, `get_check_suites`, `list_workflows`, `list_workflow_runs`, `get_workflow_job`, `list_artifacts` (6) | none: the old routes already are `**` families |
| `look_up` | `get_authenticated_user`, `list_user_repos`, `list_installation_repos` (each keeps its `connect_methods`), `get_repo`, `search_repositories`, `search_users`, `get_user`, `list_user_public_repos`, `get_org`, `list_org_repos`, `get_rate_limit` (11) | `list_public_repos` `/repositories`, `user_orgs` `/user/orgs`, `users_orgs` `/users/*/orgs` |
| `graphql_queries` | `graphql_query` (POST `/graphql`, `graphql: query`) | none |
| `other_reads` | none | `other_reads`: GET `/**` on `api.github.com` (`/api/v3/**` on `{instance}`) |

The checks and statuses of a commit (`/repos/*/*/commits/*/check-runs`, `…/check-suites`, `…/status`,
`…/statuses`) stay in `read_code` as in 2.9.0 (`get_commit`, `/commits/*/**`): a path can belong to one tool only,
and the linter refuses two tools that could both take it.

**Writes** (`new` = no tool in 2.9.0). Every named write sends one JSON body and **no query string**
(`refuse_query: true`, `json_only`), only the members listed, and its card shows each with `whole: true`. This is
the body check the older seven writes did not have (FIX-348's follow-up, absorbed): `create_issue`, `update_issue`,
`create_issue_comment`, `create_pull`, `merge_pull`, `write_contents`, `create_ref` gain one.

| Route id | Old tool | New tool | Matches | Body (`allow_keys`; `kinds`) |
|---|---|---|---|---|
| `create_issue_comment` | same | `comment` | POST `/repos/*/*/issues/*/comments` `[5]` | `body` string |
| `create_pull_review_comment` | same | `comment` | POST `…/pulls/*/comments` `[5]` | as 2.9.0 |
| `reply_pull_review_comment` | same | `comment` | POST `…/pulls/*/comments/*/replies` `[5, 7]` | `body` |
| `create_issue` | same | `change_issues` | POST `/repos/*/*/issues` | `title` string, `body` string, `labels` strings, `assignees` strings, `milestone` integer, `type` string |
| `update_issue` | same | `change_issues` | PATCH `…/issues/*` `[5]` | those and `state`, `state_reason` strings |
| `add_issue_labels` | same | `change_issues` | POST `…/issues/*/labels` `[5]` | as 2.9.0 |
| `remove_issue_label` | same | `change_issues` | DELETE `…/issues/*/labels/*` `[5]` | no body |
| `create_pull` | same | `change_pull_requests` | POST `/repos/*/*/pulls` | `title`, `body`, `head`, `base` strings, `draft`, `maintainer_can_modify` booleans (no `head_repo`, no `issue`) |
| `update_pull` | same | `change_pull_requests` | PATCH `…/pulls/*` `[5]` | as 2.9.0 |
| `request_reviewers` | same | `change_pull_requests` | POST `…/pulls/*/requested_reviewers` `[5]` | as 2.9.0 |
| `create_pull_review` | same | `review` | POST `…/pulls/*/reviews` `[5]` | as 2.9.0 |
| `submit_pull_review` | same | `review` | POST `…/pulls/*/reviews/*/events` `[5, 7]` | as 2.9.0 |
| `write_contents` | same | `change_code` | PUT, DELETE `/repos/*/*/contents/**` | `message`, `content`, `sha`, `branch` strings; `committer` and `author` only `name`, `email` |
| `create_ref` | same | `change_code` | POST `…/git/refs` | `ref`, `sha` strings |
| `update_ref` | new | `change_code` | PATCH `…/git/refs/**`, `when_body: {member: force, value: false, or_absent: true}` | `sha` string, `force` boolean |
| `create_release` | same | `change_code` | POST `…/releases` | as 2.9.0 |
| `create_commit_status` | same | `change_code` | POST `…/statuses/*` | as 2.9.0 |
| `git_push` | same | `change_code` | `git: push`, GET and POST, `push_updates: plain` | §Pushes |
| `git_lfs_push_batch`, `git_lfs_push_verify`, `git_lfs_push_lock`, `git_lfs_push_unlock` | `git_lfs_push` (four tails) | `change_code` | four `tail` routes as 2.9.0 (upload batch with `when_body operation = upload`, verify, lock, unlock without force) | as 2.9.0, the card split per route |
| `rerun_workflow_run`, `rerun_failed_jobs`, `cancel_workflow_run`, `dispatch_workflow` | same | `run_workflows` | as 2.9.0 | as 2.9.0; the card of the re-runs, the cancel and the dispatch gains the CI warning (§What stays) |
| `merge_pull` | same | `merge` | PUT `…/pulls/*/merge` `[5]` | `commit_title`, `commit_message`, `sha`, `merge_method` strings; empty ok |
| `delete_ref` | new | `delete_or_overwrite` | DELETE `…/git/refs/**` | no body; card: owner, repository, ref |
| `update_tag_ref` | new (D-575) | `delete_or_overwrite` | PATCH `…/git/refs/tags/**` (declared before `update_ref` and `update_ref_force`, so a tag never reaches them) | as `update_ref`; whatever `force` says: a tag that moves is an overwrite |
| `update_ref_force` | new | `delete_or_overwrite` | PATCH `…/git/refs/**`, `when_body: {member: force, value: true}` | as `update_ref` |
| `git_push_delete` | new | `delete_or_overwrite` | `git: push`, POST, `push_updates: destructive_or_unreadable` | §Pushes |
| `git_lfs_force_unlock` | same | `delete_or_overwrite` | the force-unlock `tail` route | as 2.9.0 |
| `other_changes_graphql` | new | `other_changes` | POST `/graphql`, `graphql: mutation`, no `graphql_fields` | raw card; §The GraphQL mutations |
| `other_changes` | new | `other_changes` | POST, PUT, PATCH, DELETE `/**` on the API host | raw card; `json_only`, `empty_ok`, no `refuse_query`; `answer_drop` |
| 41 routes `gql_<snake_case_field>` | `graphql_mutation` | the tools of the map below | POST `/graphql`, `graphql: mutation`, `graphql_fields: [field]` | §The GraphQL mutations |

`other_changes_graphql` is declared **before** `other_changes` inside the tool: a first match inside a tool decides,
and `/**` also covers `/graphql`, so a mutation document that no named route took must meet the GraphQL route
first. (Every `POST /graphql` is a query or, on any doubt, a mutation, so none reaches the REST route.)

`update_ref`, `update_tag_ref`, `update_ref_force` and `delete_ref` are new so that the REST ref routes have the same
split as a push: creating a ref (a tag included, `create_ref`) and moving a branch without force are "Change code";
moving a tag, moving a ref by force and deleting a ref are "Delete or overwrite" (D-575); `update_ref`'s `force` that is neither `true` nor `false` picks neither route and is refused. Each commit and
ref write that was not tooled in 2.9.0 (a ref update, merging branches `POST /repos/*/*/merges`, update-branch,
re-running one job, labels and milestones edits, reactions) falls to "Other changes", which always asks.

### The linter's rules, checked (`09 §6`)

`fallback_not_last`: `other_reads` and `other_changes` are the last tool of their group, and inside
`other_changes` the GraphQL route is first. `fallback_path_not_family`: `/**` on the API host for the REST routes;
the GraphQL fallback's `/graphql` is the exception named below. `fallback_number_segments` and
`fallback_route_kind`: no `number_segments`, `git` or `tail` on a fallback route (a `graphql` one is allowed).
`fallback_write_not_always` and `fallback_write_needs_raw_card`: `other_changes` is `approval: always` and both its
routes have a raw card. `fallback_read_not_off`: `other_reads` is `default: off`. `fallback_needs_block_untooled`:
`grants.block_untooled: true`. `fallback_shadows_route`: the first example of `other_reads` is a GET of
`/repos/o/r/pages`, of `other_changes` a POST of `/repos/o/r/topics`, of `other_changes_graphql` a mutation of
`transferIssue`; none is taken by a named route. `graphql_fields` only on routes with `graphql: mutation`, 1 field
each. `tool_description_required`: every tool has its line. `role_not_nested`: the four roles, narrowest first.
`route_id_*`: unique, snake_case, at most 64 characters, none equal to another tool's id. `push_updates_gap` and
`push_updates_overlap`: one `plain` and one `destructive_or_unreadable` push route per app and host.
`replaces_duplicate` and `replaces_route_clash` are the relaxed rules above.

## Read families

All GET, on `api.github.com` (`{instance}` under `/api/v3`). `*` is an owner, a repository name or a number. As in
`26`, a family has no `number_segments`: GitHub reads a number by its leading digits and a suffixed number
selects the same read tool (`09`), so nothing is stepped around. What matters is the refused list, matched first.

| Tool | Patterns | Derived from |
|---|---|---|
| `read_issues_pulls` | `/repos/*/*/issues/**`, `…/pulls/**`, `…/labels/**`, `…/milestones/**`, `/search/issues`, `/issues`, `/user/issues`, `/orgs/*/issues` | 45 operations: issues, comments, events, timeline, reactions, dependencies, sub-issues; pulls with reviews, review comments, files, commits, requested reviewers, merge check |
| `read_code` | `/repos/*/*/contents/**`, `…/readme/**`, `…/commits/**`, `…/git/**`, `…/branches/**`, `…/tags/**`, `…/releases/**`, `…/compare/**`, `…/comments/**`, `…/tarball/**`, `…/zipball/**`, `/search/code`, `/search/commits` | 46 operations. `branches/**` includes the branch protection reads: a read of settings that holds no secret. |
| `read_workflows` | `/repos/*/*/actions/workflows/**`, `…/actions/runs/**`, `…/actions/jobs/**`, `…/actions/artifacts/**`, `…/check-runs/**`, `…/check-suites/**` | 26 operations: workflows, runs, attempts, jobs, logs (`…/logs`, which redirect to a signed address), artifacts and their download, check runs with annotations, check suites |
| `look_up` | `/user`, `/user/repos`, `/installation/repositories`, `/repos/*/*` (exactly), `/users/*`, `/users/*/repos`, `/orgs/*`, `/orgs/*/repos`, `/search/repositories`, `/search/users`, `/rate_limit`, `/repositories`, `/user/orgs`, `/users/*/orgs` | 14 operations |

**Answer reduction.** The description's `repository` entity has a member `temp_clone_token`, in the repository
answers (`/repos/*/*`, every repository list, search results) and in the repositories embedded in pulls, issues and
events. Whether github.com or a given Enterprise Server ever fills it is to be checked (§To check), but the drop
costs nothing where it is empty, so the routes that can return a repository carry **`answer_drop:
[temp_clone_token]`** (`09`: removes the member at every depth of a JSON answer, a top-level array included):
every route of `read_issues_pulls`, `search_code`, every route of `look_up`, `other_reads`, and the writes whose
answer is an issue or a pull request (`create_issue`, `update_issue`, `create_pull`, `update_pull`,
`request_reviewers`) and `other_changes` (creating or forking a repository answers with the entity). This is the
only credential member found in an answer that a route of this app can return; every other one found
(`secret`, the variables' `value`, `temp_download_token`, the registration tokens) is on a refused path. The
`gql_…` routes answer GraphQL data, which has no such member.

### Reads that return secrets

Found by walking the description (method). Each is refused:

| GET | Member | Handled by |
|---|---|---|
| `/repos/*/*/secret-scanning/alerts`, `…/alerts/*`, `/orgs/*/secret-scanning/alerts` | `secret` (the leaked secret itself) | refused (`secret-scanning/**`) |
| `/repos/*/*/hooks`, `/orgs/*/hooks` and `…/config` | `secret` | refused |
| `/repos/*/*/actions/variables`, `…/variables/*`, `…/organization-variables`, environment and organization variables | the variable's `value` | refused |
| `/repos/*/*/actions/runners/downloads`, the registration and remove tokens | `temp_download_token`, a token | refused |
| `/app/hook/config` | `secret` | refused (`/app/**`) |
| `/repos/*/*/keys`, `/user/keys`, `/user/ssh_signing_keys`, `/user/gpg_keys`, `/users/*/keys` | keys (public) | refused as the class |
| `/repos/*/*/actions/secrets/**`, dependabot, codespaces, environment, organization secrets | names and public keys only | refused as the class |

Artifacts, workflow logs and release assets are allowed (as 2.9.0): their content is what a workflow wrote.

## Refused by name (`refuse.paths`)

Checked first, under every grant and whatever credential wins, with the hardening of the tools (case, `%`-encoding,
a double or trailing slash, and a `.json` or other suffix do not escape; GitHub reads a number by its leading
digits, so numbers need no extra rule here). Reason `app_path_refused`. Each entry carries the optional `host` key
(`09`), set to `api.github.com` for `github` and to `{instance}` for `github-ghes`, with `/api/v3` before each
pattern below; without it `/repos/foo/hooks/x` of the git host would be refused as a repository named `foo` of an
account named `repos`. All = any method; writes = `[POST, PUT, PATCH, DELETE]`. **69 entries** per app (47 for all
methods, 22 for writes; above the 64 `09` allows today, so that limit is raised with this package). **Aurora's own
reads are not agent requests** and `refuse.paths` does not apply to them: the connect probe, the lookups of a card
and any check of a token's rights go out from the core with the person's credential, not through the gateway's
matching.

1. **Tokens and identities** (all): `/app/**`, `/app-manifests/**`, `/installation/token`, `/applications/**`,
   `/authorizations/**`, `/user/gpg_keys/**`, `/user/keys/**`, `/user/ssh_signing_keys/**`, `/users/*/keys`,
   `/users/*/gpg_keys`, `/users/*/ssh_signing_keys`, `/orgs/*/personal-access-tokens/**`,
   `/orgs/*/personal-access-token-requests/**`, `/orgs/*/credential-authorizations/**`, `/repos/*/*/keys/**`,
   `/repos/*/*/actions/runners/**`, `/orgs/*/actions/runners/**`, `/enterprises/**`. 18 entries.
   (`/installation/repositories` is a read of "Look up": the pattern is `/installation/token`, not
   `/installation/**`.)
2. **Instance administration** (all; the Enterprise Server's, harmless on github.com): `/admin/**`,
   `/enterprise/**`, `/setup/**`, `/manage/**`, `/scim/**`, `/users/*/site_admin`, `/users/*/suspended`. 7
   entries. On Enterprise Server `/setup/**` and `/manage/**` are at the root of the host (without `/api/v3`).
3. **Secrets in settings** (all): `/repos/*/*/actions/secrets/**`, `…/actions/variables/**`,
   `…/actions/organization-secrets`, `…/actions/organization-variables`, `…/dependabot/secrets/**`,
   `…/codespaces/secrets/**`, `…/environments/*/secrets/**`, `…/environments/*/variables/**`,
   `…/agents/secrets/**`, `…/agents/variables/**`, `/orgs/*/actions/secrets/**`, `/orgs/*/actions/variables/**`,
   `/orgs/*/dependabot/secrets/**`, `/orgs/*/codespaces/secrets/**`, `/orgs/*/private-registries/**`,
   `/orgs/*/agents/secrets/**`, `/orgs/*/agents/variables/**`, `/user/codespaces/secrets/**`,
   `/repos/*/*/hooks/**`, `/orgs/*/hooks/**`, `/repos/*/*/secret-scanning/**`, `/orgs/*/secret-scanning/**`. 22
   entries.
4. **Who may do what** (writes): `/repos/*/*/collaborators/**`, `…/invitations/**`, `…/branches/*/protection/**`,
   `…/rulesets/**`, `…/transfer`, `…/actions/permissions/**`, `…/environments/**`, `…/import/**`, `/repos/*/*`
   (repository settings and deletion, PATCH and DELETE; the GET is "Look up"), `/orgs/*/rulesets/**`,
   `/orgs/*/members/**`, `/orgs/*/memberships/**`, `/orgs/*/teams/**`, `/orgs/*/invitations/**`,
   `/orgs/*/outside_collaborators/**`, `/orgs/*/organization-roles/**`, `/orgs/*/custom-repository-roles/**`,
   `/orgs/*/security-managers/**`, `/orgs/*/actions/permissions/**`, `/orgs/*/actions/runner-groups/**`, `/orgs/*`
   (settings and deletion), `/teams/**`. 22 entries. Anything else of the kind (pages, topics, interaction
   limits, security settings of one repository) goes to "Other changes" and is asked about each time.

There is no GraphQL entry: GraphQL is a tool here (§GraphQL queries and §The GraphQL mutations).

## GraphQL queries

`graphql_queries` holds one route `graphql_query` (POST `/graphql`, `/api/graphql` on Enterprise Server,
`graphql: query`, `connect_methods` as 2.9.0), on by default as today and in Reader (Q-P6-GL2-3). It matches only a
document read for certain as queries (every operation that could execute); a missing, truncated or unparsable
body, a subscription or any doubt is a mutation (`07`), so it can never reach this tool. A document that
mutates through a query-shaped field does not exist in GraphQL. The route reads whatever the token reads, wider
than the REST families; a person who wants less turns the tool off, and `gh` stops working with it.

**What a person is told (D-574).** The tool is named for the decision, not the mechanism: **"Read anything the
account can read"**; the word GraphQL is in its description and under Technical details only. Its line in the
access table carries the sentence "While this is allowed, the read lines above do not limit what the agent
reads", and the Reader role's description says "Reads everything the connected account can read; changes
nothing", because that is what Reader is on GitHub. So the four read lines are a real limit only for a person
who turns this one off (and gives up `gh`); the spec does not pretend otherwise. "Other reads" stays the REST
remainder, off by default. Changes are not affected: every mutation is a named route of a write tool or "Other
changes".

## The GraphQL mutations

A route id is `[a-z][a-z0-9_]*`, so the id of a field's route is `gql_` and the field in snake_case (`addComment`:
`gql_add_comment`; `enablePullRequestAutoMerge`: `gql_enable_pull_request_auto_merge`, the longest, 36
characters). A mutation document is matched by its **top-level field**. A named route has `graphql: mutation` and
`graphql_fields: [one field]`, and matches a document read for certain with exactly one operation whose selection
is exactly that field (an alias does not rename it; several fields, several operations, a fragment at the top, or a
document that cannot be read for certain match no named route). Every other mutation, and all of those doubts, are
`other_changes_graphql`: always asks, document and variables shown whole (`whole: true` on the `variables` object
renders it as compact JSON). The fallback is declared after every named mutation route (the linter proves it, and
`fallback_not_last` holds because it is in the group's last tool). Its path `/graphql` is not a `**` family: that is
`fallback_path_not_family`'s one exception, for a `graphql` route, which `09` has to state.

Each named route sends `{query, operationName, variables}` only (`json_only`, `refuse_query`, `allow_keys: [query,
operationName, variables]`; a batch array is refused) and has a card: title "make a GraphQL change: <words>",
fields **Change** (`source: words`), **Document** (`/query`, `whole: true`) and **Variables** (`/variables`,
`whole: true`). The card of 2.9.0 showed the operation name and the field names only, not the variables.

The 41 fields, from the mutations the `gh` command sends (read from `api/*.go` and `pkg/cmd/**` of `cli/cli`,
trunk, 2026-12-06: 66 distinct mutation fields: 40 mapped here, 26 not), plus `submitPullRequestReview` of the proposal:

| Tool | Mutation fields (route `gql_<field in snake_case>`) | `gh` commands |
|---|---|---|
| `comment` (4) | `addComment`, `updateIssueComment`, `addDiscussionComment`, `updateDiscussionComment` | `issue comment`, `pr comment` (also `--edit-last`), discussions |
| `change_issues` (18) | `createIssue`, `updateIssue`, `closeIssue`, `reopenIssue`, `addLabelsToLabelable`, `removeLabelsFromLabelable`, `replaceActorsForAssignable`, `updateIssueIssueType`, `pinIssue`, `unpinIssue`, `lockLockable`, `unlockLockable`, `addSubIssue`, `removeSubIssue`, `addBlockedBy`, `removeBlockedBy`, `createDiscussion`, `updateDiscussion` | `issue create`, `edit`, `close`, `reopen`, `pin`, `lock`; labels and assignees of `issue`/`pr edit` |
| `change_pull_requests` (10) | `createPullRequest`, `updatePullRequest`, `closePullRequest`, `reopenPullRequest`, `markPullRequestReadyForReview`, `convertPullRequestToDraft`, `requestReviews`, `requestReviewsByLogin`, `revertPullRequest`, `disablePullRequestAutoMerge` | `pr create`, `edit`, `close`, `reopen`, `ready`, `revert`, `merge --disable-auto` |
| `review` (2) | `addPullRequestReview`, `submitPullRequestReview` | `pr review` (`submitPullRequestReview` is not sent by `gh`; it is the proposal's) |
| `merge` (2) | `mergePullRequest`, `enablePullRequestAutoMerge` | `pr merge`, `pr merge --auto` |
| `change_code` (2) | `createLinkedBranch`, `updatePullRequestBranch` | `issue develop`, `pr update-branch` (the second adds a commit to the pull request's branch) |
| `delete_or_overwrite` (3) | `deleteIssue`, `deleteIssueComment`, `deleteDiscussionComment` | `issue delete`, `comment --delete-last` |

**Not mapped, so "Other changes" (always asks)**: `transferIssue`, `archiveRepository`, `unarchiveRepository`,
`createRepository`, `cloneTemplateRepository`, `updateRepository`, and every Projects (v2) mutation:
`addProjectV2DraftIssue`, `addProjectV2ItemById`, `archiveProjectV2Item`, `clearProjectV2ItemFieldValue`,
`copyProjectV2`, `createProjectV2`, `createProjectV2Field`, `deleteProjectV2`, `deleteProjectV2Field`,
`deleteProjectV2Item`, `linkProjectV2ToRepository`, `linkProjectV2ToTeam`, `markProjectV2AsTemplate`,
`unarchiveProjectV2Item`, `unlinkProjectV2FromRepository`, `unlinkProjectV2FromTeam`,
`unmarkProjectV2AsTemplate`, `updateProjectV2`, `updateProjectV2DraftIssue`, `updateProjectV2ItemFieldValue`
(26 fields). `gh project …`, `gh repo create` and the like therefore ask every time under any grant; naming a
"Change projects" tool is for later (Open points). `gh api graphql` with any document is the fallback unless it is
exactly one mapped field.

This closes 2.9.0's way around `merge_pull`: `mergePullRequest` and `enablePullRequestAutoMerge` are Merge, which
asks first.

## What stays as today, per route

Stated once: `refuse_query` and the body checks of every named write, with the card showing every member (the
FIX-348 rule that a card never shows less than is sent); `number_segments` on every write's number (digits only);
the Git LFS answer shape (no header that holds a credential, no upload action elsewhere than on this server,
`own_server_actions`, FIX-348); `git_lfs_force_unlock` named by `force: true`; a REST path cannot pass as git;
`except_path: "/api/**"` on the Enterprise Server's git routes; no query string on writes; the CI and CODEOWNERS
warnings on commit-like writes (`write_contents`, the refs, `create_release`), which the follow-ups of FIX-341 and
FIX-348 asked for on `dispatch_workflow`, `rerun_workflow_run`, `rerun_failed_jobs` and `create_commit_status`
as well, and which this version gives them. A near miss of a named route (a number that is not plain digits, a
refused query or body, a `force` that is not a boolean, a document of two fields) is refused, never passed to a
fallback.

## Pushes

As in `26 §Pushes`, for `github.com` (host `github.com`) and Enterprise Server (`{instance}`, `except_path:
"/api/**"`) alike: `change_code` holds `git_push` (`git: push`,
GET and POST, `push_updates: plain`); `delete_or_overwrite` holds `git_push_delete` (POST, `push_updates:
destructive_or_unreadable`: a delete, a tag that is moved, or a list not read for certain, D-575). The card of each is the owner and repository fields of 2.9.0 plus `{ label: Branches and
tags, source: push_updates }`, and the fixed line "A forced update looks like any update; no file is shown."

## Operations index

- Generated from the description (OpenAPI 3; no conversion) limited to the named routes and read families (about 131
  reads on github.com) and the named writes, never "Other" and never a refused path; the overlay of today's
  `agent/github/operations.json` keeps its entries, naming the **route id** in the field `route` where it names a tool id
  (its `tool` follows from the route, `24 §3.5`). New entries: `delete_ref`, `update_ref`.
- **3.0.1 (FIX-362).** The index lists only what the write routes take: the overlay narrows the bodies of
  `actions_create_workflow_dispatch`, `issues_create`, `issues_update`, `pulls_create` and `pulls_create_review`
  (it no longer lists `return_run_details`, `status`, `assignee`, `issue_field_values`, `parent_issue_id`,
  `duplicate_issue_id`, `head_repo`, `issue` or `comments`, which the routes refuse), gives `issues_add_labels` its
  `labels` field, types `milestone` as an integer, and `update_ref` has no `force` (a forced move is the
  `update_ref_force` entry, which asks a person). Tools, routes and roles are those of 3.0.0.
- GraphQL: no operations file entry for a mutation (GraphQL is not listed in an operation index); the agent
  instructions say that `gh` works and which commands ask.
- The agent instructions drop "any other path or method is refused" for the API host (it now reaches the fallbacks)
  and say what "Other changes" is, without internal references.

## The upgrade from 2.9.0

Conversion at activation (`07 §Grants`), per app, on the same rule as `26 §The upgrade`:

| New tool | Old tools that map to it |
|---|---|
| `read_issues_pulls`, `read_code`, `read_workflows`, `look_up`, `graphql_queries` | the old read tools of the table above (`git_lfs_fetch` through `replaces`) |
| `comment` | `create_issue_comment`, `create_pull_review_comment`, `reply_pull_review_comment`, `graphql_mutation` |
| `change_issues` | `create_issue`, `update_issue`, `add_issue_labels`, `remove_issue_label`, `graphql_mutation` |
| `change_pull_requests` | `create_pull`, `update_pull`, `request_reviewers`, `graphql_mutation` |
| `review` | `create_pull_review`, `submit_pull_review`, `graphql_mutation` |
| `change_code` | `write_contents`, `create_ref`, `create_release`, `create_commit_status`, `git_push`, `git_lfs_push`, `graphql_mutation` |
| `run_workflows` | `rerun_workflow_run`, `rerun_failed_jobs`, `cancel_workflow_run`, `dispatch_workflow` |
| `merge` | `merge_pull`, `graphql_mutation` |
| `delete_or_overwrite` | `git_lfs_force_unlock`, and by `replaces` `git_push`, `graphql_mutation` |
| `other_reads`, `other_changes` | none: blocked after the upgrade (`other_changes` always asks when named) |

A full grant stays full; "always allowed" exceptions convert the same way; hand-written rules that name old ids
become inert and are listed in the warnings panel. For people: Merge asks first even under "Change without
asking"; a grant that allowed `graphql_mutation` now has each of the seven tools mapped to it limited by the
REST tools it also needed, so nothing is allowed that was not and a mixed line asks. Tools reaching further for
people who already allow them (`update_ref`, `update_tag_ref`, `delete_ref`, `update_ref_force`, `git_push_delete`, the mapped
mutations) are reported in the upgrade comparison.

## To check on github.com and on a GitHub Enterprise Server

Not verifiable from the description:

1. Whether `temp_clone_token` is ever filled (github.com, and the supported Enterprise Server versions), as which
   user, and whether any other route returns a repository entity without `answer_drop` (the routes that carry it are
   listed under Answer reduction).
2. Every refused path with a different case, `%`-encoded letters, a double or trailing slash, and on Enterprise Server
   with `/api/v3` missing or doubled; that GitHub does not route `/repos/o/r/hooks` through another spelling.
3. Each family: one GET per listed operation; no credential-bearing member in any answer of a named family (walk
   the real answers).
4. The mutation map: every one of the 41 fields through `gh` against a test repository (field, document shape, the
   card text); documents with an alias, with two fields, with a fragment, with a variable-only field, and with
   `operationName` that does not match; a batch array; GHES versions that lack a field (`requestReviewsByLogin`,
   `addSubIssue`) and the fallback they then take.
5. `update_ref` and `update_ref_force` bodies; `create_pull`'s body with a fork (`head: "user:branch"`), `type` and
   `milestone` of issues, `committer` and `author` of a file write.
6. Pushes: create, update and delete of a branch and a tag, several refs, push options, a signed push, an LFS push
   beside it, on github.com and on Enterprise Server.
7. `connect_methods` on routes (`get_authenticated_user`, `list_user_repos`, `list_installation_repos`): an
   installation token has no user.
8. That the GitHub App's installation token can use the families it is allowed (permissions differ per route).
9. The description for the oldest supported Enterprise Server version imports within the operations limit.
