# P6-CARD-3: the GitLab apply-suggestion cards show what will be committed (phase 6; owner D-546, D-547)

Starts after P6-CARD-1 is merged. Read `P6-CARDLOOKUP.md` (Q-P6-CARD-5), `P6-CARD-1.md`, `docs/audit/fix-324-review.md` and
`FIX-326.md`.

## Why
`apply_suggestion` / `apply_suggestions` commit text someone else wrote to a merge request's source branch, and their card cannot
show which merge request, file, lines or text: the request is `PUT /api/v4/suggestions/{id}/apply` (or `batch_apply` with up to
four ids) and GitLab has **no read of a suggestion by id** (404, proved on CE in FIX-324). The owner relaxed the always-ask rule
(FIX-326, D-547) knowing this, so the card is the only thing left to make honest.

## Change
- **A context hint** (new, small, in the P6-CARD-1 format; extend it if CARD-1 did not include it): a tool may declare
  `hints: { merge_request: { pattern: "^[0-9]{1,12}$" }, project: {...} }`. The agent sends the hint in a header
  (`X-Aurora-Context: project=123; merge_request=45`), which the gateway **reads and strips like `X-Aurora-Dry-Run`: never
  forwarded**, validated against the declared patterns, usable in lookup templates as `{hint.merge_request}`. The hint is a
  question the agent asks, never a fact: only what the lookup finds counts.
- **The lookup**: `GET /api/v4/projects/{project}/merge_requests/{merge_request}/discussions` (paged: 100 per page; read up to
  the cap `CARD_LOOKUP_PAGES_MAX` you justify), find the suggestion whose id is the one in the request, **verify** it is in that merge
  request, and show: merge request (title and `!iid`), source branch (where it will be committed), file, line range, the proposed
  text (quoted, clamped, the suggestion block rendering FIX-324 already has), and its state (open / applied / outdated).
  For `apply_suggestions` do it for every id (one read serves all) and show all, or "not verified" for the ones not found; never a
  shorter list than is sent.
- A `find` step for `take` (match an element of a list by a value) if CARD-1's pointers cannot express it; keep it as small as the
  need: one list path, one equality, no expressions.
- **`lookup_required: true`** on both tools: when the suggestion is not found in the stated merge request (a wrong or missing hint,
  an unknown id, an outdated or already-applied one, a page cap hit), the request is **refused** with a sentence that tells the agent
  what to send; so an apply that cannot be shown is never asked, and with the owner's ask settings (FIX-326) an apply that can be
  shown goes through or is asked as the person set it.
- Update the `gitlab-suggestions` skill: send the hint, with exactly how; what the refusal means; still say file, lines and text
  before applying. Bump the GitLab app version; new lookups are a widening an admin approves (say it in the report).
- Prove on a real GitLab CE (as FIX-324 did; `connectors/gitlab/tests/live_ce.rs`): apply one with a right hint (shown and applied),
  a wrong merge request (refused), a batch, an applied or outdated suggestion, a missing hint, a hostile suggestion text.

## Security (Opus review)
The hint is attacker-controlled: it chooses which merge request is read; the id check and `lookup_required` make it safe only if the
found suggestion is the one GitLab will apply (ids are server-wide, so a found id is the same suggestion). Check that, the header strip
(never forwarded, cannot be smuggled in another case or twice), the paging cap, and that the card cannot show less than is sent.

## Tests
Gateway fixtures with mocked pages (found on page 2, not found, hint missing, hostile text), the registry linter for hints, the
fixture runner, `live_ce`. Update FIX-326's registry test if it asserts the tools' fields.

## Not in this brief
Resolving threads, reactions, other apps.
