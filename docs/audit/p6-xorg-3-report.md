# P6-XORG-3 report: picking a partner organization by name

Built 2026-12-04 on `alexiri/p6-xorg-3`, not merged, not pushed. Owner decision D-552; C-1255; SEC-191. No migration.

## The route

`GET /v1/orgs/{org}/partner-organizations?q&limit&cursor` (`listPartnerOrganizations`)

| Field | What |
|---|---|
| `items[]` `{ id, name }` | every **other** organization whose name contains `q` (at most 80 characters, ignoring case, `%` and `_` literal), in name order; `limit` 1..=200, default 50 |
| `next_cursor` | holds the last entry's own name and id, nothing else |
| `partners[]` `{ id, name }` | the ids stored in `settings.agent_links_cross_org.partners` that still exist, whatever `q` and the page |

**The slug is not disclosed** and is not searched. Existing org summaries do pair it with the name, so the brief allowed
it; D-552 speaks of names only, and nothing needs it. Organizations of one name are told apart in the screen by their id.

The list is in name order, not the usual `created_at desc`: the usual cursor would have carried each page's last
organization's creation time.

## Who is refused

| Caller | Answer |
|---|---|
| member of `{org}` (session, or their API key of it) | 403 |
| workspace API key | 403 |
| not a member (an owner of another organization and an instance administrator included), suspended member | 404 |
| another organization's API key | 404 |
| nobody | 401 |
| owner or admin of `{org}` (session, or their API key of that organization) | 200 |

**For the reviewer:** an organization API key of an owner or admin reads the list, as the brief says (keys without the
role are refused as for other settings). The cross-organization agent picker gives a key nothing (P6-XORG-1 review).
Making this route session-only would be a one-line change.

Rate limits: the general and per-organization buckets, as other organization reads. Nothing else changed: the agent
picker, link creation, tasks, `cross_org_allowed` and the 404 for another organization's agent are untouched.

## Screen

Manage <org> › Settings › Agent links › **Only organizations I name**: a server search over every organization, **Load
more organizations**, the chosen ones heading the unsearched list. "An organization you aren't in (<id>)" is replaced by
**A removed organization (<id>)**, shown only for a listed id the API has no name for. The status line lost "The list
offers the organizations you can see." The shared `LoadMore` button is now `type="button"`, so it doesn't send a form
around it.

## Checks

Through `scripts/dev/test.sh p6-xorg-3` or `scripts/dev/heavy.sh p6-xorg-3`.

- `aurora-api`, filters `cross_org permission_matrix openapi agent_links`: 32 passed (`openapi.json` regenerated first).
- `aurora-db`, filter `cross_org`: 4 passed.
- Whole vitest: 316 files, 4550 tests passed.
- Mocked Playwright `p6-xorg-2` (the tab, both themes, 1280 and 390 px, axe and overflow): 16 passed.
- Mocked Playwright `stage4-axe stage4-routes -g org-settings`: 18 passed.
- `pnpm typecheck` clean; `pnpm lint` 0 errors, 7 warnings in files this lane did not change; `pnpm build` passed.
- `cargo fmt --all --check`; `cargo clippy -p aurora-db -p aurora-api --all-targets -- -D warnings`; `scripts/guards/run-all.sh`;
  `scripts/extract-schema.py --check`: all passed. `web/openapi.json` and `schema.d.ts` regenerated.
- The first `aurora-api` run failed all 17 tests with "connection refused": the shared test Postgres had died during the
  compile (podman still listed it as up). `test.sh` recreated it on the next run.
- Not run: the rest of the Rust and Playwright suites, the production Playwright project, any real-cluster journey.

## Commits

372280f9 (brief, D-552, code, tests, docs, tracking, this report) and the commit that adds this line.

## Tracking

PROGRESS: the P6-XORG-3 row (built, not merged), phase 6 "In progress" 1, and the **All** row recomputed as the column
sums (it read 747/701/4; the columns add to 748/704/2). FEATURES: `P6/07§partner-names`.
