---
name: gitlab-api-conventions
description: "How the GitLab REST API v4 is addressed, paginated and rate-limited, and its errors; read before the first request"
---

# GitLab REST API v4 conventions

`$H` is the GitLab address shown with the account in `app.md`. Everything below goes through the
proxy with no credential and no `-k`. Several accounts: add the header
`x-aurora-connection-id: <connection id>` (see `app.md`).

## Addressing

- A project is `$P`: its numeric id (find it with `GET /api/v4/projects?search=<words>`). The
  gateway refuses an encoded slash (`%2F`) in any path with `ambiguous_path`, so a project or group
  cannot be addressed by its full path: use the id.
- Git over HTTPS: `https://$H/<group>/<project>.git`.

## Pagination

List endpoints return 20 items by default. Ask for more with `per_page=100` (the maximum) and walk the
pages with `page=<n>`; the response headers `x-next-page` (empty on the last page), `x-total-pages` and
`x-total` say where you are. Stop when `x-next-page` is empty. Large lists can be sampled with
`per_page=100&page=1` before walking them all. Before you conclude that something is missing, check every
page (`x-next-page`, or the `more` line of `aurora-agent call`) and read the saved answer file, not only the
printed preview.

## Request bodies and errors

- Send write bodies as JSON with `-H 'content-type: application/json'`, so the approval can show
  what a change does.
- Commits, file writes, new branches and new discussions take a JSON body and nothing else: no form
  and nothing in the address, a deletion of a file included. See "Commit and write files" below.
- `401` means the connection has no valid credential; `403` that the token's scope or the person's role
  does not allow it; `404` that the project does not exist **or is not visible**; `409` and `422` come
  with a `message` that names the field.
- A refusal by Aurora (policy or approval) has a JSON body with `error.code`; read it and tell the person.

## Common requests

| Task | Request |
|---|---|
| Find a project | `GET /api/v4/projects?search=<words>&membership=true` |
| Merge requests | `GET /api/v4/projects/$P/merge_requests?state=opened` |
| Is there already a merge request for a branch | `GET /api/v4/projects/$P/merge_requests?state=all&source_branch=<branch>` (or `iids[]=<iid>`) |
| One merge request's diffs | `GET /api/v4/projects/$P/merge_requests/<iid>/diffs` |
| Issues | `GET /api/v4/projects/$P/issues?state=opened&labels=<l>` |
| A file at the repository root, by name | `GET /api/v4/projects/$P/repository/files/<name>/raw?ref=<branch>` |
| A file in a folder, by its blob id | `GET /api/v4/projects/$P/repository/blobs/<id>/raw` (see below) |
| Pipelines and jobs | see the `gitlab-pipeline-failed` skill |

`state=opened` hides merged and closed merge requests. To find a particular one, filter by branch or iid with
`state=all`. A merge request opened from a fork targets this project and is in its list; one opened into another
project is in that project's list.

`iid` is the number shown in the web UI (per project); `id` is the global id. `tools.md` lists the operations
the catalogue covers and what you are allowed to do with each; a request that matches none is refused, with any
access: GraphQL, a path ending in `.json`, anything but the plain digits of an issue, merge request or
suggestion number (no suffix, no leading zero), and every other route.

## Merge requests for a ticket, across a group

A group can hold hundreds of projects; do not walk them one by one. Find the group, take its numeric `id`
(a subgroup cannot be named by its path, which has `%2F`), and list the merge requests of every project in it:

```sh
aurora-agent call gitlab list_groups search=<group name>
aurora-agent call gitlab list_group_merge_requests group=<id> search=<KEY-123> state=all per_page=100
```

`search` looks in the title and description. If nothing is found, a `source_branch=` guess matches the whole
branch name only; search the group instead:

```sh
aurora-agent call gitlab search_group group=<id> scope=merge_requests search=<KEY-123>
```

`scope` can also be `projects`, `issues`, `milestones` or `users`; `blobs`, `commits`, `notes` and `wiki_blobs`
need advanced search on the GitLab server and are refused without it. Check that each hit really refers to
the ticket: a key matches a longer one (`ABC-12` is inside `ABC-123`). Each hit carries its `project_id`
and `iid`, which the other operations take.

## Git LFS

A repository that stores large files with Git LFS works with a normal `git clone` and `git push`: where
`git-lfs` is installed, as it is in Aurora's sandbox, LFS files come down with the clone, so don't write the
LFS requests yourself. If an LFS download is refused or fails, the clone ends in a failed checkout;
`GIT_LFS_SKIP_SMUDGE=1 git clone …` gets the repository with pointer files instead. Downloading and the lock
check before a push go with cloning and fetching. Uploading objects, locking files and releasing your own locks are a separate
permission from the push, approved on their own: one push may ask for the upload list, each object and the push
itself. Releasing a lock by force (`git lfs unlock --force`) breaks another person's lock: it is asked about
on its own. Do it only when the person asks for it.

