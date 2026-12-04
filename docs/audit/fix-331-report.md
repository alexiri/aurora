# FIX-331 build report (2026-12-04, branch `alexiri/fix-331`, not merged, not pushed)

## How a bulk decision binds to what was seen

| Surface | What "allow several" decides now |
|---|---|
| API `POST /v1/approvals/batches/{id}/decision` | `approve` needs `ids`; only those that are waiting members of that batch and agent the caller may decide. Others change nothing and come back in `not_decided`. At most 1 000. |
| Dashboard "Allow all N once" | The ids of the cards listed in the group; N is that list. A member arriving over the live stream is listed and counted before a click can name it. Members behind "more exist than are shown" are never named. |
| Chat "Allow all once" | Judged at click time: the clicked card's request, plus waiting members of the same conversation whose cards were queued before it for the same space of the same integration and reached the platform. Later, undelivered, other-conversation members stay waiting. Each allowed one must be showable in the space clicked. No token change, so cards already posted follow the rule. |
| Always allow (`also_ids`) | A bulk path too: it approved every other waiting request of the same kind. Now only those named: the Approvals page names the agent's other listed requests; the conversation card names none. |
| `approve <code>`, single Allow, status rail, delegated-task card, CLI `approvals watch` | One request each; unchanged. |
| Push, e-mail, action approvals | No approve actions or no bulk action. No "allow for a while from a batch" exists. |

**Deny all** still denies every waiting member when no ids are sent (dashboard and chat): it lets nothing through, and a
person pressing it wants the batch stopped. With ids, it denies those.

## Old clients

- An old dashboard's batch allow (no `ids`): `409 batch_ids_required`, "Reload the page and try again: …", nothing
  decided. The check comes after authorization, so 404 and 403 answers are as before.
- An old dashboard's Always allow: the clicked request and the access change as before; no other request goes ahead.
- Old chat cards: covered by the click-time rule.
- Rolling upgrade: an old API replica ignores `ids` and decides the whole batch until it is replaced.

## Commit messages

New package field `whole: true` (request sources only): a line, or a block (P6-CARD-4's, same budget) when it has line
breaks or is longer than 200 characters.

- Now blocks: GitLab 1.10.0 `apply_suggestion`, `apply_suggestions`, `create_commit`, `write_repository_file` (JSON,
  address and form); GitHub 2.6.0 `write_contents` (both apps).
- This needed a core change (the flag, and a gateway refusal): `403 card_text_not_whole` when a `whole` value does not
  fit the card; for `lookup_required` tools (the apply tools) also when the body cannot be read for certain. This is
  stricter than before: the "JSON body not sent as JSON that also reads as a form" apply fixture was approvable with a
  warning and is now refused. A park made on an older apply card is asked again.
- Left: `create_commit`, `write_repository_file`, `write_contents` bodies over 16 KiB (large file content) or
  unreadable still show **no** body value, the message included, with the card's warning, and stay approvable (as
  before; refusing would block large commits). GitHub `merge_pull` and the other merge tools show no commit message on
  their cards at all. `git_push` shows none. Grafana `update_dashboard`'s save message is an ordinary row.

## Also changed

`QuotedBlock` is a labelled group instead of a region: two cards quoting a "Message" gave two identically named page
landmarks (axe `landmark-unique`, found by the new mocked spec). Chat batch cards gained a context line saying what the
two batch buttons decide.

## Checks

| Check | Result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy --all-targets -D warnings` on api, gateway, registry, summary, db, core, channels, cli | clean |
| `rust -p aurora-api` filtered (channels_, approval, approve_by_code, openapi, plugins_, peer_, builtin, direct_visibility, permission_matrix, route_inventory, foundation) | 606 passed |
| `rust` db, core, summary, registry, cli | 99, 112, 60, 303, 70 passed |
| `rust -p aurora-gateway` | 573 of 574 passed; `llm_bedrock_large_body_from_a_full_client_socket_is_answered` fails on this machine as in the P6-CARD-4 review (its precondition does not occur here) |
| `scripts/plugins/check-builtin.sh` (run with `bash`; the file is not executable here) | all 16 ok |
| `web vitest` (whole) | 317 files, 4560 tests passed |
| `pnpm typecheck`, `lint`, `build` | passed (lint: 7 warnings, 0 errors) |
| mocked Playwright `fix-331`, `p6-card-4`, `approvals-question` | 8, 8, 10 passed |
| `scripts/guards/run-all.sh`, `extract-schema.py --check` | passed, up to date |
| `web/openapi.json`, `schema.d.ts` | regenerated |

One first API run failed wholesale because the shared test Postgres had stopped accepting connections; `test.sh`
recreated it and the rerun passed. Not run: live GitLab/Mattermost checks, non-mocked e2e.
