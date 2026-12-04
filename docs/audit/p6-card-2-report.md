# P6-CARD-2 report: Indico cards name the room and the booking, and the sweep

Lane `p6-card-2` (branch `alexiri/p6-card-2`), built 2026-12-02 to 2026-12-04, **not merged**. Brief
`docs/tasks/P6-CARD-2.md`; the mechanism is P6-CARD-1's (`docs/audit/p6-card-1-report.md`, `-review.md`).
A first worker stopped at a spend limit with uncommitted Indico changes; they were reviewed against Indico's
source and corrected (below). No core code changed; no rule was loosened.

## 1. Two things the brief asked for that cannot be built with a package alone (owner decides)

1. **`book_room` cannot name the room.** It is served by the `/api/` host entry, the room read
   (`/rooms/api/rooms/{id}`) by `/rooms/api/`. The gateway makes a lookup only on the host entry that serves the
   held request (SEC-188, review finding 1, a **High**), so it sends nothing. Declaring the lookup would only put
   "not verified" and a warning on every card, so none is declared. Other reads of a room live under `/export/`,
   a third entry. Options: (a) leave it; the skills could prefer `create_booking` where the connection has
   `full:everything`; (b) **recommended if the owner wants the name**: a core change that lets a lookup use another
   host entry of the same app under the same registration **only when both entries inject identically**, with its own
   security review.
2. **The cancellation cards cannot name the room.** Indico 3.3.14's `GET /rooms/api/bookings/{id}`
   (`ReservationDetailsSchema`) has `room_id` and no room object, and a lookup takes its values from the held request
   only. The cards show the room's number, read from the booking. Options: (a) leave it; (b) a core change for one
   chained lookup (a second read whose variable comes from the first answer, same pattern rules); security review.
   The first worker's package pointed at `/room/full_name`, which a real Indico would never have answered; its
   mocked fixtures hid that.

## 2. Indico (package 1.7.0): cards before and after

| Tool | Before | After |
|---|---|---|
| `book_room` | Room ID, From, To, Time zone, Booked for, Reason | unchanged |
| `create_booking` | Room ID, Start, End, Repeats, … | **Room**, **Location**, Room ID, Start, End, Repeats, … |
| `cancel_booking` | Booking | **Room ID**, **Starts**, **Ends**, **Booked for**, Booking |
| `cancel_booking_occurrence` | Booking, Date | **Room ID**, **Booking starts**, **Booking ends**, **Booked for**, Booking, Date |
| `add_favorite_room`, `remove_favorite_room` | Room (a number) | **Room** (name), Room ID |

A `cancel_booking` card, as the fixtures assert it (before: `Booking 42` only):

```
cancel a room booking
Room ID     57
Starts      2026-12-03T10:00:00
Ends        2026-12-03T11:00:00
Booked for  Jane Doe
Booking     42
```
and when Indico refuses or does not answer:
```
cancel a room booking
Warning     (some values could not be checked against the app)
Room ID     not verified: the app answered with an error
Starts      not verified: the app answered with an error
Ends        not verified: the app answered with an error
Booked for  not verified: the app answered with an error
Booking     42
```

`lookup_required`: **off for every tool**. Booking destroys nothing; a cancellation must stay possible when the read
fails, and it can fail for reasons the person cannot fix (below).

### Who sees names, who sees "not verified"

Every tool with a lookup needs `full:everything`, which also covers both reads (`read:everything` or
`full:everything`). No lookup needs more than its tool.
- Personal token levels "Read only" (`read:user`, `read:legacy_api`, `read:everything`) and "Read and write" (adds
  `write:legacy_api`) do not include `full:everything`: with declared scopes these five tools are not offered;
  `book_room` works and its card is unchanged. Whoever ticks `full:everything` (token or OAuth) sees names.
- "not verified: <reason>": a token whose scopes are undeclared or wrongly declared and cannot read (Indico 403); no
  room-booking permission; booking details hidden from the user (`booked_for_user` is null, and one missing value
  leaves the whole lookup unverified); deleted booking or room; a slow Indico; **an answer over 64 KiB**. Indico's
  booking answer carries every occurrence and the room's other bookings in the same span, so long recurring series in
  busy rooms are likely to be "too large" (not measured on a real server).
