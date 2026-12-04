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
`per_page=100&page=1` before walking them all.

## Request bodies and errors

- Send write bodies as JSON with `-H 'content-type: application/json'`, so the approval can show
  what a change does.
- `401` means the connection has no valid credential; `403` that the token's scope or the person's role
  does not allow it; `404` that the project does not exist **or is not visible**; `409` and `422` come
  with a `message` that names the field.
- A refusal by Aurora (policy or approval) has a JSON body with `error.code`; read it and tell the person.

## Common requests

| Task | Request |
|---|---|
| Find a project | `GET /api/v4/projects?search=<words>&membership=true` |
| Merge requests | `GET /api/v4/projects/$P/merge_requests?state=opened` |
| One merge request's diffs | `GET /api/v4/projects/$P/merge_requests/<iid>/diffs` |
| Issues | `GET /api/v4/projects/$P/issues?state=opened&labels=<l>` |
| A file at the repository root, by name | `GET /api/v4/projects/$P/repository/files/<name>/raw?ref=<branch>` |
| A file in a folder, by its blob id | `GET /api/v4/projects/$P/repository/blobs/<id>/raw` (see below) |
| Pipelines and jobs | see the `gitlab-pipeline-failed` skill |

`iid` is the number shown in the web UI (per project); `id` is the global id. `tools.md` lists the operations
the catalogue covers and what you are allowed to do with each; a request that matches none is refused.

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
