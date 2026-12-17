# 07 — Policy, Grants and Approvals

Phase: **0**. Crate: `aurora-policy` (pure, no I/O), linked by **both** the
gateway (enforcement) and the API (simulation, effective views, warnings).
There is exactly one implementation of every matcher and of the evaluator.

## One rule model, three jobs

1. **What a request may do**: allow, block, require approval, rate-limit.
2. **Which credentials may be injected** for an agent (injection selection).
3. **Defaults**: a per-scope Default Rule (deny-by-default posture for
   credentialed traffic).

## Rule sources and order

Per **scope** (organization; workspace) the evaluator receives one ordered list:

1. **Hand-authored rules** of the scope's *published* generation, by ascending
   `priority`.
2. **Derived rules** of the scope (from grants and app blocklists), ordered by
   `(source_kind, source created_at, ordinal)` — `blocklist` before `grant`.
3. The scope's **defaults**:
   - the **Default Rule** (`default_action`: `none` = no default) for
     requests on which a credential is injected;
   - the **uncredentialed default** (`none` | `block`, with an allow-list) for
     requests on which nothing is injected. For the org scope it comes from the
     org's effective **egress posture** (`08 §11.6`: `credentialed_only` ⇒
     `block`, allow-list = org egress allow-list ∪ instance baseline); for the
     workspace scope from the published generation's
     `uncredentialed_default` / `uncredentialed_allowlist`.

Hand-authored rules are the administrator's overrides and therefore come first;
grants provide the per-agent defaults beneath them.

LLM governance (`08 §11`) is not expressed as rules: it is enforced by its own
gateway step before evaluation (`06`), so it cannot be loosened by any rule.

## Rule anatomy

**Fail-closed speaker binding (phase 2, RFE-005).** A privilege tied to a
person is never granted to unattributed traffic: an **allow** rule whose
identities are `user` kinds does not match (so it neither allows nor *selects a
credential for injection*, see *Injection selection*) when there is no matching
speaker. A **block / require-approval / rate-limit** rule naming a `user` also
does not match speakerless traffic — that traffic is not that person's; to
restrict unattributed traffic write the rule with an `agent` identity or empty
identities. Authors who want "anyone with access" write empty identities, not a
roster of users. Existing phase-0 rules are not rewritten; their meaning
narrows, and the editor/warnings say so (below).

**Group identities (phase 4, P4-GRP-1, D-131, SEC-71).** A `group` identity
(`{ "kind": "group", "id": uuid }`, a directory group of the rule's org, `04 §Groups`)
matches **only when the request has a speaker and the group id is in the evaluator's
principal set**, i.e. the turn's author is currently a member of that group. The
principal set is `{agent_id} ∪ speaker_group_ids` (`06 §Credential authentication`):
the gateway resolves the speaker's groups once per credential resolution and passes them
in; `aurora-policy` stays pure and never loads a group. Everything said for `user`
identities applies unchanged and for the same reason: **with no speaker** (boot-token,
BYO, schedule, webhook, watch, peer, system, bot-authored turns, or a speaker who lost
`can_use`) a group identity never matches, so a privilege granted to a group is never
granted to unattributed traffic, and an allow rule naming only groups neither allows nor
selects a credential for such traffic (*Injection selection*); a block, require-approval
or rate-limit rule naming a group also does not match it. Identities are OR-ed with the
other kinds. Three more rules keep the semantics from widening:

- **A removed group never turns a rule into "anyone".** Deleting a group does not rewrite
  rules (published generations are immutable and drafts are not touched): a rule whose
  identities are non-empty keeps them, and a dead group id is simply in no principal
  set, so such a rule matches nobody. The author is told by the warning
  `rule_names_removed_group` (below); an empty `identities` array is still the only way
  to say "anyone".
- **Authoring validates.** A `group` identity must name a group of the **scope's org**
  (the org rule's org, the workspace rule's workspace org), else 422
  `unknown_identity`; a rule holds at most `RULE_GROUP_IDENTITIES_MAX` (20) group
  identities. Group ids are not secrets; the editor shows names.
- **Org and workspace stay separate.** A group identity in an org rule matches speakers
  of any workspace of the org (the group is org-wide); in a workspace rule it matches the
  same way. Membership, not workspace binding, is what is tested: a group that holds no
  binding on the workspace still matches its members' turns there (a person must still
  have `can_use` to be a speaker at all).

Stored in `policy_rules` (hand) or `derived_rules.rule` (derived).

