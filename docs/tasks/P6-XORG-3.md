# P6-XORG-3: an organization admin can pick any organization by name as a link partner (phase 6; owner D-552)

## Owner (2026-12-04, D-552)
"Naming partner organizations: Organization names aren't sensitive, showing them is absolutely fine."

## Why
P6-XORG-2 found that `agent_links_cross_org.partners` holds bare ids and no route names an organization the admin is not a member of,
so the partner list offers only organizations the viewer can already read; others show as "An organization you aren't in (<id>)".

## Change
- **API**: a read for owners and admins of organization `{org}` only: a searchable, paginated list of **other organizations' ids and
  names** (and the URL slug only if the existing org summaries already pair it with the name; say which), for choosing partners, and
  names for the ids already stored as partners (in the settings answer or the same route). Nothing else about another organization:
  not whether it allows links, its settings, members, workspaces, agents, governance or counts. Deleted organizations are left out
  (a stored id of one reads as removed). Members who are not owners or admins, and API keys without that role, get the same refusal
  as for other org settings. Rate-limited like other org reads. Add it to the permission matrix and OpenAPI; regenerate web types.
- **Web** (Manage <org> › Settings › Agent links): the partner search offers every organization by name; stored partners show their
  names; the "organization you aren't in" fallback stays only for an id that no longer exists. Help text unchanged otherwise.
- This discloses organization names to organization owners and admins, on the owner's explicit word. **Nothing else is widened**: the
  agent picker, link creation, the 404 behaviour for agents of other organizations and every other cross-organization rule stay.

## Tests and gate
API (who may call; fields returned are exactly id, name (slug); search, paging; deleted orgs; non-admin refused), permission matrix,
web unit and the mocked Playwright spec for the tab (390 px, themes, axe). fmt, clippy on changed crates, guards, schema, generated
files, web typecheck/lint/vitest/build. Docs: `05`, `04` or `07` as fits, `API_CONTRACTS.md` (C-1255), `17-security.md` and
`tests/security-coverage.md` (SEC-191), `90-decisions.md` (D-552), PROGRESS, FEATURES (counts, next free).
