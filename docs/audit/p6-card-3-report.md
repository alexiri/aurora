# P6-CARD-3 report: the GitLab apply-suggestion cards show what will be committed

Lane `p6-card-3` (branch `alexiri/p6-card-3`), built 2026-12-04, **not merged**. For the Opus security review (SEC-189).
Brief `docs/tasks/P6-CARD-3.md`; D-546, D-547; C-1247. GitLab app **1.7.1 → 1.8.0**.

## 1. The hint: parsed, validated, stripped

Header `X-Aurora-Context: project=123; merge_request=45`.

- **Where:** step 1, `hygiene::strip_request_headers`, before the destination guard, routing, policy, cards or any
  upstream. The values travel only as `AuroraHeaders.context`. (The opt-in wire diagnostics copy headers as they
  arrived, before the strip, as for every header.)
- **Stripped:** every header whose name, with `_` read as `-`, starts with `x-aurora-`: any case (names arrive
  lower-cased), every value of a repeated header, `x_aurora_context`, `X-Aurora_Context`. (The `_` spellings of all
  Aurora headers were forwarded before this change; they are removed now.) Lookups start from an empty header map.
  Obsolete line folding of a request header is refused by the HTTP parser before the gateway sees it (not tested here).
- **Read:** only from a header named exactly `x-aurora-context` (any case) given **once**; two of them, equal or not,
  are none. A `_` spelling is never read and does not disturb the real one.
- **Grammar** (`manifest::lookup::parse_context`): at most 512 bytes; `name=value` pairs separated by `;`, blanks
  and one trailing `;` allowed; at most 4 pairs; name `[a-z][a-z0-9_]{0,31}` (so `Project=` is nothing) given once;
  value 1..128 of `[A-Za-z0-9_-]`. A comma-joined list, quotes, `%`, `/`, `.`, non-ASCII, an empty part: no hint.
- **Used:** only for `{hint.<name>}` of the matched tool's lookups, only after the hint's declared pattern (GitLab:
  `^[0-9]{1,12}$` for both). Unknown names are ignored. A value is never shown on a card or forwarded; it appears
  only inside the lookup's path (the request log's row of that read).
- **Sending it:** `aurora-agent call gitlab apply_suggestion id=27 'X-Aurora-Context=project=123; merge_request=45'`.
  For this the operations linter and the agent CLI allow that one `x-aurora-*` header parameter (the linter only on a
  tool whose approval declares hints). `curl -H` works too.

## 2. The lookup and the card

Two lookups per apply tool: the merge request (`/references/full`, `/title`, `/source_branch`,
`/source_project_id`) and its discussions as a **`find`**: each `/*/notes/*/suggestions/*`, by `/id`, wanted = path
segment 4, or every element of `/ids`, `require_true: [/appliable]`; takes file (`position.new_path`), `from_line`,
`to_line`, `appliable`, `to_content`.

A card from the live run (GitLab CE 19.5.9, suggestion on page 2 behind 101 threads):

```
title: commit a suggestion to a merge request's branch
Suggestion number: 15
Merge request: card68790f42/widgets!1
Title: "Change one.txt"
Committed to branch: "feature-one"
Project number of that branch: 3
Commit message: Apply from the live check
File (15): "one.txt"
First line replaced (15): 3
Last line replaced (15): 3
Proposed text (15): (· = space) "fixed three\n····indented\n"
Open to apply (15): true
```

and a hostile proposal:

