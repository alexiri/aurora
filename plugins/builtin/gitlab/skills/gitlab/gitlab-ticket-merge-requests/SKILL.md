---
name: gitlab-ticket-merge-requests
description: "Use when you are asked which merge requests belong to a ticket (a Jira key such as ABC-123), or what the state of the code for a ticket is, across all the projects of a GitLab group"
---

# A ticket's merge requests across a group

A ticket's work is often spread over several projects of one group. Do not walk the projects one by one: search
the group once.

1. Find the group's number: `aurora-agent call gitlab list_groups search=<group name>` and take its `id`. A
   subgroup cannot be named by its path; use its number.
2. Run the script of this skill:

   ```sh
   scripts/ticket-mrs <group id> ABC-123            # every state
   scripts/ticket-mrs <group id> ABC-123 opened     # only the open ones
   ```

   It asks GitLab twice (`list_group_merge_requests` for the key in titles and descriptions, `search_group` for
   the key anywhere GitLab searches), merges the answers, drops a hit where the key is only a part of a longer one
   (`ABC-12` inside `ABC-123`), and prints one line for each merge request: state, project number, `!iid`, title
   and link.
3. Say what you found: the merge requests with their state, which are merged, which are still open and what they
   wait for (`gitlab-review-merge-request` reads one in full). If the script finds nothing, say so, and do not
   guess: a branch named after the ticket is found by the search above when it is in the title or the branch name;
   work that never mentions the key cannot be found this way.

Both searches are reads that a person allowed for GitLab; if the answer is a refusal, tell the person which
read was refused. The search needs the group to be readable by the connected account.

The project number and `!iid` the script prints are what the other operations take (`project=` and `iid=`).
