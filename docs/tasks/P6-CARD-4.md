# P6-CARD-4: card lookups keep parking and "allow for a while"; a long proposal is shown in full without a two-page card (phase 6; owner D-551)

## Owner (2026-12-04, D-551)
- "Card lookups: change the core, if it's really needed. I don't want to lose parking or "allow for a while". the lookup can be
  done when the request is initially received, it doesn't have to be redone after the parking."
- "Cut proposal: a, show the full text over several rows. careful with the UI, though, make sure the card doesn't become 2 pages long."

## Start
This branch (`alexiri/p6-card-4`, from local master) must first take the two finished, unmerged lanes: merge `alexiri/p6-card-3`
(GitLab apply cards, security-reviewed) and then `alexiri/p6-card-2` (Indico cards and the sweep). Resolve conflicts keeping both.
Read `docs/audit/p6-card-1-report.md`, `-review.md`, `p6-card-2-report.md`, `p6-card-3-report.md`, `-review.md`.
Another lane (FIX-329, GitLab reviews) holds GitLab app **1.8.0** and the same suggestions skill and will probably merge first: this
branch's GitLab app takes **1.9.0**; keep your GitLab skill edits small and easy to merge.

## A. Lookups keep parking and grants
Today a tool with lookups is never parked and no grant lets it through (`tool_approval.is_none()`-style guards; P6-CARD-1 chose it
because "a park or grant stores no card to compare"). Change the core so both work exactly as for any other tool:
- **Parking**: the lookups run when the request is first received; their card values are **stored with the parked approval** (a
  migration if needed) and are what the approver sees. When the parked request is later approved and repeated, **no lookup is
  re-run and no card comparison is made** (the owner's word). What binds is what binds every park today: the exact request (method,
  host, path, query, body digest, connection, tool) and policy re-evaluated at release. `lookup_required` is decided at first receipt:
  unverifiable then → refused, nothing parked.
- **A live hold** (not parked) keeps the P6-CARD-1 re-read at release (Q-P6-CARD-4, D-547). If the same approval moves from a live
  hold to a park, say which rule applies and make it consistent: after parking, no re-read.
- **"Allow for a while" and standing grants**: offered and consumed for tools with lookups under the same rules as other tools. A
  request let through by a grant (or an allow at the Act level) reads nothing, shows no card and goes through, as today for
  allowed requests (D-547); `lookup_required` does not change what an allowed request does. The first card that offers the grant
  must say, in the same words other cards use, what will pass without asking.
- Check every place the old guard sits (park eligibility, grant consumption, grant offer in the API/web/chat cards, batch approval,
  the `aurora-agent` command's wait/park messages) and the texts and docs that say lookup tools cannot be parked.

## B. A long proposed change is shown in full, compactly
Today a long proposal is cut on the card with a Warning row. Instead:
- The card carries the **whole** proposed text (and file/lines) as a multi-line value, not one clipped row: add a block value to the
  card model (or several rows) with its own cap (propose one, e.g. 200 lines / 16 KiB for all blocks of a card; justify), keeping line
  breaks and indentation, shown as untrusted quoted text (no markup; hidden and bidi characters made visible or warned as now).
- **What still does not fit the cap is refused** for a `lookup_required` tool (with a sentence telling the agent to post smaller
  suggestions or apply fewer at once); for other tools it is "not verified: too large". Nothing is ever approvable after being cut.
- **The card must not become two pages long** (dashboard): a block shows a bounded height (about 12 lines, less at 390 px) with its
  own scroll and a "Show all N lines" expander; several blocks (a batch of four) collapse each to a few lines with the file and line
  range as its heading; Approve and Deny stay reachable without scrolling past the whole text. Tokens only, shared primitives, both
  themes, no horizontal page scroll at 390 px (long lines scroll inside the block). `docs/14-web-dashboard.md` §Visual design.
- **Where the full text cannot be shown** (chat platforms' cards, push, e-mail, the terminal): show a short excerpt with how much is
  missing and **offer no approve action there** (only deny/block and a link to the dashboard), as the P6-CARD-3 review set for dropped
  rows. A text that fits those places whole keeps its approve buttons.
- Every surface that renders approval cards is checked: chat approval card, approvals inbox, push/notification text, activity/audit
  views, shared (D-178) cards, parked approvals, the CLI.

## Security (Opus review before merge; SEC-192)
The reviewer attacks: a parked approval released with a different body/connection; a stored card shown for another request; a grant
widening what passes beyond today's grant scope; `lookup_required` bypassed through park or grant; a block value forging card rows or
controls; the cap and the cut paths (nothing approvable unseen, on every surface); migration safety.

## Tests and gate
Gateway (park with lookups: stored card, approve, repeat executes without lookup; refused at receipt; live hold re-read unchanged;
grants offered and consumed), summary/block limits, API, web unit and mocked Playwright (long single block, batch of four, 390 px,
both themes, axe, buttons reachable), chat card tests, package fixtures, `check-builtin.sh`, fmt, clippy, guards, schema, generated
files. Docs: `06`, `07`, `09`, `13`, `14`, `API_CONTRACTS.md` (C-1252..C-1254), `17-security.md`, `tests/security-coverage.md`
(SEC-192), `90-decisions.md` (the D-551 row is there), PROGRESS, FEATURES (P6-CARD-2, -3, -4 rows, counts, next free).
