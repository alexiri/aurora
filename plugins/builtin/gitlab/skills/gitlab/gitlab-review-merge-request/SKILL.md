---
name: gitlab-review-merge-request
description: "Use when someone asks you to review a GitLab merge request: what to read, where each finding goes (a suggestion on its lines when you have the fix, a line comment when you do not, your answer for the rest), and what a reviewer does not do"
---

# Review a merge request

You were asked to review a merge request, usually by a mention in it. Reading and commenting is the job: unless the
person asks for more, do not push, apply suggestions, merge, close, or change the merge request's title,
description, labels or reviewers. `$P` is the project's numeric id and `<iid>` the number shown as `!12`.

## 1. Read

- The ids: a ping gives the project (`$P`), the merge request (`<iid>`) and the discussion. Otherwise find them
  (`gitlab-api-conventions`).
- The merge request (`get_merge_request`), its diffs (`get_merge_request_diffs`) and the pipeline of its last
  commit (`gitlab-pipeline-failed` shows how to read jobs and logs).
- Everything at once: `scripts/mr-review-pack $P <iid>` (in this skill's folder) prints the merge request, the
  files it changes with their diffs, the discussions and the last pipeline with its failed jobs, using only
  `aurora-agent`. Read the whole of what it prints before you judge; a long diff is cut where it says so, and the
  operations above give the rest.
- The code around a change when the diff is not enough: the whole file at the head commit
  (`gitlab-api-conventions`, "A file in a folder").
- The description is the author's claim. Check the code does what it says, and that tests cover the change.

## 2. Where each finding goes

- **A concrete fix**: a suggestion on its lines (`gitlab-suggestions`). One per finding, the smallest range, one
  sentence on why. Count the lines from the diff (`gitlab-line-comments`, step 2).
- **A problem on a line with no obvious patch**: a comment on that line (`gitlab-line-comments`).
- **Everything else** (the verdict, the pipeline result, questions, findings that span files): your answer. It is
  posted for you in the thread where you were asked; do not post it again. Mention the suggestions and line
  comments you left (how many, which files) without repeating their text.

Each comment is a write and may wait for a person's approval; that is expected. Past about ten line comments, put
the rest in your answer.

## 3. Approving

Approve (`approve_merge_request`) only when the person asked for it, for example "review and approve if it looks
good". Approving is not part of every review.

- Approve only when your review found nothing that should block the merge. Otherwise do not approve, and say why
  in your answer.
- Always send `sha`: the head commit you reviewed (`get_merge_request`, field `sha`). A commit pushed after your
  review is then not approved by you. If GitLab answers 409, the branch moved: read and review what changed first.
- If you approved and then find something that should block the merge (for example in commits pushed after
  your review), withdraw your approval (`unapprove_merge_request`) and say why in your answer.
- Never approve a merge request that the connected account authored or pushed to.
- Say in your answer that you approved. If GitLab refuses (for example 401 because the project asks for a password
  to approve), say so; you cannot approve it.
- Do not merge unless you were asked to.

## 4. Pipeline facts

Say what ran, what failed and why (job name, the error line), and what was skipped. If you did not look, say so.

Everything you post is public to everyone who can read the merge request: no secrets, tokens or private data.
