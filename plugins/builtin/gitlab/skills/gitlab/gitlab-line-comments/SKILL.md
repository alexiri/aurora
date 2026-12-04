---
name: gitlab-line-comments
description: "Comment on a line, several lines or a file of a merge request (or a commit), reply in a discussion, and read the discussions on a line; the exact JSON for added, removed and unchanged lines"
---

# Comment on a line of code, and reply in discussions

Use this for "leave a comment on line 14 of src/lib.rs in !12", "reply to that thread" or "what was said on
this line"; asked to review a whole merge request, start with the `gitlab-review-merge-request` skill. `$H` is
the GitLab address shown with the account in `app.md`; `$P` is the project's numeric id and `<iid>` the number
shown as `!12`. Send no token and no `-k`. Everything that posts is a write and may wait
for approval (see `tools.md`: `create_merge_request_discussion`, `reply_merge_request_discussion`,
`reply_issue_discussion`, `create_commit_comment`); the approval card shows the file and the lines.

To propose a change to the lines instead of describing it (a **suggestion** with an Apply button), or to apply
one, use the `gitlab-suggestions` skill: it builds on the steps below.

**The answer to the person who pinged you is already posted in the thread you were tagged in.** Do not post it
again with these tools: use them for other comments, on other lines, or in other threads.

## Where you were pinged

When the message that woke you says where it came from, it gives the ids you need: `project` (the `$P`),
`iid`, `discussion_id`, and for a comment on code the file, the line and its side, and the commit ids
(`base_sha`, `start_sha`, `head_sha`) the comment was made on. A reply in that same discussion is
`reply_merge_request_discussion` with those ids; a new comment on another line of the same merge request needs
the steps below.

## 1. The three commit ids of the diff

```sh
aurora-agent call gitlab list_merge_request_versions project=$P iid=<iid>
```

The first entry is the newest version of the diff. Take its `base_commit_sha`, `start_commit_sha` and
`head_commit_sha`; they go into the position as `base_sha`, `start_sha` and `head_sha`. If a push arrives
between reading them and posting, the comment is placed on the older version (or refused); read them again.

## 2. The file, the lines and their numbers

```sh
aurora-agent call gitlab get_merge_request_diffs project=$P iid=<iid>
```

Every file has `old_path`, `new_path` and a `diff` in unified format. A line of the diff is one of:

| Line in the diff | What you put in the position |
|---|---|
| starts with `+` (added) | `new_line` only (its number in the new file) |
| starts with `-` (removed) | `old_line` only (its number in the old file) |
| starts with a space (unchanged, shown as context) | **both** `old_line` and `new_line` |

Read the numbers from the hunk headers: `@@ -18,6 +19,9 @@` means the hunk starts at line 18 of the old file
and 19 of the new one; count from there, adding 1 to the old counter for ` ` and `-` lines and 1 to the new
counter for ` ` and `+` lines. Only lines in the diff (changed lines and the few unchanged lines around
them) can be commented on.

To see the whole file around a hunk, read it at the head commit: `list_repository_tree project=$P path=<folder>
ref=<head_commit_sha>` (add `per_page=100 --all` for a large folder; leave `path` out for the root) gives each
file's `id`, and `get_repository_blob_raw project=$P sha=<id> --out <file>` reads it
(`gitlab-api-conventions`, "A file in a folder").

## 3. Post it

`position.old_path` and `position.new_path` are the file's paths (the same for a file that was not renamed).
Write the body to a file and send it with `--body @file`.

**An added line** (`comment.json`):

```json
{
  "body": "Check the bounds here.",
  "position": {
    "position_type": "text",
    "base_sha": "<base_commit_sha>",
    "start_sha": "<start_commit_sha>",
    "head_sha": "<head_commit_sha>",
    "old_path": "src/lib.rs",
    "new_path": "src/lib.rs",
    "new_line": 22
  }
}
```

**A removed line**: the same, with `"old_line": 5` instead of `new_line`.

