# FIX-329 report: GitLab reviews, files by blob id, the export's release line (2026-12-04, lane fix-329)

Built on `alexiri/fix-329`; not merged, not pushed. Brief: `docs/tasks/FIX-329.md` (D-550).

## Files changed

GitLab app (`plugins/builtin/gitlab`), 1.7.1 → **1.8.0**:
- `plugin.yaml`: version; new read tool `get_repository_blob_raw` (`GET /api/v4/projects/*/repository/blobs/*/raw`).
- `agent/gitlab/operations.json`: new operations `get_repository_blob_raw` (`project`, `sha`) and
  `get_repository_file_raw` (`project`, `file`, `ref`); `list_repository_tree` gains `per_page` and a summary that
  names the blob id.
- `skills/gitlab/gitlab-api-conventions`, `gitlab-line-comments`, `gitlab-suggestions`: below.
- `skills/gitlab/gitlab-review-merge-request/SKILL.md`: new.
- `tests/read.yaml`: positive and PATCH-negative for `get_repository_blob_raw`; `repository/files/src%2Fmain.rs/raw`
  refused `ambiguous_path` (the positive and negative of `get_repository_file_raw` existed).

Feedback export:
- `services/aurora-api/src/domains/friction/export_load.rs`: no `release`; a built-in package prints
  `directory plugins/builtin/<dir>, version <installed version>` (from the registry snapshot, nothing if the package
  is not in it); other Aurora targets print `, commit <sha>` from `AURORA_BUILD_COMMIT` when set. Unit test
  `aurora_names_a_packages_version_or_the_builds_commit_never_a_release`.
- `services/aurora-api/tests/it/tool_problems_export.rs`, `tests/fixtures/tool_problems/{instance,organization}_merged.txt`.

Docs and tracking: `docs/API_CONTRACTS.md` (C-1203 amended in place), `docs/26-gitlab-connector.md`, `docs/PROGRESS.md`,
`docs/FEATURES.md`, this report. P6-FRICTION's example shows an addon line and no `release`: unchanged.
`docs/09-app-plugins.md` lists no GitLab operations: unchanged. `web/tests/tool-problems-copy.test.tsx` pins no
`maintained by:` line: unchanged. No file lists the package's skills by name (`agent_files_hashes.txt` holds no gitlab
entry).

Beyond the brief's letter: `per_page` on `list_repository_tree` (GitLab returns 20 entries by default, and
`aurora-agent` refuses an undeclared argument), and the conventions table's dead reference `pipeline-failed.md` now
names the skill `gitlab-pipeline-failed`.

## Final texts of the changed skill parts

### `gitlab-api-conventions`

Table rows:

```
| A file at the repository root, by name | `GET /api/v4/projects/$P/repository/files/<name>/raw?ref=<branch>` |
| A file in a folder, by its blob id | `GET /api/v4/projects/$P/repository/blobs/<id>/raw` (see below) |
| Pipelines and jobs | see the `gitlab-pipeline-failed` skill |
```

After the table:

````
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
````

### `gitlab-line-comments`

First paragraph, new clause: `…"reply to that thread" or "what was said on this line"; asked to review a whole merge
request, start with the `gitlab-review-merge-request` skill.`

End of §2:

```
To see the whole file around a hunk, read it at the head commit: `list_repository_tree project=$P path=<folder>
ref=<head_commit_sha>` (add `per_page=100 --all` for a large folder; leave `path` out for the root) gives each
file's `id`, and `get_repository_blob_raw project=$P sha=<id> --out <file>` reads it
(`gitlab-api-conventions`, "A file in a folder").
```

### `gitlab-suggestions`

Description: `Use when reviewing a merge request and a finding has a concrete fix (post it as a suggestion with an
Apply button), or when a comment proposes a change: read, post and apply GitLab code suggestions, the exact request for
one or several lines, applying safely`

New section before "Post a suggestion":

```
## When to post one

When you review a merge request and a finding has a concrete fix, post the fix as a suggestion on its lines
instead of only describing it: the author applies it with one click. One suggestion per finding, on the smallest
range of lines that carries it, with one sentence saying why. Keep plain comments for findings with no obvious
patch, and questions. You propose; the author applies. Apply one yourself only as described under "Apply a
suggestion".
```

