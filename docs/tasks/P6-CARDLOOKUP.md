# P6-CARDLOOKUP: approval cards that show what a request points at — **proposal — phase 6**

> **Status: proposal (2026-12-02), owner's go to write it up (D-546); owner's answers 2026-12-02 (D-547): every
> recommendation accepted (see Answers below); briefs P6-CARD-1..3 written 2026-12-02, owner's go to build; P6-CARD-1
> in progress.** On the apply-suggestion card that cannot show what will be committed, the owner pointed out that
> Indico confirmations for room bookings also show internal room IDs instead of the room name, so the person has to
> trust that the agent is doing what it is supposed to; making the core aware of every app and how to talk to all APIs
> would not scale or make sense, and asked whether there was another way. The owner then asked for this proposal to be
> written and added to phase 6.

## Goal
An approval card for a write names **what the request acts on**, in words a person can check, without the core
learning any app's API. The app's package says how to read the name, and the gateway does the reading.

## Today
- **What a card can show** (`09 §approvals`, `06 §Approval holds`): only what the request itself carries, read by core
  decoders (`path`, `query`, `header`, `body` with steps: `json`, `form`, `base64url`, `mime_header`, `suggestion`, …),
  or by an `approval.summarize` hook. The hook runs in the hook host on the held request's body prefix and **has no
  egress** (`09 §permissions`: "approval.summarize never allowed").
- **So a card shows ids when the request has ids.** Examples we know:
  - Indico room booking confirmations show the internal room id, not the room's name.
  - FIX-324's `apply_suggestion` / `apply_suggestions`: the request is `PUT /suggestions/{id}/apply` with a number and a
    message. The card cannot show the merge request, file, lines or text that will be committed. It ships as *always
    ask* with the limit stated in its title (SEC-187, `docs/audit/fix-324-review.md`).
  - Any other write that refers to a thing by id.
- The person approving has to trust the agent's own account of what the id means, and a prompt-injected agent can give
  a false one.
- **Principle 1 of the app format** (`09 §1`): "A new mechanism is a core change (bar: needed by ≥2 apps)". Indico and
  GitLab already make two.

## Proposal
1. **Declared lookups in the package.** An app's `approvals` entry may declare one or more **lookups**: a read-only
   `GET` with a path template over the request's own values, and JSON pointers for what to take from the answer.
   Sketch:
   ```yaml
   approvals:
     book_room:
       title: Book a room
       lookups:
         room:
           get: "/rooms/api/rooms/{body./room_id}"      # values from the held request, validated (below)
           take: { name: "$.full_name", building: "$.building" }
       fields:
         - { label: Room, source: lookup, lookup: room, take: name }
   ```
   The core knows only: run the declared read, take the declared pointers, put them in the card. It names no app.
2. **The gateway runs it when it builds the card** (the approval hold, `06 §Approval holds` step 1), with **the held
   request's own connection credentials**, so it reads what that connection may read.
3. **Hard limits** (all in the package linter, and again in the executor):
   - `GET` only; the **same host** as the held request (or another host the package already claims); no redirects;
   - each template variable comes from the request through a declared decoder and must match a declared pattern
     (digits, a uuid, a slug), so a value cannot add a path segment, a query or a second host;
   - at most `CARD_LOOKUPS_MAX` (2) lookups per card, a short timeout, a response cap (64 KiB), results clamped like
     any card value; the call counts toward the connection's rate limit and is audited as a gateway-made read.
4. **Failure shows itself.** A lookup that fails, times out, answers a non-200 or does not contain the pointer gives the
   field the value **"not verified: <reason>"** plus the existing `Warning` field. It never shows a made-up value and
   never silently falls back to the id.
5. **What was shown is what is done.** When the approval is released, the lookup is read again and compared with what the
   card showed; a difference sends it back to *ask* with a new card (as the grant and policy are re-read on release
   today). This closes the window in which the thing changes between hold and release.
6. **The looked-up text is untrusted.** A room name, a file path or a suggestion's text is what somebody on the platform typed:
   quoted, clamped, and no markup, as every platform value on a card.
7. **Optional per tool: `lookup_required: true`.** A tool that is dangerous without the answer (apply a suggestion) is
   refused instead of asked when its lookup could not verify. Default off.
8. **Packages declare it, admins see it.** A package that adds lookups widens what the gateway reads for it, so the
   lookup list is part of the manifest diff an admin approves (as new hosts and tools are today).

## What it fixes, and what it does not
- **Indico**: room name instead of id on booking and cancellation cards, and similar on other id-only cards. This is
  the easy case: the request carries the id and the API has a read for it.
- **GitLab apply**: **harder than it first looks.** `PUT /suggestions/{id}/apply` carries no project or merge request, and
  GitLab has **no read of a suggestion by id** (404; found on CE in FIX-324). A lookup can only list a merge request's
  discussions and find the id in it, so the card needs the merge request from somewhere. Options in Q-P6-CARD-5.
  Until that is decided the apply tools stay as FIX-324 shipped them.
