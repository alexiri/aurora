# P6-CARD-3 security review (Opus, 2026-12-04, lane p6-card-3)

Reviewed: `git diff master...HEAD` on `alexiri/p6-card-3` (build a15ecb52..b17a5e1d over master cc1e0cc9), read in
full, not from the builder's report (`docs/audit/p6-card-3-report.md`). The rules of the P6-CARD-1 review
(`docs/audit/p6-card-1-review.md`) and of FIX-324 were checked again on the hint and the `find` lookup. Probes on a
throwaway GitLab CE 19.5.9 (`p6-card-3-review-gitlab-ce`, removed with its three volumes). SEC-189 in
`17-security.md` and `tests/security-coverage.md`.

## Findings and changes

| # | Severity | Finding | Change |
|---|---|---|---|
| 1 | **Medium** | **A chat card that drops rows still offered Allow.** The 1:1 chat approval card holds 12 rows. A batch apply of four has 27 (two body rows, four of the merge request, the message, five per suggestion), so suggestions 2 to 4 (file, lines, proposed text) were never on the card, and "Allow once" and "Allow all once" were there. The builder's notice ("N more rows … read all of them before you decide") informed but did not stop an approval made without seeing what is committed. | A card that leaves rows out mints **no Allow token**: only Block (and Block all for a batch, since allowing the batch allows this one too); the notice now says to allow it on the approval page, which shows every row. Cards that fit are unchanged. Tests `channels_cards::a_chat_card_with_more_rows_than_it_holds_says_so` (buttons asserted) and `a_batch_card_that_leaves_rows_out_offers_no_allow`. b4343568 |
| 2 | **Medium** (partly left for the owner) | **A cut proposal is approvable.** A card value is 200 characters, so a proposed text longer than about 150 to 190 characters is cut. The builder announces it inside the value ("CUT, read all of it in the app (n lines, m characters)") and the release compares the whole text, but the person can approve after seeing only the start: a harmless first line with harmful lines after the cut is the attack (anyone who can comment on the merge request writes the suggestion; an injected agent applies it). | Done: a card whose quoted value is cut or has hidden characters puts a **Warning row first** ("Some text below is cut short … Read it in full in the app before you approve."), where a chat card's row cut cannot drop it (with finding 1, a cut chat card is also not approvable there). **Left for the owner** (see below): whether a cut proposal may be approved at all. Test `find_cards::a_cut_or_hidden_proposal_is_warned_about_first`, the hostile `write.yaml` case asserts the Warning, `card_gitlab_live` asserts it first. 82bf20eb |
| 3 | Low | **The card's row cap could drop a row unsaid.** `ApprovalSummary::clamp` keeps 33 rows. The linter reserved 3 for Warning rows beside at most 30 declared rows, but a card can put up to five first (address, form, body, not verified, and now quoted text not whole), so a 30-row card with four or five warnings lost its last rows silently. | The linter reserves five: a card with lookups has at most 28 rows (a `find` field counting four). GitLab's batch card has 27. Test `lookups::a_card_with_lookups_keeps_room_for_all_five_warnings`; `09` updated. 82bf20eb |

## Probes on GitLab CE 19.5.9 (by hand, own project, root token)

