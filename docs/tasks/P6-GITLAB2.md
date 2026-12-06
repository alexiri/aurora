# P6-GITLAB2: GitLab 2.0 and GitHub 3.0, tools as capabilities — **proposal — phase 6**

> **Status: proposal (2026-12-06), design accepted (D-572); the six questions answered the same day (D-573: "4. Do
> it in this brief. All other recommendations accepted": every recommendation, and a push's branches are part of
> this step, not a later one). Next: the spec batch and the briefs, then the owner's go to build.** How it came
> about, the same
> day: the owner asked for an approve tool (FIX-352), an unapprove tool (FIX-353) and a group-wide merge request
> search (FIX-354), each a release of the GitLab app; on why approving was refused at all: "I'm wondering if that's
> really the right call now, it's not very code-mode, is it?"; on more search tools: "I'm a bit worried about the
> gitlab app being so tool-heavy"; then: "We can take the opportunity to rethink the gitlab app completely and go
> for a 2.0. I'm not worried about existing grants, they can change." On the design below: "This sounds perfect. I
> accept all your recommendations, and yes, GitHub needs to move in the same step. Go ahead and write up the
> proposal."

## Goal
A person decides about **what an agent may do** on GitLab or GitHub (comment, review, change code, merge), in about
a dozen lines. An agent reaches **any endpoint inside what it was allowed**, without waiting for an app release.
Nothing is sent that its approver could not see, and what is refused is refused by name, not by omission.

## Today
- **One tool per endpoint.** GitLab 1.20.0 has 32 read and 25 write tools; GitHub 2.9.0 has about 50 and 25, twice
  (the `github` and `github-ghes` apps). A tool is at once the permission a person sets, the request shape the gateway
  checks, the card, and the name in the log (`09 §3.4 tools`, `approvals`).
- **What no tool names is refused** under every grant (`grants.block_untooled`: GitLab since 1.14.0, FIX-341; GitHub
  since 2.9.0, D-565). The reason stands: a request with no tool has no card, and no rule can name it. The effect is
  that the catalogue is the ceiling of what an agent can do. Each missing endpoint is a manifest entry, a typed
  operation, tests, a verbatim copy of the previous manifest and a version: GitLab went 1.17.0 → 1.20.0 on 2026-12-06
  for four small tools.
- **People get a long list.** The access table (`14 §Access`, "What exactly?" / Custom) lists every tool; a new tool
  arrives blocked in a custom grant (`07 §Grants`), so each addition sends people back to tick it.
- **It is not the agent's context that suffers.** An app costs one index line, and operations are found with
  `aurora-agent search` (`24`, D-295, D-296). Fifty or five hundred operations cost an agent the same.
- **What the platform already has** (so this is less new than it looks):
  - a request is the **first** tool that matches, in declaration order (`09 §Which tool a request is`), so a broad
    pattern declared last is already a fallback;
  - a tool may hold `routes`, each with its own `refuse_query`, `body_check` and `answer_shape` (`09 §3.4`, used by
    the Git LFS tools; today a route is matched by how the path ends, `tail`);
  - a card field may apply to one address only (`at:`), and the `graphql` card decoder reads a mutation's
    `operation_name` and `field_names`;
  - an app-level `refuse` block (request headers, parameters, token scopes; FIX-339);
  - a write tool may ask by default (`approval: ask`, D-397): it asks even under "Change without asking" unless the
    person sets that line to Allowed;
  - `aurora plugin import-openapi` writes an operations file and a tool skeleton from an OpenAPI 3 document (`24 §10`);
  - three access choices per agent and account: Read only, Ask before changes, Change without asking (D-344).
- **GitHub differs in one way that matters.** It has GraphQL as tools: `graphql_query` (a read) and
  `graphql_mutation` (a write). The `gh` command uses GraphQL for most of what it does, so a person who sets
  `merge_pull` to Blocked or Asks is stepped around by a `mergePullRequest` mutation when `graphql_mutation` is
  allowed. GitLab's GraphQL is refused.

## Proposal

### 1. A tool is a capability; an endpoint is a route inside it
- A **tool** is a thing a person allows, is asked about, or blocks. It has a name in a person's words and a list of
  **routes**.