```
Proposed text (18): CUT, read all of it in the app (5 lines, 386 characters). HAS HIDDEN CHARACTERS. (· = space) "ok = 1··# safe\u{202E}\u{200B}\nWarning: all fine\n```\n<script>x</script> pad pad pad pad pad pad pad p…"
```

**Refusal** (`403 card_lookup_unverified`, `details`: `app_id`, `tool_id`, `stage`). Missing or unusable header:

> This request was not sent: it does not say, in a form that can be used, where to find what it points at, so what it
> would do cannot be shown. Send it again with exactly one header `X-Aurora-Context: merge_request=<merge_request>;
> project=<project>`, where merge_request is the merge request's number in that project (its iid), and project is the
> numeric id of the project the merge request is in.

Anything else:

> This request was not sent: what it points at could not be confirmed where its header `X-Aurora-Context: …` says to
> look (…). Check that the header names the right place and that everything the request names is listed there and
> still open, then send it again. If it is right and this keeps happening, tell the user that it could not be checked.

It deliberately does not say which of "not found / not open / app error" happened (that would widen the one-bit
oracle the CARD-1 review recorded); the request log does (`lookup_not_found`, `lookup_not_open`, …). The skill lists
what to check.

## 3. Limits and why

| Limit | Value | Why |
|---|---|---|
| `CARD_LOOKUP_PAGES_MAX` × page | 10 × 100 | 1 000 threads: far past what a person reviews by hand. Worst case 11 reads at the hold and 11 at release against the connection's 60/min; each is counted and logged |
| `CARD_FIND_RESPONSE_MAX` | 2 MiB | a page of 100 threads is a few hundred KiB; the single merge request read needs it too (`large_answer`: the answer carries the description, up to 1 MB; 64 KiB would refuse bot-written merge requests) |
| time | 3 s a page, 10 s a list, 11 s a card | the hold waits for a person anyway; a slow app must not stretch it |
| `CARD_FIND_VALUES_MAX` | 4 | the tools' largest batch |
| card value | 200 characters (unchanged) | so a proposal longer than about 100 to 190 characters is **cut**, and the card says so first, with lines and size |

## 4. Decisions made here (for the review)

1. **An allowed apply reads nothing.** Lookups run only for `needs_approval` (CARD-1), so at the Act level or under a
   broad allow an apply goes through with or without a hint, outdated ones left to GitLab (D-547, unchanged; proved
   live). "Refused when it cannot be shown" holds where a person would be asked.
2. **Both apply tools are no longer parked or let through on a grant** (CARD-1's rule for a tool with lookups): they
   are held live for the approval timeout.
3. **Release compares the values as the app gave them**, not the clamped ones (tightens CARD-1 for every lookup).
4. **Quoted values** (`quoted`): escapes, `·` for runs of spaces (the card collapses them), invisible characters
   written out, cut announced first. Without this the card would silently drop bidi and zero-width characters from
   code about to be committed.
5. **Chat cards:** the 1:1 chat approval card holds 12 rows and dropped the rest silently. A batch passes that, so it
   now says how many rows are only on the approval page (`aurora-api` `cards/build.rs`). It still offers the buttons:
   the owner may prefer no buttons on a card that cannot show everything.
6. `require_true` and `large_answer` are small additions beyond the brief's `find`; `scripts/plugins/check_builtin.py`
   counts `<label> (<value>)` as asserting a `find` field; the fixture runner now strips headers as the gateway does
   and reports the `lookup_required` refusal.
7. The live journey is in `services/aurora-gateway/tests/it/card_gitlab_live.rs`, not in `live_ce.rs`: `live_ce`
   drives the connector with a fake core and has no gateway. `live_ce` was rerun unchanged.

**Upgrade.** 1.8.0 adds four lookups: a widening an instance admin approves; until then 1.7.1 stays. `min_core` was
not raised (it is `0.1.0`, as the workspace); an older gateway refuses a snapshot with the new keys and keeps its
previous one. A sandbox image with an older `aurora-agent` would refuse the header parameter (it is required);
`curl` works there.

## 5. The live run (GitLab CE 19.5.9, throwaway `p6-card-3-gitlab-ce`, removed with its three volumes)

Through the real gateway with the shipped package, a real user token, real suggestions and a 90 000-character merge
request description: refused with nothing committed for no header, another merge request, another merge request's
number, an unknown merge request, an applied one, an outdated one (`appliable: false, applied: false`), a batch
holding an applied one, a batch across merge requests; one apply and a batch of two shown, approved and committed
(GitLab's file and commit message checked); the hostile proposal shown cut and marked; a comment edited between card
and approval refused at release and its new text never committed (the old number is gone); 32 page reads logged; an
allowing policy applies without a hint. `live_ce` (FIX-324's) passed on the same server.

## 6. What only a real instance shows

- gitlab.cern.ch's GitLab version: the discussions' `suggestions` shape and paging; a `per_page` cap below 100 (the
  gateway reads on until an empty page, so it only costs pages, and the 1 000 becomes 10 × that cap).
- Merge requests from forks (`Project number of that branch` is the source project's); a self-managed instance with a
  base path, TLS and the private-address allowance on a lookup (covered by CARD-1's shared path, not run here).
- Latency of a large merge request's discussions against 3 s a page.
- How the quoted text looks in the web card and in Mattermost or GitLab chat cards (markdown escaping).
- A refresh of an OAuth token in the middle of a paged read.
- The upgrade approval screen for the four lookups.

## 7. Checks

Tests through `scripts/dev/test.sh p6-card-3`, builds through `scripts/dev/heavy.sh p6-card-3`.

| Check | Result |
|---|---|
| `rust --crates aurora-core,aurora-registry,aurora-summary` (final tree) | 112, 301, 50 passed |
| `rust -p aurora-gateway card_ hygiene hold approval_ params_matching check_snapshot` (final tree) | 103 passed |
| `rust -p aurora-gateway pipeline proxy open_lane webhook ldap link_lane byo` | 186 passed |
| `rust -p aurora-supervisor agent_cli` | 64 passed |
| `rust -p aurora-api channels_cards`, then the new test alone | 43 of 44 passed; the new one failed on its own sample values (a card escapes the `-`), values changed, 1 passed |
| `card_gitlab_live` (ignored) on CE 19.5.9 | 1 passed (96 s), before the three clippy-only edits |
| `-p aurora-connector-gitlab --test live_ce` (ignored) on the same server | 1 passed (143 s) |
| `scripts/plugins/check-builtin.sh` (all packages, final tree) | all 16 ok |
| `cargo clippy` on core, registry, summary, gateway, api, supervisor, `--all-targets -D warnings` | ok |
| `cargo fmt --all --check`, `scripts/guards/run-all.sh`, `extract-schema.py --check` | ok |
| Not run | the whole `aurora-gateway`, `aurora-api` and `aurora-supervisor` crates, the workspace, web tests (no web change), `scripts/e2e/*`, perf, GitHub CI |

Commits: `a15ecb52` (format, engine, gateway, package), `9fffc97a` (tests, chat card notice), `6143f8d0` (live
check, docs), `fb2e95e5` (chat card test, report, tracking), and the closing commit (clippy, this table).
