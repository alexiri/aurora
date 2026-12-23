---
name: jira-dc-search
description: "Search Jira Data Center issues with JQL, and look for existing issues before filing one"
---

# Search Jira issues, and look before you create

Use for "find the issues about X", "what is open in project ABC", and before filing any new issue.

## The call

```sh
aurora-agent call jira-dc search_issues 'jql=project = ABC AND statusCategory != Done ORDER BY updated DESC' fields=summary,status,updated maxResults=50 --out /tmp/aurora-agent/s.json
```

Query parameters are bare `name=value` arguments (there is no `--query`); `aurora-agent describe jira-dc
search_issues` lists them. Quote an argument that has spaces. `fields=` limits what comes back (without it
every field of every issue is returned, which is large). The answer has `total`, `startAt`, `maxResults` and
`issues`: when `total` is more than the issues returned, ask for the next page with `startAt=50`, `100`, and so on.

## Links on a ticket

A ticket's web links (the GitLab commits and merge requests GitLab adds to it, other pages) are not in the
changelog or the comments, and `fields.issuelinks` holds links to other Jira issues, not web links. Read them with:

```sh
aurora-agent call jira-dc list_issue_remote_links issueIdOrKey=ABC-123 --out /tmp/aurora-agent/links.json
```

The answer is a list (empty when the ticket has none). Each link has `object.url` (the address),
`object.title`, and `application.name` (the system that added it, such as GitLab; it can be empty for a plain
link). A GitLab merge request address names its project: `…/<group>/<project>/-/merge_requests/<iid>`, so you can
then read that merge request with the GitLab app. A ticket you cannot see answers `404`.

## JQL you will need

- Open issues: `statusCategory != Done`. Do not list status names; they differ between projects.
- `labels = ops`, `assignee = currentUser()`, `updated >= -7d`, `created >= -30d`, `ORDER BY updated DESC`.
- `text ~ "disk"` searches summary, description, comments and more; `summary ~ "disk"` only the summary.
  Several words: `text ~ "disk" OR text ~ "quota"`. An exact phrase needs inner quotes: `text ~ "\"disk full\""`.
- Text search reserved characters are `+ - & | ! ( ) { } [ ] ^ ~ * ? \ :` (and `/`). They are not indexed;
  searching for a path or an error message verbatim finds nothing or fails. Search for its words.
  `*` and `?` are wildcards: `text ~ "dis*"`.
- A `400` from the search shows the JQL error; fix the query rather than retrying it.

## What a search can get wrong

- Search reads an index that can be behind the issue itself, and nothing in the answer says so. Use it to **find**
  issues; before you act on one or report its state (comment, move, "this is closed"), read it with `get_issue`.
- An empty or surprisingly short answer is not proof that nothing matches: search once more with a wider condition
  before you say so. If a search stays wrong for long, tell the person: a Jira administrator can check the index.
- Times: prefer relative ones (`updated >= -30m`, `-2h`, `-7d`). A written date-time (`"2026-01-31 14:00"`, to the
  minute, with no way to give a zone) is read in the connected account's time zone (`timeZone` in `get_myself`), not
  yours or UTC, and a time still ahead there finds nothing, without an error. Times in answers carry their own offset,
  which may be another zone: convert before you write one into JQL.
- A check that runs regularly looks back further than its interval (every hour: `-2h` or more) and skips what it has
  already handled, so that a late index loses nothing.

## Before filing: search broadly

Run the script with broad words: the component, the host, the product, the key word of the error, not an
exact path or message. Tickets are written in people's own words, and an exact phrase misses them.

```sh
"$SKILLS_DIR/jira-dc-search/scripts/jira-find-similar" --project ABC disk quota demo-host
"$SKILLS_DIR/jira-dc-search/scripts/jira-find-similar" --project ABC --label my-agent    # your own open issues
```

It searches the open issues of the project that match any word (`--include-done` for finished ones too,
`--max N`, `--account A`), prints the JQL it sent, the count, and one line per issue: key, status, updated,
labels, summary. Words are quoted for you; reserved characters are dropped.

- A match that is the same problem: comment on it (`jira-dc-create-issue` has the comment steps) or tell the
  person; do not file a second one.
- A related one: file the new issue and mention it in the description (`Related: ABC-123`).
- Quote the printed JQL when you report the search.
