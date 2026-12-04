# FIX-330: `aurora-agent` arguments read files, and `@path` is never sent as text (2026-12-04)

Lane `fix-330`, branch `alexiri/fix-330`. Code commit `dd0e995d`. Built, not merged, not pushed.

## What changed
- `services/aurora-supervisor/src/agent_cli/request.rs`: `parse_args(items, cap)` resolves the `@` forms for both targets; the
  file reader is injected in unit tests. Long values and paths are cut in error messages (a value can now be a whole file).
- `agent_cli/call.rs`: the app cap (16 MiB) is one constant for `--body` and arguments.
- `agent_cli/platform.rs`: passes `BODY_MAX` (1 MiB); `--body path` without `@` is refused; `describe` gains the `files:` line.
- `agent_cli/show.rs`: `describe` for an app operation with parameters or body fields gains the `files:` line.
- `agent_cli/mod.rs`: `call` help text. `instructions.rs`: one sentence in the platform tools paragraph.
- Snapshots: `describe_search_rooms`, `describe_book_room` (one added `files:` line each), `platform_tools_on_demand` (one added
  sentence). Edited by hand from the reviewed diffs; no other line changed.
- Tests: `tests/it/tools.rs` (7 new), `request.rs` unit tests (4 new, `argument_syntax` extended).
- `docs/24-apps-for-agents.md` §10a: *Arguments* bullet and the *Target `aurora`* bullet.

## Error texts (exit 2, nothing sent)
- `argument content: cannot read file "/path/to/file.md": No such file or directory. To send text that starts with @, write content=\@… or content:='"@…"'`
  (the same for `name:=@`; the reason is the OS's, without its `(os error N)` suffix)
- `argument content: no file path after @. To send text that starts with @, write content=\@… or content:='"@…"'`
- `argument content: file "/p" is not UTF-8 text; use --body @file, or an operation that takes binary`
- `argument content: file "/p" is over 1 MiB; nothing was sent` (apps: `16 MiB`)
- `argument note: the arguments together are over 1 MiB; nothing was sent`
- `argument field:=@…: file "/p": not valid JSON: <serde message>`
- `--body takes @file or - (stdin)` (now also for target `aurora`)
- A `json` app field given as `name=@file` gets the existing hint (`… this field is JSON; pass it as name:=<json> …`).
- A file's text that fails coercion gets the existing messages, for example `argument count: "seven" is not an integer`;
  the quoted value is cut at 120 characters.

## Help lines
- `describe` (both targets, after `example:`): `files: name=@file sends a file's text as the value and name:=@file.json its JSON; write name=\@… for text that starts with @`
- `call` help: `` … `name=@file` sends a file's text as the value and `name:=@file.json` its JSON; write `name=\@…` for text that starts with @. ``
  and on the arguments: `` The operation, then `name=value` / `name:=<json>` arguments (`name=@file` and `name:=@file.json` read a file; `name=\@…` is a literal @). ``
- Instruction file, platform tools paragraph: `` `key=@file` sends a file's text, `key=\@…` a literal `@`. ``

## Choices
- **Trailing newline:** exactly one final newline (`\n` or `\r\n`) is dropped from `name=@file`, for every type including
  strings. Everything else is kept (`"  a\n\n"` is sent as `"  a\n"`). `name:=@file` is parsed as JSON.
- **Read rules:** the same as `--body @file`: `File::open` of the path as written (relative to the process's current
  directory), read up to the cap plus one byte. No path restriction beyond the OS's, and none looser; no `~`, glob or stdin
  form (`name=@-` is a file named `-`). Approval cards are unchanged: they show what is sent.
- **"The whole set within the cap":** the sum of all `name=value` and `name:=` values (file content, or the typed text).
  `--body` keeps its own separate cap.

## Release notes line
Behaviour change: in `aurora-agent call`, an argument value that starts with `@` now names a file (`name=@file`,
`name:=@file.json`) and is no longer sent as text. `assignee=@alice` reads a file called `alice` or fails; write
`assignee=\@alice` or `assignee:='"@alice"'`.

## Tests and gate
- New tests first, against the unchanged code: 8 run, 8 failed (`test.sh fix-330 rust -p aurora-supervisor`, filtered to them).
  `the_cap_covers_each_file…`, `only_a_leading_at…` and `a_long_path…` use the new injected reader and were added with the code.
- First run after the code: 97 run, 94 passed, 3 failed: two expected snapshot diffs, and one test of mine that sent a file of
  exactly 1 MiB through the tools socket, whose request limit also counts the envelope. The exact-cap case moved to a unit test.
- Final: `scripts/dev/test.sh fix-330 rust -p aurora-supervisor -E 'test(/agent_cli/) | test(/instructions/) | test(aurora_target) | test(file_argument) | test(leading_at) | test(trailing_newline) | test(platform_body_path)'`:
  **98 passed**, 0 failed, 645 skipped.
- `cargo fmt --all --check`: passed. `scripts/dev/heavy.sh fix-330 cargo clippy -p aurora-supervisor --all-targets -- -D warnings`: passed.
- `bash scripts/guards/run-all.sh`: all guards passed. `python3 scripts/extract-schema.py --check`: up to date.
- Not run: whole crates, the workspace, any end-to-end script or cluster. CI is the full gate.

## Observations (nothing changed for them)
- Platform target: the tools socket refuses a request line over 1 MiB, so arguments or a `--body` within a few hundred bytes of
  1 MiB (less once JSON escaping is counted) pass the CLI's cap and fail at the socket. This was already so for `--body`.
- Built-in skills show no `name=@…` as text; none was edited. The shipped helper scripts that call `aurora-agent` with
  `name=value` put a fixed prefix, an id, a date or JQL beginning `project = ` there; none passes free text that could start
  with `@`. A future script that passes outside text as `name=value` must escape a leading `@` (or use `--body`), otherwise that
  text chooses a local file to send.
- Skills kept outside this repository were not checked.