The answer to the LFS batch request carries no `Authorization` header and no other credential: send the object
requests to the `href` as given, with the headers the answer does give. Aurora adds the account's credential. An
`href` on another host (a server's object storage) is a request like any other to that host, with no GitLab
credential; if it is refused, tell the person that host has to be allowed.

## Pushing with git

A `git push` may wait for a person to approve it: git prints `remote:` lines saying it is waiting, and nothing has
been sent yet. If the push ends without approval (a person said no, or nobody answered in time), git prints why and
stops: tell the person, ask them to approve it, and push again once they have. Do not retry in a loop.

## Commit and write files

For anything larger than a few small files, use git: clone over HTTPS, commit and push. Over the API, a commit
takes `branch`, `commit_message` and `actions`, and optionally `start_branch`, `start_sha`, `force` (overwrites
the branch's history), `author_name` and `author_email`. Each action takes `action` (`create`, `update`, `move`,
`delete` or `chmod`) and `file_path`, and optionally `previous_path`, `content`, `encoding` (`text` or
`base64`), `last_commit_id` and `execute_filemode`. Anything else is refused, `start_project` included. An
`update` always sends `content` (the whole new file).

```sh
cat > commit.json <<'EOF'
{ "branch": "fix-typo", "start_branch": "main", "commit_message": "Fix a typo",
  "actions": [ { "action": "update", "file_path": "docs/setup.md", "content": "…the whole new file…\n" } ] }
EOF
aurora-agent call gitlab create_commit project=$P --body @commit.json
```

One file at the repository root can also be written with
`/api/v4/projects/$P/repository/files/<name>` (`POST` creates, `PUT` changes, `DELETE` deletes), with the JSON
body `branch`, `commit_message` and, as needed, `content`, `encoding`, `start_branch`, `last_commit_id`,
`author_name`, `author_email` and `execute_filemode`:

```sh
curl -s -X DELETE "https://$H/api/v4/projects/$P/repository/files/old.txt" \
  -H 'content-type: application/json' -d '{"branch":"fix-typo","commit_message":"Remove old.txt"}'
```

An approval lists each file with the size of its new content, not the content, and the whole commit message. A
commit of more than 100 files, or a message too long to show, is refused when it has to be approved. A request
body over 256 KiB is refused: push with git instead.

A branch is made with `aurora-agent call gitlab create_branch project=$P branch=<new> ref=<branch or sha>`.

## Read a file

A file at the repository root is read by its name:

```sh
aurora-agent call gitlab get_repository_file_raw project=$P file=README.md ref=<sha or branch> --out /tmp/aurora-agent/README.md
```

### A file in a folder

By name it would need its path encoded (`src%2Fmain.rs`), which the gateway refuses. Read it by its blob id
instead, in two calls: list its folder at the ref you want, then read the blob with the `id` of the file's entry
(the one with that `name` and `"type": "blob"`). For `src/main.rs`:

```sh
aurora-agent call gitlab list_repository_tree project=$P path=src ref=<sha or branch> per_page=100 --all --raw | jq -r '.[] | select(.name == "main.rs" and .type == "blob") | .id'
aurora-agent call gitlab get_repository_blob_raw project=$P sha=<that id> --out /tmp/aurora-agent/main.rs
```

For a merge request, the ref is its head commit: `head_sha` when the message that woke you gives it, else the
`head_commit_sha` of the first (newest) entry of `list_merge_request_versions`.

`--out <file>` writes the bytes as GitLab sent them; use it for a large or binary file, and read the part you
need from the file. One call saves at most 64 MiB of an answer and says when it cut it. For work on the whole
tree (searching many files, building, changing code) use git over HTTPS.

### A preview shows part of a list

`aurora-agent call` prints a short preview of an answer and saves the whole answer to a file; the preview of a
list shows only its first entries. A folder of eleven files can print as three. Read the saved file (the path is
printed with the preview) or add `--raw` to get the whole answer on standard output. A request without
`per_page` returns 20 entries; GitLab says there are more pages in its `Link` header, and `--all` reads every
page.

## What a person is asked

People allow GitLab by what an agent may do, not by request, and these are the words they see when a request
waits for them:

- **Change code** pushes branches and tags, commits and writes files, applies suggestions.
- **Merge** merges a merge request. It asks first unless the person chose otherwise.
- **Delete or overwrite** deletes branches, tags and files, and overwrites a branch or a tag by force. It asks
  first. A push that deletes a branch, or moves a tag, belongs here too.
- **Other reads** is off unless a person turned it on: reading something no other line of the list covers.
- **Other changes** is any other write. A person is shown the raw request (method, address and body) and decides
  on that; give a short reason with the request so they can.

`aurora-agent search gitlab <words>` finds the operation that does something GitLab can do (for example
`aurora-agent search gitlab create release`); `aurora-agent describe gitlab <operation>` shows its parameters.
When no operation fits, a write you send as a plain request goes through Other changes, and may be refused if a
person has not allowed it.