| Part | Shape / meaning |
|------|-----------------|
| `identities` | `[{ "kind": "agent", "id": uuid } | { "kind": "user", "id": uuid } | { "kind": "group", "id": uuid }]` (phase 4, P4-GRP-1: `group`, below). Empty = anyone. An `agent` identity matches when the id equals the request's agent. A `user` identity: **phase 0** matched when the user is in the request identity's `principals` (users with `can_use` on the agent's workspace — "workspace roster" semantics, so a rule naming Alice matched every request by the agent whoever was speaking). **From phase 2 (RFE-005)** a `user` identity matches **only when the request's `speaker_user_id` equals that user**, i.e. the turn that caused the request was authored by that person (`06 §Credential authentication`). With **no speaker** (boot-token, BYO agent-token and BYO context traffic, schedule/webhook/watch/peer/system/bot-authored turns, or a speaker who lost `can_use`) a `user` identity **never matches**. Several identities are OR-ed. |
| `targets` | Empty = anywhere. Kinds below. A rule matches if **any** target matches. |
| `action` | `allow` \| `block` |
| `require_approval` | allow only. (phase 2, RFE-011a) With the optional `approval_timeout_secs` (60 … `approvals.max_timeout_secs`; absent = no preference, see *Approval deadlines*) |
| `rate_limit` | allow only: `{ "count": 1..100000, "per": "minute"|"hour"|"day" }` |
| `conditions` | AND-ed: `[{ "on": "body", "op": "contains"|"not_contains"|"equals", "value": string ≤1024, "json_pointer"?: string }]` |
| `enabled` | disabled rules are skipped |

Target kinds (matching uses the **request facts** below):

| Kind | Fields | Matches when |
|------|--------|--------------|
| `app` | `app_id`, `tools?: [tool_id]` | request's app = `app_id` and (no tools, or request tool ∈ tools) |
| `connection` | `id`, `tools?` | winning credential is that connection (and tool constraint) |
| `app_connections` | `app_id`, `scope: workspace|organization|any`, `tools?` | winning credential is a connection of `app_id` at that scope |
| `secret` | `id` | winning credential is that secret (generic or LLM) |
| `secrets` | `scope: workspace|organization|any`, `kind?: generic|llm` | winning credential is a secret at that scope (and kind) |
| `network` | `host` pattern, `path?` pattern, `methods?` | host/path/method patterns match |

**Request facts**: `host`, `port`, `path` (normalized), `method`, `body_prefix`
+ `truncated`, `app_id?`, `tool_id?`, `winning_credential?` (`connection{id,
app_id, scope}` \| `secret{id, kind, scope}`), `injected` (= winning credential
present), `is_llm_host`, `identity` (agent id, principals; from phase 2 also
`speaker_user_id?`; phase 4, P4-GRP-1: `principals` also holds the speaker's group ids).

(phase 6, P6-GITLAB2, D-572, D-573) **Tool and route.** The request facts carry both `tool_id?` and
`route_id?`: the **tool** is what a person allows, is asked about or blocks, and the **route** is the one
request shape inside it that matched (`09 §3.4 tools`). **Every rule, grant, "Always allow" and the access
table work on tools; a route is never a rule target** and is not grantable. The route is evidence: it goes into
the trace, the approval record, the request log and the card's title. An old-style tool (matching keys on the
tool itself, no `routes`) is a tool with one route of the same id, so every existing rule, grant and log row
reads as before. When a request matches no named route, the one **fallback** tool whose routes cover it
(`fallback: true`, `09 §3.4`) is the request's tool, and its route is the fallback's route.

## Matching primitives

- **Host patterns**: case-insensitive, no trailing dot. Either exact, or
  containing **exactly one** `*` that splits the pattern into prefix and suffix:
  a host matches if it starts with the prefix, ends with the suffix and is
  strictly longer than both together (`*.example.com` matches `a.example.com`
  and `a.b.example.com`, not `example.com`). Patterns with more than one `*`
  are rejected at authoring and, if ever encountered at runtime, match nothing.
  An optional `:port` in a pattern must equal the request port; without it any
  port matches. (FIX-109) Host patterns are ASCII: clients send the punycode form, so an
  internationalised name is written in its punycode form (`xn--bcher-kva.example`);
  authoring refuses other characters with that hint (a Unicode pattern would be accepted
  and never match).
- **Path patterns**: `/`-separated segments; a segment is a literal, `*` (exactly
  one non-empty segment) or, as the **last** segment only, `**` (zero or more
  segments). A literal segment may end with `*` for prefix matching within that
  segment (`/v1/file*`). Query strings never participate. (FIX-109) A trailing `/` is
  not significant: `/a/b` and `/a/b/` match the same literal pattern (most frameworks
  serve both identically, and doubt only tightens: a block on `/v1/users` must also stop
  `/v1/users/`). For allow rules this loosens by the slash variant.
- **Methods**: uppercase list; empty = any.
- **GraphQL kind** (tools tagged `graphql: query|mutation`): parse the JSON
  body (`{query, operationName}` or a batch array) and the GraphQL document
  (`graphql-parser`). Result is `query` only if every operation that could
  execute is a query; **missing, truncated or unparsable body, subscriptions,
  or any doubt ⇒ `mutation`**. So is a URL that carries `query`,
  `operationName` or `extensions` (some servers let the URL override the body;
  names are decoded and compared without case, and one that cannot be decoded
  counts). A block on mutations always holds on doubt; an
  allow on queries never admits a mutation.
- **Git operations** (tools tagged `git: push|fetch`): `…/git-receive-pack` and
  `…/info/refs?service=git-receive-pack` are `push`; `…/git-upload-pack` and
  `…/info/refs?service=git-upload-pack` are `fetch`.
- **Conditions and truncation**: a condition whose answer depends on bytes
  beyond the buffered prefix (or on an unparsable JSON body when
  `json_pointer` is set) is **unknown**. What an unknown condition does to a
  rule that no other condition rules out depends on the rule (*Doubt*, below).
- **Doubt** (FIX-309, D-531). Doubt never gives a more permissive verdict than
  either answer to it ("the rule matched" or "it did not"), at request time and
  at CONNECT time:
  - a **block** rule in doubt **matches**;
  - a **plain allow** rule (no approval, no rate limit) in doubt does **not**
    match;
  - an allow rule with **`require_approval` or `rate_limit`** in doubt both
    restricts and permits, so it **does not end evaluation by itself**. The
    scope is read both ways, the rule matched (hold, or count the limit) and not
    matched (the rest of the list, then the defaults), and the stricter reading
    decides: `block` > `rate_limited` > `needs_approval` > allow with a limit >
    plain allow > no verdict. So a later block still blocks (and nothing is
    held or counted); where nothing later refuses, the request is still held, or
    still allowed under the limit and `rate_limited` once it is spent. A limit
    is counted only when the reading that used it decides; when two readings end
    in the same verdict, both limits count and the shorter approval deadline
    applies (a doubtful request must not spend only the looser one), and the
    rule in doubt is the one reported. Such a match is never the explicit allow
    that satisfies a package's *Ask* default. The trace marks as matched only
    the rule of the reading that decided.
- **One reading of a JSON body** (FIX-284). A decision is made on a parsed body
  and the receiver gets the bytes, so a body two parsers may read differently is
  doubt. Member names are taken literally (`serde_json`'s private raw-value name
  included, which its own `Value` parser would unwrap). Whatever a decision reads
  must have one reading:
  - on the way to a pointer, no name is held twice, and none matches the token
    only, or also, without case (the Kelvin sign, the long s and the dotless i
    fold to `k`, `s` and `i`);
  - the value a condition compares repeats no name at any depth, holds no two
    names in one object that differ only in case (`force` beside `Force`; FIX-309),
    and holds no whole number the bytes did not write as an integer (`1e2`,
    `100.0`);
  - (FIX-309) when that value is an object or an array, the case of its member
    names does not decide. It is compared as text, with case, and what is found
    so is found. Where it is not found so but would be with every character of a
    member name read without case, the condition is Unknown: `contains
    "force":true` against `{"Force":true}`, for every operator (`not_contains`
    included). Because a name's case also moves it among its siblings, the text
    is read without case twice: members sorted as the body spells them, and
    sorted without case. String values and numbers keep their case and bytes. For
    this reading the rule's value is not taken apart or changed, so it may be any
    fragment. A compared string (not an object or array) is compared with case;
  - (FIX-311, FIX-312) when that value is an **object or an array** and the
    rule's value names members of an object or is an array, neither the place of
    those members or elements nor the type a value is written in decides either.
    A value names members when it reads as JSON object members: a **braced**
    object with one or more (`{"force":true}`), **two or more** without braces
    (`"force":true,"branch":"main"`), or **one** without braces
    (`"force":true`, `"opts":{"a":1}`, `"labels":["prod"]`; under `equals` only
    one whose value is an object, since no other is ever the whole text of an
    object). A value is an array when all of it reads as a JSON array with at
    least one element (`["prod"]`). A value that is neither (cut in the middle
    of a member, or with two names that are one without case), `{}` and `[]` are
    text only here. A hit in the text decides as before, wherever it is found.
    Where the text misses, with and without case, but what the value names is
    held as follows, the condition is Unknown, for every operator:
    - `contains` and `not_contains`: **some object within the compared value**, at
      any depth, the compared value itself included, holds every named member at
      any position among its own members; or, for an array value, **some array**
      there holds it. So a rule on `/actions` finds
      `"action":"delete","file_path":".gitlab-ci.yml"` in whichever element of the
      array holds both (a pointer cannot: the sender chooses an element's place).
      One object must hold all the named members: members spread over sibling
      objects are a miss. An object given as a named member's or listed
      element's value (inside its arrays too) may hold more members than the
      rule writes. An **array** is held by one that has **every element listed**,
      in any order and among any others (`"labels":["prod"]` finds
      `["dev","prod"]`); an element listed twice need be there once, and `[]`
      only by an empty array;
    - `equals`: the compared value itself is exactly that: an object with
      **exactly** those members, or an array with exactly those elements in that
      order, and so is every object and array inside them.

    Member names are read without case at every depth. The values compare as
    JSON values, not as text: `3.0` is `3`, strings keep their case, and a
    scalar is also compared as a receiver that coerces types reads it (next
    item). A member or element that is missing or has another value is a miss;
  - (FIX-312) many receivers **coerce types** (form-style APIs read `"true"` or
    `1` as `true`), so a scalar written in another of these forms is doubt, not a
    miss. This is the whole list, and it works both ways, whichever side the rule
    writes:
    - a boolean: `true` is also `"true"`, `"1"` and `1`; `false` is also
      `"false"`, `"0"` and `0`;
    - a number and a string that writes it as JSON writes numbers, with nothing
      around it (`5` and `"5"` or `"5.0"`; not `"05"`, `"+5"` or `" 5"`);
    - `null` and `""`.

    Two strings are never coerced to each other (`"1"` is not `"true"`,
    `"5"` is not `"5.0"`), and nothing else is: not `"TRUE"`, `"yes"`, `"on"`,
    `2`, nor `null` for `false` or `0`. It applies to every value read by member
    or element (above), and to a pointer that leads **to a scalar** (a string,
    number, boolean or null): there the rule's whole value is also read as one
    JSON scalar (an empty value as `""`), and where the text misses but the two
    are one value by this list, or are the same value written differently
    (`1.50` for `1.5`, `"main"` with its quotes for the string `main`), the
    condition is Unknown, for every operator. A value that is a scalar or a
    piece of text, compared with an object or array, is not coerced;
  - the GraphQL kind applies the first rule to `query` and `operationName`.

  In short: a whole number written as a float (`100.0`, `1e2`, `-0`), a name
  that also, or only, appears in another case, or two names in the compared value
  that differ only in case make a policy condition **Unknown**: a block rule
  blocks the request, a plain allow rule does not match, and a rule that requires
  approval holds it (or a rate limit counts it) unless the rest of the scope is
  stricter (*Doubt*, above).

  So how `contains` and `equals` read the values of a body (`not_contains` is
  `contains` turned round, and unknown stays unknown). Because the lookup by
  member, element and type (FIX-311, FIX-312) only ever makes a condition
  Unknown, a block rule holds when a request puts another member between the
  named ones, writes them in an order the sorted text does not have, nests them
  deeper, adds elements to a named array or reorders it, or writes a value in
  another of the listed types; an approval rule holds such a request unless the
  rest of the scope is stricter; and a **plain allow rule still does not match
  it**: it matches only what the text finds, with an object's members in sorted
  order, nothing between the named ones, and values in the types the rule
  writes. Write an allow rule's members in that order, or use one condition per
  member with a `json_pointer` to each.

  What is off the path decides nothing. The same reader serves every other place
  that parses a request body and lets the bytes, or a rewrite of them, go on: a
  model allow-list reads `/model` (no reading ⇒ no model); an approval card
  shows no value from such a body and says so (`06 §Approval holds`), and a
  `summarize` hook is not asked about it; an outgoing webhook's slot values with
  a repeated name are refused; and `git_commit_trailer` forwards such a body
  unchanged. Raw conditions (no `json_pointer`) match the bytes themselves.

## Injection selection

Before any rule is evaluated, the gateway computes which candidates the agent
may use. A candidate is **selected** if at least one **enabled allow rule** (hand
or derived, either scope, regardless of order) whose identities match the
request identity has a target that *names* it: `connection{id}`,
`app_connections{app_id, scope}` covering it, `secret{id}`, or `secrets{scope,
kind}` covering it. `app` and `network` targets never select credentials. The
selection is a union and order-independent. **No selecting rule ⇒ nothing from
the workspace/org pool is injected** — there is no "all credentials" default.

(phase 2, RFE-025) **Broad rules arm future agents.** An allow rule with **empty
identities** that names credentials selects them for *every* agent of its scope —
including a BYO agent created minutes later by a member. That is intended for
convenience rules but easy to forget, so the policy editor and
`GET …/policy/warnings` flag it: warning `rule_applies_to_all_agents`
(severity `warning`, `details.rule_id`, `details.targets`) — "applies to all
agents, including agents created later" — for every enabled **hand-written** allow
rule (org or workspace) with empty identities and at least one target of kind
`connection`, `app_connections`, `secret` or `secrets` (derived rules always name
their agent; `app` and `network` targets select nothing and do not warn). When the
scope's effective BYO posture is `enabled` the warning's text adds "and by members
creating BYO agents". The warning never blocks publishing; the editor shows it
inline on the rule and in a confirmation step before publish listing the rules
concerned.

## Evaluation

```
verdict(scope) =
  for rule in ordered_rules(scope):
     if rule.enabled and identity_matches and (no targets or any target matches) and conditions_match:
         return outcome(rule)          # block | allow | allow+approval | allow+ratelimit(…)
                                       # a match only doubt supports, of an allow with approval or a
                                       # limit, returns nothing yet: the strictest of it and what
                                       # follows is returned (§Matching primitives, Doubt)
  if not facts.injected and uncredentialed_default(scope) == block:
     if allowlisted(scope, host, path) → no verdict          # fall through to nothing: allowed unless the other scope objects
     else → block (reported as egress_denied)
  default_action(scope) applies:
     none  → no verdict
     allow → allow
     block → block only if facts.injected and not facts.is_llm_host, else no verdict
```

Under `uncredentialed_default = block`, an explicit allow rule that matches the
request (e.g. a `network` target) still allows it, because rules are evaluated
before defaults. Allow-list entries use the policy host/path patterns.

### A package's default of Ask (phase 5, P5-TOOLASK, D-397, C-1042, C-1043)

A catalogue **write** tool may carry `approval: ask` (`09 §3.4`). After both scopes are evaluated
and combined by strictness, a verdict of **allow** becomes **needs approval** when the matched tool
has this default, the request is not a `CONNECT`, and **neither scope's matched allow rule names
that tool** (a target's `tools` lists it: a custom grant's allow list, **Always allow**, a hand rule
with a tool list). So:

| What decided | Result for a tool whose package default is Ask |
|---|---|
| any block (either scope, the Default Rule, a limit) | block, unchanged |
| a rate limit or an ask rule | unchanged |
| an allow rule that names the tool (either scope) | allow: the explicit Allow wins |
| a whole-connection allow (`full` grant, the **Act** level), a broad `network` allow, the Default Rule's allow, or no rule | **needs approval** |

The hold has no rule: the approval's `rule_name` is "This app asks before this action" and
`rule_logical_id` is null (the card says so, `asked_by.kind = "package"`, C-1043); **Always allow
is therefore not offered** on it: a person who wants the tool to run without asking sets it to
Allowed in the account's actions table (a custom grant, which names the tool). The policy simulator
adds the trace entry `App default: asks first` (`package_default_ask`) and the effective view the
reason "The app asks before this action." A dry run never holds, as for any ask.

### A tool that is off by default, and one that always asks (phase 6, P6-GITLAB2, D-572, D-573, SEC-201, SEC-202, C-1262)

Two more defaults a package can give a tool (`09 §3.4 tools`), the read-side mirror of the first and a
stronger form of it.

**`default: off`** (any group; in practice a read tool such as GitLab's "Other reads"). The tool is not
covered by anything that allows a connection **as a whole**: a `connection`, `app_connections` or `app`
target **without `tools`** (a `full` grant, the **Act** and **Ask before changes** levels, a hand-written
rule with no tool list), a `network` allow, the Default Rule's allow, and a role that does not list the
tool. For a request whose tool is `default: off`, those rules match nothing (they neither allow nor select
the credential for injection, as for `custom_only`, above). **Only a rule whose target's `tools` names the
tool allows it**: a custom grant's list, a role that lists it, the access table's Allowed or Asks you, a hand
rule with a tool list. When no allow names it, the verdict is `block` after both scopes are evaluated
(403 `blocked_by_policy`, `details.reason = "tool_default_off"`; trace entry `Off unless turned on`, reason
`tool_default_off`, `via = default_off_blocked`; the effective view says "Off until someone turns it on."),
and nothing is injected. A `default: off` tool is not an exception to anything else: block rules, limits,
read-only connections, scopes and approvals apply to it as to any tool, and a read-only connection may use it
when a rule names it (it is in the read group). Not at `CONNECT` time. The organization scope is evaluated the
same way, so an organization's block still wins and an organization's allow that names the tool counts.

**`approval: always`** (write group only; "Other changes"). Stronger than `approval: ask`: after both scopes
are combined, **every verdict of allow becomes needs approval for this tool**, **including one made by a rule
that names it** (a custom grant's allow list, **Always allow**, a hand rule with a tool list), and the
`full`-grant and whole-connection allows. Only a **block** (either scope, a limit, the pre-rule checks)
stays a block, and a rate limit and an ask rule are unchanged. The hold is the package's own, as for
`approval: ask`: `rule_name` "This app asks before this action", `rule_logical_id` null, `asked_by.kind =
"package"` with `always: true` (C-1262). **Always allow is never offered** (`can_always_allow` is false), and
a `decision` with `always` for it is refused `422 always_not_available`; the access table offers **Asks you**
and **Blocked** only, and an attempt to save Allowed is refused `422 tool_always_asks` (`details.tool_id`);
a custom grant that lists the tool in `allow_tools` (a grant written before the tool had the default, or
by hand) is compiled into the ask list and reads **Asks you**. A **parked** approval of such a tool is never
a grant that lets a later request through unasked: the parking and resume rules (`§Park and resume`) apply
unchanged, because each resume still consumes one specific approval. The simulator adds the trace entry `App
always asks` (`package_always_ask`); a dry run never holds. A tool cannot carry both `approval: ask` and
`approval: always` (one value, `09 §3.4`).

**Where the pre-rule checks stand, in order** (each only tightens; none is overridden by a grant, rule or
approval; none applies at `CONNECT` time). For a request whose winning credential is a connection of an app:
1. **The app's refused paths** (`refuse.paths`, phase 6, P6-GITLAB2): the gateway refuses the request before any
   route is tried (403 `blocked_by_policy`, `details.reason = "app_path_refused"`; reason `app_path_refused` in
   the trace and request log). It is decided at identification (`06 §Per-request pipeline`, step 5) and does
   not depend on the credential: it holds under every grant, rule and winning credential, a generic secret and
   no credential included, for the app's hosts. It is the first refusal of the app, beside the refused
   inputs of FIX-339.
2. **A near miss** (phase 6, P6-GITLAB2): a request that a **named** (non-fallback) route would match but for its
   hardening (a format suffix, a number segment that is not plain digits or has a leading zero, a `when_body`
   that picks no route) has no tool and **does not reach a fallback tool**. It is refused as `block_untooled`
   refuses (403 `blocked_by_policy`, `details.reason = "app_untooled_blocked"`), whether or not the app sets
   `block_untooled`, with the route it nearly matched named in the trace (`near_route`). A route that matched
   and then refused the query or the body is no near miss: it keeps its own code (`tool_query_refused`,
   `tool_body_refused`, `request_input_refused`). An `except_path` hit is not a near miss. SEC-198.
3. `block_untooled` (above), then the read-only connection check, then tool scopes: as before.
4. **A tool's condition** (phase 6, FIX-380, D-600, C-1281, SEC-208; `09 §3.4 Tool conditions`): after the tool
   is chosen and after `refuse`, `refuse_query` and `body_check` and the rules' blocks, before any allow or ask
   (any counter charge, hold, approval, card or parking).
   A tool that has one reads what its package declares (with the connection's own credential, as a card's
   lookups do) and refuses the request when a read cannot be verified or two values differ: 403
   `tool_condition_failed`, nothing sent, nobody asked, whatever the grant (`write`, custom or `full`) or rule
   (an allow without asking included). The refusal is logged `blocked` with that code. It is checked again
   when an approved request is released, a parked one included.

The order is the same in the gateway, the effective view and the simulator, which share the identification
function (`aurora-registry`, C-934).

### Why the Default Rule skips LLM hosts (phase 3, RFE-023, D-66)

A Default Rule of `block` means "block every credentialed request that no rule
allows" — **except requests to governed LLM hosts** (`08 §LLM hosts`). This
carve-out is deliberate and was undocumented until phase 3:

- **Why.** The agent's own model loop is credentialed traffic: every turn calls an
  LLM host with an Aurora-injected key. A Default Rule that blocked it would brick
  every agent the moment an administrator chose "default: block" (the reasonable
  default-deny posture for *tool and app* credentials), and administrators would
  have to remember to write an allow rule for each LLM endpoint. Control of LLM
  traffic is a different question with its own, purpose-built controls: **LLM
  governance** (`08 §11`) decides which endpoints and keys may be used at all
  (instance → org, `sanctioned_only`, key origin verification, model allow-lists)
  and runs *before* policy in the gateway pipeline (`06`).
- **What it means.** An administrator who sets Default Rule = block and expects
  *everything* not allow-listed to stop will still see LLM traffic flow, subject to
  governance. To restrict LLM traffic use `08 §11` (posture `sanctioned_only`,
  endpoint permissions, model allow-lists) — and, for a specific host, an explicit
  rule.
- **What still applies to LLM hosts.** (1) **Explicit rules win**, as always: rules
  are evaluated before defaults, so a **block rule naming an LLM host** (a
  `network` target, or any target that matches it) blocks it, and so do
  require-approval and rate-limit rules; an explicit allow rule is simply
  redundant. (2) The **uncredentialed default** (`credentialed_only` egress) still
  governs requests to an LLM host on which Aurora injects nothing (the agent
  brought its own key): they are blocked unless allow-listed. (3) The `allow`
  Default Rule is unaffected (it allows anyway). (4) Everything in `08 §11`.
- (phase 5, FIX-138 item 1b, D-247) **The web terminal's `claude`/`codex` are the agent's traffic.**
  They reach the LLM through the same machine proxy and boot-token credential as a turn's model
  calls, so governance and this carve-out apply unchanged, the calls count against the agent's
  budgets and rate limits, and the request log shows them as the agent's `mitm` requests with the
  agent's injected key and **no turn or conversation** (the person at the terminal is not
  recorded as a speaker). The terminal holds only the placeholder credential (SEC-01/SEC-34).
- (phase 5 (D-138, moved from phase 4), P4-LLM, D-121) **More endpoint hosts, same rule, still exact.** The
  providers of `08 §Phase 4 providers` (OpenAI, Azure OpenAI, Bedrock, Vertex, generic
  OpenAI-compatible) add the **exact hosts** of their configured endpoints to the
  governed LLM hosts, so the carve-out covers them and only them: enabling Bedrock
  exempts `bedrock-runtime.<region>.amazonaws.com`, never `*.amazonaws.com`, and the
  S3/EC2 hosts of an AWS app connection stay under the Default Rule. Because such a
  credential (an IAM key, a service account) could do more than call a model, the
  carve-out is paired with the inference-only path set of `08` (SEC-65): a request
  the set refuses is refused by governance before policy, whatever the Default Rule
  says.
- The carve-out is exactly the pseudocode condition `facts.injected and not
  facts.is_llm_host`; it is evaluated per scope, so an org Default Rule of `block`
  and a workspace one behave identically. Simulation and the effective view show
  the reason `default_rule_skipped_llm_host` instead of "no verdict" when the
  carve-out applied to a request.

1. Evaluate the org scope and the workspace scope independently.
2. Map each to a **scope verdict**: `block`; `rate_limited` (the matched rule's
   counter for this agent and window is already at the limit); `needs_approval`;
   `allow`; or none.
3. **Combine by strictness**: `block` > `rate_limited` > `needs_approval` >
   `allow`. The final verdict is the strictest scope verdict; if neither scope
   produced one, `allow`. Consequence: a workspace rule can never loosen an org
   rule, and a workspace cannot widen the org's egress allow-list. When the
   strictest verdict comes from a Default Rule the reported decision is
   `default_denied`; from an uncredentialed default, `egress_denied`.
4. Rate-limit counters of matched rate-limited rules are incremented only when
   the final verdict is `allow` or `needs_approval` (a blocked request does not
   consume quota). (phase 4, P4-CNT) The evaluator stays a pure function: the
   caller passes in the current counts of the matched rate-limited rules (a
   `counts` argument, empty for rules without a count) and receives the list of
   `(rule logical_id, period, limit)` to consume when the final verdict allows;
   the gateway then consumes them atomically through the `CounterStore`
   (`06 §Rate limiting`), and a consume the store refuses turns the answer into
   `rate_limited`. With a shared backend a peek can be stale by one request; the
   consume is authoritative. Simulation (`POST …/policy/simulate`) neither
   reads nor consumes counters, as before (it reports the rule's limit, never a
   count), whatever the backend.
5. The evaluator returns a **trace** (per scope: rules considered, the matching
   rule, why) used by simulation and the request log (`rule_logical_id`,
   `rule_name`). (D-178, Q-R5-14) The block response to the agent names the deciding rule
   and the workspace policy URL only for a **workspace** rule; for an **organization**
   rule it answers generically (no rule name, no organization policy URL). The request
   log and the dashboard keep both.

Performance: rules are part of the cached ResolvedHost; **the per-request
decision never touches the database**.

### CONNECT-time evaluation (open lane; phase 1, RFE-003)

In the open lane the gateway sees only `host` and `port` when it must decide
(the tunnel is opaque afterwards) and injects nothing. Phase 0 left rules with
`path`, `methods`, conditions or tools undefined at that moment. From phase 1:

- **Unknowable** facts at CONNECT time: `path`, `method`, `body_prefix`,
  `app_id`/`tool_id` beyond "this host is served by app X", and GraphQL/git
  classification. **Known**: `host`, `port`, the request identity, and that
  *no credential is injected* (`winning_credential = none`, `injected = false`).
- **Could it match?** To ask whether a rule *could* match, every unknowable part
  counts as matched: a `network` target matches on host/port alone even if it
  carries `path`/`methods`; an `app` target matches when the host is served by
  that app (its `tools` are treated as matched); body conditions are treated as
  matched. Targets that name a *winning credential* (`connection`,
  `app_connections`, `secret`, `secrets`) do **not** match: the tunnel uses no
  credential, which is known.
- **Block rules** that could match, **match**: CONNECT refused, 403
  `blocked_by_policy` (`details.connect_time = true`, so the agent learns the
  rule was applied to the whole host).
- **Allow rules**, whatever else they ask for, match **for certain** only on a
  **full match on what is knowable**: *every* constraint the rule carries is
  knowable and satisfied (identity, host, port), so it has no `path`, `methods`,
  body conditions, tools or credential targets.
  - A **plain allow** that only could match is **not matched** (an allow scoped
    to `/org/**` must not admit a tunnel that can reach every path). The same
    holds for uncredentialed allow-list entries: an entry with a `path` does not
    admit a tunnel.
  - An allow with **`require_approval` or `rate_limit`** that only could match is
    **in doubt** (*Doubt*, above; D-531): it does not end evaluation, and the
    stricter of "matched" and "not matched" decides. So a rate-limited allow on
    `/safe/**` never opens a tunnel that a later block or the uncredentialed
    default refuses; a require-approval rule on `/pay/**` still refuses the
    tunnel; and where the rest of the scope allows anyway, the tunnel still
    counts against a limit on a path (ignoring the rule there would leave the
    host unlimited).
  - The outcome of an allow that matches: `require_approval` → refused (a tunnel
    is never held), 403 `blocked_by_policy` with `details.reason =
    "approval_required"`; `rate_limit` → the tunnel counts as **one request**
    against the rule.
  - The open-lane `allowlist_only` check counts only a **plain** allow that
    matches for certain.
- The credentialed Default Rule never applies to the open lane (nothing is
  injected). The **uncredentialed default** applies as for the MITM lane
  (`credentialed_only`, workspace `block`) using these matching rules, and the
  open-lane posture of `06 §Open-lane admission and posture` adds the
  `allowlist_only` check.
- Scope combination, rate-limit accounting (increment only when the final
  verdict is `allow`) and the trace are as in *Evaluation*; the request-log row
  of a tunnel records `lane = open` and the deciding rule.

Policy simulation (`POST …/policy/simulate`) accepts `"lane": "open"` with a
`url` of the form `https://host[:port]` and evaluates under these rules.

## Grants and their compilation

A grant attaches a connection or a secret to one agent. Grants are compiled
into `derived_rules` in the agent's workspace scope, transactionally with the
grant write, and the gateway is invalidated (`agent` scope).

| Grant | Derived rules (identity = that agent) |
|-------|---------------------------------------|
| Secret `S` | 1. `allow` target `secret{S}` |
| Connection `C`, mode `full` | 1. `allow` target `connection{C}` (all tools, including future ones) |
| Connection `C`, mode `custom` | 1. `allow` target `connection{C, tools: allow_tools}` (if non-empty) · 2. `allow + require_approval` target `connection{C, tools: ask_tools}` (if non-empty; phase 2, RFE-011a: carrying the grant's optional `ask_timeout_secs` as `approval_timeout_secs`) · 3. `block` target `connection{C}` (everything else, including requests with no matching tool) |
| Connection `C`, mode `role` (phase 6, P6-GITLAB2, D-572, D-573) | 1. `allow` target `connection{C, tools: …}` · 2. `allow + require_approval` target `connection{C, tools: …}` · 3. `block` target `connection{C}`: lists below, *A role grant* |

**App-level restrictions (phase 4, P4-GRANTS, D-123, SEC-67).** An app's manifest may
declare `grants.custom_only` and `grants.block_untooled` (`09 §3.4 grants`). They are
facts of the approved manifest, copied into the snapshot, and apply **below** the rules:

- `custom_only`: creating or editing a grant of a connection of that app in mode `full` is
  refused (422 `full_grant_forbidden`, `details: { app_id }`) on every path that writes grants
  (routes, CLI, first-run and template flows, agent proposals); the table's `full` row is never
  compiled for such an app. **Defence in depth** in the evaluator: for a request whose
  winning credential is a connection of a `custom_only` app, a `connection` or
  `app_connections` target **without `tools`** (whether in a derived or a hand-written rule)
  matches nothing — it neither allows nor selects the credential for injection — so a stale
  or hand-made full-style rule can never grant what the manifest forbids. Rules with
  `tools` are unaffected. The warnings panel reports such a hand-written rule as inert
  (`app_custom_only_target_inert`).
- `block_untooled`: for a request whose winning credential is a connection of that app and
  whose `tool_id` is `None`, the scope verdict is `block` before any rule is consulted
  (403 `blocked_by_policy`, `details.reason = "app_untooled_blocked"`; reason
  `app_untooled_blocked` in the trace and request log). No rule, allow or approval, can
  override it, and it applies under every grant mode and to hand-written rules alike. It
  does not apply at CONNECT time (no credential is injected there) and does not affect
  requests to the same host without that connection as the winning credential.
  (FIX-382, D-602, C-1283) With `block_untooled: writes` the same block applies only when the request line's
  method is not `GET`, `HEAD` or `OPTIONS`; an untooled read is decided as without the flag (a `full` grant
  allows it). The credential carries it as `block_untooled_writes`.
  (phase 6, P6-GITLAB2, D-572, D-573) An app with **fallback tools** (`09 §3.4`) leaves
  few requests with no tool on its API host: what is neither a named route, nor a fallback's, nor refused by
  name (`refuse.paths`) does not exist there. The flag stays set (the app's web pages and other hosts are still
  untooled and blocked) and the **near-miss** check (`§A tool that is off by default, and one that always
  asks`, check 2) refuses what a named route nearly matched, flag or not.
- **Read-only connections** (phase 5, FIX-133, D-240, C-740). A connection's `access` is `read`
  or `write` (`03 §app_connections`; default `write`). For a request whose winning credential
  is a `read` connection, the scope verdict is `block` **before any rule is consulted**, like
  `block_untooled`, unless the request's `tool_id` is a tool of the app's `read` group: a write
  tool, and a request that matches no catalogue tool (it cannot be proven a read), is refused
  (403 `blocked_by_policy`, `details.reason = "read_only_connection"`; reason
  `read_only_connection` in the trace and request log, trace `via = read_only_blocked`). Order
  within the two pre-rule checks: `block_untooled` first, then read-only. No grant, rule or
  approval overrides it; it applies under every grant mode, to hand-written rules, and not at
  CONNECT time. It works for any app with a read/write split and does not rely on the vendor.
  The effective view and the simulator evaluate it too (the simulator from FIX-159 on, D-329). Grants of a read-only connection are
  shown with a "Read-only connection" note (`14`).
- **Tool scopes** (phase 5, FIX-136, D-241, C-741). A tool may declare `scopes` (any of). When the
  request's `tool_id` declares them and the winning connection's scopes are **known** (non-empty:
  an OAuth token's granted scopes, or those declared for a pasted token) and hold none, the scope
  verdict is `block` before any rule is consulted (after `block_untooled` and the read-only check),
  403 `tool_scope_missing` with `details.tool_id` and `details.needs`, trace `via = tool_scope_blocked`;
  nothing is injected, so the token is not sent. Unknown scopes refuse nothing, and declared scopes
  never widen: they can only remove tools. Not at `CONNECT` time. The effective view evaluates it,
  so the grant forms list such tools as unavailable (`14`). No grant, rule or approval overrides it.
- **Composition.** The restrictions only tighten: they combine with grants, rules,
  approvals, governance and the Default Rule by the usual strictness order (`block` wins), never
  add an allow, and never change a custom grant's compilation (rules 1–3 above already block
  untooled requests and unlisted tools). An `ask` tool still holds for approval; a `block`
  entry still blocks. Activation of a package version that introduces `custom_only` converts
  existing full grants (`09 §10`).

(phase 2, RFE-011a) A grant may carry `ask_timeout_secs` (custom connection grants with `ask_tools`; validated like a rule's timeout, 422 `approval_timeout_out_of_range`).

Validation laws (422): a custom grant needs ≥1 tool in `allow_tools ∪
ask_tools` (message: "detach instead"); a tool may not be in both lists; every
tool id must exist in the app's current catalogue. **New catalogue tools
arrive blocked** in custom grants (they are in neither list). Tools removed by
a package upgrade remain in the lists, are flagged `inert` in the UI and match
nothing. (phase 6, P6-GITLAB2, D-572, D-573) A tool with `approval: always` cannot be in `allow_tools`
(422 `tool_always_asks`, `details.tool_id`); it may be in `ask_tools`. A `full` grant is
every tool **except** those `default: off` (`§A tool that is off by default, and one that always asks`), and an
`approval: ask` or `always` tool still asks as `§A package's default of Ask` says.

### A role grant (phase 6, P6-GITLAB2, D-572, D-573, SEC-203, C-1260, C-1267)

An app may declare **roles** (`roles: [{ id, name, description, tools }]`, `09 §3.4`): named sets of its
**tools** (never routes), listed from the narrowest to the widest. A grant of a connection of such an app may be
**`mode = role`**: `{ mode: "role", role_id, ask_changes: bool, allow_tools? }`. It is what the dashboard
writes for the **Role** control and the **Ask before changes / Change without asking** choice beside it (D-344;
Reader has no write tool and shows no choice). `role_id` names a role of the app's **active** version.
`allow_tools` holds, for a role grant, only the **always allowed** exceptions of an Ask-before-changes role
(tools of the role's write group that were moved from asked to allowed, by **Always allow** or by hand;
never an `approval: always` tool); `ask_tools` is empty. No other tool list is stored: the role says the rest.

**Compilation** (derived rules of the grant, identity = that agent; the same transaction as the grant write; `agent`
invalidation). Let `R` be the role's tools, `Rr` those in the read group, `Rw` those in the write group, and `Q`
the tools of `Rw` that carry `approval: ask` or `approval: always`:
1. `allow` target `connection{C, tools: Rr ∪ (if ask_changes = false: Rw ∖ Q) ∪ allow_tools}` (if non-empty);
2. `allow + require_approval` target `connection{C, tools: (Q ∪ (if ask_changes = true: Rw)) ∖ allow_tools}`
   (if non-empty; an `approval: always` tool is never in `allow_tools`, so it is always here);
3. `block` target `connection{C}`: everything else, including every tool the role does not list, every
   `default: off` tool the role does not list, and requests with no tool.

So a role compiles to **at most its tools** and never anything wider (`custom`'s rule 3 has the same effect);
`default: off` tools are allowed only if the role lists them (**Other reads** is in no role); an `approval: ask` or
`always` tool asks under either choice unless a person set an `ask` tool to Allowed (it is then in
`allow_tools`, which an explicit allow may do, `§A package's default of Ask`; **Merge** asks under Change
without asking by default); an `always` tool is held by the evaluator whatever the rules say
(`§A tool that is off by default, and one that always asks`), so being listed in rule 2 is the compile-time
twin of that check. The rule names carry the role ("<Role>: allowed", "<Role>: asks first") for the traces.

**Limits.** A role grant on an **organization's account** is refused `422 above_account_limit` (with `who_can`
and `details.limit_role_id` / `details.limit`) when the role is **above the account's `max_role_id`** (later in
the app's role list), or when the choice exceeds the account's `limit_level` as for any grant: a role with a
write tool under `read`, `ask_changes = false` under `ask` (C-980, C-990, C-1261). A saved role grant above a limit
that was lowered afterwards is lowered with it (same transaction, audited with `via: "limit"`, as for levels): a
role above the new maximum becomes the **widest role not above it**, keeping `ask_changes`, and its
`allow_tools` drop to what that role lists. A limit that names a role the active version no longer has reads as
the **narrowest** role. SEC-203.

**Other validation (422).** `role_unknown` (`details: { role_id }`: no such role in the active version),
`roles_not_supported` (the app declares no roles), `role_grant_invalid` (`allow_tools` names a tool outside the
role's write group, an `approval: always` tool, or `ask_tools` is not empty). Creating or editing a role grant
needs the same permission as any grant (`04 §Permission matrix`); an agent's proposal cannot ask for a role
above what the person may give. `custom_only` (`full_grant_forbidden`) is unaffected: a role is never `full`.

**Recompilation when a package version activates.** A role is a list in the manifest, so an activation that
changes a role's tools, or an app's `default`/`approval` of a tool, recompiles every role grant of the app's
connections in the activation transaction (derived rules rewritten, `agent` invalidation per grant, an
`allow_tools` entry the role no longer lists dropped). A version in which **a role gains a tool** (or a role is
added, or a tool loses `approval: always` or `default: off`) is a **widening of that package** and is reported
as one (`Widening::RoleGainsTool { app, role, tool }`, `RoleAdded`, `DefaultWidened`; kinds `role_gains_tool`,
`role_added`, `default_widened`, in the permission diff, `09 §10`, C-1267): an uploaded or addon version is held for an instance administrator like any
widening, a built-in one activates by itself (D-381) and the audit row names the role changes. A role that
**loses** a tool narrows the grants at activation, with no hold. A role removed from a version converts its
grants to `custom` with the tools the role had that still exist (never more), audited `grant.converted_by_app`.

**Conversion when a version changes tool ids** (GitLab 2.0.0 and GitHub 3.0.0 are the first; phase 6,
P6-GITLAB2, D-572, D-573, SEC-202, C-1266). A major version that replaces one-tool-per-endpoint ids with
capability tools converts every grant **and every rule made from one** in the same transaction as the
activation (one audit row per converted grant or rule, `grant.converted_by_app`, with `grant: { from, to,
tools }`). The mapping from an old tool id to a new tool is: the old id **is a route id** of the new tool, or it
is listed in the new tool's `replaces`; an old id mapped to no new tool maps to nothing. **An old id may map
to several new tools** (GitHub's `graphql_mutation`, GitLab's `git_push`); each new tool is judged on its own old tools
by the law below, so a mixed or partly allowed old tool never allows more than it did. Then:
- a **`full`** grant stays `full` (it is now every tool except those `default: off`; `approval: ask` and `always`
  tools ask, so **Merge** and **Delete or overwrite** ask first under a converted full grant, which they did not
  before);
- a **`custom`** grant: a new tool is **Allowed** (in `allow_tools`) if **every** old tool that maps to it was
  Allowed; **Asks you** (in `ask_tools`) if at least one was Allowed or Asks you but not all were Allowed;
  otherwise it is in neither list, blocked. **No tool becomes allowed unless every old tool that maps to it was allowed**; the routes of that tool that had no old tool (a family of reads, a newly named endpoint) **come with it**, and the activation review says so (`routes_added`, C-1266). A mixed line asks, and the
  grant's `ask_timeout_secs` stays. A tool that is `approval: always` is never in `allow_tools` (it goes to
  `ask_tools` when its old tools were Allowed or Asks you). A `default: off` tool is converted by the same law,
  so a new tool whose old tools did not exist is blocked;
- **"Always allow" rules** (the rule made by an Always allow answer, and the Allowed exceptions of an
  Ask-before-changes grant): converted by the same law: a rule on each new tool *T* whose old tools are all
  inside the rule's tools (with its other conditions, expiry and owner kept), and an ask rule on each *T* where
  only part of its old tools were in it, so for a new tool made of several old ones the exception holds only
  when all of them were allowed;
- **hand-written block rules** that name old tool ids are **rewritten**: the `tools` list becomes every new tool
  that any of its old ids maps to (never fewer than it forbade; a mapped tool may now cover more routes), the
  rule keeps its other fields, and the count shows in the activation review (`rules_block_rewritten`, C-1266;
  audited `grant.converted_by_app`-style, one row per rule);
- **hand-written allow and ask rules** that name old tool ids are **not** converted: they match nothing after the
  upgrade and the warnings panel lists them (`app_tool_inert`, as for removed tools); a rule with other targets
  is untouched;
- **role grants** do not exist yet at that point (the first version with roles is the one converting), so
  nothing converts to them: a person chooses a role afterwards;
- **approvals that are waiting** (D-574): every approval of that app's connections that is still pending or
  parked when the version activates is **expired** in the activation transaction (the usual expired answer, with
  the sentence "The app was updated while this waited; send the request again."). It was asked about under a
  tool and a card of the old version; the request is identified again by the new version when the agent
  repeats it, and asked about under the new tool. None is carried over, released or re-labelled. The review
  shows the count (`approvals_expired`, C-1266);
- **what was stored before** (the request log, decided approvals, audit rows, tool-problem evidence) keeps its
  old `tool_id`. Every old tool id that still exists is a **route id** of the new version, so a reader that
  finds a `tool_id` that is no tool of the app resolves it as a route and shows that route's title and its
  tool's name (C-1264); an id that is neither is shown as stored. Nothing is rewritten in history;
- **agent templates** (`25 §apps`): a template's `tools` split that names ids the app does not have (old
  per-endpoint ids after this upgrade) is **not** converted and never widened: the entry is offered as Read
  only with the note "This template's detailed access no longer fits <App>; choose the access yourself", and
  the template check reports it. A template names a **role** instead (`25`).
The activation is held `pending_approval` with reason `converts_grants` and the impact shows the counts (`09
§10`, C-412, C-1266); the permissions review says that **Merge now asks first** under a full grant and under Change without asking.
Applying a conversion twice does nothing (it is keyed on the grant's current tool ids). A failed activation
leaves grants and audit rows untouched.

**App blocklists** (manifest `agent.default_blocklist`): when a connection is
created, a `blocklist` derived rule is created in the connection's scope:
`block` target `network{host}` for each listed host, identities empty. Deleted
with the connection.

Org-scoped connections and secrets can be granted to agents in any workspace of
the org; the derived rule lives in the agent's workspace scope.

### Tool levels in the UI

Each app's catalogue groups tools into `read` and `write`; a group may offer a
wildcard tool that is valid only if it is a true superset (host set, path
prefixes, method set) of the group — enforced by the plugin validator. For a
connection grant the UI offers per tool **allow / ask / block**; "full" is a
separate mode.

(phase 6, P6-GITLAB2, D-572, D-573) **Tools are capabilities, and a line can open.** The table lists the app's
**tools** (GitLab: fourteen; GitHub: fifteen), each with one sentence; a line opens to list its **routes** in
words ("Review: approve a merge request, withdraw an approval") for people who want the detail, read only, from
the catalogue (`GET /v1/apps/{app}`, C-1259). The choices of a line are what its tool allows: **Allowed**,
**Asks you**, **Blocked**; a tool with `approval: always` offers **Asks you** and **Blocked** only (no
Allowed); a `default: off` tool reads **Off** until a person names it, and Allowed or Asks you turns it on
(Blocked is the same as Off, written as Off). For an app that declares roles, **Role** is the first control and
the choice **Ask before changes / Change without asking** the second (`14 §Access`): picking one writes a role
grant (`§A role grant`); opening **Custom…** from a role converts the grant to a `custom` grant holding the role's
tools as they are now (the person is told, and the role is gone from that grant until they pick it again).

### Effective views

`GET /v1/agents/{agent}/effective[?speaker=<user_id>]` (phase 2, RFE-005: the
optional `speaker` selects the person whose turns are evaluated; default: the
caller; `speaker=none` shows speakerless traffic; credentials whose selection
depends on the speaker are flagged `depends_on_speaker`; phase 4, P4-GRP-1: the
selected speaker's **current groups** are resolved from the database and passed as
principals, `group` identities included, and the response lists them as
`speaker_groups`; `speaker=none` has none, and `POST …/policy/simulate` with
`speaker_user_id` does the same) returns, for every
candidate credential in scope: whether it is selected, by which rule(s), and for each app tool the
combined decision with the org-only decision exposed as `org_ceiling` so the UI
can explain locks. Computed by running the evaluator over synthetic request
facts per tool (one per tool's first method/path example).

(phase 6, P6-GITLAB2, D-572, D-573, C-1263) **Per tool, with its routes.** The unit stays the **tool** (a
decision is a tool's: rules do not see routes). Each tool entry also lists its **routes** (`route_id`, a sentence,
the methods and path pattern as technical detail), and the synthetic request is run **once per route**: the
tool's `decision` is the one of its first route that no pre-rule check blocks, and a route whose own result
differs (a route with `scopes` the account lacks, `§Grants and their compilation`, tool scopes) carries its own
`decision` and `reason`, so no line says Allowed for something one of its routes cannot do. A **fallback**
tool is evaluated on its family path (`/api/v4/**`) the same way. Two tool-level facts are reported: `default:
"off"` for a tool outside every whole-connection allow (its `decision` reads `block` with the reason "Off until
someone turns it on." unless a rule names it) and `approval: "ask" | "always"` (an `always` tool's `decision` is
`ask` whatever allows it, with the reason "A person always decides this." and no way to make it Allowed). For
an account with a role grant the view also says which role and choice produced each decision (`reason.layer =
"role"`).

## Authoring

- **Drafts**: each scope has exactly one draft generation. `PUT …/policy/draft`
  replaces the whole draft (rules, Default Rule, and — for workspace scope —
  `uncredentialed_default` and `uncredentialed_allowlist`) and requires the current
  `draft_revision` (409 `stale_revision` otherwise). Rules keep their
  `logical_id` when edited; new rules get a new one.
- **Publish**: copies the draft into a new `published` generation (previous
  becomes `superseded`), creates a fresh draft as a copy, invalidates gateways.
- **Rollback**: publishes a copy of an older generation's rules as a new
  generation (history is append-only). (FIX-109) It replaces the current draft, so it
  requires the draft revision the caller last read (`expect_revision`; 409
  `stale_revision`): a colleague's saved draft is never discarded silently.
- **Validation at authoring** (422): (phase 2, RFE-011a) `approval_timeout_secs`
  outside `[APPROVAL_TIMEOUT_MIN, approvals.max_timeout_secs]` →
  `approval_timeout_out_of_range`, and a timeout on a rule without
  `require_approval`; host patterns with >1 `*`, invalid path
  patterns, unknown identities (agent/user not in scope), connection/secret
  targets outside scope, unknown app or tool ids (warn only — may be a removed
  tool), modifiers on block rules, rate limits out of range, condition values
  too long.
- **Warnings** (`GET …/policy/warnings`; phase 2, RFE-005: rules with `user`
  identities carry the informational warning `user_rule_needs_speaker` — "matches
  only turns spoken by <name>; never schedules, webhooks, BYO or boot traffic" —
  and, for allow rules that grant credentials, `user_rule_no_agent_fallback`;
  phase 2, RFE-025: `rule_applies_to_all_agents`, see *Injection selection*;
  (phase 4, P4-GRP-1) rules with `group` identities carry `group_rule_needs_speaker`
  — "matches only turns spoken by a member of <group>; never schedules, webhooks, BYO
  or boot traffic" — and, for allow rules that grant credentials,
  `group_rule_no_agent_fallback`; `group_rule_empty` (info) when a named group has no
  members; and `rule_names_removed_group` (severity `warning`, `details.group_id`,
  "this rule names a group that no longer exists and matches nobody") — the last also
  appears in the editor next to the identity chip, and publishing is never blocked by
  any of them):
  (FIX-311) two warnings of severity `warning` for enabled rules, one of each per
  rule at most. Here a rule *restricts* when it blocks, requires approval or
  limits the rate. `condition_fields_unreadable`: a restricting rule's condition,
  or a `not_contains` condition of any rule (getting past it frees the request
  there too), has a `json_pointer` and a value that seems to name several fields
  but does not read as whole members or as an array (*One reading of a JSON
  body*), so only its
  text is compared and a request can put other fields between them. It is a hint
  from the value's punctuation and decides nothing. `condition_raw_fields`: a
  restricting rule's condition has no `json_pointer` and a value that reads as one
  or more members; it is compared with the bytes, so a request can reorder or
  space these fields: use a JSON pointer;
  rules shadowed by an earlier
  unconditional rule with identical/broader identities and targets; rules
  naming removed tools or lost host claims (inert); allow rules in workspace
  scope fully overridden by an org block.
- **Simulate**: `POST /v1/workspaces/{ws}/policy/simulate` builds request facts
  from `{agent_id, method, url, body?, speaker_user_id?}` (phase 2, RFE-005:
  omitted = no speaker, so `user` rules do not match; the dashboard pre-fills the
  caller) using the same resolution code as the
  gateway (candidates, selection, app/tool identification) and returns the
  verdict, the winning credential, and the full trace; `use_draft: true`
  substitutes the draft generations. (Phase 5, FIX-159, D-329, C-930: until FIX-159 the
  simulator built only secret candidates and never identified the app or tool, so every
  connection grant was skipped as `target_mismatch` and requests the gateway blocks could show
  `allow`. FIX-159 makes the sentence above true: app and tool identification is one shared
  function in `aurora-registry` used by the gateway, the simulator and the effective view, and
  a test asserts that simulate and the gateway decide the same.)

## Approvals (gateway holds)

**Trigger**: final verdict `needs_approval` (an *ask* tool or an explicit
require-approval rule). The hold mechanics are in `06 §Approval holds`.

### Tool and route on the approval; what "Always allow" covers (phase 6, P6-GITLAB2, D-572, D-573, SEC-201, C-1264, C-1265)

- **The record names both.** An approval row has `tool_id` (what a person allows) and `route_id` (the request shape
  inside it that matched; `03 §Planned changes`). The card's title comes from the **route's** card
  (`approvals.<route id>`, `09 §3.4`); its subtitle says the tool in a person's words ("Comment", "Merge").
  For a request that matched a **fallback** tool the card is the **raw card** (the method, the decoded path,
  the query string and the body, each whole, titled "send a request Aurora has no description for"); a request
  that cannot be shown whole is refused instead of held (`06 §Approval holds`). The decision, the audit rows
  (`approval.decided`) and the transcript events carry `tool_id` and `route_id`.
- **Always allow names what it will cover.** Because a tool covers several routes, the card offers it with the
  coverage written out: "Always allow: Comment — comments, discussions and replies on issues, merge requests
  and commits" (the tool's name and its one-sentence description, which the catalogue carries, C-1265). It
  moves **the tool** (not the route) from asked to allowed for that agent and account, as before
  (C-982), and for a role grant it adds the tool to the grant's `allow_tools` (`§A role grant`). The other
  waiting approvals it also approves (FIX-331) are the ones of the same tool, whatever their route; the
  Approvals page lists each with its route's title before the person confirms.
- **Never offered, as before, and in one more case:** a hold with no rule (a package default of Ask,
  `asked_by.kind = "package"`), and now any hold of a tool with **`approval: always`** (`can_always_allow` false,
  `asked_by.always = true`, `§A tool that is off by default, and one that always asks`). An `always`
  decision is refused `422 always_not_available`. The chat-platform cards never offered it.
- **The raw card of "Other changes"** says so in its title and, in the subtitle, that this tool always asks.

### Approval deadlines (phase 2, RFE-011a, D-56)

Phase 0 gave every approval the same fixed `APPROVAL_TIMEOUT` (300 s). A "deploy to
prod" ask deserves longer than a routine one, so from phase 2:

- A rule or custom-grant ask may set `approval_timeout_secs`. The **effective
  timeout** of a hold is the **minimum** of the timeouts *set* on the matching
  requiring rules of both scopes (a rule without one expresses no preference); if
  none is set it is `approvals.timeout_secs` (default 300 s). It is always within
  `[APPROVAL_TIMEOUT_MIN` (60 s)`, approvals.max_timeout_secs]`; the **instance
  maximum** defaults to 3 600 s, may be raised to at most 14 400 s, and startup
  refuses a maximum ≥ `TURN_CEILING − TURN_CEILING_WARNING` (a hold must not be able
  to outlive the turn ceiling).
- `approvals.deadline = now() + effective timeout` at hold creation (`06`); the card
  and dashboard show the exact expiry; `GET …/policy/simulate` and the effective view
  show the timeout a request would get; the transcript `approval.pending` event
  carries `expires_at`. Expiry still **denies** (`expired`, 403 `manual_approval_expired`).
  (FIX-109) The deadline is part of the decision itself: a decision after the deadline is
  refused (409 `already_decided`) and the approval is expired in the same transaction,
  whether or not the expiry sweep has run (the sweep keeps its 30 s grace only for rows
  nobody touches).
- Clients may time out before a long deadline (an agent tool's own HTTP timeout is
  the client's business). Parking a request and resuming it later is **not** part of
  phase 2. (phase 5 (D-138, moved from phase 4), RFE-011b, D-133) From phase 4, and only when the operator enables
  it, a long deadline can be served by **parking** instead of holding the connection:
  *Park and resume* below. With parking off (the default) everything in this section is
  unchanged.

**Stall exemption (phase 2, RFE-011a).** Stale-turn recovery fails a turn after
`TURN_STALL` (10 min) without progress. A turn that is *blocked on a pending
approval* makes no progress by design, so with timeouts beyond 10 min the platform
would have killed turns it was itself holding. The rule: **while any approval row of
the turn is `pending`** (gateway hold with `turn_id`, `deadline` not passed) the
turn is **exempt from stall detection**; the clock restarts when the approval is
resolved (`approvals.resolved_at`, set on approve, deny, expire and abandon). Stalled
means: no pending approval of the turn **and** `now − GREATEST(last_progress_at,
latest approval resolved_at) ≥ TURN_STALL`. The exemption never extends `TURN_CEILING`
(wall-clock cap, still `failed time_limit`) and does not apply to action approvals
(the agent is not blocked on them: it received `pending_approval` and continued).
(phase 5 (D-138, moved from phase 4), RFE-011b) Nor does it apply to **parked** approvals (`parked = true`): the
agent was refused and is not blocked, so a turn that keeps running after a parked
refusal is subject to stall detection like any other.

**A git push held for approval** (FIX-384, C-1284) tells git it is waiting and why it ended: a `denied`, `expired` or `abandoned` hold is printed by git as the refusal's sentence (`06 §Approval holds`); the approval row, the request log and the audit still carry the real decision.

**Lifecycle**: `pending` → `approved` | `denied` | `expired` | `abandoned`. (phase 2, RFE-006) Freezing the agent, its workspace or its org marks its `pending` approvals `abandoned` and pending action approvals `rejected` (reason `frozen`); unfreezing does not revive them. **An approval authorizes the held request only under the policy in force when it is released.** Deleting or narrowing the grant the request would use, disabling or deleting its connection or secret, and activating a snapshot under which the request would be blocked each mark the affected pending approvals `abandoned` in the same transaction (as freezing does). Independently, the gateway re-resolves the credential and re-evaluates policy after `approved`; if the request would now be blocked or has no usable credential it is refused as it would be on arrival, and a request that would still need approval is released (the approval stands). (FIX-084)
First decision wins (`UPDATE approvals SET status=… WHERE id=$1 AND
status='pending'`); a losing decider gets 409 `already_decided`.

**Who may decide**: any user with `can_use` on the approval's workspace
(phase 0/1; **from phase 2 (RFE-012): `can_approve`**, i.e. workspace `owner` or
`approver` — a plain `member` cannot decide; **since FIX-234 (C-1160) in their
own right only: an organization role is no longer a decider and there is no
org fallback**), through the dashboard, the API (session or key of such a user), or a channel
card (clicker resolved through the user link; `13 §Clicker authorization`).
The chat platform never authorizes. (phase 1, RFE-009) The decider set is further
intersected with **conversation visibility**: an approval whose `conversation_id`
is a `direct` conversation can be seen and decided only by callers who
`can_see_conversation` it (the direct user and `can_own`; `04`). Approvals
without a conversation are unaffected. Other members neither see such approvals
nor receive their cards/notifications (SSE, long-poll, batch).

**Delivery**:
- Dashboard: `GET /v1/approvals/stream` (SSE) and the agent chat view (the
  `approval.pending` transcript event). (phase 2, RFE-011a) With the user's opt-in
  the dashboard also raises a **browser notification** (below).
- API/SDK: `GET /v1/approvals/pending?wait=` long-poll.
- Channels: when the approval names a conversation that has a thread link, the
  channel core posts a card into that thread (`13 §Approval cards`). Approvals
  without a conversation (BYO without context credential, boot-token traffic)
  are delivered to the dashboard and API only.

- **E-mail when no surface is live (phase 2, RFE-011a).** A schedule- or webhook-
  triggered turn in a workspace with no channel presence used to die silently.
  Now, for every approval (gateway hold or action approval) still `pending`
  `APPROVAL_NOTIFY_DELAY` (20 s) after creation, the API checks for a **live
  delivery surface**: (a) a channel card whose `message.post` op finished
  successfully, or (b) a **watcher** — a user who can decide it and holds an open
  `approvals/stream` or `approvals/pending` long-poll seen within
  `APPROVAL_WATCHER_TTL` (45 s; replicas record `approval_watchers`). If neither
  exists it sends **one e-mail per decider** (the decider set of this section:
  `can_approve` users with an explicit workspace `owner`/`approver` binding,
  in their own right (FIX-234, D-477: no fallback to the org's owners/admins;
  a workspace with no own-right decider leaves its approvals unnotified — they
  expire undecided),
  intersected with conversation visibility, `04`; (phase 5, P5-APIGAP-4, SEC-138) a person
  suspended in the workspace is not a decider, through a direct or a group binding, and
  their decisions are refused like any non-member's) through the SMTP mailer (`04 §Email`). The e-mail
  is platform voice, sanitized, and carries only: agent and workspace names, the
  approval's title (no summary fields, no body), the rule name, the expiry and a
  link to the dashboard approvals page (`<external>/o/<org>/w/<ws>/approvals?focus=<id>`)
  — **never** an approve/deny link (deciding needs a signed-in session). Approvals
  sharing a `batch_id` produce one e-mail; each user receives at most
  `APPROVAL_EMAIL_PER_USER_HOUR` (20) per hour, the rest folded into a "N more
  waiting" digest; `approval_notifications` makes it idempotent across replicas. A
  user can turn it off (`PATCH /v1/me { approval_email: false }`); with SMTP unset the
  mail is logged (log-only mode) and the instance overview warns "approval e-mails
  disabled". `approvals.email_notifications = false` disables it instance-wide.

**Transcript**: when an approval names a conversation, the API appends
durable events `approval.pending` (at creation) and `approval.decided`
(`{approval_id, decision, decided_by_label, via}`) or `approval.expired`.

**Batching**: requests carrying `x-aurora-batch-id` (+ label, total) are grouped
in UIs and cards ("Approve all 14 / Deny all"); a batch decision applies to
*pending* approvals of that batch id within the same agent that the caller may
decide. (phase 6, FIX-331, D-555, SEC-193) **Allowing several decides only what the person saw.** The
decision names the approvals (the dashboard: the ones listed on the page, which the button counts; a member
that arrives while the page is open is listed and counted before it can be allowed; members behind "more
exist than are shown" are never named). A request to allow a batch that names none is refused
(`batch_ids_required`: an older page is told to reload) and a named id that is not a waiting member the
caller may decide changes nothing and is reported. **Block all** without names denies every waiting member:
it lets nothing through. Chat's rule is `13 §5.6`. **Always allow** likewise approves, of the other waiting
requests of the same kind, only those the person saw (the Approvals page names the ones it lists; a card
in a conversation names none); the others stay waiting.

- **Web Push when the user has no live tab (phase 5 (D-138, moved from phase 4), RFE-011b, D-134).** Besides the
  e-mail above, a decider who registered a browser for Web Push (`§Web Push`) receives a
  push for each approval created while they have no live `approvals/stream` or
  long-poll in that workspace. It is per user and per device, independent of the e-mail
  (the e-mail remains the fallback and is **not** suppressed by a push), and never an
  approve/deny action.

### Park and resume (phase 5 (D-138, moved from phase 4), RFE-011b, D-133, SEC-74)

**Problem.** A gateway hold keeps the agent's connection open until a person decides
(`06 §Approval holds`). That is right for minutes and wrong for hours: the sandbox is
kept awake by an active turn, the connection and the turn can outlive an edge or tool
timeout, and every approval deadline is capped by `approvals.max_timeout_secs` (1–4 h)
so that no hold outlives the turn ceiling (RFE-011a). Chat-based approvers routinely
take longer. **Parking** ends the wait without losing the decision: the request is
**refused** to the agent in a way that tells it to stop waiting, the approval stays
`pending` for as long as its deadline says, and a decision becomes a **single-use grant**
for the identical request, delivered to the agent by a platform follow-up message in the
same conversation. Nothing is suspended and nothing stays in memory: the agent's turn
ends, the sandbox idles and parks like any other, and the grant is only data in Postgres.

**Opt-in.** `approvals.park.enabled` (default `false`). With it off nothing in this
section runs and phase 2 behaviour is exact. (P4-011B spec batch, D-264(b), D-265(c)) The
`approvals.park.*` keys are **instance settings** (section `approvals`, `15 §Instance settings`),
so the switch can change while parked rows exist: it governs only whether **new** approvals park.
Grant lookup and consumption, decisions, follow-ups, reminders and expiry keep running for parked
rows created earlier, so turning parking off never strands an approved grant; requests that would
have parked are held and clamped from then on.

**Which approvals park** (all must hold at the moment the gateway reaches the hold,
`06` step 8; otherwise the request is held exactly as before):

1. Parking is enabled and the **effective timeout** (*Approval deadlines*) exceeds
   `approvals.park.threshold_secs` (default 900 s). The effective timeout is computed as
   today (minimum of the timeouts set on the matching requiring rules, else
   `approvals.timeout_secs`); its **upper bound** is `approvals.park.max_timeout_secs` (default
   86 400 s, at most 604 800) for a parked approval and `approvals.max_timeout_secs` for a
   held one. Authoring (`approval_timeout_secs`) accepts up to the park maximum when parking
   is enabled; a request that **cannot** park is clamped to the hold maximum, never held
   longer.
2. The request belongs to a **turn of a hosted agent**: the identity is a hosted `context`
   credential with `conversation_id` and `turn_id`, so a follow-up can reach the agent.
   BYO, boot-token and conversation-less traffic is always held.
3. The request is **fully bufferable**: not a WebSocket upgrade or tunnel, a body no larger
   than `approvals.park.max_body_bytes` (256 KiB) that the gateway can read completely within
   `PARK_BODY_READ_TIMEOUT` (10 s). Otherwise held (and clamped as above).
4. The decision **does not depend on who is speaking**: the evaluator is run a second time
   with no speaker and must give the same verdict from the same requiring rule and winning
   credential. The resume turn is a system turn without a speaker (below), so a request that
   was approvable only because of `user`/`group` identities (RFE-005, D-131) would not be
   approvable on retry; such requests are held (or, when the hold limit is shorter than the
   deadline, clamped), never parked.
5. The agent is under its limits: at most `approvals.park.max_pending_per_agent` (20) parked
   `pending` approvals and `PARK_PER_AGENT_HOUR` (60) new parked approvals per hour, else
   403 `approval_limit_reached` (`x-should-retry: false`): a prompt-injected agent cannot
   flood the approvers' queue. (Held approvals keep their existing behaviour.)
6. (P4-011B spec batch, D-264(c)) The request is **not to a governed LLM endpoint** (`06` step
   6a): that is the harness's own model call, which the agent cannot repeat byte-identically and
   whose refusal would fail the turn. It is held and clamped as before.

Settings rule (D-265(c), C-829): `approvals.park.threshold_secs ≤ approvals.max_timeout_secs ≤
approvals.park.max_timeout_secs`, checked at start and on every settings write, so a timeout the
hold cannot serve is always parkable (when the request is eligible) rather than silently clamped.

**What is persisted** (`03 §Planned changes`, columns of `approvals`): `parked`, a salted
request `fingerprint`, `resume_state`, `resume_expires_at`, `consumed_at`, `resume_turn_id`. The
fingerprint is `SHA-256(salt ‖ canonical)` over: agent id, conversation id, method, host:port,
the normalized path **and query** (exact), the SHA-256 of the complete body, the requiring
rule's `logical_id`, the winning credential's id and the tool id. The salt is random per row
(so the stored value is not a confirmation oracle for a guessable body and cannot be matched
across rows); the raw body, headers and query values are **never** stored (the redacted
summary is, as for every approval).

**What the agent sees.** The request is **not sent** and is answered at once with
**403 `approval_parked`** (`x-should-retry: false`; `details { approval_id, expires_at,
resume_window_secs, manage_url }`) and a guidance message written for an LLM: *"This request
needs a person's approval and that may take hours. It was not sent. Do not retry it now and do
not look for another way around it. Finish what you can without it, tell the user what you are
waiting for, and end your turn. Aurora will message you in this conversation when it is
decided; if approved, repeat exactly this request once within <N> minutes."* The agent
instructions (`10 §Agent instructions`) teach the same. Repeating the identical request while
the approval is pending answers the same 403 with the same `approval_id` (no new approval, no
new notification); the repeat counts against the API's usual limits.

**Decision** (same deciders, same `can_approve` and conversation-visibility rules, same
critical audit and first-decision-wins, through dashboard, API or channel card):

- **Approve** → `status = approved` and, in the same transaction, `resume_state = ready`,
  `resume_expires_at = now() + approvals.park.resume_window_secs` (default 1 800 s); after commit
  the API queues a **system follow-up turn** in the origin conversation (the mechanism of action
  approvals, `§Action approvals` step 4: a `joining` follow-up if the origin turn is still
  running and can steer, else a new `queued` turn with `speaker_kind = system`) whose text is
  **platform-composed** — approval title, "approved by <label>", the sanitized redacted request
  line and the deadline — never model or request text beyond the sanitized summary. A frozen
  agent gets no turn (creation is refused, `04 §Freeze`) and the grant is revoked.
  (P4-011B spec batch, D-264(e), C-823, C-824) The follow-up is written **in the deciding
  transaction** (with the decision and its audit row), so a crash cannot leave a grant the agent
  is never told about; a decision transaction that covers several parked approvals of one
  conversation (a batch) writes **one** follow-up listing them (at most `PARK_FOLLOWUP_LINES_MAX`,
  then "…and N more"). Its door is `{ kind: "system", ref: "approval:<id>" }`. A conversation that
  no longer exists gets no follow-up and the grant is `revoked`.
- **Deny** → `status = denied`; a follow-up tells the agent "denied by <label>, do not retry". A
  retry of the same fingerprint within `approvals.park.deny_cooldown_secs` (default 900 s) is
  answered 403 `manual_approval_denied` without creating a new approval.
- **Expire** → the expiry job (`05 §Background jobs`) sets `expired` at the deadline (a parked
  approval has no gateway holding it); the transcript gets `approval.expired` and a platform
  `notice`, and **no turn is started** (waking an agent hours later to say "nothing happened" is
  not worth a sandbox).
- **Resume window passes unused** → `resume_state = expired` (audit best-effort, transcript
  notice, no turn).

**Consuming the grant** (gateway, step 8). When the verdict is `needs_approval` (whatever
`approvals.park.enabled` says now, D-264(b)), before creating anything the gateway looks for an open approval of the same agent and
conversation (`parked`, `resume_state = ready`, unexpired), recomputes the fingerprint with that
row's salt and, on a match, **consumes it atomically** (`UPDATE … SET resume_state = 'consumed',
consumed_at = now() WHERE id = $1 AND resume_state = 'ready' AND resume_expires_at > now()
RETURNING`, so two concurrent retries cannot both pass) and continues the pipeline as if
approved; the request-log row records `approval_id` and `resumed = true`. The grant never
overrides policy: the verdict is re-evaluated on the retry, so a rule that has since become
`block`, a different requiring rule or a different winning credential makes the fingerprint not
match, and a rule that became `allow` simply allows. Consumption happens before credential
refresh and forwarding: a request that then fails upstream or at refresh has used its approval
(fail closed; the agent gets the error and a new approval is needed). Without a match, parked
approval or hold proceeds as above.

**Tools whose card has lookups** (phase 6, P6-CARD-4, D-551, C-1252; `06 §Card lookups`) park and
consume grants under the same rules. Their card is built when the request is received and stored
with the approval; nothing is read or compared after parking, and an identical repeat of a waiting
or cooling-down request is answered without a lookup. The row also keeps a digest of the entry's
lookup declaration: where the tool says `lookup_required`, only a grant whose digest is the
current one is consumed, so a card approved before a package update required (or changed) a lookup
lets nothing through. A request waited for live is read again at release; a request never moves
from a live hold to a park.

**What revokes a grant or approval.** Freezing the agent, its workspace or its org marks its
`pending` parked approvals `abandoned` (as for holds, `§Approvals`) and its `ready` grants
`resume_state = revoked`; unfreezing revives neither. (P4-011B spec batch, D-264(d), C-826) The
same holds, in the event's own transaction and with the predicate it already uses for pending
holds (FIX-084, *Lifecycle*), for deleting or narrowing the grant the request would use, disabling
or deleting its connection or secret, and activating a snapshot under which it would be blocked:
the agent is told now (`approval_grant_revoked` notice) rather than after a futile retry, and
consumption still re-resolves and re-evaluates. For the conversation concerned (or every
conversation of the agent), **deleting the agent or the conversation** and **bumping
`harness_session_epoch`** (a harness switch, a redaction with `reset_session`) also abandon its
pending parked approvals and revoke its ready grants: there is no conversation to resume in, or the
agent no longer holds the exact request. The rows themselves survive as history (`03 §approvals`).
A grant is bound to the conversation and agent, single use, short-lived, and dies with its window.

**Sandbox lifecycle.** A parked approval is **not** a keep-awake reason (`11 §Keep-awake`): the
turn ends, the sandbox idles out after `IDLE_STOP` and parks (home volume kept) like any other.
The resume turn wakes it through the normal due-work arms, in a new boot with the harness
session restored from `harness_session_ref`; processes of the old boot are gone. This is the
point of parking: a pending approval costs a database row, not a container.

**Interaction with other rules.** RFE-011a deadlines, e-mail, cards, SSE and Web Push are
unchanged and apply to parked approvals (the e-mail and push text says "the agent has stopped
waiting and will resume when you approve"); a **reminder** is sent once, to deciders with a
push subscription or e-mail enabled and no live watcher, when half of a parked approval's time
has elapsed and it is still `pending` (D-265(b): the reminder e-mail is claimed in
`approval_notifications` with `stage = 'reminder'`, the push in `approval_push_claims`; C-828). Action approvals already work this way and are unaffected.
Batches (`x-aurora-batch-id`) park per request. The app-turn cap (`APP_TURN_CAP`) does not count
system turns, and each resume needs a human decision, so a retry loop is metered by people.
Limits and honesty: parking suits requests the agent can repeat **byte-identically**; a client
that puts a timestamp, nonce or idempotency token in the body will produce a different
fingerprint on retry and must be approved again (documented in the guidance and `17`).

### Web Push (phase 5 (D-138, moved from phase 4), RFE-011b, D-134, SEC-75, SEC-76)

RFE-011a notifies by dashboard SSE (an open tab) and e-mail (when *nobody* has a live
surface). Web Push (RFC 8030, 8291, 8292) reaches a **person's device** when their browser is
closed, so a decider can act without polling a mailbox. It is optional, per user, and carries
almost nothing.

**Opt-in at three levels.** (1) The operator: `push.enabled` (default `false`; `15`). (2) The user:
in the dashboard, by a deliberate gesture, grants the browser's notification permission and
registers **this browser** (`05` routes); there is no default registration and nothing is
migrated from the phase 2 in-tab notification. (3) Per device: a subscription can be paused,
given a label, set to show names, or removed. API keys cannot register a browser.

**A push is delivered only to a browser that could act on it.** A subscription is bound to the
**session** that created it (`push_subscriptions.session_id`, `03`): when the session is revoked
(sign-out, "sign out other sessions", deactivation), expires or is pruned, the subscription
stops receiving and is deleted. Deciding needs a signed-in session, so a push to a device
without one is noise at best and a leak at worst; this also fixes shared computers. Registering
an endpoint that already exists under another user **moves** it to the registering user's
current session (the browser profile that holds the endpoint is the one signed in now).
(P4-011B spec batch, D-266(c), C-831) Precisely: sign-out, "sign out other sessions", an
administrator's revocation and deactivation **delete** the session's subscriptions in the revoking
transaction; idle or absolute expiry stops delivery at once (the send-time liveness check is the
authentication check) and the daily session pruning deletes the rows. When the same person comes
back in that browser with a new session, the dashboard **re-binds** the device silently
(`rebind: true`), which succeeds only for an endpoint already registered **to the caller**; a
different person never inherits a device without the deliberate gesture (a move needs a gesture
registration).

**Who receives what, and when.** On `aurora_approval created` (gateway hold, parked approval or
action approval) the API picks the users with an unpaused, unexpired subscription whose session is
live, who are **deciders of that approval at send time** (effective `can_approve` through
`aurora-db::authz`, groups included, intersected with conversation visibility exactly like the
e-mail and the SSE feed) and who have **no live watcher** (`approval_watchers`) in that workspace.
It waits `APPROVAL_PUSH_DELAY` (5 s, so a tab that is open can show its own notification first),
re-checks that the approval is still `pending` (decided, expired, frozen → nothing is sent) and
the user's authority, claims `(approval, user, stage)` in `approval_push_claims` (idempotent
across replicas) and sends one push per live subscription. Approvals sharing a `batch_id` produce
one push; each user receives at most `PUSH_PER_USER_HOUR` (30) per hour, the rest folded into one
"N approvals waiting" digest push (same `Topic`, so it replaces); a parked approval also gets the
one reminder of *Park and resume*. The e-mail path is **independent**: a user may get both, and
turning one off leaves the other (`approval_email`, subscriptions). A push is not retracted when
the approval is decided (Chrome requires every push to display something); clicking it opens the
Approvals page, which shows "already decided by X".

**What a push contains.** The payload is end-to-end encrypted to the browser (RFC 8291
`aes128gcm`) and at most 1 KiB of JSON: `{ v: 1, type: "approval.pending" | "approval.reminder" |
"approval.digest" | "test", approval_id, workspace_id, expires_at, parked, url, count?, agent?,
workspace? }` where `url` is the dashboard **path** `/o/<org>/w/<ws>/approvals?focus=<id>`.
**Never** in a push, whatever the setting: an approval title, summary field, rule name, host,
path, method, query, body or any text derived from a request or from the model, a token, a
credential, an approve/deny link, an e-mail address or a user's name. By default (`show_details =
false`) the notification reads "Aurora — an approval needs you / Open Aurora to review it"; with
`show_details = true` the service worker also shows the **agent and workspace names** (sanitized,
each ≤ 40 characters; the same information the e-mail already carries). The notification has no
action buttons: deciding needs the dashboard and its session.

**VAPID keys** (RFC 8292; ES256 on P-256). Instance-wide. Normally **generated** by the first API
replica that finds none (under an advisory lock) and stored in `webpush_vapid_keys` with the private
key **sealed** through the SecretVault (purpose `webpush.vapid`, `08 §1`; D-266(b): always the
`inline` store, as are the subscriptions' sealed material) and the public key in
clear; only the API ever opens it (never the gateway, a runner, a sandbox or a response; the public
key is served to signed-in users). An operator who prefers to manage the key sets
`push.vapid.private_key_env` (the name of an environment variable holding it); Aurora then
generates and rotates nothing. **Rotation** (`aurora-api push rotate-vapid`) makes a new key
`active` and the old one `retired`; a browser subscription is tied to the application-server key it
was created with, so each subscription keeps its `vapid_key_id` and is signed for with *its* key
while the dashboard silently re-subscribes on the user's next visit (the permission persists) under
the new key and deletes the old subscription (D-266(d): the browser reports the public key it
subscribed with, so detection is the same for generated and operator-managed keys); a retired key and its secret are destroyed when no
subscription references it or after `PUSH_VAPID_RETIRE` (30 days). With an operator-managed key
rotation is a redeploy that invalidates every subscription (users re-subscribe). The VAPID subject
(`push.vapid.subject`, default the external URL) is the contact the push service may use.

**Delivery and failure.** The API sends from a bounded pool (`push.concurrency`, 16) through the
**guarded resolver and destination guard** used for every untrusted destination (public addresses
only, resolution pinned for the connection, TLS to system roots plus `tls.extra_ca_bundle`, **no
redirects**, `push.timeout_secs` 10 s), and only to an endpoint whose host matches
`push.allowed_endpoint_hosts` (validated at registration *and* before every send, `15`). Headers:
`TTL` = the approval's remaining time capped at `PUSH_TTL_MAX` (24 h) and at least 60 s, `Urgency:
high` for a new approval, `Topic` (32 URL-safe characters, D-266(e): derived from the
subscription id and the approval id, so the push service learns neither the approval id nor which
pushes to a person's devices concern the same approval) so a later push for the same approval
replaces the earlier. In tests only, `push.dev_endpoint_overrides` sends to a loopback mock push
service (D-267(b), C-837, C-839); it is refused outside a loopback development instance. Outcomes: 201 → success; 404/410 → the subscription
is deleted; 413/400/403 → failure (a 403 after rotation means a key mismatch); 429/5xx → at most 3
tries within 60 s. Five consecutive failures set `disabled_at` and the dashboard shows "not
receiving — re-enable". A push failure never affects an approval, a decision or the e-mail. Metrics
`aurora_push_sent_total{result}`, `aurora_push_duration_seconds`, `aurora_push_subscriptions`.

### Administration decisions: e-mail and push (FIX-167 Part B, D-370, C-1022..C-1024)

Some things only an **instance admin** can decide: a connector or app package that waits for
approval, an add-on source whose signing key changed, a host claim that waits for a winner. When
one of these **first appears**, each instance admin gets **one e-mail and one Web Push** (and the
item shows on Administration, `14 §Needs your attention`).

* **First appears** means a new subject reaches its pending state: a connector's first
  registration, a connector's new widened manifest digest, a package version reaching
  `pending_approval` (a `claim_conflict` is its own kind), an addon source reaching
  `signing_key_changed` with a new key. The state change writes one `admin_attention_notices` row
  per active instance admin in **its own transaction** (`03`), keyed by `(kind, subject_id,
  subject_version, user_id)`: a retried or replayed registration or ingest finds the row and sends
  nothing more. Items that were already pending when this shipped, and the informational kinds
  (`connector_down`, `ownerless_org`), are never e-mailed or pushed (they would flap).
* **Claim, then send, after commit.** A sweeper (every `10 s`) claims `mailed_at` with
  `FOR UPDATE SKIP LOCKED`, then hands the mail to the mailer (a crash between the two loses one
  e-mail, never doubles one). The Web Push loop claims `pushed_at` the same way. With `email.smtp_url`
  unset the mailer only logs, like every other e-mail. With `push.enabled` off nothing is claimed
  for push; a notice older than 1 hour is never pushed.
* **E-mail.** Subject "Aurora needs your decision: <title>"; the body is the title, the detail
  and a link to `<external_url>/admin`. It names the connector or package, the version and what it
  adds, never a setting value, a secret or a token. An admin who turned the switch off
  (**Account → Notifications**, `admin_attention_email`, default on, C-1024) gets none.
* **Push.** The payload is `{ "v": 1, "type": "admin_attention", "url": "/admin" }`, plus `title`
  only on a device whose owner turned names on (`show_details`). The notification reads "Aurora —
  something in Administration needs your decision / Open Administration to review it". Push follows
  the device's own opt-in and ignores the e-mail switch; the audience is the administrator's
  deliverable devices (live session, key servable) exactly as for approvals (SEC-75: no secret, no
  setting value, no detail). Clicking opens `/admin` (C-835 allows exactly that path).

#### Reminder answers (phase 5, P5-SCHED-ONCE, D-422, C-1095, SEC-144)

When a one-time schedule's run that happened in its creator's own chat (`10 §Schedules`) ends
`done`, the same delivery loop claims `schedule_runs.answer_pushed_at` and sends **one push to each
opted-in device of the schedule's creator** (the claim requires the conversation to still be that
person's direct chat, so no other person's device is ever reached). (FIX-253, D-490) A schedule
made in a delegated task's conversation belongs to the task's requester and wakes in the task
conversation, which is not a direct chat: the claim never matches, so no push is sent. The payload is
`{ "v": 1, "type": "schedule_answer", "url": "/o/<org>/w/<ws>/agents/<handle>?c=<conversation>" }`,
plus `title` (the schedule's name, `NAME`-capped) only on a device with `show_details`; never the
answer, the prompt or any other text, so a lock screen shows only the service worker's fixed
"Aurora — a scheduled task has an answer for you / Open the conversation to read it." (with
`title`: "Aurora — <title>"), tag `aurora-schedule`. `Urgency: normal`, `TTL` = `PUSH_TTL_MAX`,
`Topic` per C-1023 (`schedule_answer\n<run>`). A run older than 1 hour is never pushed; recurring
runs and runs in their own thread never are. It is sent even when the person has the chat open.

## Action approvals (platform-level)

For privileged agent **actions** that are not HTTP requests. Registered
handlers by `action_key` (phase 0: `send_message`, `message_agent` when the link
requires it). Unknown key at decide time → 500 and a logged error (fail loud).

1. A platform tool creates an `action_approvals` row with the **frozen
   payload** and a **platform-composed** one-line summary (never raw model
   text; recipient labels sanitized) and returns to the agent
   `{ "status": "pending_approval", "approval_id" }`.
2. Cards/dashboard as for gateway holds.
(phase 2, RFE-012) Action approvals follow the same rule: decided by `can_approve`.
3. Decision `approve` → `approved` (durable, so a crash before execution is
   visible) → handler executes → `executed` or `failed` with error. `deny` →
   `rejected`. Expiry → `expired`.
4. The outcome is appended to the origin conversation as a `notice` event and,
   when the origin turn has already finished, a system follow-up turn is
   queued ("Your message to #ops was approved and sent.") so the agent learns
   the result.
5. (phase 1, RFE-009, D-47 clarification C) **Cross-workspace approvals.** The
   conversation-visibility rule applies to an approval only within the
   conversation's own workspace. An action approval whose workspace differs from
   its conversation's (the other side of a cross-workspace `message_agent`
   sent from a direct conversation) is decided under its own workspace's law,
   but its decider sees only the platform-composed summary: the frozen payload
   (including the message text) and the conversation and turn ids are never
   exposed to them in any DTO, card or activity row (`conversation_id` and
   `turn_id` are `null`, `conversation_hidden: true`).

## Agent links and peer tasks

- **Agent link**: one row per unordered agent pair, policy per side (`ask`,
  `allow`, `blocked`). A message from A to B flows only if neither side is
  `blocked` and every `ask` side has approved (the approval is an action
  approval decided by someone with `can_use` on that side's workspace — phase 2, RFE-012: `can_approve`; approving
  sets that side to `allow`). The first `message_agent` creates the link with
  both sides `ask` (or `allow` for agents in the same workspace — same
  operators), `direction: both`, `created_by: agent`.
- **People create links** (phase 5, P5-REFINE-10, D-411, C-1085, SEC-142). An
  agent cannot know which other agents exist, so a person links two agents
  (`POST /v1/agents/{agent}/links`, picker `GET /v1/agents/{agent}/linkable`):
  - **Who may link:** `can_use` on **both** agents' workspaces. The picker
    lists only the same-organization agents of workspaces the caller can use
    (an organization owner or admin: every workspace; a workspace API key: its
    workspace), with a name, a handle and a workspace name; any other agent is
    a 404, whether it does not exist, belongs to another organization or sits
    in a workspace the caller cannot use. A person who cannot use one side asks
    someone who can.
  - **Hosted and not frozen only:** a BYO agent is 409 `not_hosted`; a frozen
    agent (either) is 423 `frozen`. An agent cannot be linked to itself (409
    `link_self`).
  - **Consent follows approval rights (FIX-110):** each side of the new link
    starts `allow` when the creator `can_approve` that side's workspace (the
    creator's act is that side's consent), else `ask` (the first task still
    needs an approver of that side). The creator never sets `blocked`; a side's
    policy changes afterwards only through `PUT …/policy` (C-29).
  - **Direction** (who may hand tasks to whom): `both`, or one way, stored on the
    pair (`a_to_b` / `b_to_a`) and shown from each agent's side (`outgoing`,
    `incoming`). A task is **opened** only in the link's direction: an opening
    against it is refused with "This link is one-way: <Sender> only works on
    tasks that <Target> sends it, so you cannot hand <Target> a task." before
    any approval is created, and an approval decided after the direction
    narrowed fails with the same text. Messages inside an open task, the task's
    report and its cancellation are not directional; tasks already open or
    queued when the direction changes run on. **Widening** (any new flow) needs
    `can_approve` on both sides' workspaces; **narrowing** needs `can_use` on
    the side the change is read from.
  - **Removing** a link needs `can_use` on either side (it only restricts): the
    pair's queued, then open, tasks are cancelled with the platform's line
    ("…cancelled: the link between these agents was removed."), its pending
    `message_agent` approvals end `expired` with a line to their origin, and the
    row goes, in one transaction. A later `message_agent` from an agent creates
    the link again (agent path unchanged).
  - What a linked agent can reach: only `message_agent` to its peer within the
    direction and the side policies above; a link grants no access to the
    peer's workspace, conversations, tools, files or credentials (the peer task
    runs in the peer's own conversation, under the peer's own grants and
    policy). What a link carries back is the report **and the files the helper
    chose to send with it** (`complete_task` `files`, `10 §Attachments`,
    SEC-205): copies of files it sent with `send_file` in that task.
  - `agent_link.create`, `agent_link.direction` and `agent_link.delete` are
    security-critical audit rows written in the change's transaction.
- **Peer task**: opened by `message_agent` when the sending turn has a person as
  speaker; creates a `peer` conversation on the receiving agent and a turn.
  One open task per ordered pair (later ones `queued`); `PEER_TASK_BUDGET`
  messages and `PEER_TASK_TTL`; exactly one report reaches the requester's
  origin conversation — the receiver's `complete_task` report, or the
  platform's own close line on budget/TTL exhaustion or cancellation.
  (FIX-252, D-489) **An approval raised in the task's conversation travels back
  to the origin**: the origin conversation gets the same approval card a chat
  raises, with the D-178 redaction of the origin link's kind (in a shared
  channel only the agent and a one-line action plus a link), and later the
  outcome (approved, denied, expired) as a notice with the delegating agent's
  follow-up turn. The card's buttons add no right: Approve and Deny still mean
  `can_approve` in the approval's (target) workspace; a plain requester sees
  Ask an approver (e-mails the deciders at once, one claim per approval so the
  notifier does not repeat it) and Cancel the task (the stored requester only).
  The requester also hears through their own channels — the same e-mail and
  push a decider gets, after the same delay, and skipped when a live surface
  already shows the card (the origin conversation watched, or the card posted).
  (FIX-264) The e-mail goes only to a requester who can still use the sending
  agent's workspace.
  A task with a pending approval is not closed by the end of the receiving
  turn; it keeps the task out of cancellation until the approval is decided,
  expires or the requester cancels the task.
- (FIX-288, D-509) **Delegation chains.** Only a person's turn opens a task,
  so a further task (A → B → C) is opened by a person speaking in a task
  conversation. A chain is at most `PEER_CHAIN_DEPTH_MAX` tasks deep: a message
  that would open one more is refused with a plain line, before any approval is
  created, and so is the opening of a message approved later.
  **Where the card goes.** "The origin" of an approval, everywhere above, is
  found by walking up the task origins **while the same person asked**: it is
  the first conversation that is no task conversation (also an automation's
  thread, when that is where the person wrote), or the task conversation where
  somebody else asked. The waiting and outcome notices, the channel card and
  its D-178 redaction (by that conversation's thread link) are there, and
  nowhere in between. The requester of the approval's task is then also the
  person of that conversation, so Ask an approver and Cancel the task stay the
  stored requester's; Approve and Deny stay `can_approve` at the approval's
  workspace. A walk longer than the limit (a chain opened before it) ends at
  the task's own origin, and so does one that would reach a conversation in a
  workspace the person can no longer use. If that task is closed with the
  approval still pending, its close line is posted where the card stands too,
  which settles it. The approver's name is written only into a conversation
  that is one person's own (a `direct` channel thread, or with no thread a
  `direct` chat), in the notice and in each follow-up (D-178).
  **The outcome** wakes the approval's task as ever, and every delegating agent
  from that task's origin up to the card gets a follow-up turn in its own
  conversation, all in the one transaction that posts the outcome notice, so it
  happens once. A task cancelled on the way sends its close report one level
  up, and that is the upper agent's only wake for this event.
  **A delegating task waits for its onward tasks.** A task opened from a task
  conversation that is `queued`, `open` or `waiting` is a wake registration of
  the task working there (below), with no notice of its own. What such an
  onward task sends up (its report or close line, a message inside the task, an
  outcome further down) **wakes** the delegating task through the same wake
  helper: the requester is re-checked, and such an onward wake counts toward
  neither of the woken task's caps and is stopped by neither (`10`, which also
  states what bounds it). While the
  delegating agent runs, the follow-up queues behind its turn (not when the
  agent itself caused it in that turn: cancelling its own task, or a task
  refused at once). While it is **frozen**, only its own wake-up is held: the
  rest of the delivery (the approval's task, the notices, the other agents)
  goes at once, and the 60 s sweep delivers the held one once, after the
  unfreeze (`peer_held_wakes`).
- (FIX-253, D-490(b)) **A peer task can wait.** When the receiving turn ends
  while a wake is registered — an armed `process_watch` in the task
  conversation, a one-time schedule created from that conversation, a
  pending approval (the FIX-252 minimum), or (FIX-288, above) a live onward
  task — the task goes to `waiting` instead
  of being cancelled, and the requester sees one `peer_task_waiting` notice
  (words from `14 §Vocabulary`; a pending approval adds none beyond
  FIX-252's card, nor does an onward task alone, and the notice shows once per
  wait, not per turn). Only the
  receiving agent's own registrations count: a watch or a schedule of another
  conversation never keeps the task alive, nor does a schedule a person set in
  the task conversation (the agent's own wake-up is the one that carries the
  task's deadline), and a registration removed before
  the turn ends (a deleted schedule, a finished watch) still cancels the task
  as today ("finished without a report"). `waiting` holds no worker and no
  sandbox — it is a state in the database. **The wake resumes the task**: the
  watch firing, the schedule firing and the approval decision (or deadline)
  each give the task conversation its own turn and return the task to `open`,
  with the same grants and policy it had — a wake never extends rights. Every
  wake that starts a turn (also one that arrives while the task is still
  `open`) first re-checks that the requester can still use the sending agent;
  a failed check cancels the task with a "could not continue" line and starts
  no turn. While the receiving agent, its workspace or its organization is
  frozen, every wake is held — the task keeps waiting (a watch stays armed, a
  one-time schedule waits, an approval decision and its notice are delivered
  within a minute of the unfreeze). A `waiting` task holds the
  pair's slot like an `open` one: a second task queues behind it, and ending it
  promotes the queued one. A waiting task still ends by `complete_task`,
  Cancel, or its overall expiry/budget (the expiry report reaches the requester
  as today).
  **Bounds.** Each of a task's own wake turns is charged to `PEER_TASK_BUDGET`
  like a task message; one task is woken that way at most
  `PEER_TASK_WAKES_MAX` times without its report (onward wakes are not counted,
  FIX-288, above); at most `PEER_TASK_WAITING_PER_REQUESTER_MAX` tasks of one requester
  and `PEER_TASK_WAITING_PER_RECEIVER_MAX` tasks of one receiving agent wait at
  once. A task that would exceed a bound is closed with a line saying which.
  The two waiting bounds are soft under concurrency: turn ends that overlap
  never wait for each other to count (that could deadlock chained tasks), so
  each may pass a bound by at most one task per other one in flight.
  A wake that fires while the receiving turn is still running queues its turn:
  the task stays `open` and that turn's end decides.
  (FIX-257) **A person's own turn in the task conversation** ends with the same
  check but never closes the task, however the turn ended: with a wake
  registered it goes `waiting` (and the wake resumes it as above); with none,
  or over a waiting bound, it stays `open` with its expiry. A wake-up a person
  asked for in such a turn is the person's own and does not count.
  **Nothing left to wait for.** When the last wake-up of a waiting task ends
  without firing (the schedule is deleted or switched off; the watch is lost
  with its sandbox) and no approval is outstanding, the task is cancelled with
  the usual report — at once for a schedule, within a minute otherwise.
- **App-turn cap**: turns whose speaker is a bot or agent increment
  `conversations.app_turn_streak`; any person-authored turn resets it. When the
  streak reaches `APP_TURN_CAP` further bot/agent turns are refused with a
  notice until a person writes or an owner clicks "continue" (resets the
  streak). No timers: people meter loops by being present.

### Agent links across organizations

(phase 6, P6-XORG-1, D-543, D-549, C-1248..C-1251, SEC-190; screens: P6-XORG-2.) An organization is the unit of
rules (its admins, LLM governance, egress, approvals, retention, audit, emergency read access, usage), so a task that
crosses between two of them moves work and data between two rulebooks. It is allowed **only** when every condition
below holds, at link creation and at **every** task step; whatever they do not allow is as denied as before.

- **The setting.** `organizations.settings.agent_links_cross_org = { enabled (default false), partners (null = any
  organization that also allows it, or a list of organization ids; an empty list allows none), governance_gate (default
  true) }`. Owners **and admins** of that organization, and no one else, write it through `PATCH /v1/orgs/{org}`
  (`settings.agent_links_cross_org`, C-1250); every change is the security-critical audit row
  `org.agent_links_cross_org.update` with the values before and after. A value that is not that shape reads as off.
- **The one predicate.** `cross_org_allowed(a, b)` (`aurora_db::repo::cross_org`, the only reader of the setting): the two
  ids differ, **both** organizations have `enabled`, and each lists the other (or has `partners: null`). No other code reads
  the setting. With the governance gate (below) it makes the one decision `pause_of(link)`: the predicate, then the gate of
  every flow the link allows. Link creation, every task check, the link views and the settle all use it (security review:
  a task check that read only its own flow opened tasks on a link shown paused, which the next settle then ended).
- **Who bridges.** The caller needs access **in their own right** (an active direct or group binding on the workspace,
  `own_access`) on **both** agents' workspaces, as for same-organization links. An organization role never counts, on either
  side (D-473, D-477, D-478): an owner or admin of both organizations who uses neither workspace can neither see the other
  agent nor link it. A personal workspace follows the same rules (its organization must allow it too).
- **The picker and creating a link.** `GET /v1/agents/{agent}/linkable` also lists the agents of the caller's own-right
  workspaces in every organization for which `cross_org_allowed(the agent's organization, that one)` holds
  (`organization_id`, `organization_name`, `cross_org`). `POST /v1/agents/{agent}/links` to such an agent works under the
  same two conditions and creates the link as for the same organization: each side starts `ask` unless the creator
  `can_approve` there; widening the direction needs `can_approve` on both sides. Anything else (the organizations do not
  allow it, the agent does not exist, the caller has no own-right access to a workspace) is the same 404 as an unknown agent.
- **Naming partners** (phase 6, P6-XORG-3, D-552, C-1255, SEC-191). Organization names are not secret from the people who
  write partner lists: `GET /v1/orgs/{org}/partner-organizations` gives the owners and admins of `{org}` every other
  organization's **id and name**, searchable by name, and the names of the ids already listed (a deleted organization has
  neither). It says nothing else about another organization, not even whether it allows links, and it changes no other rule
  here: knowing a name or an id allows no link and no task, and the picker and the 404 above stay.
  The organizations' rows are locked `FOR SHARE` while the decision is made and the link written, so a switch-off cannot
  slip between them. An API key (workspace or organization key) is confined to its organization: the picker lists no other
  organization's agent through it and it cannot create such a link (404), whatever its owner may use elsewhere.
- **Tasks.** `message_agent` resolves an agent of another organization **only through an existing link** (by id or handle;
  live agents first: one frozen at agent, workspace or organization level is set aside while any live one has the handle; a
  live agent of the own workspace wins over the rest of the organization, and a linked agent of another organization
  beside any live agent of the own organization is ambiguous (refused, "use the agent id"), never picked silently; with
  only frozen ones the answer is "paused by an administrator"; C-1258, D-561); an unlinked one is "No such agent", and an
  agent never creates a link by itself. `list_agents` lists the own workspace's agents and the linked agents of other
  organizations that the person-independent checks below allow (1–3), each with `frozen` and the latter with their
  organization's name. Before any approval is created, at `open_task` (also for a message approved later), for a
  queued task when it is promoted, at **every wake**, for the receiver's messages inside the task, **when the receiver's
  report would cross** (`complete_task`: a failing check ends the task with the close line and the report stays on the
  receiver's side), when an approval's notice or card would cross, for **Ask an approver**, and when an approver approves a
  side, the **cross-organization check** holds (`peer_tasks/cross_org.rs`): (1) the link exists, neither side is
  `blocked`, and its direction lets the sender hand tasks; (2) `cross_org_allowed`; (3) the link is not paused
  (`pause_of`: the receiving organization's gate of **every** flow the link allows, so a paused link carries no task in
  either direction); (4) the requester, the person speaking in the sending turn, has own-right access to **both**
  workspaces. A task that fails it is refused with a plain line, or, when it is already running, closed with the
  platform's close line (its one report); the lines name no setting of the other organization and no internal id.
- **The governance gate.** The receiving organization R's `governance_gate` (default on) requires the **sending**
  organization S to be **at least as strict** as R: every LLM endpoint S's effective governance (instance ∩ organization,
  `08 §11.1`) permits is also permitted by R's, and for each such endpoint every key scope S permits is also permitted by R's.
  Posture, model lists and key origin are not compared. Compared on `organizations.llm_reach` (the effective permitted
  endpoints with their key scopes), kept by the `08 §11.2` re-evaluation (governance change, instance change) and refreshed
  when a link is created or its direction widens, and recomputed **every minute** for every organization with a
  cross-organization link (`governance::service::refresh_cross_org_reaches`, compare-and-set on the document revision, the
  links of an organization whose reach moved are settled): after an instance change a stored reach is at most a minute
  behind, also when the re-evaluation job failed. A reach never computed is not as strict as anyone (fail closed). It is
  read for **every direction the link allows**: a link is refused at creation (422 `governance_gate`, a line naming the rule
  and no organization) when a direction it would allow breaks it, and is paused (both directions) when a change makes one
  break it; narrowing the direction to the flows that pass resumes it at once.
- **What crosses.** The receiver works under its own organization's governance, grants, egress and approvals. The sender
  gets the task's report, the files the receiver chose to send with it (they cross when the report does, under the same
  check; SEC-205) and the messages inside the task; nothing else of the other side (no conversations, other files, tools,
  credentials or memory). An approval raised in the receiver's task appears in the requester's origin conversation with the
  FIX-252 redaction and **names the receiving organization**; Approve and Deny stay `can_approve` in that organization.
  Chains: every hop must pass the check; the depth limit is unchanged. An approval's notices and channel card climb the
  chain (FIX-288 `card_home`) only through cross-organization tasks that are live and pass the check **now**
  (`card_home_checked`; `peer_task_card_home` itself never walks through a closed one): they stop below the first hop that
  may not carry anything, and are not posted at all when even the approval's own task may not cross.
- **Switching it off, or any change that breaks a condition** (`agent_links/settle.rs`, run right after the change commits
  and by the 60 s sweep): the link is **paused** (`agent_links.paused_reason`: `setting_off`, `not_partner`,
  `governance_gate`), its queued, open and waiting tasks end with the close line, new tasks are refused at once (the checks
  read the setting live), and the link stays and reads "Paused: <Org> no longer allows links with other organizations". When
  the cause ends the link resumes by itself (an old link is no consent that outlives the setting: it works again only because
  both organizations allow it again). A paused link is not listed among an agent's peers.
- **Audit and visibility.** Both organizations' audit logs get a row (critical, same transaction) for link create, direction
  change, policy change, delete, pause and resume, and every task (`peer_task.cross_org.open`, `.report`, `.close`) with the
  other organization's **name** and the agents' names, never the task text. `GET /v1/orgs/{org}/agent-links` (C-1251, owners
  and admins) lists the organization's cross-organization links: agent, other organization, other agent, direction, state,
  who linked; it shows no conversation (an administrator sees neither side's conversations unless a member, D-538) and the
  organization's emergency read access (D-478) stays per organization. A reader who cannot use the peer's workspace does not
  read its name on a link.
- **Deleting and leaving.** Deleting an organization cascades its agents' links. A person who loses access to either
  workspace keeps the links (others may use them) but their tasks stop at the next check; removing a link needs `can_use` on
  either side.

## App availability

`organizations.app_posture = open` (default): every active app is available.
`restricted`: an app is available to a workspace only if
`org_app_availability` has `(org, app, NULL)` or `(org, app, workspace)`.
Enforced at connect time (403 `app_unavailable`) and in the gateway (candidates
of unavailable apps are dropped; requests get `app_unavailable`).

## Audit and logs

- Policy publish/rollback, grant changes, approval decisions, action-approval
  decisions → `audit_log`. (phase 2, RFE-008) These are **security-critical**:
  the audit row is inserted in the same transaction as the publish, grant write
  or decision (`04 §Audit`), so a decision that cannot be audited is not made
  (the decider gets 503 `audit_unavailable`; the approval stays `pending`).
- Every proxied request → `request_log` with the deciding rule's
  `logical_id` and denormalized `rule_name` (survives deletion).
  (phase 6, P6-GITLAB2, D-572, D-573, C-1265) The row, the trace and the approval record name **both** `tool_id`
  and `route_id` (`merge` / `merge_merge_request`); `route_id` is null for a request with no tool, and equals
  `tool_id` for an old-style tool. Refusals before any rule add decisions and reasons to the log's list:
  `app_path_refused` (`refuse.paths`), `tool_default_off`, `push_too_many_refs` (a held push only); a near miss is logged
  `app_untooled_blocked` with the route it nearly matched in the trace only. A grant converted by a package
  activation is audited `grant.converted_by_app`, as before, with the counts of `§A role grant`.