- It shows **what a request points at, not whether doing it is wise.** The person still decides.
- It adds a read before every held write of an app that opts in: latency on the hold path, and one more thing that can fail
  (which is why failure is explicit, item 4).

## Alternatives considered
- **The core knows each app's API.** Rejected by the owner: does not scale.
- **An `approval.summarize` hook with egress.** The hook host already exists. It would run app code (WASM) with network
  access on every hold: more power than a template reading `GET` + pointers, and `09 §1` keeps code to slow paths in the
  sandbox for a reason. It stays the fallback for what a template cannot say.
- **Show the agent's own description, labelled "the agent says".** Cheap, and useful in addition, but it is the very
  trust we are trying not to depend on.
- **Reuse responses the agent already read.** The gateway sees the agent's earlier `GET`s and could extract names from
  them. No new calls, but it only works if the agent read the right thing first, and an injected agent chooses what it reads.

## Security (an Opus review per brief)
- **A read oracle?** The gateway reads with the connection's credentials on the strength of a request the agent wrote.
  Everything it reads is shown only on the card, to people who can approve there. Two checks: the value shown must not exceed
  what the app declares in `take`, and a lookup is allowed only where the same connection could make that read as a
  tool (its scopes cover it); decide in Q-P6-CARD-3 whether the approver must also be able to use the connection.
- **SSRF and path injection** (item 3): the pattern per variable, one host, no redirects, no userinfo, `https` as for
  every instance host, the instance base path (D-467) built by the one resolver.
- **No new way to widen anything**: lookups never write, never forward the agent's headers, and never run for a request
  that policy already denies.
- **Cards must not show less than is sent** (FIX-322/323 review): lookups add information; they never replace the rules
  for repeated fields, folded names or form bodies.

## Questions for the owner (recommendation first)
- **Q-P6-CARD-1: Where does the read run?**
  - (a) Recommended: in the gateway, declared in the package (this proposal).
  - (b) In the hook host through a fetch function limited to the package's declared lookups.
  - (c) Not at all; keep cards as they are.
- **Q-P6-CARD-2: When a lookup fails?**
  - (a) Recommended: the card says "not verified" and may still be approved; a tool can ask for `lookup_required`.
  - (b) A failed lookup always refuses the approval.
  - (c) Always allowed, no flag.
- **Q-P6-CARD-3: Who sees looked-up data?**
  - (a) Recommended: any approver of that workspace; the lookup reads with the connection's own credentials and
    only what the package declares.
  - (b) Only approvers who could use the connection themselves.
- **Q-P6-CARD-4: Re-check at release (item 5)?**
  - (a) Recommended: yes, a changed answer asks again.
  - (b) No, show once.
- **Q-P6-CARD-5: GitLab apply, which merge request?**
  - (a) Recommended: leave FIX-324's apply tools as they are until the mechanism exists, then add an optional
    **context hint** the package declares (the agent says which merge request; the lookup lists its discussions and
    verifies that the id is in it, else "not verified" and `lookup_required` refuses). The hint is never trusted: only
    what the lookup finds counts.
  - (b) Withdraw the apply tools until then.
  - (c) Do it with FIX-324's follow-up now.
- **Q-P6-CARD-6: Other apps?**
  - (a) Recommended: Indico first, then one sweep of the built-in packages for cards that show only ids.
  - (b) Indico only.
  - (c) Every built-in package in one go.

## Answers (owner, 2026-12-02, D-547: all recommendations accepted)
- Q-P6-CARD-1: (a) the gateway runs the declared lookups. Q-P6-CARD-2: (a) "not verified", still approvable; a tool may
  set `lookup_required`. Q-P6-CARD-3: (a) any approver of the workspace sees what the package declares. Q-P6-CARD-4: (a)
  re-read at release; a changed answer asks again. Q-P6-CARD-6: (a) Indico first, then one sweep of the built-in packages.
- **Q-P6-CARD-5 (GitLab apply), with the owner's change:** (a) holds for the later context hint and `lookup_required`,
  **but FIX-324's apply tools no longer always ask: they follow the user's configured ask settings** like every other write
  tool (FIX-326). Until the lookup exists, at the Act level an apply goes through with a card, or none, that cannot show the
  file, lines or text; the owner chose that knowingly.

## Relations
- FIX-324 (apply tools; the case that raised it), FIX-322/323 review (rules cards must keep).
- `09 §1` principle 1: two apps need it. `06 §Approval holds`: the place it plugs in.
- D-467 (instance base path): the lookup's URL is built by the same resolver.

## Briefs (after the answers)
- P6-CARD-1: the format (`lookups`, `source: lookup`, linter), the gateway executor with its limits, the release
  re-check, audit rows, the card engine, docs; Opus security review (new SEC row).
- P6-CARD-2: Indico (room names on bookings and cancellations), then the sweep of other built-in cards; package tests
  (positive, failing lookup, hostile value).
- P6-CARD-3 (if Q-P6-CARD-5 allows): GitLab apply with the context hint and `lookup_required`.

## Numbers
D-546 (the owner's go for this proposal). C, SEC and migration numbers are taken when it is specified.
