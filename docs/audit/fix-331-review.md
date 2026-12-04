# FIX-331 security review (Opus, 2026-12-04, branch `alexiri/fix-331`, SEC-193)

Scope: `git diff master...HEAD` after merging local master (FIX-330, then FIX-332's brief), the brief
`docs/tasks/FIX-331.md` (owner D-555: a bulk allow decides only the approvals the person saw, on every bulk
path; a write card shows its commit message whole or is not approvable), the build report
`docs/audit/fix-331-report.md` and `docs/audit/p6-card-4-review.md`.

## Findings

| # | Severity | Finding | Change |
|---|---|---|---|
| 1 | Medium | `create_commit`, `write_repository_file` and `write_contents` with a body over 16 KiB (any file of some size next to the message) showed **no** body value: neither the commit message nor the branch. The card carried its generic warning and stayed approvable, so a person could allow a commit to a branch, with a message, they never saw (the builder's leftover). The same held for a body with two readings (a `commit_message` given twice in JSON or in a form) and for a body that is not what it says it is: `whole` refused those only on `lookup_required` entries (the apply tools). | A card whose entry shows a body value `whole` now reads `APPROVAL_WHOLE_BODY_PEEK` (256 KiB) of the body instead of 16 KiB (`hold::summary_peek`; live gateway and `check-snapshot` alike; rules keep their own buffer, the extra read is a second `buffer_prefix` over the replayed body). On **every** entry, a `whole` body value that cannot be read for certain refuses the request (`403 card_text_not_whole`): a body still read only in part, with two readings, a form naming it twice, or a body that none of the entry's `whole` values' decoders reads (a form-encoded body under `Content-Type: application/json`). A body one of them reads and that has no message has none, so a form merge without a message is still asked about. A `whole` row past a card's 33 rows is reported too (no built-in entry has that many). Agent message: "… no longer than 256 KiB in all (split a larger change into several smaller requests)". 6cbecafa, 07ed1979 |
| 2 | Low | Merge cards showed no commit message at all: GitLab `merge_merge_request` (merge and squash commit messages, which GitLab also reads from the address and a form) and GitHub `merge_pull` (commit title and message, both apps) were approvable with a message the person never saw. | `whole` fields added (six on GitLab, two per GitHub app); fixtures for JSON, address, form, a message twice, a non-JSON body, a form without a message. Inside the unreleased GitLab 1.10.0 and GitHub 2.6.0 bumps; only stricter. 07ed1979 |
| 3 | Low | Chat "Allow all once" took any card of the token's approval in the integration as the clicked one; the clicked card's space and message (which Mattermost reports) were not used. With one card per approval this was hard to reach, but a token clicked from a card in another space, or a re-posted card, could count members posted before a card the person did not click. | `batch_shown_in_chat` binds the clicked card to the click's `space_ref` and `message_ref` where the connector reports them (the message by the card's stored ref or its post op's result). From another space or another message, only the token's own request goes ahead. Without either (no connector today), today's rule. 7e8765eb |

## Checked, no change

- **Batch decide API.** `approve` without `ids` is `409 batch_ids_required` after authorization (404/403 unchanged); named ids filter the UPDATE (`a.id = ANY($10)`) on top of agent, batch, scope, `may_decide()` and the locked conversations; late, foreign, other-agent, duplicate and already-decided ids change nothing and come back once in `not_decided`; at most 1 000 ids (checked before authorization, says nothing about the batch). Deny without ids still denies every waiting member (lets nothing through), with ids those only.
- **Dashboard.** The ids are the group's rendered items (`g.items`) from the same render as the button and its number; a member arriving over the stream re-renders the group before it can be named; members behind "more exist than are shown" are not in the list; collapsed `QuotedBlock`s keep the whole text in the page (spec checks `textContent`). Always allow names only the listed requests of the same agent; the server keeps its same-kind filter.
- **Chat.** Earlier members count only when their card for the same space and integration was queued before the clicked card and reached the platform (`posted`, or its post op `done` with a message ref); undelivered (`failed`, pending) ones do not. Each counted member must be showable whole in the click's space kind (P6-CARD-4's `allowable_from`; shared spaces show no rows). A card deleted on the platform by a person cannot be known; it was delivered.
- **Other paths.** Single Allow, `approve <code>`, the status rail, the delegated-task card, `aurora-client`/CLI and chat Always allow decide one request each (chat passes no `also_ids`); push, e-mail and action approvals offer no bulk allow; no "allow for a while" is created from a batch.
- **Blocks.** Commit messages reach chat as `│ `-prefixed quote lines (no line can start a row or control), the web as text in a `<pre>`; the block budget (200 lines, 16 KiB per card) and the excerpt path are P6-CARD-4's. `whole` is refused on lookup fields by the registry (`card_whole_invalid`); it only narrows what is asked about.
- **Package bumps.** GitLab 1.10.0 and GitHub 2.6.0 add `whole` flags and summary fields only: no new tool, host, scope or grant.

## Left, for the owner

- **Commits whose request body is over 256 KiB are now refused** (`card_text_not_whole`) on `create_commit`, `write_repository_file`, `write_contents`; before, they were asked about with no message or branch shown. A larger change has to be split into several commits. Raising the limit costs gateway memory per held request (the prefix is buffered while the request waits).
- **`git_push`** shows no commit message (the messages are inside the pack); D-555 cannot be met there without reading packs.
- **E-mail bodies** (Gmail `Message`, Microsoft 365 `Message`) and Grafana `update_dashboard`'s save message are ordinary rows cut at 200 characters; D-555 named commit messages only. Making them `whole` would refuse long e-mails that do not fit a card.
- **Rolling upgrade**: an old API replica ignores `ids` and decides the whole batch until replaced (as the build report says).

## Checks (this review, after the fixes)

| Check | Result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy -p aurora-core -p aurora-summary -p aurora-db -p aurora-registry -p aurora-gateway -p aurora-api --all-targets -D warnings` | clean |
| `rust` aurora-summary, aurora-registry, aurora-core, aurora-db | 62, 303, 112, 99 passed |
| `rust -p aurora-gateway` | 574 of 575 passed; `llm_bedrock_large_body_from_a_full_client_socket_is_answered` fails on this machine as in the build report and the P6-CARD-4 review (an LLM path this change does not reach) |
| `rust -p aurora-api` filtered (channels_, approval, approve_by_code, openapi, plugins_, peer_, builtin, direct_visibility, permission_matrix, route_inventory, foundation) | 607 passed |
| `scripts/plugins/check-builtin.sh` | all 16 ok |
| `web vitest` (whole) | 317 files, 4560 tests passed |
| `pnpm typecheck` | passed |
| mocked Playwright `fix-331` | 8 passed |
| `scripts/guards/run-all.sh`, `scripts/extract-schema.py --check` | passed, up to date |

No web, OpenAPI or migration change in the review; no database role touched.