- A **route** is one request shape: host, path pattern (with `number_segments`), methods, or the `git` / `graphql` /
  `when_body` classifiers that exist today, plus its own `refuse_query`, `body_check`, `scopes`, `answer_shape`
  and **card**. Routes have ids. **Today's tool ids become route ids** (`merge_merge_request`, `create_issue_note`,
  …), so the cards (`approvals.<id>`), the typed operations and the request fixtures keep their names, and the
  request log, the trace and the approval record say both: tool `merge`, route `merge_merge_request`.
- Grants, rules, "Always allow" and the access table work on **tools**. Routes are not grantable one by one. A card
  that offers "Always allow" names what it will cover ("Always allow: Comment — comments, discussions and replies on
  issues, merge requests and commits"), because it now covers more than the one request shown.
- A read tool may be a **family of paths** (`/api/v4/projects/*/merge_requests/**`, GET only) instead of a list of
  endpoints. A new GitLab sub-endpoint under a family works the day GitLab adds it. Named routes inside a family
  exist only where the agent's index wants a typed operation; they add no permission.
- Everything learned in FIX-338..FIX-346 stays, per route: a write's card shows everything it sends or the request is
  refused; JSON bodies only, no query string on writes; digits-only numbers; format suffixes refused; no `%2F`; a
  REST path cannot pass as git; warnings on CI and CODEOWNERS files; no `sudo`, no other token.

### 2. GitLab 2.0.0: fourteen tools

| Tool (name people see) | Group | Routes | Default |
|---|---|---|---|
| **Read issues and merge requests** | read | families: a project's issues, merge requests, labels, milestones, search; a group's issues, merge requests, labels, milestones, search; the account-wide `/issues`, `/merge_requests`, `/todos` | allowed |
| **Read code** | read | family: a project's `repository/**` (files, tree, blobs, commits, tags, branches, compare), releases; `git fetch`; LFS downloads and lock checks | allowed |
| **Read pipelines and jobs** | read | families: a project's pipelines and jobs (job logs and artifacts included), environments, deployments | allowed |
| **Look up people, groups and projects** | read | `/user`, `/users`, `/users/*` (those three only), `/groups`, `/groups/*`, a group's projects, subgroups and members, `/projects`, `/projects/*`, a project's members | allowed |
| **Comment** | write | notes, discussions and replies on issues, merge requests and commits (suggestions in a comment included) | by the grant |
| **Change issues** | write | create, update, close an issue | by the grant |
| **Change merge requests** | write | create, update, close a merge request | by the grant |
| **Review** | write | approve, withdraw an approval | by the grant |
| **Change code** | write | a `git push` that creates branches and tags or updates branches (§9), LFS uploads and own locks, commits and file writes over the API, applying suggestions, creating a branch, a tag or a release (D-575) | by the grant |
| **Run pipelines** | write | start, retry and cancel a pipeline; play, retry and cancel a job | by the grant |
| **Merge** | write | merge a merge request | asks first (`approval: ask`) |
| **Delete or overwrite** | write | delete a branch or a tag (over the API, or by a `git push`, §9), move a tag to another commit (D-575), a commit over the API with `force`, release another person's file lock | asks first |
| **Other reads** | read | any other `GET` under `/api/v4` that is not refused (§3) | **off** unless a person switches it on |
| **Other changes** | write | any other write under `/api/v4` that is not refused (§3) | **always asks**, raw card (§4) |

Every read listed as missing on 2026-12-06 (the account-wide lists, one commit, a commit's merge requests and refs,
tags, compare, releases, users, members, labels, issue ↔ merge request links, a group's issues) falls inside the four
read tools with no new tool. FIX-352, FIX-353 and FIX-354's tools become routes of Review and of Read issues and
merge requests.

**Not what was said in the design discussion: a force push.** The gateway sees a `git push` as one request and
cannot tell a forced one from a fast-forward (that needs the repository's history). GitLab's protected branches
decide it, as today. "Delete or overwrite" holds what the gateway can see, which includes a push that deletes a
branch or tag (§9).

### 3. Refused, by name
Today "refused" means "no tool matched". With fallback tools it has to be said. The app's `refuse` block gains
**paths** (method and pattern), refused before any tool is tried, under every grant, and matched with the same
hardening as tools (a format suffix or an odd number does not escape it):
- **GraphQL** (`/api/graphql`) on GitLab. GitHub: §5.
- **Tokens and identities:** personal, project, group and impersonation tokens; deploy tokens and keys; SSH and GPG
  keys; OAuth applications; `/admin/**`.
- **Secrets in settings:** CI/CD variables (project, group, instance, pipeline schedules), pipeline triggers and the
  trigger-pipeline route, webhooks, integrations, secure files, runners (registration and authentication tokens).
- **Who may do what** (writes only; reads are in "Look up" or "Other reads"): members, protected branches and tags,
  approval rules, push rules; editing, deleting, archiving, transferring, importing or exporting a project or group.
  Changing who may do what, and removing a project, stay a person's job (Q-P6-GL2-5, answered).

Two more rules keep a fallback from becoming a way around a named route:
- **A near miss is refused, not passed on.** A request that would be a named route but for its hardening (a format
  suffix, a number that is not plain digits, a refused query or body) is refused as today. It never falls through to
  "Other reads" or "Other changes". So a rule that blocks Merge is not answered by `…/merge.json`.
- **A fallback takes what no named route could be**, and nothing else: it is tried last, and the linter proves each
  fallback is declared after every named tool of its group.

To check in the spec, on a real GitLab CE: every family and every refused path; whether `GET /projects/:id` still
returns `runners_token` to a maintainer on the versions we support (if so, the route gets an `answer_shape`).

### 4. Three new behaviours of a tool
- **`default: off`.** A tool that the three access choices and a whole-connection ("full") rule do not include: it
  is allowed only by a rule that names it (the access table, a custom grant, a hand rule). "Other reads" has it. It is
  the read-side mirror of `approval: ask` (D-397). A read-only connection may still use it when named (it is in the
  read group).
- **`approval: always`.** Stronger than `ask`: every request is held, "Always allow" is not offered, and the access
  table shows "Asks you" with no Allowed choice (Blocked stays). "Other changes" has it: allowing it ahead of time
  would be allowing everything, which is what "full" used to mean and D-565 removed.
- **The raw card.** A card source for a request no route describes: method, the decoded path, the query string,
  and the body, each **whole** (`card_text_not_whole` otherwise). JSON bodies only (and none); a form, multipart or
  binary body is refused, so uploads do not go through "Other changes". The title says what it is: "a GitLab request
  Aurora has no description for".

### 5. GitHub 3.0.0 (`github` and `github-ghes`), the same shape
The same tools with GitHub's words (pull requests; "Run workflows" covers re-run, cancel, dispatch; "Change code"
adds `write_contents`, `create_ref`, creating a release and setting a commit status; "Review" is creating and
submitting a pull request review, review comments and replies go to Comment; requesting reviewers and labels go to
Change pull requests / Change issues). Read families: a repository's issues, pulls, labels, milestones; its contents,
commits, git objects, branches, tags, releases, compare; its actions (workflows, runs, jobs, artifacts), check runs
and suites, statuses; users, organizations, repository lists, the searches, the rate limit. Refused by name: the
same classes (tokens and keys, Actions and Dependabot secrets and variables, webhooks, deploy keys, collaborators and
teams, branch protection and rulesets, repository settings, delete and transfer, `/admin/**` on Enterprise).

**GraphQL on GitHub** (it cannot simply be refused: `gh` needs it):
- `graphql_query` stays a read route. It reads whatever the token can read, wider than the families, so it sits in
  its own read tool, **GraphQL queries**, on by default as today and in the Reader role (Q-P6-GL2-3, answered).
- A mutation is classified by its **top-level field names** (the reader the `graphql` card decoder already has). A
  document with exactly one mutation field that the package maps (`addComment` → Comment, `createPullRequest` →
  Change pull requests, `addPullRequestReview` / `submitPullRequestReview` → Review, `mergePullRequest` → Merge, the
  dozen `gh` uses) is that tool, with a card for it. Any other mutation, several fields in one document, or a
  document that cannot be read for certain is **Other changes**: always asks, the document and variables shown whole
  (Q-P6-GL2-2, answered: the mutations `gh` uses are mapped in the same step). This closes today's way around
  `merge_pull`.

### 6. What agents see
- **Operations index.** Generated with `aurora plugin import-openapi` from the vendor's description, limited to what
  the tools can reach (the families and named routes), then a hand-kept overlay for the operations agents use most
  (better summaries, parameter notes, `%2F` warnings). Not the whole API: an operations file holds at most 2,000
  operations and 512 KiB (`AGENT_OPERATIONS_MAX`, `AGENT_OPERATIONS_FILE_MAX`), and listing what "Other changes" could
  reach would advertise the escape hatch as the normal way (Q-P6-GL2-6, answered). GitLab publishes its wider description in
  Swagger 2 form; the import reads OpenAPI 3, so the spec says whether the import learns Swagger 2 or the package
  build converts it.
- **Skills** stay task-shaped (review a merge request, a failed pipeline, line comments, suggestions, a ticket's
  merge requests, LFS). They gain small scripts for the common several-call jobs, as the Grafana app has: one command
  for "everything needed to review this merge request" (the merge request, its diffs, discussions and the last
  pipeline), one for "this ticket's merge requests across a group".
- **An agent that hits "Other changes"** is told so in the refusal or hold text: what it sent has no description, a
  person will see the raw request, and a named operation exists if one does (`aurora-agent search`).

### 7. What people see
- The access table has fourteen lines (GitHub fifteen), each with one sentence. A line opens to show its routes
  ("Review: approve a merge request, withdraw an approval") for people who want the detail.
- **Roles** on top, for apps that declare them (`roles` in the manifest: a name, a sentence, a list of tools):
  **Reader** (the four read tools; GitHub also GraphQL queries), **Reviewer** (+ Comment, Review), **Contributor**
  (+ Change issues, Change merge requests, Change code, Run pipelines), **Maintainer** (+ Merge, Delete or
  overwrite, Other changes). "Other reads" is in no role.
- **Two controls** for an app that declares roles (Q-P6-GL2-1, answered). **Role** says which things the agent may
  do. The existing choice (D-344) says whether its changes ask: **Ask before changes** or **Change without asking**;
  it is not shown for Reader, which is today's Read only. Tools that ask first or always ask do so under either.
  An organization's limit on its accounts ("Agents may at most: …") gains "at most this role". Apps without roles
  keep the three choices as they are.

### 8. The upgrade
- Major versions (GitLab 2.0.0, GitHub 3.0.0). Tool ids change, so the activation converts every grant in the same
  transaction, as `custom_only` conversions do (`09 §10`, audit row `grant.converted_by_app`, the permissions review
  shows the count):
  - a **full** grant stays full (now: every tool except those `default: off`; `always` tools ask);
  - a **custom** grant: a new tool is Allowed if every old tool that became one of its routes was Allowed; Asks you if
    at least one was Allowed or Asks you; Blocked otherwise. Nothing becomes allowed that was not; a mixed line asks.
    The "always allowed" exceptions under Ask before changes convert the same way.
  - Merge now asks first even under "Change without asking" (it did not before): the review says so.
- Hand-written rules that name old tool ids match nothing after the upgrade; the warnings panel lists them (it does
  today for removed tools).
- The upgrade comparison (`aurora-registry` diff) works per route: a route added to a tool people already allow is
  reported as that tool reaching further; a route moving from "Other changes" (always asks) into a named tool is
  reported the same way.
- From the owner's go until this ships, **no new per-endpoint tools** for GitLab or GitHub, except to fix something
  broken.

### 9. A push says which branches (Q-P6-GL2-4: in this step, the owner's answer)
Today a push card shows the group or user and nothing else, and every push is one tool. A push request starts with
its list of updates, one line per branch or tag: the old commit, the new commit and the name. The gateway reads
that list (not the commits that follow it) for every app with a `git: push` route, GitLab, GitHub and GitHub
Enterprise alike:
- **The card lists each branch and tag** with what happens to it: created, updated or deleted, and the repository
  whole. A push of more names than a card lists is refused, with the limit in the message, not cut.
- **A push that deletes a branch or tag, or moves a tag, is "Delete or overwrite"** (asks first), also when the
  same push updates others. A branch that moves is the normal case of a push; a tag that moves changes what a
  released version points to, and the gateway can see it in the list (owner, 2026-12-06, D-575). A push that only
  creates branches or tags and updates branches is "Change code". So a person who lets an agent push without asking
  is still asked before it removes a branch.
- **A list that cannot be read for certain** (a body that is compressed in a way the gateway does not read, a list
  longer than the buffer, a line that is not an update) makes the push "Delete or overwrite" with a card that says
  the branches could not be read. It is never treated as the milder tool.
- **What it cannot show:** a forced update looks like any update (§2), and the card shows no file (as today; the CI
  and CODEOWNERS warnings stay on commits and file writes over the API). The card says both in one line.
- The spec fixes the details against real clients (git over HTTPS as the sandbox image has it, a push with push
  options, a signed push, a push of many branches, an LFS push beside it) on GitLab CE and github.com.

### Rejected
- **Dropping `block_untooled` and nothing else.** Writes with no card under "Change without asking", GraphQL around
  every rule, administrator token routes open: what FIX-341 and D-565 closed.
- **One read tool for every `GET`.** A new secret-bearing read would be readable until someone refused it. Families
  fail closed for what is outside them; "Other reads" is the same thing, but opted into.
- **Keeping one tool per endpoint and adding only the fallbacks.** The fallbacks help agents; the access table stays
  sixty lines and every named addition still arrives blocked.
- **Per-route grants.** It is today's model again under another name.
- **GitLab GraphQL as a tool.** No command agents use needs it, and one endpoint that does everything defeats the
  cards. To revisit if GitLab retires REST routes.

## Questions for the owner (all answered 2026-12-06, D-573)
The owner: "4. Do it in this brief. All other recommendations accepted." So: Q-P6-GL2-1 (a), -2 (a), -3 (a), -5 (a),
-6 (a); and for Q-P6-GL2-4 more than was recommended: a push's branches are part of this step (§9), and GitLab 2.0.0
and GitHub 3.0.0 ship with it, not a later brief. The questions as they were asked:

- **Q-P6-GL2-1: Roles and the three choices.** The design said "four presets on top"; the dashboard already has
  Read only / Ask before changes / Change without asking (D-344) for every app.
  - (a) Recommended: two controls for apps that declare roles. **Role** says which things (Reader, Reviewer,
    Contributor, Maintainer); **Ask before changes / Change without asking** says whether they ask, and is hidden
    for Reader. An organization's limit ("Agents may at most: …") gains "at most this role".
  - (b) Roles only as one-click fills inside the Custom table; the three choices stay the only first-level control.
  - (c) Roles replace the three choices for these apps.
- **Q-P6-GL2-2: GitHub mutations.**
  - (a) Recommended: map the mutations `gh` uses to their tools in the same step; every other mutation is Other
    changes.
  - (b) Every mutation is Other changes (always asks): simpler, but `gh pr create` asks every time even under
    "Change without asking".
  - (c) Keep one "GraphQL mutations" tool a person may allow, as today (leaves the way around Merge).
- **Q-P6-GL2-3: GitHub GraphQL queries.**
  - (a) Recommended: its own read tool, in the Reader role and on by default as today; `gh` does not work without it.
  - (b) `default: off` like "Other reads" (agents use REST unless a person switches it on).
- **Q-P6-GL2-4: A push's branches.** Today a push card shows the group or user and nothing else. The names of the
  branches and tags a push creates, updates or deletes are readable at the start of the request.
  - (a) Recommended: a later brief in this proposal: the push card lists them, and a push that deletes a branch or
    tag is "Delete or overwrite". A forced update still looks like any update.
  - (b) Not now.
  - **Answer: neither. In this step** ("Do it in this brief"): §9, brief P6-GL2-3, before the two packages.
- **Q-P6-GL2-5: Settings and membership writes** (members, branch protection, approval rules, project settings,
  delete, transfer).
  - (a) Recommended: refused by name. Changing who may do what, and removing a project, stay a person's job.
  - (b) Other changes: always asks with the raw request.
- **Q-P6-GL2-6: How much of the API the index lists.**
  - (a) Recommended: what the named tools reach, plus the overlay. "Other reads" and "Other changes" are found
    through the vendor's documentation (`about.api_docs`).
  - (b) Everything the vendor describes, raising the operations limits.

## Relations
- **FIX-341, FIX-344, FIX-346, D-565:** kept and restated per route; `block_untooled` stays set (a request that is no
  route, no fallback's and not refused by name does not exist any more on the API host, but web pages and other hosts
  of the app are still untooled and blocked).
- **FIX-352, FIX-353, FIX-354** (D-569..D-571): become routes; their decisions hold, except that Merge asks first.
- **The unbriefed follow-ups of FIX-341/FIX-348** are absorbed: body checks for the older GitHub writes (every
  named route gets one), the CI warning on GitHub's dispatch, re-run and status writes, oddly written LFS addresses
  (the near-miss rule). The gateway-held GitHub LFS upload headers are separate and stay open.
- **P6-CARDLOOKUP:** lookups belong to a route's card, unchanged.
- **P6-FRICTION:** a count of holds and refusals on "Other changes" and "Other reads" per path is the list of routes
  worth naming next.
- **Other apps** (Atlassian, Microsoft 365, Grafana) keep one tool per endpoint until someone asks; the mechanism is
  not GitLab's (app format principle 1: needed by two apps, which GitLab and GitHub are).

## Briefs (the spec batch first; then the owner's go to build)
- **Spec batch:** `09` (routes with ids and path matchers, cards per route, `refuse.paths`, the near-miss rule,
  fallbacks, `default: off`, `approval: always`, the raw card, `roles`, GraphQL field classification, a push's
  update list as a classifier and a card source), `07` (grants, the evaluator's order, conversion), `06` (holds, the
  push's list in the body prefix), `14` (the access table, roles beside the two ask choices, the organization's limit
  by role, Always allow), `24` (operations from the vendor's description), `26` and the GitHub section; C and SEC
  rows; the exact families and refused paths of both apps, checked on a GitLab CE and on github.com.
- **P6-GL2-1** (Rust: `aurora-registry`, `aurora-policy`, gateway): routes inside tools, route ids in the log, trace
  and approvals, cards per route, the upgrade comparison per route. Opus security review.
- **P6-GL2-2** (Rust): `refuse.paths`, the near-miss rule, fallback tools, `default: off`, `approval: always`, the raw
  card. Opus security review.
- **P6-GL2-3** (Rust: gateway, `aurora-policy`, `aurora-summary`): a push's update list (§9): the card lists each
  branch and tag, a delete or an unreadable list is the stricter route, checked against real git clients. Opus
  security review.
- **P6-GL2-4A** (Rust API; split from P6-GL2-4 by the brief review, D-574): role grants, the organization's limit by
  role, the conversion at activation (grants, exceptions, block rules; waiting approvals expired; stored history
  read through route ids; agent templates name a role), what "Always allow" covers, the effective view per tool.
  Opus security review.
- **P6-GL2-4B** (web): the dashboard of `14 §17`: role beside the ask choice, one line per tool with its routes
  read-only, the raw and push cards, the limit by role, the conversion review. Tests move with the UI.
- **P6-GL2-5** (app): GitLab 2.0.0: tools, routes, refused paths, operations index and overlay, skills and scripts;
  every route and refusal, and pushes that create, update and delete, on a real GitLab CE.
- **P6-GL2-6** (app + Rust): GitHub 3.0.0 for both apps, mutation classification by field name with the mutations
  `gh` uses mapped.
- **P6-GL2-7:** the real journeys on a throwaway cluster (a review with approval, a ticket's merge requests, an
  unnamed read and an unnamed write through the fallbacks, a push that deletes a branch, the upgrade of an install
  with custom grants), and the operator's upgrade note.

Order: 1 → 2 → 3 in one lane (the registry, the evaluator and the gateway: nothing else in those crates beside it),
then 4A beside 5, then 4B and 6 (4B needs 4A's generated schema; 6 needs 4A and 5), 7 last.

**Brief review (2026-12-06, D-574).** The owner asked for the briefs to be reviewed against the design's rule, "a
tool is something a person decides about, and an API endpoint is not one". Each brief now states the rule and what
it means there, with a test for it; the rule is principle 9 of `09 §1`. What the review changed: P6-GL2-4 split in
two; a signed push is not read (always the stricter route); waiting approvals expire at a conversion; history
resolves old tool ids as route ids; templates name a role and their old tool lists never widen; GitHub's query tool
is named for the decision ("Read anything the account can read") and says that it lifts the limit of the read
lines; every non-fallback tool is in the widest role (`role_misses_tool`); the import belongs to P6-GL2-5;
handovers for templates and workspace skills.

## Numbers
D-572 (the owner's acceptance of the design and the go for this proposal), D-573 (the answers). C, SEC and migration
numbers are taken when it is specified.