- An edited comment's suggestion gets a **new number** (10 became 12) and applying the old number answers `404`
  ("not found"): the text read at hold and re-read at release is the text GitLab commits; an edit between the two is
  a changed card or a refusal (the builder's live run also shows the release refusal).
- `batch_apply` with one number twice: `404`, nothing applied (the card shows the number twice: more, never less).
- Numbers sent as JSON strings (`["11"]`) apply the same suggestion; the card reads them the same (`"11"`).
- `PUT /suggestions/011/apply` is read by GitLab as 11 (answered as the already applied one, not `404`); the card
  looks for `011`, does not find it and the request is refused at the Ask level: fail closed. Same for `"011"` in a
  batch.
- `per_page=100` is honoured (`X-Per-Page: 100`).

## Reviewed, sound, unchanged

- **The hint header.** Read only from `x-aurora-context` given once (`HeaderMap::get_all` is case-insensitive, so
  two headers in different cases are "twice": no hint); the closed grammar rejects commas, quotes, `%`, `/`, `.`,
  non-ASCII, empty parts, repeated or upper-case names and values over 128; at most 4 pairs, 512 bytes. Every header
  whose name, with `_` read as `-`, starts with `x-aurora-` is removed at step 1 of every request of the proxy
  listener (MITM and absolute form; webhooks, git and link lanes pass through the same function), before routing,
  policy, cards or any upstream; lookups start from an empty header map. A trailing dot (`x-aurora-context.`) still
  starts with the prefix and is removed. HTTP/2 pseudo headers are not in the header map. Obsolete line folding is
  refused by the parser. Values reach only `{hint.<name>}` of the matched tool's declared lookups after the hint's
  pattern (GitLab: `^[0-9]{1,12}$`), so a hint chooses neither host, segment nor query; the rendered path is
  rechecked whole. Unknown names are ignored; a tool without hints ignores the header (still stripped).
- **Binding.** Suggestion numbers are the server's: the element found in the hinted merge request's discussions
  under the very number the request sends is the suggestion GitLab applies; another project, another merge request
  or a made-up number is not found and refused; the merge request lookup and the discussions lookup use the same two
  hint values, so the merge request shown is the one whose discussions hold the number. Values looked for come from
  the request under the card's doubt rules: a repeated or case-folded `ids`, a truncated body, a fifth number, a
  float, a nested list, a value outside the pattern: no plan, refused. Two different elements under one number:
  "not verified". A list longer than 10 pages of 100: "too long", refused; a page over 2 MiB, not JSON, or with an
  ambiguous name: the whole lookup unverified, refused. Notes the account cannot read are not listed, so their
  suggestions are not found (refused). The source branch of a merge request cannot be changed; a retarget changes
  nothing that is committed, and any change of a shown value (title, branch, file, lines, text, compared whole) asks
  again at release. An attacker who can comment can make an apply fail (a giant note, a thousand threads): refusal
  only, never a wrong card.
- **Ask settings (D-547).** Lookups run only for a request policy has decided `needs_approval` and that no grant
  covers; an allowed apply (Act level, broad allow) reads nothing and is forwarded as on master (the header is
  stripped, not required by the gateway). `lookup_required` only turns an asked-about apply that cannot be shown
  into a refusal. Tools with lookups are never parked and never consume a conversation grant, so the apply tools now
  ask every time they are asked about (stricter than 1.7.1).
- **Credential path.** Unchanged from P6-CARD-1 (its High fix holds): the first page's path goes through
  `served_alike`, the intercept check, `identify_tool` as a read tool the connection's scopes cover, the instance
  and tenant guards, `ensure_fresh`, `inject_and_route`/`finalize_request` per page, the echo needles per page; later
  pages differ only in `page=`. Each page takes one slot of the connection's lookup window (60/min, 5 000/day) and
  writes one request-log row. Worst case per held apply: 1 + 10 reads at the hold and again at release (22), so the
  window allows about five full holds a minute per connection; a flood is refused at the window, then at the
  agent's own request limits.
- **Card text.** Quoted values escape line breaks, tabs, quotes and backslashes, write every invisible character
  out, mark runs of spaces, and never exceed the value cap, so no row can be forged and nothing vanishes unsaid;
  markup stays literal and chat cards escape it.
- **Compatibility.** An older gateway refuses a snapshot with `hints`, `find`, `quoted` or `large_answer` and keeps
  its previous one (the P6-CARD-1 review proved this behaviour of master's parser for unknown keys). 1.8.0's four
  lookups are a widening the admin approves (`diff.rs` also widens when a used hint's pattern changes). Agent-facing
  text (skill, operations, refusal sentences, hint descriptions) cites no internal ids.

## Left, and why (owner decisions)

- **May a cut proposal be approved?** (finding 2). Options: (a) accept as now: cut said in the value and by a
  Warning row first, the whole text compared at release, the person reads it in GitLab; (b) refuse an apply whose
  proposal does not fit (a clear refusal telling the agent the person must apply it in GitLab), which makes most
  multi-line suggestions unappliable through an approval; (c) **recommended**: show a quoted text over several rows
  (or in the card's 1 000-character `text` slot for a single apply) within the card's row budget, and refuse only
  what still does not fit. (c) is a format change (rows vary with the text), so it was not done in the review.
- **Shared-space chat cards (D-178)** show no rows and still offer Allow; the `approve <code>` text command of a chat
  without buttons is not limited by finding 1's row rule. Both predate this lane; the owner's D-178 chose the first.
  Options: no Allow on any chat card of a tool with lookups, or keep.
- **"Allow all once" on another card of the same batch** still allows a request whose own card left rows out
  (batch semantics: allowing a batch from one card was always allowing requests whose cards the person did not
  open). Keep, or let a batch decision skip approvals whose chat card was not whole.
- **Internal notes:** a suggestion in an internal note is read with the connection and shown to every approver of
  the workspace (Q-P6-CARD-3 (a), D-547), who may not see internal notes in GitLab.
- **Old `aurora-agent`:** the header parameter is `required` in 1.8.0's operations file and an older
  `aurora-agent` forbids `x-aurora-*` headers, so with an old sandbox image the apply operations cannot be called
  through `aurora-agent` at all, even at the Act level (`curl` works). Ships with the gateway that understands it;
  low.
- **Lookup concurrency:** a `find` lookup holds one of the gateway's 16 lookup places for up to 10 s; many slow
  holds across connections can make other cards' lookups wait into "timed out" (refused where required). Bounded by
  the per-connection window; low.
- **Request trailers** of a chunked request body are not header-stripped (pre-existing, every `x-aurora-*` header;
  GitLab ignores them).

## Checks (tests through `scripts/dev/test.sh p6-card-3`, builds through `heavy.sh p6-card-3`)

On 6b0219f3 (the review's last code commit):

- `cargo fmt --all --check`: clean.
- `cargo clippy -p aurora-summary -p aurora-registry -p aurora-api -p aurora-gateway --all-targets -- -D warnings`:
  clean.
- `rust -p aurora-gateway card_ hygiene hold approval_ params_matching check_snapshot`: 103 passed.
- `rust --crates aurora-summary,aurora-registry`: 51 and 302 passed.
- `rust -p aurora-api channels_cards`: 45 passed.
- `card_gitlab_live` (ignored) on GitLab CE 19.5.9: 1 passed (77 s), with the Warning row asserted.
- `-p aurora-connector-gitlab --test live_ce` (ignored) on the same server: 1 passed (114 s).
- `scripts/plugins/check-builtin.sh` (all packages, rebuilt binaries): all 16 ok.
- `scripts/guards/run-all.sh`: all guards passed. `python3 scripts/extract-schema.py --check`: up to date.
- Not run: the whole gateway, api and supervisor crates, the workspace, web tests (no web change), `scripts/e2e/*`,
  GitHub CI. `aurora-supervisor` unchanged by the review.

Commits: 82bf20eb (Warning row, linter room), b4343568 (chat card), 6b0219f3 (fmt), and the docs commit.