### New: `gitlab-review-merge-request`

The brief's text, with `get_merge_request` named for reading the merge request and one sentence saying what `$P` and
`<iid>` are; every tool and parameter name checked against the catalogue. The file is
`plugins/builtin/gitlab/skills/gitlab/gitlab-review-merge-request/SKILL.md`.

## `aurora-agent call` and non-JSON answers

Read in the code (`services/aurora-supervisor/src/agent_cli/{call,files,preview}.rs`): without `--all` or a projection
the saved and `--raw` bytes are the response body as received, whatever its content type; the preview of a non-UTF-8
body is `(binary body)`; the default file extension follows the content type. The cap is `AGENT_CLI_SAVE_MAX`
(64 MiB), beyond which the body is cut with a note. No gateway cap on an ordinary response was found, so the skill
states only the `aurora-agent` one.

## Version and admin action

Minor bump, 1.7.1 → 1.8.0. **No admin action**, handled as the 1.6.0 read tools were (C-1238): a new tool on the same
host widens nothing (`aurora_registry::diff::widens`), and a built-in version activates by itself (`09 §10`).
Grants by access level get the read tool as any read; **existing custom grants get it blocked** (`09 §10`, "New tools
arrive blocked") until a person allows it there.

`alexiri/p6-card-3` also takes 1.8.0 and touches `plugin.yaml`, `operations.json`, `gitlab-suggestions/SKILL.md`:
whichever merges second rebases and takes the next minor.

## `AURORA_BUILD_COMMIT`

**Not wired.** There is no single obvious place: every service image is built from one shared `builder` stage of
`images/services/Containerfile`, used by the CI jobs `images-builder`, `images-services`, `images-api` and
`images-api-pr`, none of which passes build args for it; a value would have to be passed identically in all of them (a
differing one recompiles the workspace in each) and in local builds. The variable stays optional: today a platform
tool, `aurora-agent` or the sandbox reads `maintained by: Aurora, <url>`.

## Security

No SEC number and no migration: one read-only tool on the app's existing host, under the same access level as
`get_repository_file_raw`. The gateway's `%2F` refusal is unchanged (a new fixture pins it for the raw file route).

## Gate (all run in this worktree)

| Check | Result |
|---|---|
| `heavy.sh fix-329 bash scripts/plugins/check-builtin.sh gitlab` | ok |
| `test.sh fix-329 rust -p aurora-registry gitlab builtin package` | 49 run, 49 passed (245 skipped) |
| `test.sh fix-329 rust -p aurora-api tool_problems_export aurora_names_a_packages repository_comes_from operation_is_named_whole` | 9 run, 9 passed (3006 skipped) |
| `cargo fmt --all --check` | clean |
| `heavy.sh fix-329 cargo clippy -p aurora-api --all-targets -- -D warnings` | exit 0 (only the three existing "unused workspace dependency" manifest warnings) |
| `bash scripts/guards/run-all.sh` | all guards passed |
| `python3 scripts/extract-schema.py --check` | up to date |

The 9 `aurora-api` tests: in `tool_problems_export`,
`the_instance_and_an_organization_copy_of_a_merged_issue_match_their_golden_files`,
`a_target_with_two_maintainers_has_two_blocks_with_their_own_versions`,
`each_copy_holds_only_the_text_its_dashboard_may_read`,
`report_text_stays_in_its_field_and_a_flagged_workaround_is_withheld`,
`a_workaround_met_alongside_the_apps_tool_restriction_is_withheld`,
`a_known_issue_target_is_described_by_where_it_is_maintained`; and the three unit tests of `export_load.rs`.

## Not done

- No check against a real GitLab: none was up for this lane (optional in the brief). The two-call recipe and the
  `--all --raw | jq` line are checked against the catalogue and the `aurora-agent` code only; GitLab CE has not
  answered `list_repository_tree` + `get_repository_blob_raw` here.
- The web vitest was not touched and not run. GitHub CI is the full gate.