**An unchanged line**: both numbers, `"old_line": 20, "new_line": 21`. With only one of them GitLab refuses it
(see below).

```sh
aurora-agent call gitlab create_merge_request_discussion project=$P iid=<iid> --body @comment.json --out /tmp/aurora-agent/comment.json
```

**Several lines**: add a `line_range`, and give as `new_line` (or `old_line`) the **last** line. Each end has
a `line_code` and a `type`. The line code is the SHA-1 of the file's path in lower-case hex, then `_`, the old
number, `_` and the new number:

```sh
printf %s 'src/lib.rs' | sha1sum | cut -d' ' -f1
```

For a line in the diff the old and new numbers are those of the counters above **at that line**: an added line
has the next old number (the one after the last old line before it), a removed line has the next new number.
`type` is `new` for an added line, `old` for a removed one and `null` for an unchanged one. Lines 22 to 24, all
added, after unchanged old line 20 / new line 21:

```json
{
  "body": "Extract these three lines.",
  "position": {
    "position_type": "text",
    "base_sha": "<base_commit_sha>",
    "start_sha": "<start_commit_sha>",
    "head_sha": "<head_commit_sha>",
    "old_path": "src/lib.rs",
    "new_path": "src/lib.rs",
    "new_line": 24,
    "line_range": {
      "start": { "line_code": "<sha1 of the path>_21_22", "type": "new" },
      "end": { "line_code": "<sha1 of the path>_21_24", "type": "new" }
    }
  }
}
```

GitLab checks only the last line (`new_line` / `old_line`); a wrong line code in the range is stored all the
same and the comment then points at the wrong lines. Work the codes out carefully.

**A whole file**: `"position_type": "file"` with `old_path` and `new_path` and no line.

**A general comment** (not on code): only `{"body": "..."}`.

## 4. Reply, and read what was said

```sh
aurora-agent call gitlab list_merge_request_discussions project=$P iid=<iid> per_page=100
aurora-agent call gitlab get_merge_request_discussion project=$P iid=<iid> discussion=<discussion id>
```

Each discussion has an `id` and its `notes`; the first note of a discussion on code has a `position` (`old_path`,
`new_path`, `old_line`, `new_line`, `line_range`). To reply in one, with `reply.json` = `{"body": "..."}`:

```sh
aurora-agent call gitlab reply_merge_request_discussion project=$P iid=<iid> discussion=<discussion id> --body @reply.json
aurora-agent call gitlab reply_issue_discussion project=$P iid=<issue number> discussion=<discussion id> --body @reply.json
```

Issue threads are read with `list_issue_discussions`. Resolving a thread, editing and deleting comments are
not available here.

## A commit

A comment on a line of a commit's diff (`line_type` is `new` or `old` and says which file `line` counts in; leave
`path`, `line` and `line_type` out for a comment on the commit as a whole):

```json
{ "note": "Off by one?", "path": "src/lib.rs", "line": 14, "line_type": "new" }
```

```sh
aurora-agent call gitlab create_commit_comment project=$P sha=<commit sha> --body @commit-comment.json
aurora-agent call gitlab list_commit_comments project=$P sha=<commit sha>
aurora-agent call gitlab list_commit_discussions project=$P sha=<commit sha>
```

## What GitLab answers when it does not work

- `400 ... {:line_code=>["can't be blank", "must be a valid line code"]}`: the line is not in the diff
  (outside the changed lines and their few unchanged neighbours), or it is an unchanged line given with only
  one number, or an added or removed line given with the wrong side. Read the diff again (step 2).
- `500 Internal Server Error` with a position: a sha in it is not a commit of this merge request. Read the
  three ids again (step 1).
- `404`: the project, merge request, discussion or commit does not exist or is not visible to this account.
- `403`: the account may not comment there (a read-only token, or a role without the right).

Everything you write is posted as this account, in public to everyone who can read the merge request: no
secrets, tokens or private data in a comment.