- The core's reason list is closed: the card cannot say "needs `read:everything`". The setup guide says it.

Fixtures (`plugins/builtin/indico/tests/lookups.yaml`, `write.yaml`, `instance.yaml`): verified, 404, 403, timeout,
hidden details, missing value, hostile room name (markup, a fake card line, a right-to-left override), a very long
name, and ids outside the pattern (booking, favorite room, room in JSON): no read. The create fixtures assert the
room's name beside the dates (the card test the brief asked for). No web screen or web test lists these tools.

## 3. The sweep

Easy and fixed: same host entry, a read tool of the app, no extra scope, a value that is always present.

| Package (version) | Tool | Card showed | Read | State |
|---|---|---|---|---|
| indico 1.7.0 | see §2 | ids | rooms / bookings by id | **fixed** (except `book_room`; cancel room name) |
| sentry 2.5.0 | `update_issue` | org, issue number | `GET /api/0/organizations/{org}/issues/{id}/`: title, shortId | **fixed** |
| grafana 1.10.0 | `delete_alert_rule` | rule uid | `GET /api/v1/provisioning/alert-rules/{uid}`: title, group | **fixed** |
| atlassian 1.7.0 | confluence-dc `update_content` | page number (and the new title) | `GET /rest/api/content/{id}`: current title | **fixed** |
| indico | `add`/`remove_favorite_user` | user number | no by-id user read | listed |
| indico | `add`/`remove_favorite_category`, `_event` | number | `GET /export/categ/{id}.json`, `/export/event/{id}.json`: another host entry (as `book_room`) | listed |
| indico | `create_booking` "Booked for" (`User:101`), "Linked id" | identifier, number | no user read under `/rooms/api/`; events under `/export/` | listed |
| atlassian | confluence (Cloud) `create_page`, `update_page`, `create_footer_comment` | space / page number | `GET …/wiki/api/v2/spaces/{id}` (name), `…/pages/{id}` (title) | listed: **needs `read:space:confluence` / `read:page:confluence`, scopes the write tools do not require; owner decides** (both are default scopes) |
| atlassian | jira, jira-dc `edit_issue`, `add_issue_comment`, `transition_issue` | issue key, transition number | `GET …/issue/{key}?fields=summary`; the transition's name is in a list (a pointer cannot select by id) | listed: the key is readable; a lookup would cost parking on frequent comments |
| github, github-ghes | issue, comment, `merge_pull` | owner/repo, number | `GET /repos/{o}/{r}/issues/{n}` or `…/pulls/{n}`: title | listed: repository names with a `.` fail the pattern grammar and would always read "not verified" |
| github | `create_ref` | source commit sha | `GET /repos/{o}/{r}/git/commits/{sha}`: message | listed (same) |
| github, linear | `graphql_mutation` | operation and field names (ids in variables) | GraphQL reads are `POST`; lookups are `GET` | listed |
| gitlab | all project-addressed writes | project number or path, MR / issue / pipeline / discussion number | `GET /api/v4/projects/{id}` (path), `…/merge_requests/{iid}` (title) | listed: the usual `group%2Fproject` form fails the grammar (no `%`) and would always read "not verified" |
| gitlab | `apply_suggestion(s)` | suggestion numbers | P6-CARD-3 | listed |
| google-workspace | gmail `send_draft`, `modify_message` | draft / message id, label ids | `GET …/drafts/{id}`, `…/messages/{id}`, `…/labels/{id}`: recipients and subject are headers selected by name (a pointer cannot), only the snippet is reachable | listed |
| google-workspace | calendar `update_event`, `delete_event` | calendar id, event id | `GET …/calendars/{cal}/events/{id}`: summary, start | listed: calendar ids that are addresses (`@`) fail the grammar; untitled and all-day events miss a value |
| google-workspace | drive writes on a file | file id | `GET /drive/v3/files/{id}?fields=name` | listed: these cards use the summarize hook, which excludes lookups |
| microsoft-365 | `create_calendar_event` | calendar id | `GET /v1.0/me/calendars/{id}`: name | listed: Graph ids contain `=`, outside the grammar |
| notion | `update_page`, `create_comment`, `create_page`, `append_block_children` | page / block id | `GET /v1/pages/{id}`: `url` (the title's property name varies) | listed: needs the integration's read capability, apart from update/insert; owner decides. Blocks are not pages |
| grafana | `create_alert_rule`, `update_alert_rule` | folder uid, data source uid | `GET /api/folders/{uid}`, `/api/datasources/uid/{uid}` | listed: the cards are at the field limit for a card with lookups (30) |
| grafana | `update_dashboard` folder uid, `create_annotation` dashboard uid | uid, optional | `GET /api/folders/{uid}`; dashboards by uid are often over 64 KiB | listed: an absent optional value reads "not verified" every time |
| grafana | `delete_silence` | silence id | `GET …/alertmanager/grafana/api/v2/silence/{id}`: comment, creator | listed: no read tool serves it (adding one is a new tool) |
| caldav | `delete_event`, `move_event` | version, target address | `GET` of the `.ics` | listed: lookups read JSON only |
| aws-keys | S3 writes, `ec2_call` | bucket and key, action | — | readable already; instance ids in EC2 forms have no cheap `GET` read |
| postgresql, webhook, ics-calendar | — | no id-only card (no card, no fields, no writes) | — | nothing to do |

## 4. What an update means

- Each new lookup is a manifest widening (`Widening::Lookup`: indico 5 tools, sentry, grafana and atlassian one each).
  **For the packages shipped in a release nothing waits for approval**: project-signed built-ins activate with the
  release, widenings included, with the audit row `plugin.auto_approved` (D-381, `09 §10`). A copy from a directory,
  an upload or an addon source is held, and the instance admin sees one line per lookup ("<app> reads <path> with the
  connection and shows <pointers> of the answer on the approval card of <tool>").
- Existing grants and connections are unaffected: no tool, host or scope changes.
- Behaviour that does change for the eight tools with a new lookup (P6-CARD-1): a held request is never parked, and an
  earlier "allow for a while" approval grant does not cover it; each is waited for live and re-read at release.
- `min_core` stays `0.1.0` (the core's version has not moved); an older gateway refuses a snapshot with lookups.

## 5. Checks

All in this worktree on 2026-12-04, tests through `scripts/dev/test.sh p6-card-2`, builds through
`heavy.sh p6-card-2`.

| Check | Result |
|---|---|
| `scripts/plugins/check-builtin.sh` (all packages) | 16 ok |
| `test.sh rust --crates aurora-registry,aurora-summary` | 294 passed, 45 passed |
| `test.sh rust -p aurora-api plugins_upgrade` (run on the Indico commit; Indico unchanged since) | 9 passed |
| `test.sh rust -p aurora-api one_sentry_app` | 1 passed |
| `test.sh rust -p aurora-gateway grafana_`, `card_` | 2 passed, 23 passed |
| `cargo clippy -p aurora-registry -p aurora-api --tests -- -D warnings` | ok |
| `cargo fmt --all --check`, `scripts/guards/run-all.sh`, `extract-schema.py --check` | ok |
| Not run | the whole gateway and API crates, web tests (no web change, no screen lists these tools), `scripts/plugins/*_skills_test.sh` (no skill changed), `scripts/e2e/*`, GitHub CI |

Tests changed with the packages, none loosened: `builtin_versions` now asserts exactly which tools widen (card lookups
only; anything else fails), `plugins_upgrade` asserts the shipped Indico from a directory source is held for its five
lookups and replaces 1.1.1 once approved, `plugins_supersede` follows Sentry's new version.

## 6. What only a real Indico (or app) shows

Not run: the repository has no way to start an Indico, and no real Sentry, Grafana or Confluence was used. Indico
response shapes and permissions were read from the public 3.3.14 source. Unproven: the answers' real size (the
64 KiB cap on booking details), latency within 3 s, 403 behaviour for narrow tokens, a base-path instance, and the
Sentry, Grafana and Confluence answer shapes (written from knowledge of those APIs; not checked against their source
or a server).
