# FIX-322 / FIX-323 security review (Opus, 2026-12-01, lane fix-322)

Reviewed: `git diff master...HEAD` on `alexiri/fix-322` (brief 4eb24402, FIX-322 3871aef4, FIX-323 b971d9fa),
read in full, not from the builder's report. Probes on the lane's throwaway GitLab CE 19.5.9
(`fix-322-gitlab-ce`, restarted for the review; it had stopped). SEC-186 in `17-security.md` and
`tests/security-coverage.md`.

## Findings and changes

| # | Severity | Finding | Change |
|---|---|---|---|
| 1 | High (every write tool of every app) | The shared summary decoders read the **first** of a repeated query or form name; GitLab reads the **last** (`?body=Harmless&body=Evil` posts "Evil"). Proved on CE. | `aurora-summary` template: a `query` source and a `form` step show a name only when it is there once in one spelling and splitting on `;` too reads the same; otherwise no value from that source, and a warning. deae7a89 |
| 2 | High (same reach) | GitLab folds spellings into a name: `[body]`, `body]`, ` body` are read as `body` (CE). The decoders read them as absent, so a comment sent that way left no trace on the card. | Same: a folded spelling (case, white space, brackets) is doubt, never absence. deae7a89 |
| 3 | High (every JSON-only card) | GitLab reads a body sent as a form, **or with no content type**, as a form even when it is JSON: `{"title":"Innocent","x":"&title=Evil&"}` created the issue "Evil" (CE) while `create_issue`'s card showed "Innocent". | Core: a JSON body not sent as JSON that, read as a form, names a member a JSON field reads shows no body value, with a warning. deae7a89 |
| 4 | Medium | A `form` step read text inside any body (a multipart part, a JSON string), which the receiver does not read as a form; GitLab reads multipart (CE). | Core: a form step that starts a body chain reads only a body sent as a form (urlencoded or no content type); a multipart body shows no body value, with a warning. deae7a89 |
| 5 | Medium (GitLab app) | The old write cards (`create_issue`, `update_issue`, `create_merge_request`, `update_merge_request`, `create_branch`, `create_commit`, `write_repository_file`) read JSON only; GitLab also reads the address and a form. `create_pipeline` read the address only, so a ref in the JSON body was hidden. | Every old write card shows the address and form values too; `create_pipeline` shows a JSON or form ref; instructions ask for `Content-Type: application/json` and each value once. Fixtures for each. deae7a89 |
| 5b | Low (tool matching) | `aurora-policy` `params::once` folded case only, so `Action=DescribeInstances&%20Action=TerminateInstances` matched an aws-keys read tool while a Rack-like receiver reads two actions (AWS likely does not fold; not proved). | White space and brackets fold too: such a spelling is doubt, the tool does not match. Tightening only. 35d3fe99 |
| 6 | Low–Medium (FIX-322) | A history entry's marks were capped by nothing: two 500-character file names quote to up to 6 000 characters each, so twenty line comments on hostile names made the earlier-messages block outgrow the turn text and the final clamp cut the tagging message away. | File part of a mark capped at 400 characters (the line always kept). Unit test. 573def0f |

## Reviewed, sound, unchanged
- Rendering: free text as JSON strings with `<`/`>` escaped after control, format (bidi) and line-break
  characters are removed; ids, discussion ids and space ids only from `A-Z a-z 0-9 . _ ~ : / # ! -` (no space,
  comma or `=`, so no forged id or line); shas 4–64 hex; links re-serialised by the URL parser (spaces, quotes,
  `<>` percent-encoded). The location block is put in front at dispatch by `in_front` and never clamped; the
  text's tail gives way. Re-cleaned at ingest, door and render.
- Links: the on-server check on both event kinds (https, same host and port, no userinfo, under the base path,
  `..` normalised before the check, `forge-evil` and look-alike hosts refused); a bad link is dropped, never the
  event; a server whose public address differs loses links, keeps tags.
- Privacy: internal GitLab notes and restricted Jira comments have their own `thread_ref`, so their location and
  follow-ups stay in their conversation; history filters them; a discussion's position is never taken from an
  internal opener for a public note; no e-mail in `location`; Mattermost DMs name no channel; refused, unlinked,
  closed and ignored events have `location` stripped from the inbox row at `complete`.
- Compatibility: `location` optional and lenient (only `location` and history `code`); the stored value is
  re-serialised from the typed struct (unknown members dropped); `addressed_problem` still validates the item.
  No `deny_unknown_fields` on these structs, so an older core ignores the field.
- FIX-323 patterns: `*` is one segment; resolve (PUT), edit (PUT), delete, draft notes and `.json` suffixes match
  no tool; a negative fixture per write tool exists.
- Agent-facing text (skill, `operations.json`, instructions, turn-context strings) cites no internal ids.

## Left, and why
- A terminally `failed` inbox row keeps its payload, location included (like the rest of the payload), under the
  inbox retention: no turn, no reader.
- Connectors read before the core decides: Mattermost's team read (cached; shared bot's token, else the acting
  presence's, never the admin's) and GitLab's commit-comments read for a legacy commit line comment (the
  presence's own token). Nothing of it is stored for a refused event.
- Card fields beyond the shown ones (merge options of `merge_merge_request`, a commit's `actions`,
  `update_*`'s other attributes) were already not shown; out of this review's scope.

| 7 | Low (test) | `live_ce` still expected the bare description first in history; the builder had not rerun it. | Assertion updated; run on CE 19.5.9: passes (line comment and reply locations included). 2e451a16 |

## Checks (on 2e451a16, all through `scripts/dev/test.sh fix-322` / `heavy.sh fix-322`)
- `cargo fmt --all --check`: clean.
- clippy `--all-targets -D warnings`: aurora-summary, aurora-policy, aurora-api, aurora-connector-gitlab clean.
- aurora-api filtered set (`location channels_open_spaces followups turn_context tagged inbox channels_ ping
  connector`): 471 run, 471 passed. aurora-api `--lib history_line location`: 4 passed.
- aurora-gateway (`summar approval hold snapshot params`): 79 passed. aurora-policy 82, aurora-summary 32 passed.
- `scripts/plugins/check-builtin.sh` (every package, rebuilt binaries): all 16 ok.
- `scripts/guards/run-all.sh`: pass. `python3 scripts/extract-schema.py --check`: up to date.
- `live_ce` against GitLab CE 19.5.9: 1 passed.
- Not run: the whole workspace, web tests (nothing in web changed), e2e scripts, GitHub CI.
