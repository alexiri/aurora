---
name: jira-dc-create-issue
description: "Create an issue with the right project, type and fields"
---

# Create an issue with the right project, type and fields

Use this for "file a bug in project ABC". Send no token and never send these requests to another host;
`aurora-agent` adds the credentials and the instance's base path. Creating an issue or a comment is a write:
it may wait for approval (see `tools.md`: `create_issue`, `add_issue_comment`). (Plain `curl` to
`<address>/rest/api/2/...`, with the address shown with the account in `app.md`, also works, without
`aurora-agent`'s conveniences.)

Jira changes only through the actions listed in `tools.md`; a request that is not one of them and is not a read is refused,
so tell the person what you cannot do instead of trying another address.

## 0. Search first

Look for an existing issue before you file: read `jira-dc-search` and run
`"$SKILLS_DIR/jira-dc-search/scripts/jira-find-similar" --project ABC <broad words>`. The same problem
already open: comment on it or tell the person instead of filing.

## 1. Find the project and its issue types

```sh
aurora-agent call jira-dc list_projects --out /tmp/aurora-agent/projects.json
aurora-agent call jira-dc get_project projectIdOrKey=ABC --out /tmp/aurora-agent/project.json
```

The first lists the projects visible to the token's user (`key`, `name`); pick the key. The second shows
the project, including its `issueTypes` (`id`, `name`, `subtask`). Use only a type the project lists; ask
the person when it is not clear.

Before you create, check that the account may:

```sh
aurora-agent call jira-dc get_my_permissions projectKey=ABC --out /tmp/aurora-agent/permissions.json
```

Read `permissions.CREATE_ISSUES.havePermission` in the answer. When it is `false`, do not try to create:
Jira would only answer with misleading field errors. Tell the person that the account (`get_myself` shows
its name) may not create issues in ABC, that a Jira project administrator grants this (usually by adding the
account to a project role such as Developer), and offer the issue text so someone else can file it. Browsing
a project and commenting on it do not need this permission, so a project you can read may still refuse a
create. If the check itself is refused or fails, say so and treat a missing create permission as the likely
cause of a "cannot be set" error on `summary`, `project` or `issuetype`, or on every field you sent.

To see what the create screen of a type holds, and which fields are `required`:

```sh
aurora-agent call jira-dc get_create_fields projectIdOrKey=ABC issueTypeId=10001 --out /tmp/aurora-agent/fields.json
```

Each entry has `fieldId`, `name`, `required` and often `allowedValues`; send every `required: true` field.
Use it when the person names fields to set or a create fails on one field. An empty `400` answer means the
account may not create issues there, or an id is wrong: check `get_my_permissions` and the ids.

## 2. Create

Write the description in Markdown to `draft.md`; `md2jira` converts it to Jira wiki markup and builds the
body (text that Jira would read as markup is escaped, so a draft cannot add macros):

```sh
"$SKILLS_DIR/jira-dc-create-issue/scripts/md2jira" --issue-json --project ABC --type-id 10001 --summary "Login fails with SSO" < draft.md > issue.json
aurora-agent call jira-dc create_issue --body @issue.json --out /tmp/aurora-agent/created.json
```

The `.json` file is the whole body, so it goes with `--body @issue.json`; `fields:=@issue.json` would nest it inside itself.

- `--type NAME` instead of `--type-id ID` also works; `--label L` (repeat) and `--priority High` are optional.
  No label is added for you. The summary is one line, at most 255 characters.
- In API v2 `description` and comments are Jira wiki markup (not Markdown, not ADF); that is why you write
  Markdown and convert. `md2jira < draft.md` alone prints the markup.
- Write links as `[text](https://…)`. A Jira-style `[text|https://…]` is converted too (not inside a table);
  anything else in square brackets (`[~name]`, `[text|ABC-123]`) is shown as text, so name people in words and
  issues by their key.
- Other optional fields go into `issue.json` under `fields`: `assignee: {"name": "<login>"}` (Data Center
  uses the user name), `parent: {"key": "ABC-1"}` for a subtask. Set what the issue needs: every field you
  send is shown on the approval, and very long field values can't be approved.
- A `400` with "Field '...' cannot be set. It is not on the appropriate screen, or unknown." on `summary`,
  `project` or `issuetype`, or on every field you sent, means the account may not create issues in that
  project: check `get_my_permissions`, tell the person, and stop. The body is not wrong. A `403` saying the
  account has no permission to create issues means the same. On one other field, that field is not on the
  create screen: check `get_create_fields`, then drop it or ask the person. Any other `400` names a field the
  project requires or a value it refuses; report the field to the person and do not guess a value. Never
  retry with other variations of the body.
- Confirm project, type and summary with the person first. Create **once**; after an error or a timeout
  search for the issue (`jira-find-similar`, or `search_issues` on the summary) before trying again.

## 3. Comment on an existing issue

Check first that the account may comment (`get_my_permissions issueKey=ABC-1`, for that issue, since issue security can differ per issue; read
`permissions.ADD_COMMENTS.havePermission`); when it is `false`, tell the person instead of trying.

```sh
"$SKILLS_DIR/jira-dc-create-issue/scripts/md2jira" --comment-json < comment.md > comment.json
aurora-agent call jira-dc add_issue_comment issueIdOrKey=ABC-1 --body @comment.json --out /tmp/aurora-agent/comment.json
```

The `.json` file is the whole body, so it goes with `--body @comment.json`; `body=@comment.json` would post the JSON itself as the comment.
To pass the comment as a field instead, write plain wiki markup (`md2jira < comment.md > comment.txt`, then `body=@comment.txt`).

To correct a comment you posted, edit it rather than posting a second one: write the whole new text as above, then
`aurora-agent call jira-dc edit_issue_comment issueIdOrKey=ABC-1 id=<comment id> --body @comment.json --out /tmp/aurora-agent/comment.json`
(the id is in the answer of `add_issue_comment` and in `list_issue_comments`). Delete one with `delete_issue_comment` (same
arguments, no body) only when it should not exist at all; a deleted comment cannot be restored. You can change or delete only
comments the connected account wrote: another person's are refused.

Post a comment with `add_issue_comment`, never inside `update` of a create, edit or move request. What such a request
carries in `update` or `properties` (and, when moving an issue, `fields`) is shown whole on the approval card, so a long
comment or value there cannot be approved. A query string on these requests is refused. Inside `update`, a comment can only be added: `edit` and `remove` of a comment are refused (use `edit_issue_comment` and `delete_issue_comment`, for your own comments).

## Data on a comment

A comment can carry data that the page does not show, for a later run or another tool to read back (a comment property).
Anyone who can read the comment can read it over the API, so never store secrets or anything people need to see: put that in
the comment text. Keys are short and namespaced, for example `<agent>.<name>`; a value is any JSON (an object, a list, text, a
number) of at most 32,768 bytes. The person approving sees the whole value on the approval card, and a value too large for the
card cannot be approved, so keep values small.

With the comment, in one call: add `properties` to the whole body, `{"body": "…", "properties": [{"key": "agent.name", "value": {"state": "done"}}]}`,
and send it with `--body @comment.json` as above.

Afterwards, on a comment that already exists (the account must be able to edit it: normally only its own comment):

```sh
echo '{"state": "done"}' > value.json
aurora-agent call jira-dc set_comment_property commentId=10000 propertyKey=agent.name --body @value.json
aurora-agent call jira-dc delete_comment_property commentId=10000 propertyKey=agent.name
```

Read it back: `aurora-agent call jira-dc list_issue_comments issueIdOrKey=ABC-1 expand=properties --out …` returns each comment's
`properties` (`get_issue` does not), or `get_comment_property commentId=10000 propertyKey=agent.name`, and `list_comment_properties
commentId=10000` lists the keys. A key that is not set is a 404. End a key with a name, never with `.json`.

## 4. Report

The answer has `key`; the link is `https://<address>/browse/<key>`. Tell the person the key, the type and
the link.
