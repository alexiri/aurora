# 09 — The App Plugin System

Phase: **0** (system, SDK, CLI, fixture packages) · **2** (built-in app
catalogue). Crates: `aurora-registry`, `aurora-summary`, `aurora-hook-wit`,
`aurora-plugin-sdk`; services: API (ingest/compile), gateway (mechanisms),
`aurora-hookhost`.

Implements Proposal 01. **Apps are data; the core provides mechanisms.**

## 1. Principles (normative)

1. **Configure, don't extend.** A manifest selects and parameterizes core
   mechanisms. A new mechanism is a core change (bar: needed by ≥2 apps or must
   run on the request path).
2. **Code only on slow paths, only in the sandbox.** Hooks run in the hook host
   during connect flows, on token expiry (mint) and when a request is held
   (summarize). Never per request, never in the gateway process.
3. **Substitution, not a language.** Templates substitute declared variables,
   escaped for their context. No conditionals or loops.
4. **Structure enforces safety.** A package injects only into hosts it declares;
   tenant-derived and rewritten hosts sit under a declared zone; token endpoints
   are https and fixed or zone-constrained. Checked at load.
5. **Least privilege, declared up front, approved by an instance admin.**
   Hooks, egress per hook, context variables and host claims are listed in the
   manifest, shown at install, enforced by the core; widening needs re-approval.
6. **All plugin output is untrusted data** (labels, metadata, summaries, guides,
   icons, agent snippets): sanitized, clamped, rendered as data.
7. **Fail per plugin, not per platform.** An invalid package is disabled with a
   visible reason; everything else keeps working.
8. **Built-in apps use the same format and the same sandbox.** The core
   contains zero app-specific code.
9. **A tool is something a person decides about; an endpoint is not one.**
   (phase 6, P6-GITLAB2, D-572, D-574) A tool is named in a person's words for
   what they allow, are asked about or block ("Comment", "Change code", "Merge").
   One request shape is a **route** inside a tool (`§3.4 Tools as capabilities`):
   it carries the path, the checks and the card, and nobody grants it. A package
   that needs a new endpoint adds a route (or nothing, inside a read family),
   not a tool; a new tool is a new decision for people and is reviewed as one.
   Packages written before this keep one tool per endpoint until they are
   redone; new built-in work does not add tools that way.

## 2. Package format

A package is a **gzip-compressed tar** (`<package_id>-<version>.aurora-plugin`,
≤ `PACKAGE_MAX`) of:

```
plugin.yaml            # manifest (required)
assets/icon.png        # required, PNG, ≤256 KiB, square, ≥64 px
assets/icon-dark.png   # optional
docs/setup.md          # required, CommonMark without raw HTML, ≤64 KiB
hooks.wasm             # optional, WebAssembly component (wasm32-wasip2 target, no WASI imports used)
tests/*.yaml           # fixtures (required for built-ins; recommended otherwise)
agent/<app_id>/<file>  # optional: the operations file named by apps[].agent.operations (24 §3.5); older guide files are ignored
skills/<app_id>/<name>/<path>  # optional (phase 5, P5-APPSKILL-1, D-453): the app's skills, SKILL.md plus UTF-8 text files, scripts allowed (24 §3.2)
SIGNATURE              # required
```

No other paths, no symlinks, no absolute or `..` paths, no duplicate entries.
(phase 5, P5-APPSKILL-1, D-453) `skills/<app_id>/<name>/…` holds the **skills** of an app: what a
hosted agent can read and run about the app. Names, content rules and sizes are in `24 §3.2`
(the rules of a skill-library skill, applied by one shared validator); files are UTF-8 text, a
script is a text file, and none is ever interpreted by the core. `agent/<app_id>/<file>` holds the
operations file (`24 §3.5`); any other file there belongs to the old agent-guide format and is
ignored with the warning `agent_guide_ignored`. A core that does not know the paths rejects the
package.

**Canonical digest**: list every file except `SIGNATURE`, sorted by path
(bytewise); for each emit `<path>\0<sha256 hex of content>\n`; the package
digest is `sha256` of that text. (phase 5, P5-APPSKILL-1, C-1131) For an entry **under `skills/`
whose tar mode has the owner-execute bit** the line is `<path>\0<sha256 hex of content>\0x\n`;
every other line is unchanged, so the digest of a package without `skills/` is what it always
was, and the executable bit of a skill file is signed with its content. One function computes
it for `aurora plugin build`, `sign`, `verify` and API ingest; `build` writes mode `0755` for a
source file that is executable on disk and `0644` otherwise. **SIGNATURE** contains
`aurora-sig-v1\n<key_id>\n<base64 ed25519 signature over the digest bytes>\n`.
`key_id` is `builtin` or the base64 public key. The signature verifies against
the compiled-in project key (publisher `aurora`) or a non-revoked
`trusted_keys` row whose `publisher` equals the manifest's
`package.publisher`.

Unsigned packages are refused unless `plugins.allow_unsigned = true` (dev only;
the API logs a warning at startup). (FIX-107, D-187) **`key_id` is the canonical
standard-base64 (padded) encoding of the 32-byte public key**, or `builtin`; any other
spelling of the same key (URL-safe, unpadded) is `signature_malformed`, so revocation and
`enable` can compare key ids as strings. A migration rewrote older rows.

## 3. Manifest contract v1 (`plugin.yaml`)

YAML, strict: unknown keys are errors at contract 1. Ids:
`[a-z][a-z0-9_-]{1,47}`. All human strings are sanitized on load.

### 3.1 `package`
```yaml
package:
  id: todoist                   # immutable package id
  version: 1.2.0                # semver
  contract: 1                   # manifest contract version
  min_core: 0.1.0               # minimum Aurora version
  publisher: aurora             # must own the signing key
  name: Todoist
  description: Tasks and projects
  homepage: https://example.org  # optional, https
```

### 3.2 `permissions` (reviewed and approved by an instance admin)
```yaml
permissions:
  hooks: [connect.exchange, token.mint, approval.summarize]   # must equal hooks.wasm capabilities used
  egress:                                                     # per hook; approval.summarize never allowed
    connect.exchange: [github.com, api.github.com]
    token.mint: [api.github.com]
  context: [org_external_id]                                  # core context variables read by templates/hooks
```
Host claims are derived from `apps[].hosts` and shown alongside.

(FIX-115) **Hook-based connects report no requested scopes**: `requested_scopes` stays
empty and `missing_scopes` is always empty for them; the hook reports what was granted.
`app_connections.source_connection_id` is reserved (nothing writes it yet); deletion
handles one level of children until it is used.

### 3.3 `oauth_clients` (shared by the package's apps)
```yaml
oauth_clients:
  - id: google
    authorize_url: https://accounts.google.com/o/oauth2/v2/auth
    token_url: https://oauth2.googleapis.com/token
    # authorize_url may be templated the same way (S-14)
    # (FIX-107, SEC-17) Static token and authorize endpoints lie on a claimed host or a host
    # listed in `permissions.token_hosts` (exact hosts, never reserved or private); a new token
    # endpoint host is a widening and is shown at approval.
    # or tenant-derived: token_url: { template: "https://{connection.tenant_host}/oauth/token", zone: "*.zendesk.com" }
    pkce: true                    # S256
    client_auth: body             # body | basic
    body_format: form             # form | json
    fields:                       # what an admin enters when configuring the client (BYOC / instance)
      - { name: client_id, label: Client ID }
      - { name: client_secret, label: Client secret, secret: true }
    setup_note: "Create an OAuth client of type Web application."
```
(FIX-233, D-476, C-1159) A fixed authorize or token URL may place one of the client's own
non-secret fields in its **path**, as a whole segment: `{client.<field>}`. Microsoft Entra puts
the directory there, so a single-tenant registration signs in at its own tenant:
```yaml
    authorize_url: https://login.microsoftonline.com/{client.tenant}/oauth2/v2.0/authorize
    token_url: https://login.microsoftonline.com/{client.tenant}/oauth2/v2.0/token
    fields:
      - { name: tenant, label: Directory (tenant) ID, default: common }
```
- The host stays literal, so `token_hosts`, claims and the upgrade diff read the manifest alone.
  Only `{client.<field>}` placeholders are allowed in a fixed URL; `{instance}` URLs take none.
- The field must be declared, non-secret, and have a `default` (1–256 characters, itself a valid
  segment). A field with a `default` is optional when a client is registered; a secret field
  never has one (`client_field_default_invalid`). Any other misuse is
  `oauth_url_client_field_invalid`.
- The value (the client's stored one, else the default) must be 1–253 characters of
  `[A-Za-z0-9.-]`, start and end with a letter or digit, and contain no `..`: a GUID or a domain
  name. The API refuses another value when the client is saved (422 on `/fields/<name>`), and the
  API (sign-in, code exchange, Test) and the gateway (refresh) fail closed on one already stored.
The redirect URI to register with every provider is always
`<external_url>/v1/oauth/callback`.

### 3.4 `apps[]`
One package may contain several apps (e.g. a vendor suite sharing one client).

#### `about`
```yaml
about:
  id: gmail                     # immutable app id, globally unique across packages
  name: Gmail
  description: Read and send email
  summary: Messages, threads and labels in your Gmail.        # optional, 1-100 chars, one plain sentence (P5-POLISH-3, C-1031)
  first_prompt: "Summarize my unread emails from today."      # optional, 1-120 chars: a question a person could send to try the app
  category: communication       # open vocabulary for UI grouping
  api_docs: https://developers.google.com/gmail/api
  api_spec: https://…/openapi.json      # optional
  web_hosts: [mail.google.com]          # hosts allowed in approval links
  connect_note: { text: "An admin must enable API access first.", url: https://… }   # optional
  label_hint: "Account email"
  family: { id: github, name: GitHub, variant_label: github.com }   # optional, phase 5 (D-242)
```

**`family`** (phase 5, FIX-135, D-242, C-744, manifest contract 1, additive). Apps of **one
package** that are the same product in different deployments (GitHub on github.com and on a
GitHub Enterprise Server; Jira Cloud and Data Center) declare the same `family`. It is
presentation only: the apps stay separate (own hosts, tools, token kinds, SEC-04/SEC-59 and the
gateway unchanged). The catalogue shows **one tile per family**, the connect window asks where the
product runs (the hosted variant, then each registered server of the family's instance-bound apps),
and every list, picker, grant dialog and approval names the app "<family name> · <variant_label>"
(a registered server adds its address). Linter: `id` is a lower-case slug
(`family_id_invalid`); `name` and `variant_label` are non-empty (`family_label_empty`); every
member of a family has the same `name` (`family_name_mismatch`), `variant_label` is unique in the
family (`family_variant_duplicate`), at most one member is not instance-bound
(`family_two_hosted`), and a family id is not used by another active package
(`family_foreign_package`).

#### `credentials` and `metadata`
```yaml
credentials:                    # stored encrypted; the vocabulary templates and hooks may use
  - { name: access_token, secret: true }
  - { name: refresh_token, secret: true, optional: true }
metadata:                       # stored in clear, non-secret
  - { name: email }
  - { name: org }
```
`connection.tenant_host` is a built-in variable when any host is tenant-bound.

#### `connect[]` (one or more methods)

**`oauth2`**
```yaml
- id: oauth
  kind: oauth2
  client: google
  scopes:
    - { scope: "https://www.googleapis.com/auth/gmail.readonly", name: Read mail, access: read }
    - { scope: "https://www.googleapis.com/auth/gmail.send", name: Send mail, access: write }
  default_scopes: [ "https://www.googleapis.com/auth/gmail.readonly", "https://www.googleapis.com/auth/gmail.send" ]
  authorize_params: { access_type: offline, prompt: consent }
  access_levels:                # optional choice shown in the connect window
    - { id: user, label: "My account", authorize_params: {} }
  callback: query               # query | fragment (fragment providers use the bridge page)
  token_response:               # JSON pointers into the token response → credential fields
    access_token: /access_token
    refresh_token: /refresh_token
    expires_in: /expires_in     # special: converted to credentials_expires_at
    scope: /scope               # special: becomes connection.scopes
  fields:                       # optional (S-14); only store: metadata | tenant_host
    - { name: subdomain, label: Host, type: text, store: tenant_host, required: true, placeholder: "acme.zendesk.com" }
  probe: { … }                  # optional, names the account
```
**Text for people (P5-POLISH-3, D-387, C-1031).** `about.summary` (1 to 100 characters, one plain sentence;
cards show it whole instead of cutting `description`), `about.first_prompt` (1 to 120 characters; the
connect journey's Done step opens it as an unsent chat draft) and `access_levels[].permission_hints` (at
most 12 entries of 1 to 60 characters each: the permissions a person ticks on the app's own token screen
for that level, in the app's words, e.g. `"Contents · Read"`) are optional and checked at ingest
(`about_text_invalid`, `permission_hints_invalid`, `access_level_duplicate`). On a `fields` (token) method
`access_levels` holds the journey's choices, `read` and `write` (`access_level_unknown` otherwise), and only
carries hints: it is not an account choice like an `oauth2` method's levels. They are exposed on
`GET /v1/apps/{app}` (`summary`, `first_prompt`, `connect[].permission_hints`) and the connect plan's methods.
All three are presentation: a version that only adds or changes them widens nothing (no re-approval). Every
builtin package fills `summary` and `first_prompt` for each app and the hints of each token method whose
token screen asks for permissions (GitHub, GitHub Enterprise Server, GitLab, Sentry, Indico), citing the
service's documentation in its `docs/setup.md`.

**Ask first by default (P5-TOOLASK, D-397, C-1042).** A tool of the `write` group may carry
`approval: ask` (the only value; absent = no default; additive in contract 1, absent from the package
hash of every package that does not use it). On a `read` tool it is `tool_approval_read`. The gateway
holds the request unless a rule that names the tool allows it or any rule blocks it (`07 §A package's
default of Ask`); the tool row in the account's actions table says "Asks first (app default)" and
choosing Allowed there is the workspace's override. Built-in users: `caldav`
(`send_scheduling_message`, 1.2.0), `webhook` (`send`), `google-workspace` (1.4.0: `send_message` and
`send_draft` of Gmail, `create_event` and `update_event` of Google Calendar) and `microsoft-365` (1.3.0:
`send_mail`, `create_event`, `create_calendar_event`; FIX-184, D-400). It never widens: `widens()` ignores it.

**Tool scopes (FIX-136, D-241, C-741).** `tools[].scopes: [scope ids]` (any of; absent = no
requirement) names the scopes a tool needs; each must be declared by one of the app's connect
methods (`oauth2` `scopes`, or a `fields` method's new `scopes`), else `tool_scope_unknown`. A
`fields` method may declare `scopes: [{ scope, name, access }]` (the scopes a pasted token may
carry; the connect form asks "Which scopes did you give this token?", stored as the connection's
`scopes`, editable later) and `probe_scopes: { <scope>: { method: GET, url } }` (a read probe per
**read** scope, prefilling the declaration with the ones the token passes; write scopes are never
probed, `probe_scope_write`; duplicates `duplicate_scope`; unknown scope `probe_scope_unknown`;
non-GET `probe_scope_method`). The gateway refuses a tool whose scopes the connection's **known**
scopes lack with `tool_scope_missing` (`07 §Tool scopes`); unknown (empty) scopes refuse nothing.
No new column: `app_connections.scopes` already holds them (`03`).

**Read only (FIX-133, D-240, C-740).** Independent of any method's `access_levels`, a connection's
`access` (`read` | `write`) is Aurora's: for an app with a `tools.read`/`tools.write` split every
connect method's window asks Read only / Read and write, and the gateway lets only `tools.read`
items through a `read` connection (`07 §Read-only connections`). A method can additionally make its
**credential** read-only where the vendor allows it (the `aurora_access` hook key, §8.2); the
package's `docs/setup.md` says per method what the vendor enforces and what Aurora enforces.

**Send-only apps (phase 5, P5-REFINE-6, D-419, C-1067).** An app whose tools are all outside group
`read` (the Outgoing webhook: one `tools.write` item, `send`) is **send-only**, derived from the
snapshot, nothing declared or stored. Its levels are `ask` ("Ask before each send": `allow: []`,
`ask: [every tool]`) and `act` ("Send without asking": `full`); `read` would expand to an empty grant,
so it is never offered (`levels`, `send_only` on the app and account DTOs) and is refused with
`422 level_not_offered` (`details { app_id, offered }`) by the connect journey's `grant.level` and
`limit`, and by the level `PUT` of a grant, before anything is expanded or written. A hand-built
custom list keeps its own `empty_custom` refusal. The access notice names the account: "Dani can
now send to Ops alerts, and asks you first." / "… without asking."

**Body shape (`body_check`).** A tool may declare `body_check` — `refuse_keys: [keys]`,
`allow_keys: [keys]`, `only_keys: { key: [allowed keys] }`, `exact_len: { key: length }`,
`entry_keys: { key: [allowed keys] }`, `entry_value: { key: { from, key, value } }`,
`entry_member: { key: [{ at, member, keys, value? }] }`, `entry_at: { key: [{ at, member?, key,
value }] }` and `value: { key: scalar }` — a
request-body shape the gateway enforces on the tool's raw sends: a body carrying a refused key, a
key outside the declared allow list, an `only_keys` object with a key outside its list, or an
`exact_len` array of the wrong length is refused with `tool_body_refused` before any rule,
approval or injection, so nothing the approval card cannot show is ever held for approval. The
entry rules read the entries of an array: every entry of an `entry_keys` array is an object with
no keys but the listed ones, and from the `from`-th entry on, an `entry_value` array's entries
carry the named key with exactly the named scalar value — so an array of a fixed length whose
later entries must be the receiver's own processing steps (never another query of the agent's
own) is declarable. An `entry_member` rule checks the object an entry names along a `member`
path (member names and indexes) the way `only_keys` does — no keys but the listed ones, and,
when `value` is set, its `key` with exactly that scalar — and an `entry_at` rule pins one
entry's key, on the entry itself or along such a path, to exactly that scalar; a `value` rule
pins a top-level key the body must carry with exactly that scalar (a body without it is refused
too). A pin (an `entry_at` pin or an `entry_member` `value`) names either `value`, one
scalar, or `values`, a list of at most 8 scalars of which the key carries one. Two more entry
rules read along a `member` path from an entry, and refuse whatever they cannot find (the
array, the entry or any member on the way): `entry_len: { key: [{ at, member, len }] }` wants an
array of exactly `len` entries there (one metric, one bucket: a second one would run without
any card field showing it), and `entry_max_len: { key: [{ at, member, max, optional? }] }`
wants a string of 1 to `max` characters there; `max` is at most the 200 characters an approval
card shows of a value, so a value held to it is shown in full, and a value that is not a
string (which the card would leave out) is refused. The string must also be one the card's
text cleaning leaves unchanged: no control or invisible format characters, no whitespace but
a plain space, and no space at either end or two together (the card drops or folds these, so
the approver would read something other than what runs). With `optional`, only the last member may
be absent. `entry_greater: { key: [{ at, member, key, than }] }` wants an object there whose
`key` and `than` are whole numbers (0 or more) with `key` the larger (a time range in seconds
before now that is neither empty nor inverted). `nested_keys: [{ at, allow_keys }]` (FIX-380; at most 8 rules of at most 16 plain key names) names the keys an
object deeper in the body may carry: `at` is a path of object keys (`/update/comment/*`), and a last `*` stands for
every element of the array there, each of which must be an object with only the listed keys (`allow_keys: [add]`
lets Jira's `update.comment` add a comment and refuses its `edit` and `remove`, which change or delete any comment
the account may). A path the body does not reach passes; a place of another kind (not an object, or, before a
last `*`, not an array) is refused, as is a spelling of a key on the path or in the list that differs only in case
(`body_check_nested_keys` for a path or list the linter cannot read). An upgrade that drops the rule, moves its path
or lists another key is a widening (`body_check`). Last, `one_of: [check, …]` (at most 4) declares further shapes: the body must pass
the check itself **and** at least one variant, each a check of the same parts without a
`one_of` of its own (a variant never loosens the base), and a refusal names why each variant
failed. A `kinds` rule checks a top-level key's JSON type when the body carries it — one of
`string`, `number`, `integer` or `boolean` (an integer is a number without a fractional part);
a key the body does not carry is allowed, and a value of another kind, such as an object where
a duration belongs, is refused. (FIX-338) A fifth kind, `integers`, is a list whose every entry is an
integer, and a sixth, `strings` (FIX-348), a list whose every entry is a string. `refuse_body: true`
(FIX-348) refuses a request with any body at all: a write whose card says nothing of one (an upgrade
to it from a check without `empty_ok` is reported, since it takes the empty body that check refused). A
card field may read a list of names with the body decoder `names: <pointer>` (each quoted, so a name
holding a comma stays one name), named inputs with the body decoder `inputs: <pointer>` (one `"name" = value` line each, in the
order sent; strings, numbers and booleans only, at most `CARD_INPUTS_MAX`), the members of an object with the
body decoder `members: { at: <pointer>, except: [<names>] }` (FIX-374: one `"name" = <compact JSON>` line each, in
the order sent, the name quoted and escaped as `variables` escapes it, so no name or value passes for another line
and a string `"1"` is not the number `1`; the field must be `whole: true`, so a list that does not fit the card
refuses the request, `card_text_not_whole`; an absent or null object, or one with no member left, shows nothing; a
value that is not an object, a member name sent twice, or a body read only in part refuses the request;
`except` holds 1 to 16 different plain names that another row of the same card reads (a `json` or `json_text` row
at `<at>/<name>…`, else the linter says `card_except_unshown`), matched exactly, so `Summary` is not `summary` and
is shown; `members` is the only step of its field and `at` a pointer without `*`, else `card_members_invalid`; a
gateway that does not know the decoder refuses the package snapshot), and a `tail_segment` field
may say `name_or_number: true`: the segment is shown only when it is plain digits or starts with a
letter, `_` or `.`, since the server reads anything else by its leading digits (GitHub's workflow
address: `12-lint.yml`, `+12`, `%2012` and `12_0` are numbers); otherwise a `whole` field's request is
not asked about. Two switches of the check itself (never of a `one_of` variant): `json_only: true` refuses a body
that is not sent with exactly one `Content-Type` header of media type `application/json` (a receiver reads a
body sent otherwise, or without one, as a form); `empty_ok: true` lets a request without any body through
(a merge with no options). Fail
closed: an absent (without `empty_ok`), truncated, non-JSON or non-object body is refused too. Receivers match object
key names without regard to case, so a key the case-folded form of which
(the Kelvin sign U+212A and the long s U+017F fold to `k` and `s`) equals a checked or allowed key
but is not spelled exactly that way is refused wherever the check reads — at the top level,
inside `only_keys` objects, inside `entry_keys` arrays and inside the objects the member rules
read — and a body that repeats a key anywhere is refused (receivers do not agree on what a repeat
means). Every part is a refusal, never an allowance; key names are identifiers of at
most 64 characters, the lists are small (`refuse_keys` at most 8, `allow_keys` at most 16,
`only_keys` and `entry_keys` at most 8 keys of at most 16 allowed, `entry_member` at most 8
members of at most 16 keys, `entry_at` at most 16 pins, `entry_len`, `entry_max_len` and
`entry_greater` at most 16 rules each, `kinds` at most 16 keys, `value` at most 8 keys, member paths at
most 8 segments, `entry_value` and pin values at most
64 characters of JSON, a pin's `values` at most 8, `one_of` at most 4 variants (each held to
these limits on its own, none empty or nested), lengths at least 1 and a `max` at most 200),
and an absent `body_check`, or an absent new part, checks nothing and changes no hash.
Additive in contract 1. Built-in user: `grafana` (1.8.0: the
alert-rule tools accept only the top-level keys the grafana-alert script sends, every `data` step
is the object the script sends, the steps after the first are the server's own expression steps
whose refIds, expression links and the top-level `condition` are pinned to the script's values,
and any spelling the receiver would fold onto one of these keys is refused; 1.9.0: the query
step is one of two `one_of` shapes, one Prometheus query, or one OpenSearch Lucene query with
exactly one metric and one date histogram, every value of which the card shows in full or the
gateway pins). (D-514(f): when no line matches at all, an `avg`, `max` or `min` log rule fires
with no value on Grafana 11.0 and stays normal on 13.3, whatever its no-data state.) `gitlab`
(1.12.0: the apply tools are `json_only` too; opening or changing an issue or a merge request,
merging, commenting or replying on either, commenting on a commit and running a pipeline are `refuse_query`, `json_only` and an allow list of the members their cards show; the
merge is also `empty_ok`; a `target_project_id` is refused with every other unlisted member).

**No query parameters (`refuse_query: true`).** A read tool that serves only a fixed path may
declare that it sends no query parameters; the gateway then refuses any request on the tool that
carries a query string with `tool_query_refused`, before any rule, approval or injection — a
parameter could make the answer carry what the tool's description says never reaches the agent.
A request without a query string is unaffected. Absent = the query is not checked (and no change
to the package's snapshot hash). Built-in user: `grafana` (1.7.0: `list_contact_points`, whose
endpoint would answer `decrypt=true` with the contact points' settings and secrets).

**What an app refuses (`apps[].refuse`, FIX-339, SEC-195).** An app-wide list of what is never
sent to it, for a service where one request header, parameter or kind of token turns an account
into somebody else. Absent = nothing is refused (and no change to the package's snapshot hash).
Built-in user: `gitlab` (1.13.0: the headers `Sudo`, `PRIVATE-TOKEN` and `Job-Token`, the
parameters `sudo`, `private_token`, `access_token` and `job_token`, and the `sudo` scope; 1.14.0
adds the header `Deploy-Token` and the parameter `feed_token`; `26 §Acting as another user`).

```yaml
    refuse:
      request_headers: [Sudo]      # 0-8 header names
      request_params: [sudo]       # 0-8 query parameter or top-level body member names
      message: "It would act as another user."   # why, put after the refusal (optional, ≤200)
      token_scopes:                # optional
        scopes: [sudo]             # 1-8 scopes a token must not carry
        path: /api/v4/personal_access_tokens/self   # a GET of the token's own record
        at: /scopes                # JSON pointer of its list of scope names
        message: "This token can act as other users. Create one without it."   # ≤200
```

- **The request.** The gateway refuses (`403 request_input_refused`, never strips) a request on any
  of the app's hosts and paths, whatever tool it matches or grant allows it, that carries a listed
  header (any case, `_` read as `-`); a listed query parameter (percent-decoded; pairs split at `&`
  and `;`; without case; leading brackets and white space dropped and read up to the next bracket,
  as `sudo[]`); or a listed top-level body member. A body is read where a service would take
  parameters from it: JSON (any `…json` content type), a urlencoded form, no content type (both),
  `multipart/*` (every `name`, `filename` and `Content-ID` of every part head, anywhere in the
  body) and XML (an element of that name). It is read whole, up to 10 MiB. A body of those kinds
  that is longer, compressed (`Content-Encoding`), or not the JSON it says it is, is refused with
  the same code. Several `Content-Type` headers: every kind of every one applies. Any other content
  type (a git pack, `application/octet-stream`) is not read.
- **The token** (`token_scopes`). `path` is read with the account's credential on the host the
  credential is used on (an instance-bound app: the connection's instance and base path; else the
  app's first host). Pasted-token (`fields`) connections: at connect and reconnect and on Test by
  the API, and by the gateway once per stored version before its first use. A listed scope refuses
  the token (`422 token_scope_refused` at connect; a stored one goes `reauth_required` with
  `status_reason` `token_refused: <message>`); an answer that cannot be read as a list refuses the
  use without concluding anything (`503 token_unverified`). A sign-in granted a listed scope is
  refused at connect.

**Response projection (`project: [$-paths]`).** A tool whose answer is a JSON array of objects
with settings may declare the `$`-paths every item keeps (plain member names, 1 to 8, at most 8
segments — no wildcards, no filters); the gateway reduces every answer to those paths on the
response path, for every caller: the body is buffered whole (at most 1 MiB), parsed and
rewritten, and an answer that is truncated, not JSON or not in the projected shape is withheld
with `502 tool_response_unprojectable` instead of forwarded. An upstream error on a projected
tool is withheld the same way — its body never passed the projection — and is replaced with a
short fixed note carrying the upstream status (`tool_error_withheld`). Only the body is replaced: the
account's health and the request log take the upstream status as for any tool. The agent CLI reduces what it saves
and prints the same way. **Where it applies** (FIX-274, FIX-259): on every HTTP forwarding path of the gateway (a
connection, a granted secret on the app's host, no credential). The LDAP lane, the secret-link lane (read and `send`
mode) and the database lane apply no projection: the linter refuses `project` on any tool of an app with an `ldap`,
`secret_link` or `database` section (`tool_project_lane`), and the gateway refuses such a tool of a package stored
before that rule with `403 tool_projection_unsupported`, before any approval or rate-limit take (and a webhook's dry
run), and so before the directory is searched, the stored URL is opened or the statement reaches the database. On
the database lane the refusal is per statement (SQLSTATE `42501` to the client, the 403 in the request log). An
LDAP app limits what it returns with its `attributes` list; a database connection, with its role's privileges. The
open lane is an uninspected tunnel with no injected credential: no tool is matched there and no projection applies.
Absent = the answer is forwarded as it arrived (and no change to the
package's snapshot hash). Built-in user: `grafana` (1.8.0: `list_contact_points`, whose answer
keeps only each contact point's name and type, so the endpoint's settings and secrets reach no
caller, raw send or CLI call alike).

**Routes (`routes`, FIX-343).** A tool that is several requests, found by how a path **ends**
(a `path` pattern has no `**` in the middle), lists them. `host`, `path`, `methods` and
`except_path` stay the outer bound; a request takes the tool only on one of its routes (at most 16).
A tool with `routes` has no `git`, `graphql`, `params`, `body_check` or `project` of its own, and
an LDAP, secret-link or database app may not use them (`tool_routes_lane`). (phase 6, P6-GITLAB2,
D-572, D-573) A route now also has an `id`, may carry `host`, `path` (instead of `tail`), `git`,
`graphql`, `params`, `body_check` and the other matching keys itself, and a tool is a capability that
holds routes of every kind: `§3.4 Tools as capabilities` below. The FIX-343 routes (`tail`) are routes
of that kind, with ids, and the rule above (no matcher of the tool's own beside `routes`) still holds.

```yaml
    - id: git_lfs_fetch
      path: "/**"
      except_path: "/api/**"
      methods: [GET, POST]
      routes:
        - tail: "*.git/info/lfs/objects/batch"   # 1-8 segments: a name, `*`, or `*suffix`
          methods: [POST]
          when_body: { member: operation, value: download }
          refuse_query: true                     # as the tool's, for this route
          body_check: { json_only: true, media_type: application/vnd.git-lfs+json }
          answer_shape:                          # the only parts of the answer a caller gets
            transfer: string                     # leaves: string, number, boolean, url
            objects:                             # `[shape]` (written as a one-item list) is a list
              - oid: string
                actions: { download: { href: url } }
        - { tail: "*.git/gitlab-lfs/objects/*", methods: [GET], refuse_query: true }
```

- **`when_body`** picks the route by a member of the body, for one address that two tools share. It
  holds only for a body read whole that is one JSON object repeating no name at any depth and
  holding `member`, in no other spelling beside it, as exactly `value`, a string or a boolean (the
  reader of `body_check`); with `or_absent: true`, also for such a body that holds the member in no
  spelling. A request on such a route whose body picks no tool is refused **under every grant,
  whatever credential wins** (`app_untooled_blocked`, as a request two tools could be, FIX-341): the
  server may still read one of the two, and a rule that names it would be stepped around. A route
  that two tools without a body choice could both take is refused the same way. The route's own
  `body_check` and `refuse_query` are what bind the reading: give a `when_body` route `json_only`
  and, where the server reads the address before the body, `refuse_query`.
- **A path that a tool with `routes` covers and a tool found by its `path` pattern covers too**
  (`except_path` aside) selects neither and is refused the same way.
- **`answer_shape`** (an object at the top) reduces every successful answer, for every caller and on
  every forwarding path a `project` applies on: only the named members stay, at every depth; a named
  member that is absent or `null` is left out. The whole answer is withheld (`502
  tool_response_unprojectable`) when it is over 1 MiB, not one JSON value, repeats a name, or holds
  a named member of another kind; a `url` must be an `http` or `https` address with no user,
  password, backslash, space or control character. An error answer is withheld as for `project`.
  The request is sent without `Accept-Encoding`. Of the server's response headers only
  `Content-Type`, `Cache-Control`, `Date` and `X-Request-Id` stay; every other one, `Set-Cookie`
  included, is dropped. The LDAP, secret-link, webhook and database lanes apply no shape: they refuse
  a tool that declares one (`403 tool_projection_unsupported`), as one that declares `project`.
  Built-in users: `gitlab` (1.15.0: the Git LFS batch answer, whose `Authorization` header never
  reaches a caller), and `github`/`github-ghes` (2.9.0: a download answer keeps no header and no
  upload action; an upload answer keeps no header that holds a credential).
- **`answer_drop: [member names]`** (phase 6, P6-GITLAB2, D-572, D-573, SEC-204; a key of a tool and of a
  route): the gateway removes **every member with one of these names at every depth** of a successful JSON
  answer, top-level arrays included, for every caller and on every forwarding path `answer_shape` applies on;
  everything else is kept as the server sent it. Needed because GitLab answers `GET /projects`,
  `/projects/*`, `/groups/*` and other project lists with `runners_token` (a runner registration
  credential) and `import_url` (which may hold a credential) to some accounts: without it that is a
  credential leak to the agent. Rules as for `answer_shape`: the whole answer is withheld (`502
  tool_response_unprojectable`) when it is over 1 MiB, not one JSON value, or repeats a dropped name in
  one object (an empty or whitespace-only successful answer, such as a 204 after a `DELETE`, has nothing to
  drop and passes unchanged); an error answer is withheld as for `project`; the request is sent without `Accept-Encoding`;
  the response headers are reduced the same way (`Content-Type`, `Cache-Control`, `Date`, `X-Request-Id`);
  a lane that cannot apply it refuses a tool or route that declares it (`403 tool_projection_unsupported`).
  Both keys may be on one route: the shape first, then the drop. Linter: `answer_drop_invalid` (empty,
  duplicates, a name not `[A-Za-z0-9_]{1,64}`, more than 32 names).
- **`own_server_actions: {list, actions, message}`** (FIX-348, with `answer_shape`): the entries of the
  answer's list `list` hold named requests under `actions`, each at an `href`. Only an action on the
  server the request went to (scheme, host and port; there the gateway adds the connection's credential)
  at an address without a query can be made; elsewhere the caller would need a credential of the answer,
  a header or a signed address. An entry with any other action keeps what the shape keeps, loses
  `actions` and gets `error: {code: 403, message}`. Dropping it in an upgrade, or reading another list
  or member, is reported as a filter that keeps more. Built-in: the GitHub upload batch, where `git-lfs`
  gives up on an object answered so, instead of retrying with a new batch (and a new approval) each time.
- **A `-` segment before the tail** never matches (`<project>/-/…` starts a server's own routes), for a
  route's `tail`, a card field's `at` and a `tail_segment`.
- **`body_check.media_type`** (with `json_only`): the `application/…+json` type the body is sent as
  instead of `application/json`.

All of these are absent by default, change no hash when absent, and are refused by a gateway that
does not know them (`deny_unknown_fields`).

`scopes: []` with `default_scopes: []` is valid: the authorization request then carries no `scope`
parameter and the connection has no scopes (FIX-133: a **GitHub App's user authorization**, whose
permissions come from the app's registration, is the package's `oauth_app` method, with its own
`oauth_clients` entry `github-app` on the same endpoints as the OAuth app, and an own
`token: oauth2_refresh` for the 8-hour expiring user token with its rotating refresh token). A
probe `metadata` pointer written `header:<name>` stores that response header (at most 500
characters, nothing when absent) instead of a JSON field: the personal-token probe keeps a classic
token's `X-OAuth-Scopes` as `token_scopes`, shown on the connection.

`fields` on `oauth2` exist so a **first** connect with a templated `authorize_url`/`token_url`
can take `connection.tenant_host` from the form. The host is validated (`tenant` zone, DNS
name only: no IP literal, userinfo, port or path) **before** the authorize redirect or any
outbound request and is carried in the encrypted state. `store: credentials` (and `json_file`)
is rejected (`oauth_field_store`): credentials come from the token response only.

**`fields`** (API keys, credential imports)
```yaml
- id: api_key
  kind: fields
  fields:
    - name: api_token
      label: API token
      type: secret              # text | secret | select | file | json_file
      store: credentials        # credentials | metadata | tenant_host | label
      required: true
      placeholder: "…"
      help_url: https://todoist.com/prefs/integrations
      # select: options: [{ value, label, warning? }]
      # conditional: show_when: { field: kind, equals: service_account }
      # json_file: json_map: { client_email: /client_email, private_key: /private_key }
  probe: { … }
```

**`store: label`** (phase 5, FIX-194, D-420, C-1091). The agent tells an app's accounts apart only by
the connection's **label** (the name in the guide's Accounts section, `tools.md`, `api.json` and the
`multiple_connections` choices), so a form can have one field that names the connection:
`{ name: name, label: Name, type: text, store: label, placeholder: "Production account" }`.
- The value is the connection's label and is stored nowhere else (not in `metadata`, not in the sealed
  credentials). The field's name needs no `metadata` declaration. It is checked like a rename
  (`PATCH /v1/connections/{id}`): trimmed, 1 to 120 characters, no control or invisible formatting
  characters; a failure is the usual field error on `/fields/<name>` and nothing is stored. A blank
  value counts as empty.
- **Precedence** for a new connection: the field when it is not empty, else the probe's `label`, else
  the hook's label, else the app's name. On a **reconnect** a non-empty field replaces the label; an
  empty one keeps the connection's current label. The dashboard prefills the field with the current
  label on a reconnect, so a `required` field needs no retyping (`14`).
- Only in a `kind: fields` method (not `oauth2`, not `hook`), at most one per method, `type: text`
  only. Presentation only: adding or removing it **widens nothing**. A core that does not know the
  value rejects the package (unknown variant), as for earlier additions.
- Builtin `ics-calendar`, `webhook` and `caldav` use it for their `name` field (their former
  hard-coded rule is gone; CalDAV without a name is still `<username> at <host>`); `aws-keys`,
  `sentry` and `postgresql` offer an optional Name.

**`probe`** (inside `oauth2` or `fields`, executed by the core, not by plugin code)
```yaml
probe:
  method: GET
  url: "https://api.todoist.com/rest/v2/projects"   # host must be one of the app's hosts
  expect_status: [200]
  label: /email                 # JSON pointer → connection label (sanitized)
  metadata: { org: /org/name }  # JSON pointer → declared metadata fields
```
The probe request is authenticated with the app's own host injection for that
host, uses the gateway's destination guard rules, a 10 s timeout and a 1 MiB
response cap. Failure → 422 `connect_probe_failed` with the upstream status.

**`hook`**
```yaml
- id: github_app
  kind: hook
  authorize: true               # call connect.authorize to obtain the redirect URL
  fields: []                    # optional form collected first and passed to the hook
```

**Several methods of one app: one app per service** (FIX-123, D-195(a), D-214). Ways to
authenticate to the same service are **methods of one app**, not separate apps (a GitHub App
installation and an OAuth login are two methods of `github`; an assumed role and an access
key pair are two methods of `aws-keys`). Every method (any `kind`) accepts, all optional:

```yaml
- id: github_app
  kind: hook
  label: GitHub App                 # ≤ 60 characters, the chooser's name for the method
  description: "An app installed on the repositories you choose …"   # ≤ 400, one or two sentences:
                                    # what it is, when to use it
  recommended: true                 # the chooser preselects it and badges it "Recommended"; at most one
  token: { kind: hook, max_lifetime_secs: 3600 }   # overrides the app's `token` for connections made with this method
```

- **`token` per method.** A connection made with a method that declares `token` uses it; one made
  with a method that does not (and a connection with no recorded method, `app_connections.
  connect_method` null) uses the app's `token` (default `static`). The gateway's refresh and mint
  paths, and every other reader of the token kind, resolve it per connection:
  `AppEntry::token_for(connect_method)`.
- **`credentials` are the union** of what the methods produce; a credential a method does not
  produce is declared `optional: true`. The linter (§6) checks that a required credential read by
  host templates is produced by every `fields` and `oauth2` method (a `hook` method's output is
  not visible to the manifest). The rule applies only to an app in which a method declares its own
  `token`, so a package written before the key stays valid.
- **`tools[].connect_methods: [method ids]`** (the brief's `tools[].methods`; `methods` is the
  HTTP methods) restricts a tool to connections made with those methods: it is hidden from pickers
  and ignored by classification for connections of other methods (a tool with no list applies to
  every method; a connection with no recorded method hides nothing).
- The connect window asks "How do you want to connect?" when an app has more than one method,
  showing `label`, `description` and a **Recommended** badge; a reconnect keeps the connection's
  method unless the person picks another.
- (Phase 5, P5-UX-2, D-321, C-956) **Journey keys**, all optional and additive (contract 1):
  - `audience: person|admin` (default `person`). `admin` marks a method that needs material only an
    administrator holds (the GitHub App installation: App ID, installation id, private key). The connect
    journey never suggests it; it stays under **Advanced**.
  - `scope_presets: { read: [scope], write: [scope] }`. The scopes that "Read only" and the two
    choices that allow changes request. Each must be one of the method's scopes, and `read` may hold
    only `access: read` scopes. Without it, `read` is the method's read scopes and `write` is all of
    them.
  - `show_context: [org_external_id]` (P5-UX-13, C-942). Values the person must copy into the other
    service, shown with Copy above the method's fields.

  The setup status (C-931) reports, per method, whether it is ready for a workspace (an `oauth2` method
  needs a client that §11 step 2 can resolve) and who can fix it. The journey
  (`14 §Agents, accounts and access` §3) uses the first ready `person` method in the order:
  `recommended`, `oauth2`, `fields`, `hook`.

  Every tool has a one-sentence `description` and every method a `label` and a `description` (required
  for builtin packages, C-939, C-949); an approval template's title should complete the sentence
  "<Agent> wants to …" (C-982).

Server-owned values are never taken from client input: templates and hooks
read them from **context variables** listed in `permissions.context`:

| Context variable | Value |
|------------------|-------|
| `org_external_id` | `organizations.external_id` — stable per-org opaque id, e.g. an AWS external id |
| `org_id`, `workspace_id` | ids of the connection's scope |
| `instance_url` | external URL |
| `agent_name`, `agent_handle` | only in request-path transforms (e.g. commit trailers) |

#### `hosts[]` (request-path behaviour, executed by gateway mechanisms)
```yaml
hosts:
  - match: { host: api.todoist.com, path_prefix: /rest }   # host pattern (one * max), optional path prefix
    inject:
      - bearer: "{credentials.api_token}"
  - match: { host: "*.zendesk.com" }
    tenant: { field: connection.tenant_host, zone: "*.zendesk.com" }  # request host MUST equal the stored host
    inject:
      - basic: { user: "{metadata.email}/token", password: "{credentials.api_token}" }
  - match: { host: "s3.*.amazonaws.com" }
    inject: []
    finalize: { aws_sigv4: { region: "{metadata.region}", service: s3,
                             access_key: "{credentials.access_key_id}", secret_key: "{credentials.secret_access_key}",
                             session_token: "{credentials.session_token}" } }
```

**`path_prefix` matches whole path segments** (phase 5, FIX-215, SEC-04/SEC-59). A request path
(the normalized path of `06` step 3, below the base path on a registered instance, without the
query) matches a prefix `P` when it equals `P` or starts with `P` followed by `/`; a `P` that ends
in `/` means "this directory and below" (the path starts with `P`). `/rest` matches `/rest`,
`/rest/` and `/rest/api/2`, not `/restricted` or `/rest%2Fx`; `/api/` matches `/api/x`, not `/api`
or `/apis`; no prefix (or `/`) matches every path. Among the entries of one host that match, the
longest prefix wins. One function decides it (`aurora_registry::index::path_prefix_matches`), used
by the gateway, the policy simulator, the connect probe and the package linter. Claim overlap
(`§7`) stays a plain string comparison, which can only report more conflicts, never fewer.

#### Instance-bound hosts: self-hosted apps (phase 2, D-74)

A `tenant` zone covers SaaS subdomains (`acme.zendesk.com`). A **self-hosted**
deployment (a company's own GitLab, Jira Data Center, Sentry, Mattermost) lives
on an arbitrary domain that no zone can declare. For these, an app declares
`instances`, and its hosts, tools, probe, OAuth URLs and hook egress use the
placeholder host `{instance}`:

```yaml
instances:
  label: GitLab instance        # shown in the registration form and the connect picker
  default_host: gitlab.com      # optional: the SaaS host, a normal static claim
  probe: { method: GET, path: /api/v4/version, expect_status: [200, 401] }   # optional reachability check
hosts:
  - match: { host: "{instance}", path_prefix: /api/v4 }
    inject: [ { bearer: "{credentials.access_token}" } ]
tools:
  - { id: list_projects, host: "{instance}", path: /api/v4/projects, methods: [GET] }
oauth_clients:
  - id: gitlab
    authorize_url: "https://{instance}/oauth/authorize"
    token_url: "https://{instance}/oauth/token"
```

- `{instance}` stands for a whole host only (never part of a host or a path),
  and only in an app that declares `instances`. With `default_host`, every
  `{instance}` entry also applies to that host as an ordinary static claim.
  Manifests and the linter are unchanged by base paths (below): `{instance}`
  stays a whole host in every manifest.
- (phase 5, D-243, FIX-134) **Preset instances.** `instances.presets: [{ host, label }]`
  lists hosts the package ships as ready-made instances next to `default_host`
  (Sentry: `us.sentry.io` "US region", `de.sentry.io` "EU region (DE)" beside
  `sentry.io`). Each is a plain lower-case DNS name inside a registrable domain
  (not a public suffix), distinct from `default_host` and from the other
  presets, with a non-empty label; lint codes `instance_preset_invalid`,
  `instance_preset_not_registrable`, `instance_preset_duplicate`,
  `instance_preset_label_empty`. A preset host is a static claim of the app's
  `{instance}` rules exactly like `default_host` (the §7 conflict rules are
  unchanged). When a version that declares presets activates, the API seeds one
  **built-in** instance-wide `app_instances` row per preset (`builtin = true`,
  `03`) in the activation transaction; it is offered in every connect window
  and listed (read-only, "Built in") on Admin › Self-hosted apps, and a
  connection to it is an ordinary instance connection: injected only on that
  exact host (SEC-59). Nobody can rename, disable, promote or delete it
  (`instance_builtin`), and a registration cannot reuse its host.
- An **app instance** (`03 app_instances`) is a host registered for one app by
  an admin, optionally with a **base path** (phase 5, D-231, FIX-145):
  instance-wide by an instance admin, or for one organization by its
  owners/admins (`05 §App instances`). Registration is the trust decision
  about where that app's credentials may be sent; members never type a host.
- At registration the host MUST be a DNS name in lower case: no IP literal,
  userinfo, port or path, and not under `aurora.internal`. It MUST NOT equal or
  fall under a static claim of any active package (another app's host) or a
  governed LLM host (`08 §6`), and MUST NOT be one of Aurora's own addresses;
  these checks are per host and ignore the base path, so a path never gets
  around them (`instance_host_conflict`). The optional `probe` runs through the gateway's
  destination guard. A private address is reachable where the operator allows
  it (`gateway.allowed_private`, `06`), and (FIX-290, D-511, SEC-170) without
  an entry for an instance administrator's own registration: the API's
  registration probe made by an instance administrator for all organizations, and
  the connect probe, OAuth code exchange, sign-in app test and account test of
  that registration; and the gateway's requests as `06` §Destination guard says.
  An organization's registration and a preset get nothing.
- (phase 5, D-231) **Base path.** A registration may carry a base path for an
  app served under a path (`https://its.cern.ch/jira`: host `its.cern.ch`, base
  path `/jira`). Validation (`instance_base_path_invalid`, pointer `/base_path`):
  it starts with `/`; it has 1–8 segments; each segment is 1–64 characters from
  `[A-Za-z0-9._~-]` and is neither `.` nor `..`; the total length is ≤ 128.
  Normalization before validation: a trailing `/` is dropped, and `""` or `/`
  means no base path (`null`). Case is kept (paths are case-sensitive). The base
  path cannot be changed after registration, like the host (register again
  instead). `default_host` never has a base path: it stays a bare host.
- **Registrations that share a host.** Two registrations visible to each other
  (instance-wide and any organization's, or two of one organization) on the same
  host conflict (`instance_host_conflict`, `kind: instance`) when their base
  paths **overlap**: either is `null`, they are equal, or one is a segment
  prefix of the other (`/jira` overlaps `/jira/x`, not `/jira2`). Disjoint base
  paths on one host may be registered, for one app or different apps (Jira DC at
  `/jira`, Confluence DC at `/confluence`). Promoting an organization's
  registration to instance-wide (`instance_host_shared`) uses the same overlap
  rule. The per-host lock taken while checking is unchanged.
- **`{instance}` resolution** (D-231(b)). For a registration with a base path,
  every `https://{instance}/…` the core resolves (registration probe, connect
  probes, OAuth authorize/token URLs, token refresh, `token.mint`, `library`
  fetch) is `https://<host><base_path>/…`, built by one resolver in
  `aurora-registry`; no other code substitutes `{instance}` itself. Hook
  `permissions.egress` `{instance}` stays the host (egress is checked per host);
  the hook host request also carries `instance_base_path` (C-249, C-731).
- A connection of an instance-bound app records its `instance_id` (or none for
  `default_host`). The gateway injects it **only** on that instance's host and,
  when the instance has a base path, only under it (the path equals the base path
  or starts with base path + `/`), exactly as a tenant-bound connection only on
  its `tenant_host` (SEC-04, SEC-59).
- (phase 5, D-231(c)) **Matching under a base path.** A request belongs to a
  registration when its host equals the instance host and its path, normalized
  as for tool matching (`06 §Per-request pipeline` step 3), is the base path or
  starts with base path + `/`; a registration without a base path matches every
  path. Among several matches the longest base path wins. Everything the
  manifest decides uses the **app path**, the path with the base path removed
  (`hosts[].match.path_prefix`, tool `path`, `{path.N}` in approval templates,
  `params` conditions), so manifests work unchanged. The upstream request, the
  audit `path` and the approval display keep the **full** path. A request to the
  host outside every registered base path matches no instance and nothing is
  injected (fail closed, as for an unknown host). This supersedes D-92(e) and
  P2-CAT-7 G7 ("an instance is a bare host") for registered instances.
  A connection without an instance stands for `default_host`: `{instance}`
  resolves to that host in every gateway path (token refresh/exchange, hook
  egress, injection guard), it is injected only there, never on a registered
  instance's host (D-86).
- OAuth: each self-hosted instance has its own OAuth application, so the client
  is a BYOC client bound to the instance (`app_oauth_clients.instance_id`); the
  templated URLs resolve to that instance's host and base path and MUST be https.
- Registered instance hosts are claims for `§7`: a package activated later
  whose static claim overlaps a registered instance host needs an instance-admin
  decision like any other conflict, whatever the instance's base path (static
  claims stay host-level).
- Deleting an instance disables its connections (`status_reason:
  instance_deleted`) and its OAuth clients; nothing is injected on its host again.

#### `token`
```yaml
token:
  kind: oauth2_refresh          # static | oauth2_refresh | hook
  client: google                # oauth2_refresh: which client
  refresh_field: refresh_token
  rotate_refresh_token: true    # store a new refresh token when returned
  max_lifetime_secs: 3600       # distrust longer expiries
  extra_params: {}
  stale_codes:                  # upstream 401s meaning "token refused early" → refresh+retry once
    - { status: 401, body_contains: "INVALID_SESSION_ID" }
  reauth_codes: [invalid_grant] # token endpoint errors meaning "user must reconnect"
```
`hook` means `token.mint` produces fresh credential fields plus an expiry.
A connect method may carry its own `token` (`connect[]`, FIX-123): it overrides this one for
connections made with that method, so one app can offer an OAuth login (`oauth2_refresh`) and a
minted installation token (`hook`) side by side.

#### `tools` (permission catalogue)
```yaml
tools:
  read:
    wildcard: { id: all_read, name: All read operations }      # optional; validator proves superset
    items:
      - { id: list_tasks, name: List tasks, host: api.todoist.com, path: /rest/v2/tasks, methods: [GET] }
  write:
    items:
      - { id: close_task, name: Complete task, host: api.todoist.com, path: "/rest/v2/tasks/*/close", methods: [POST] }
      - { id: create_issue, name: Create issue, host: api.github.com, path: /graphql, methods: [POST], graphql: mutation }
      - { id: push, name: Push code, host: github.com, path: "/*/*/**", methods: [GET, POST], git: push }
```
`description` optional; `connect_methods` optional (a list of the app's `connect[]` ids, §3.4
`connect[]`); tool ids are immutable; renaming = remove + add.

**Which tool a request is.** A request is classified as the **first** catalogue tool that matches
its host, method and path: `read` items are tried before `write` items, each in declaration order.
There are no segment exclusions, so when two patterns overlap the order decides (for example
`/export/categ/favorites*` must be declared before `/export/categ/*`, and `/rooms/api/rooms/search`
before `/rooms/api/rooms/*`). Reordering `items` therefore changes which tool id a grant, an
approval and the request log see; keep specific patterns first and cover each overlap with a
fixture. Query strings never participate in matching. (phase 4, P4-GRANTS, Q8, D-124: **except
through `params`**, below; a tool without `params` is matched exactly as before.) (phase 6,
P6-GITLAB2, D-572, D-573) With routes, "the first tool that matches" is the first tool with a route that
matches: the tools in that order, each tool's routes in their declaration order, the request's tool being
the tool and its route id the route; **fallback tools** (`fallback: true`) are tried only after every other
tool, read before write, and a request that a non-fallback route nearly matches is refused before them
(`§3.4 Tools as capabilities`). The request log, the trace and the approval record name both the tool and the
route; a tool without `routes` is one route with the tool's id.

**Parameter-level matching (phase 4, P4-GRANTS, Q8, D-124, SEC-68).** Some APIs put the
operation in a parameter, not the path: AWS Query APIs (`POST https://ec2.<region>.amazonaws.com/`
with `Action=DescribeInstances`, STS with `Action=GetCallerIdentity`), AWS JSON APIs (header
`X-Amz-Target`). A tool may add an optional **`params`** list, a classifier like `graphql` and `git`:

```yaml
- { id: ec2_describe, name: Describe EC2 resources, host: "ec2.*.amazonaws.com", path: /, methods: [GET, POST],
    params: [ { source: form, name: Action, match: { prefix: Describe } } ] }
- { id: sts_get_caller_identity, name: Who am I, host: "sts.*.amazonaws.com", path: /, methods: [GET, POST],
    params: [ { source: form, name: Action, match: { equals: GetCallerIdentity } } ] }
- { id: dynamodb_query, name: Query a table, host: "dynamodb.*.amazonaws.com", path: /, methods: [POST],
    params: [ { source: header, name: x-amz-target, match: { prefix: "DynamoDB_20120810.Query" } } ] }
```

- **Conditions.** `params` is a list of 1–4 conditions, all of which must hold (AND). `source`:
  `query` (the URL query), `form` (the body, only when `Content-Type` is exactly
  `application/x-www-form-urlencoded`, optional `charset=utf-8`) or `header` (only a header from a
  fixed list, phase 4: `x-amz-target`; never `authorization`, `cookie`, `proxy-*`, `x-api-key` or any
  header a mechanism injects). `name`: `[A-Za-z0-9_.-]`, ≤64 chars (case-sensitive for `query` and `form`,
  case-insensitive for `header`). `match`: exactly one of `equals: "<v>"`, `in: [<v>, …]` (≤32), or
  `prefix: "<v>"` (≥4 chars); values `[A-Za-z0-9_.:/-]`, ≤128 chars. No regular expressions, no
  numeric or JSON-body matching (GraphQL stays the only structured-body classifier).
- **Fail closed.** The value is extracted once per request: percent-decoded one time, `+` as
  space in `form`, no case folding. The parameter must occur **exactly once** in its source, and a
  `form` parameter must not also appear in the query. If it is missing, repeated, present in both
  places, in a body that is not urlencoded, compressed (`Content-Encoding`), not valid UTF-8 or
  **truncated beyond the buffer** (`CONDITION_BODY_BUFFER`), the condition is **unknown, the tool
  does not match**, and classification continues down the catalogue (typically reaching the generic
  write tool of the same endpoint, or `tool = None`). Doubt therefore never produces a `read`
  classification. (FIX-085) A condition also treats as doubt (no match, and the request is untooled):
  **a raw `;`** anywhere in the query string or form body (some servers split pairs on it, so one
  `Action` for the gateway may be two for the upstream; `%3B` is exact and stays an ordinary
  character); **two parameters whose names differ only in case** (`ACTION` beside `Action`: a
  server that folds case sees one parameter given twice), and a lone case variant of the name
  (`ACTION=...` is not the parameter and is not read as absent either); and, for a
  `json_pointer` rule condition (`07`), **a key repeated on the way to the pointer** in the JSON
  body (the parsers disagree on which copy wins), which makes the condition unknown for allow and
  restrictive rules alike. A `form` condition requires the tool to list body methods (the linter
  refuses a tool with no `methods`, or only `GET`/`HEAD`). The linter requires, for every tool with `params`, fixtures for the positive case
  and for each of: other value, missing, repeated, query/body conflict, wrong content type,
  truncated body.
- **Query conditions and a body.** Servers merge the query and an urlencoded body, so a `query`
  condition holds only if the request has no body, or has a complete, uncompressed, urlencoded
  UTF-8 body that does not carry the parameter at all; a body that cannot be checked (other
  type, compressed, longer than the buffer) means the tool does not match.
- **Cost.** The gateway buffers the body prefix only for a request whose host, path and
  method already match a `params` tool with a `form` or `query` condition (the existing *Body prefix* step 4 of the
  `06` request pipeline); other requests are unaffected.
- **Order and superset rules.** The first-match rule above is unchanged: a `params` tool is declared
  before the generic tool that would also match (`ec2_describe` before `ec2_call`). A group wildcard
  carries no `params` and remains a superset check on host/path/methods only; a tool with `params`
  is a subset of what its host, path and methods allow.
- **Approvals, effective views, simulation.** Summaries read parameters with the existing
  `form` decoder; the effective view and the simulator build a tool's synthetic request from its
  first example **including its `params`** (`equals` → the value, `in` → the first, `prefix` → the
  prefix followed by `Example`).
- **Compatibility.** Additive in contract 1: a package without `params` is untouched. A core that
  does not know `params` rejects the package (unknown key, and `min_core`); a **gateway** that does
  not know the classifier refuses the snapshot that names it, exactly like an unknown mechanism
  (`06 §Registry snapshot`), and keeps the previous snapshot, so a rolling upgrade can never run a
  `params` tool as a path-only tool. Existing packages need no change. Adopting `params` in a
  package that already has a broader tool (splitting `ec2_call` into `ec2_describe` + `ec2_call`)
  changes which tool id the carved-out requests get: new tools arrive **blocked** in existing custom
  grants (fail closed), so the package's release notes say so and its fixtures cover both.

#### Tools as capabilities (phase 6, P6-GITLAB2, D-572, D-573, SEC-198..SEC-204)

Until now a tool was at once what a person allows, the request shape the gateway checks, the card and
the name in the log, so an API of sixty endpoints was sixty tools, and what no tool named was refused
(`grants.block_untooled`). A **tool** is now a capability: a name in a person's words and a list of
**routes**, each one request shape. Grants, rules, "Always allow" and the access table work on tools; a
route is never grantable by itself. Additive in contract 1: every key below is absent from a package that
does not use it, changes no hash when absent, and is refused by a core or a gateway that does not know it
(`deny_unknown_fields`); a package that uses one declares the `min_core` of the release that brings it
(principle 1: needed by two apps, GitLab and GitHub).

```yaml
tools:
  read:
    items:
      - id: read_code
        name: Read code
        description: "Files, tree, commits, tags, branches, releases and compare; git fetch"
        routes:
          - { id: repository_family, host: gitlab.com, path: "/api/v4/projects/*/repository/**", methods: [GET] }
          - { id: git_fetch, host: gitlab.com, path: "/**", except_path: "/api/**", methods: [GET, POST], git: fetch }
      - id: other_reads
        name: Other reads
        default: off
        fallback: true
        routes: [ { id: api_get, host: gitlab.com, path: "/api/v4/**", methods: [GET] } ]
  write:
    items:
      - id: review
        name: Review
        description: "Approve a merge request, withdraw an approval"
        routes:
          - { id: approve_merge_request, host: gitlab.com, path: "/api/v4/projects/*/merge_requests/*/approve",
              methods: [POST], number_segments: [6] }
          - { id: unapprove_merge_request, host: gitlab.com, path: "/api/v4/projects/*/merge_requests/*/unapprove",
              methods: [POST], number_segments: [6] }
      - id: merge
        name: Merge
        approval: ask
        routes: [ { id: merge_merge_request, host: gitlab.com, path: "/api/v4/projects/*/merge_requests/*/merge",
                    methods: [PUT], number_segments: [6] } ]
      - id: other_changes
        name: Other changes
        approval: always
        fallback: true
        routes: [ { id: api_write, host: gitlab.com, path: "/api/v4/**", methods: [POST, PUT, PATCH, DELETE] } ]
approvals:
  approve_merge_request: { title: Approve a merge request, fields: [ … ] }
  api_write: { title: send a request Aurora has no description for, raw: true }
roles:
  - { id: reader, name: Reader, description: "Read, change nothing.", tools: [read_code, …] }
```

- **A tool.** `id` and `name` as before, a `description` (one line of at most 200 characters; required
  once the tool has more than one route, `tool_description_required`, because it is what "Always allow"
  names), and the optional keys `default`, `approval`, `fallback`, `replaces` and `routes`. A tool id is
  immutable, and so is a **route id**: cards, fixtures, typed operations, the log and conversions key on it
  (renaming = remove + add).
- **A route.** `id` (unique across the app, `[a-z][a-z0-9_]*`, at most 64 characters), and **one** of `path`
  or `tail` (`tail` as FIX-343), with `host`, `methods` (each defaulting to the tool's outer bound when the
  tool has one, else required), `except_path`, `number_segments`, `git`, `graphql`, `when_body`, `params`,
  `refuse_query`, `body_check`, `project`, `scopes`, `answer_shape`, `answer_drop` (phase 6, P6-GITLAB2, D-572,
  D-573; below, with `answer_shape`) and `connect_methods` (a list of the app's `connect[]` ids, as a tool's;
  the route's own list, else the tool's), each as it is documented for a tool,
  and two new keys, `graphql_fields` and `push_updates` (below). A route of a write tool that is asked
  about has a card under `approvals.<route id>`. A tool has at most 64 routes. A tool may still carry
  `host`, `path`, `methods` and `except_path` of its own as an **outer bound** (FIX-343: the git LFS
  tools); a route with a `path` outside that bound is refused (`route_outside_tool`). A route's own
  `except_path` narrows it inside the bound (GitLab 2.0.0 puts `except_path: "/api/**"` on its git and `tail`
  routes, so the REST routes of the same tool stay inside a `"/**"` bound). A tool whose routes are on
  **several hosts** has no outer bound (GitHub's `api.github.com` and `github.com`); each of its `tail` routes
  then names its `host` and is a route of `path: "/**"` on that host found by its tail.
- **A family.** A `path` ending in `**` covers everything under it. A read tool may be a family (`GET` on
  `/api/v4/projects/*/merge_requests/**`): an endpoint the vendor adds under it works the day it is added.
  A named route inside a family is there only for something that needs its own id (a typed operation, a card,
  a check) and adds no permission. The rest of the matching rules stay: the FIX-341 rule for paths that end
  like git (a request that a git route and a REST route of **any** tool, a fallback included, both cover
  selects no tool and is refused), and `except_path` as the outer bound of the git tools.
- **Back-compatible.** A tool written the old way, with `host`, `path`, `methods`, `git`, `graphql`,
  `params` and the rest directly on it and no `routes`, is a tool with one route whose id is the tool's id.
  It is emitted exactly as before in the snapshot and its card is `approvals.<tool id>`. Every app that does
  not use `routes` for its own purposes, and the FIX-343 `tail` routes, work unchanged; a route of a
  `routes` tool that omits `id` is `route_id_missing`, except a `tail`-only route in a package that uses
  none of the keys of this section (the FIX-343 routes of GitLab 1.x and GitHub 2.x): its id is the tool's
  id, so those packages keep their versions until GitLab 2.0.0 and GitHub 3.0.0 give every route an id.

**Matching order.** (1) `refuse.paths` and the rest of `refuse` (below), before any tool. (2) The
**non-fallback tools**, `read` then `write`, in declaration order, each tool's routes in declaration order:
the first route that matches is the request's tool and route (a specific route is declared before the
broad one it overlaps, as tools are). (3) If none matched, the **near-miss rule**. (4) Only then the
**fallback tools**, `read` then `write`, in declaration order, with the same first-match rule inside.
The linter proves what the order promises: **a fallback tool is declared after every non-fallback tool of its
group** (`fallback_not_last`) and a fallback route is a family path (`fallback_path_not_family`; a `graphql`
route is exempt, its path being the one GraphQL address) with no
`number_segments` (`fallback_number_segments`), no `git` and no `tail` (`fallback_route_kind`; a `graphql`
route is allowed: GitHub's "Other changes" takes the documents no named mutation route took). A fallback
tool of the `write` group has `approval: always` (`fallback_write_not_always`) and a raw card on every route
(`fallback_write_needs_raw_card`); a fallback tool of the `read` group has `default: off` (`fallback_read_not_off`):
the fallback is the escape hatch, so it is opted into (read) or always held (write).

**The near-miss rule (SEC-198).** A request that no non-fallback route matched, but that one would
match **if its hardening were ignored**, is refused as it is today and **never falls through** to a fallback
tool. Hardening is what makes a route narrower than its pattern: a format suffix on the last segment (any
`.…`, the dot also as `%2E`, for an app with `grants.refuse_format_suffix`), a `number_segments` segment that
is not plain digits or has a leading zero, the **case** of a literal segment of the path (`…/PULLS/1/MERGE`: GitHub
routes it as Merge, and where a server answers 404 for it nothing is lost), and (FIX-343, already so) a `when_body` that picks no route. Not a
near miss: the host, the method or the path shape being different; a `params` classifier that does not hold;
an `except_path` hit; and a `graphql_fields` list that does not name the document's one field (that is the
intended way to a `graphql: mutation` route without `graphql_fields`, below). A route that **matched** and then refused the query or the body
(`refuse_query`, `body_check`, `json_only`) is refused with its own code: first match decides, nothing
falls through from it. The refusal is `403 blocked_by_policy`, `details.reason = "app_untooled_blocked"`
(the existing code, FIX-341) with `details.near_route` set to the route that nearly matched **in words** (its card title, never its id:
agent-facing text cites no internal id, D-483), also in the refusal text; the simulator's trace and the request
log carry the route id (`near_route`); before any rule, under every grant and whatever credential wins. So a rule that blocks or asks
Merge is not answered by `…/merge.json`, `…/merge_requests/007/merge` or `…/merge_requests/1%2E5/merge`.

**What an app refuses by name (`refuse.paths`, SEC-198).** `apps[].refuse` (FIX-339, above) gains

```yaml
    refuse:
      paths:                                     # 0-256 entries
        - { methods: [POST, PUT, PATCH, DELETE], path: "/api/v4/projects/*/protected_branches/**" }
        - { methods: [GET, POST, PUT, PATCH, DELETE], path: "/api/graphql" }
      message: "Who may do what is changed by a person, not an agent."   # as for the other members
```

`methods` (1 to 9 of the HTTP methods) and `path` (a pattern as a tool's, `**` allowed at the end), and an
optional `host` (default: every host of the app). Checked **before any tool**, under every grant, whatever
rule would allow the request and whatever credential wins (the connection's, a generic secret, none), on the
path as every tool sees it (the one normalisation of `06`), with the same hardening as the tools: with
`grants.refuse_format_suffix` an entry also refuses the address with a format suffix taken off its last
segment (`…/protected_branches.json`), and a `*` takes any segment, so a number with a leading zero or
a suffix does not escape a pattern that names a number. The literal segments of an entry compare without
ASCII case (GitHub routes `…/HOOKS` as `…/hooks`; on a server that does not, the capital spelling is a 404 and
nothing is lost), so an upper-case spelling does not escape either. Refusal: `403 blocked_by_policy`,
`details.reason = "app_path_refused"`, the entry's `methods` and `path` and the app's `message` in the text
(no secret in it), never stripped or forwarded. A refused path is not a near miss for another route: it ends
there. Each entry has a fixture that sends a request for it and one that sends the nearest request it does
not take, and the linter refuses a malformed entry (`refuse_path_invalid`: empty or unknown `methods`, a
`path` that is not an absolute pattern or has `**` anywhere but the end, a `host` the app does not
claim, more than 256 entries: GitLab 2.0.0 has 128), and an entry that no route could ever reach does no harm and is not an error.
Dropping an entry, shortening its `methods` or narrowing its `path` in an upgrade is a widening (`refusal`).

**`default: off`.** A tool with `default: off` (the only value; any group) is **not covered by any
whole-connection allow**: not by a `full` grant, not by the levels "Ask before changes" and "Change without
asking", not by a broad `network` allow or the Default Rule's allow, and not by a role that does not list it.
Only a rule whose target's `tools` names it allows it (the access table, a custom grant, a role that lists
it, a hand-written rule). A request on an off tool that no rule names is **blocked** with reason
`tool_default_off` (`07`). It is the read-side mirror of `approval: ask`. A read-only connection may use an
off tool that is named. Proof: SEC-202.

**`approval: always`** (the `write` group; on a `read` tool `tool_approval_read`, as for `ask`). Stronger than
`ask`: every request of the tool is held for approval, **also under a rule that names the tool**, "Always
allow" is not offered on its card, and the access table offers **Asks you** and **Blocked** only. A rule that
blocks still blocks. A request held on a **raw card** is never parked (SEC-201). It is not a thing a person
can switch off; `ask_default` reports `ask` dropped, and `DefaultWidened` (§10) reports `always` dropped or
weakened.

**`fallback: true`** (both groups): the tool takes what no named route could be, and nothing else
(matching order above). An app with any fallback tool must set `grants.block_untooled: true`
(`fallback_needs_block_untooled`). **`replaces: [old tool ids]`** (at most 32): the tools of the previous version this
tool absorbs, for the conversion of grants (`§10 Activation of a version that changes tool ids`); an old id
that is a route id of the tool needs no entry. (phase 6, P6-GITLAB2, D-572, D-573) The same old id may be
listed by, or be a route id of, **several** new tools. Neither key is compared in an upgrade as a widening by itself.

**GraphQL fields (`graphql_fields`, SEC-200).** A route with `graphql: mutation` (or `query`) may list
`graphql_fields: [addComment, …]` (1 to 16 field names, `[_A-Za-z][_0-9A-Za-z]*`). The route matches a
document only when the document **was read for certain** and holds **exactly one operation whose top-level
selection is exactly one field**, and that field's name (not its alias) is in the list: the reader the
`graphql` card decoder already has. Several fields in one selection (`__typename` is a field), several
operations, a fragment spread or inline fragment at the top level, a document of the wrong `Content-Type`,
longer than `CONDITION_BODY_BUFFER`, compressed, or not valid GraphQL, **matches no `graphql_fields`
route**. **A route with `graphql: mutation` and no `graphql_fields` matches any mutation document**, one with
several fields and one that cannot be read for certain included (the fail-closed classifier already counts
those as mutations). `graphql_fields` routes are tried first, as named routes (declare them before it); the
route without the list is the catch-all of the app's mutations, and GitHub's fallback tool "Other changes"
has one. Its card is a raw card (`raw: true`): it always asks and shows the document and its variables
whole. A mutation field not in any list is therefore never reached by a named route, and a document read
for certain as a mapped field and also refused by that route's `body_check` is refused. The card of a route
with `graphql_fields` reads the field's arguments through the `graphql` decoder. A `graphql` route with
neither the list nor a fallback position behaves as today.

**A push's update list (`push_updates`, SEC-199).** A route with `git: push` may declare
`push_updates: plain | destructive_or_unreadable`. Without it the push route behaves as today (every push
the route's, the card names the repository only). A `git push` over smart HTTP is two requests: the
discovery `GET …/info/refs?service=git-receive-pack`, which carries no body and no update, and the
`POST …/git-receive-pack`, whose body starts with the list of ref updates the client asks for, followed by
a pack (`gitprotocol-pack`, *Reference Update Request and Packfile Transfer*; `gitprotocol-http`, *Smart
Service git-receive-pack*). Clients use the same form for protocol versions 0 and 1; there is no version 2
for push.

- **What is read.** Only the **update list**: the `POST` body's first bytes, at most `PUSH_UPDATES_PREFIX_MAX`
  (64 KiB) **after decoding** the `Content-Encoding` (none, `identity`, `gzip` or `x-gzip`; any other
  encoding, or several, makes the list unreadable; a gzip stream is inflated only as far as that limit, and
  one whose buffered bytes end before the list's flush is unreadable, so it takes the stricter route).
  The request is forwarded unchanged: the gateway buffers the prefix, as for `params`. The body's
  `Content-Type` must be `application/x-git-receive-pack-request`. The list is pkt-lines: four hexadecimal
  digits giving the length including themselves, then the data; `0000` is the flush-pkt that ends the list.
  Nothing after that flush-pkt is read: not the push options that may follow it, not the pack.
- **What is "read for certain".** All of: zero or more `shallow <id>` lines, then **a command list**
  (`old-id SP new-id SP name` per line, the first line followed by NUL and the capability list, the list
  ended by a flush-pkt). **A signed push is not read**: a list that starts with a push certificate
  (`push-cert`) is unreadable, so a signed push takes the stricter route and its card says the branches could
  not be read (D-574: one way to read the commands, not two; agents rarely sign pushes over HTTPS, and the
  certificate's own form is one more thing to get wrong). Ids are 40 or 64 lowercase hexadecimal digits, the two of a command and all commands alike; a **zero
  id** is all zeros. A line is a **create** (old zero), a **delete** (new zero) or an **update**; both zero is
  not a command. A name starts with `refs/`, holds no control, bidirectional or format character, no NUL,
  is valid UTF-8 and fits whole on a card row. Capabilities are not interpreted (`report-status`, `atomic`,
  `push-options`, `quiet`, `side-band-64k`, `object-format=…`, `agent=…`, `push-cert=<nonce>` change what
  the server answers, not which refs a command names); a capability list that is not printable ASCII, that
  is longer than 1 KiB, or that sits after the first command, or a second NUL, makes the list
  unreadable. The exact body `0000` (what git sends to probe a large push before the real request) is a
  list with no command: read for certain, nothing deleted.
- **What is destructive (D-575).** A command is **destructive** when it is a **delete** (of any ref), or an
  **update of a tag** (a name under `refs/tags/`, old and new ids both not zero). A branch that moves is the
  normal case of a push; a tag that moves changes what a released version points to, which is an overwrite
  however it is pushed. Creating a tag or a branch, and updating a branch, are not destructive.
- **`plain`** matches a list read for certain that holds **no destructive command**; the discovery request
  (nothing to read, nothing that changes a ref) is also this route's. **`destructive_or_unreadable`** matches
  only the `POST`, and only a list with **any destructive command**, or one that is **not read for certain**: a
  `Content-Encoding` or `Content-Type` that is not the above, a list that does not end in a flush-pkt within
  `PUSH_UPDATES_PREFIX_MAX`, a pkt-line with a length under 4 or past 65520 or a `0001`/`0002` marker, a line
  that is not a command, a push certificate (a signed push), a name that cannot be shown
  whole. Doubt therefore is always the stricter tool, never the milder one.
- **Too many refs.** Classification reads the whole list within `PUSH_UPDATES_PREFIX_MAX` (a longer one is
  unreadable, so `destructive_or_unreadable`). A push that is **held** (its card would have to list more than
  `CARD_PUSH_REFS_MAX` (50) refs) is refused, `403 push_too_many_refs`, with the limit in the message; a card
  lists every ref or none is cut, as `CARD_COMMIT_ACTIONS_MAX` works. An allowed push of many refs that is not
  held goes through. (A list that is not read for certain is not counted: it is the stricter route, whose card says it
  could not be read.)
- **A held push says so on the sideband** (FIX-384, C-1284). A push whose first command lists `side-band-64k` or
  `side-band` (git always does) is answered while it is held: git prints that the push is waiting for a person,
  that nothing has been sent, a line every 30 s, and then upstream's own answer once approved, or the reason it
  ended (denied, nobody answered in time, upstream refused with its status). A refusal before the hold (a
  block, `push_too_many_refs`) is printed by git the same way. A list the gateway cannot read, and a client
  without a sideband, get the plain 403 as before. The wording is in `06 §Approval holds`.
- **The card source `push_updates`** (`approvals.<route id>.fields`, `{ label: Branches and tags, source:
  push_updates }`): one line per command in the list's order, "created `<name>`", "updated `<name>`",
  "deleted `<name>`" or, for a tag that is updated, "moved `<name>` to another commit" (the name written out, `whole`: any character that could mislead is written as an
  escape), and always the fixed last line "A forced update looks like any update; no file is shown.". For a
  list not read for certain the lines are replaced by "The branches and tags this push changes could not be
  read." and the fixed line. With no command (the probe) it is "No branch or tag is changed." Together with the
  `repository` row, which is as before. The linter refuses a route with `push_updates` whose card has no such
  field (`push_updates_card_missing`).
- **Both routes or neither.** The routes of one app and host with `git: push` that overlap are a set: **if any
  has `push_updates`, exactly two do, one `plain` and one `destructive_or_unreadable`**, so no push is
  without a tool (a gap, `push_updates_gap`) and none has two (`push_updates_overlap`, also a route with and a
  route without). Which tool each belongs to is the package's choice (GitLab: `plain` in "Change code",
  `destructive_or_unreadable` in "Delete or overwrite"); both are `write` tools. A person who may push but not
  delete or overwrite holds the first and not the second; a push that deletes a ref or moves a tag is then
  refused by that tool being blocked, or held if it asks. `push_updates` on a route without `git: push` is `push_updates_without_push`.
- **What it cannot see** (said on every card): a forced update has the same command as a fast-forward
  (telling them apart needs the repository's history; protected branches decide); and no file (the CI and
  CODEOWNERS warnings stay on commits and file writes over the API). A client that sends push options is read
  the same way: options follow the list and are not read. A signed push is not read at all (above).
- Fixtures (`§12`): a create, an update, a delete, a tag created (plain) and a tag moved (destructive), a
  mixed push, a push of 50 and of 51 refs, the probe, a
  signed push, a gzip body, an unknown encoding, a truncated list, a wrong media type; checked against the
  git clients the sandbox image has.

**Roles (`roles`, SEC-203).** An app may declare roles, the presets a person picks instead of ticking
tools:

```yaml
    roles:                       # 0-8
      - { id: reader, name: Reader, description: "Read issues, merge requests and code.", tools: [read_issues, read_code] }
      - { id: reviewer, name: Reviewer, description: "Reader, and comment and review.", tools: [read_issues, read_code, comment, review] }
```

`id` (`[a-z][a-z0-9_]*`, ≤ 32), `name` (≤ 40), `description` (one line, ≤ 200) and `tools` (1 to 64 tool ids
of the app, each once). A role names **tools, never routes**. A role lists every tool it covers. Roles are
**ordered from the narrowest to the widest**, and each role's `tools` include every tool of the role
before it (`role_not_nested`); so "above the organization's limit" (`max_role_id`) means later in the list,
and a `max_role_id` naming a role the active version does not have reads as the narrowest role. A tool with `default: off` is in a role only if the role lists it. Linter: `role_duplicate_id`,
`role_unknown_tool` (a tool the app does not have, or a route id), `role_misses_tool` (D-574: a tool that is
not a fallback and is in no role: the widest role lists every tool a person can decide about, so the roles
cover the whole table and "Custom" is never the only way to a tool), `role_empty`, `role_text_invalid` (control
characters, blank, over length), `roles_too_many`, `role_not_nested`. What a person gets from a role (the grant mode `role`,
`ask_changes`, the organization's limit) is `07 §Grants`; the access table and the two controls are
`14 §Access`. A version whose role gains a tool is a widening (`RoleGainsTool`, `§10`), held for a
package that is not built-in; it is recompiled into the grants that name the role when the version
activates. In the snapshot `apps[].roles`, in declaration order.

**Linter, new rules in short** (`§6`): `route_id_missing`, `route_id_duplicate` (a route id twice in the app),
`route_id_clash` (a route id equal to the id of another tool), `route_path_or_tail` (a route with both or
neither), `route_outside_tool`, `tool_description_required`, `fallback_not_last`, `fallback_path_not_family`,
`fallback_number_segments`, `fallback_route_kind`, `fallback_write_not_always`, `fallback_write_needs_raw_card`,
`fallback_read_not_off`, `fallback_needs_block_untooled`, `role_not_nested`, `fallback_shadows_route` (§6), `replaces_repeated` (an id twice in one tool's `replaces`), `replaces_current_tool` (an id of
`replaces` that is also a tool id of this version), `answer_drop_invalid`, `graphql_fields_without_graphql`, `graphql_fields_invalid`,
`push_updates_without_push`, `push_updates_gap`, `push_updates_overlap`, `push_updates_card_missing`,
`card_source_route` (`source: push_updates` on a route that is not `git: push`),
`raw_card_with_fields` (a raw card that also has `fields`, `lookups`, `link` or `summarize`),
`raw_card_on_read` (a raw card on a route of a read tool), `refuse_path_invalid`, `role_*` (above), and
`tool_approval_read` for `always` on a read tool.

#### `approvals` — approval summaries (templates per tool)
```yaml
approvals:
  close_task:
    title: Complete task
    fields:
      - { label: Task, source: path, segment: 4 }
  send_message:
    title: Send email
    fields:
      - { label: To, source: body, steps: [ { json: /raw }, { base64url: {} }, { mime_header: To } ] }
      - { label: Subject, source: body, steps: [ { json: /raw }, { base64url: {} }, { mime_header: Subject } ] }
    link: "https://mail.google.com/mail/u/0/#inbox"
    summarize: hook             # optional: try approval.summarize first, then this template, then generic
```
Sources: `path` (`segment` index, 1-based over `/`-split path), `query`
(`name`), `header` (`name`, only safe headers: not `authorization`, `cookie`,
`proxy-*`, `x-api-key`, or any header injected by a mechanism), `body`
(`steps`). Steps are core **decoders**: `json` (pointer), `form` (field name),
`graphql` (`operation_name` | `field_names`), `base64url`, `base64`,
`mime_header` (name; every header of that name, joined), `mime_text` (first text/plain part,
clamped), `ical` (property name: the values of that property of an iCalendar body's events, P5-CALDAV). (FIX-118, D-188) `json` accepts `*` as a path segment (every element of an array,
scalar leaves joined with `, `: `/message/toRecipients/*/emailAddress/address`), `json_count`
(pointer: the number of elements of that array, `0` when absent), `json_text` (pointer: every
`text`/`content` string below it, joined with spaces — Atlassian document format, Notion rich
text) and `mime_attachments` (the number of attachments of a message). (FIX-338) `variables` (pointer to a
list of `{key, value, variable_type?}`, a pipeline's variables): one line each, `"key" = "value"` with
quotes, backslashes and line breaks escaped so no value passes for another line, ` (file)` for a file
variable; no value is ever cut (its end is where something could hide): a list that does not fit the card's
room refuses the request, as a commit message does; any other member, kind or type gives nothing. (FIX-341)
`commit_actions` (pointer to a list of `{action, file_path, previous_path?, content?, encoding?,
last_commit_id?, execute_filemode?}`, a commit's file changes): one line each, the action (`create`, `update`,
`move`, `delete`, `chmod`), the quoted path (`from` the previous one), the size of the new content in lines and
bytes (decoded, with `sent as base64`), or without content `empty file (no content sent)` for a create, and for
an update that sends `content: null`, and `content unchanged` for a move, the executable bit and the expected
last commit (FIX-346: an update with no `content` member gives nothing, so the request is refused when it has
to be approved: GitLab refuses it);
**the content itself is never on the card**; a list over `CARD_COMMIT_ACTIONS_MAX` is too long, and any other
member, action, encoding or type, or base64 that does not decode, gives nothing. (FIX-341) `content_size`
(`{ content: <pointer>, encoding: <pointer> }`): the same size words for one file's content, under the same
rules. (FIX-341) A field may also take `source: method` with `say: { <METHOD>: <words> }`: the request's
method in those words (the method itself when none is listed). (FIX-342) `source: path_from` (`segment`) is
the path from that segment to its end, percent-decoded (as sent where that is not text) and, unlike `path`,
never redacted: the file a contents route names. GitHub (2.8.0) shows it `whole` as the File row of
`write_contents` on both apps, and GitLab (1.17.0, FIX-346) as that of `write_repository_file`. An upgrade from `path` to `path_from` of the same segment loses nothing.
(FIX-343) `lfs_objects` (pointer to a list
of `{oid, size}`): the number of Git LFS objects and their total size; an entry without a text `oid` and a
whole `size` of 0 or more, or a total past 64 bits, gives nothing. Further sources: `repository` (the path
up to its last segment named `<name>.git`), `tail_segment` (`tail`: the segment at the `{}` of that path
ending) and `words` (`text`: the package's own words). A field may carry `at` (a path ending, as a route's
`tail`): it is on the card, and its `whole` binds, only for a request whose path ends that way, so that one
tool that is several requests shows each one's values. (FIX-324, C-1241) `suggestion`
(`{ text: <pointer>, line?: <pointer> }`, a first step that reads the JSON body like `json`: for each
fenced `suggestion` block of the comment at `text`, "Suggests replacing lines 13-15 with: …", counting the
block's `-N+M` from the number at `line` (without `line`, "the commented line and N above it"); an empty
block says the lines are deleted; several start with their count; a comment with text a lenient reader may
take for a suggestion that the strict reader (`aurora_core::suggestion`) did not read (a fence-like line anywhere,
a raw HTML `pre` or `code` tag with an attribute: GitLab reads both) gets a notice **in front**, so the value's cut
never removes it; a comment with none gives no value; the repeat and doubt rules below apply to both pointers). **A summary of a request
that sends content to people outside the workspace (mail, calendar invitations, public issues and
pages) lists every recipient and shows a clamped preview of the content; packages use a
`summarize` hook where a template cannot.** (FIX-323 review, SEC-186) What a receiver reads
is what the card shows, or the card says it does not show it: a `query` source, and a `form`
step, read a name only when it is there exactly once in one spelling; given twice (some
receivers read the first, GitLab the last), in a spelling a receiver folds into it (another
case, white space, brackets: Rack reads `[body]` and ` body` as `body`), or split differently
when `;` also separates, none of that source's values is shown and a warning says so. A `form`
step that starts a body chain reads only a body sent as a form (`application/x-www-form-urlencoded`,
or no content type, which Rack reads as a form). No body value is shown, with a warning, for a
`multipart/` body, nor for a JSON body that is not sent as JSON and, read as a form, names a
member a JSON field of the card reads (GitLab reads `{"title":"A","x":"&title=B&"}` sent as a
form, or without a content type, as the title `B`). Link
templates may use `{request.host}`, `{path.N}`, `{query.name}`, `{field.Label}`
and must resolve to https on a host in `hosts` or `about.web_hosts`, or on the held request's own
host (FIX-224, D-467(e)). For a request to a registered instance with a base path,
`{request.host}` in a link is the host followed by the base path (`its.cern.ch/jira`), so
`https://{request.host}/browse/{path.5}` stays right under `/jira`; `{path.N}` counts from the app
path (D-231(c)).

**Cards per route, the raw card and the push list** (phase 6, P6-GITLAB2, D-572, D-573, SEC-199,
SEC-201). The key of an entry is a **route id** (for a tool without `routes`, the tool's id, which is its one
route's): a tool with several write routes has one card per route, shown under the tool's name and
with the tool's `description` as what "Always allow" covers ("Always allow: Comment — comments, discussions and
replies on issues, merge requests and commits"), because that choice now covers more than the request
shown. Everything a card must do for a write stays per route: show everything the request sends or refuse it
(`card_text_not_whole`), JSON bodies only and no query string on writes where the route says so
(`refuse_query`, `body_check`), plain digits, warnings of `file_warnings`. A write route with no entry
behaves as a write without a card does today.
```yaml
approvals:
  api_write:
    title: send a request Aurora has no description for
    raw: true                      # no other member
  git_push_create:
    title: Push code
    fields:
      - { label: Repository, source: repository }
      - { label: Branches and tags, source: push_updates }
```
- **The raw card (`raw: true`, SEC-201).** For a request no route describes (the fallback of the write
  group, "Other changes"). It shows, each **whole**: the method, the decoded path (percent-decoded once,
  every character that could mislead written out), the query string as sent (decoded pairs, in the order
  sent, a name given twice shown twice), and the body. The body is shown only when it is JSON (a `Content-Type`
  of `application/json` or `…+json`, UTF-8, not compressed, a value that repeats no name at any depth) or
  absent; a form, multipart, binary or compressed body, or one that does not parse, **refuses the request**
  (`tool_body_refused`), so uploads do not pass "Other changes". Anything that does not fit the card's room
  refuses the request too (`card_text_not_whole`, `06`), never cut. For a GraphQL route the body is the
  document and its variables. It has no other member (`raw_card_with_fields`), so the card says nothing the
  request did not carry, and the title says what it is. A raw card never offers "Always allow" (the tool is
  `approval: always`). A package that adds a named route for a request that arrives often moves it out of
  the raw card with a card of its own (a widening if the new route's tool allows more, `§10`).
- **`source: push_updates`** lists the branches and tags of a `git push`
  (`§3.4 Tools as capabilities`, *A push's update list*): one line per command, "created", "updated" or "deleted"
  and the name, and the fixed last line that says a forced update looks like any update and no file is shown.
  Each name is `whole`. The source is valid only on a route with `git: push` (`card_source_route`).

**Lookups: a card that names what the request points at** (phase 6, P6-CARD-1, D-546, D-547,
C-1242; additive in contract 1). A request that refers to a thing by id (a room, a booking, a
suggestion) shows only the id; the person approving would have to trust the agent's account of
what it means. An entry may declare **lookups**: reads the gateway makes, with the held request's
own connection, to fill card fields. The core knows no app: it runs the declared read and takes
the declared pointers.
```yaml
approvals:
  cancel_booking:
    title: Cancel a booking
    lookups:
      booking:                              # at most CARD_LOOKUPS_MAX (2) per entry
        vars:                               # values of the HELD request; each needs an anchored pattern
          id: { source: path, segment: 4, pattern: "^[0-9]{1,12}$" }
        get: "/rooms/api/bookings/{id}"     # GET, the request's own host and instance base path
        take:                               # name: JSON pointer into the 200 answer (no `*`)
          room: /room/full_name
          start: /start_dt
    fields:
      - { label: Room, source: lookup, lookup: booking, take: room }
      - { label: Starts, source: lookup, lookup: booking, take: start }
      - { label: Booking, source: path, segment: 4 }     # the id stays on its own row
    lookup_required: false                  # true: refuse the request instead of asking
```
- **`vars`** read the request with the card's own sources (`path`, `query`, `header`, `body` with
  steps) and the same doubt rules (a name given twice, a multipart body, a form read two ways:
  no value, so no read). Each has a **mandatory `pattern`**, one anchored character class with a
  length bound: `^[0-9]{1,12}$` (digits), `^[0-9a-f-]{36}$` (a uuid), `^[a-z0-9_-]{1,64}$` (a
  slug). The grammar is `^[` classes `]{min,max}$` (or `{n}`) over `a-z`, `A-Z`, `0-9`, `_` and a
  last `-`, at most 128 long; nothing else (no `.`, `/`, `%`, `?`, space, `+`, `*`, groups) is a
  pattern, so a value that matches is one plain path segment or query value and cannot add a
  segment, a `..`, a query or a host. A value that does not match is never used: that lookup is
  "not verified" and nothing is sent.
- **`get`** is a path starting with a single `/`, with `{name}` for a declared variable. The linter
  refuses a scheme, a host, `//`, a `.` or `..` segment, `%`, `\`, `#`, a space or control or
  non-ASCII character, `{` or `}` that is not a whole declared `{name}`, a declared variable `get`
  does not use, and a second `?`; a `?query` written in the template itself is allowed. A lookup never
  names a host: it is the held request's own, with the registration's base path in front
  (D-467), and it is a `GET` always.
- **`take`** names up to 8 values by JSON pointer (RFC 6901, one scalar, with the `json`
  decoder's one-reading rule: a name given twice or in another case in the answer is "could not
  be read"). Every `take` must be shown by a field and every field's `lookup`/`take` must exist
  (`lookup_unknown`, `lookup_take_unknown`, `lookup_take_unused`).
- **An entry with `summarize: hook`** cannot declare lookups (`lookup_with_hook`): the hook's card
  replaces the template's. A card with lookups declares at most 28 fields (P6-CARD-3 review: room for
  all five Warning rows a card may put first, so the card's cap of 33 never drops a row unsaid).
- **What the gateway reads is also a read tool.** At run time the read must be a `GET` that one of the
  app's **read** tools serves for this connection (its scopes cover it, `tool_scope_missing`'s rule,
  and its `refuse_query` and `body_check` accept it), so a lookup never reads what the same connection
  could not read as a tool. The lookup's path must also fall under the **same host entry** (path
  prefix) and registration as the request's: a `get` outside the entry that serves the tool is never
  sent, because a request to it would not carry this credential. The fixture runner reports both
  (`note`). A lookup variable never reads a header the request gives twice, and an answer that holds
  any form of the connection's secret is "could not be read".
- **On the card.** A verified value is shown like any card value (one line, control, bidirectional and
  format characters out, 200 characters, no markup). A lookup that could not be verified shows
  **`not verified: <reason>`** in the field, with a **Warning** row in front; the reason is one of a
  closed list: `could not be read` (no connection, a value outside its pattern, refused, not JSON,
  rate-limited), `timed out`, `the app answered with an error` (any status but 200, a redirect
  included: redirects are never followed), `the answer did not contain the value`, `the answer was too
  large` (> 64 KiB). The card **never** shows the id in place of a name that could not be read. The
  approval can still be approved (the person has been told).
- **`lookup_required: true`** refuses the request instead of asking when any lookup of the entry could
  not be verified: 403 `card_lookup_unverified`, no approval is created. The same at release.
- **At release** the lookups run again; if a looked-up field now says something else than the card the
  person approved (or verified before and does not now), the request is **not executed**: it is asked
  again with the new card, is not charged twice, and the request log says `approval_card_changed`.
  Unverified before and unverified now is the same state (the person accepted it).
- **A manifest that adds or changes a lookup widens** what the gateway reads for the package, so the
  upgrade needs an instance admin's approval, listing the path (`Widening::Lookup`, kind `lookup`).
  An older gateway rejects a snapshot that names `lookups` or `source: lookup` (unknown field), as for any
  mechanism it does not know; packages that use it declare `min_core`.
- **Parking and grants** work as for any tool (P6-CARD-4, D-551, `06 §Card lookups`): a parked approval keeps
  the card built when the request was received, and nothing is read or compared after parking. *At release*
  above is about a request held live.
- **Fixtures** (`12`, `scripts/plugins/check-builtin.sh`): a case may record the answer of each lookup
  (`lookups: { booking: { status: 200, body: '…' } }`, or `timeout: true`, `unreachable: true`) and expect
  the request each lookup makes and its outcome (`expect.lookups: { booking: { url, headers,
  headers_absent, answer: verified | "<reason>", not_sent } }`). Nothing is sent: the same plan, tool
  match, injection and answer reading as the gateway's run on the recorded answer, so a package tests its
  cards, a failing lookup and a hostile value offline.

**Tool conditions** (phase 6, FIX-380, D-600, C-1281, SEC-208; additive in contract 1). A card's lookups run
only when somebody is asked, so a package cannot use them to say "this write may only touch what the
connected account owns": a grant that allows the write without asking builds no card. An app's `conditions`
block, keyed by a **write** tool's id beside `approvals`, is read on **every** request the tool takes.

```yaml
conditions:
  edit_issue_comment:
    lookups:                                   # the lookup grammar of cards, above
      comment:
        vars:
          issue: { source: path, segment: 5, pattern: "^[A-Za-z0-9_-]{1,64}$" }
          id:    { source: path, segment: 7, pattern: "^[0-9]{1,20}$" }
        get: "/rest/api/2/issue/{issue}/comment/{id}"
        take: { author: /author/key }
      me:
        get: "/rest/api/2/myself"
        take: { key: /key }
    require:
      - { equal: [comment.author, me.key], refusal: "only comments written by the connected account can be changed" }
```

- **When.** After the tool is chosen and after `refuse`, `refuse_query` and `body_check`, **after the rules' block
  decisions and before any allow or ask**: a request whose verdict is already a block (a block rule, a custom grant
  without the tool, a read-only connection, a rate limit) is refused as it was and reads nothing, so a blocked
  agent cannot use the condition to learn whether a comment exists or who wrote it, nor spend the connection's
  reads. Before any counter is charged, hold, approval, card, parking or the credential of the request itself, under every grant
  that allows or asks (`write`, custom, `full`). A failed condition never asks anyone. It runs again when an approved request is
  released, and a *parked* approval also runs it at release (the request comes through the same steps again):
  who owns the target is a fact about the target, not something the person decided.
- **Failure.** Any lookup that cannot be verified (every reason of the card's closed list: not readable, timed
  out, not a 200, redirected, too large, value missing, a request value outside its pattern, the read not served
  by a read tool of the same app on the same host entry, the connection's per-minute limit) or any `equal` that
  differs refuses the request: 403 `tool_condition_failed`, nothing sent upstream. The body is the package's
  `refusal`, then ` (not verified: <reason>)` when a read is the cause, and nothing the app answered. The request
  log records the refusal (a row `blocked` with the code; each read is a `condition:<name>` row, as a card's
  reads are `lookup:<name>` rows, with the reason of the one that failed).
- **Comparing.** Both sides are `<lookup>.<take>`, verified scalars. They are equal only when the JSON type and the
  text are the same (`5` is not `"5"`), case included; an empty text or a missing value is never a value, so two
  absent values are never equal.
- **Grammar.** A condition's lookups are card lookups (`vars` may be empty: the `me` read above has none) with
  these differences: variables read a **path segment** only (a header, the query or a body can be read two
  ways), there is no `find` or `quoted`, `large_answer: true` reads an answer up to 2 MiB (a comment whose text is long
  holds more than 64 KiB), and the reads are not shown to anyone. Every lookup rule
  above applies unchanged: a `GET` that a read tool of the same app serves for this connection on the same host
  entry, one pattern per variable, no redirect, 64 KiB, no answer holding the connection's secret,
  `CARD_LOOKUPS_MAX` reads. A variable that does not match its pattern is never used: the request is refused
  and nothing is read or sent.
- **Linter** (`condition_*`): `condition_unknown_tool`, `condition_on_read_tool`, `condition_lookup_invalid`
  (none, more than 2, a bad name, a `find`, a variable `get` does not use), `condition_var_source`,
  `condition_var_pattern_invalid`, `condition_get_invalid`, `condition_take_invalid`, `condition_take_unused` (a
  take no `equal` uses), `condition_equal_unknown` (an `equal` naming a lookup or take that does not exist),
  `condition_require_invalid` (none, or more than 4) and `condition_refusal_invalid` (empty, over 200
  characters, or with a control character).
- **Upgrades.** A condition that is removed, or a `require` that is dropped or reads another lookup or take, widens
  access: `Widening::Condition` (kind `condition`), an instance admin's approval. A new or changed read is
  `Widening::Lookup` as for a card (kind `lookup`). A package that uses `conditions` declares `min_core` of the
  release that brings them (0.3.0), so an older core refuses the package (`min_core_too_new`) and installs
  nothing; the registry snapshot types refuse an unknown field (`deny_unknown_fields` on the snapshot, its apps,
  hosts, packages and OAuth clients) from that release on, so a gateway of that release or later rejects a
  snapshot that names a block it does not know and keeps the previous one. A gateway built before it ignored an
  unknown block of an app: such a gateway must be upgraded before a snapshot that names `conditions` reaches it.
- **Fixtures** (`12`, `scripts/plugins/check-builtin.sh`): `conditions: { comment: { status: 200, body: '…' }, me:
  { … } }` records each read's answer (as `lookups` does for a card), and `expect.conditions: passed |
  "<refusal>"` with `expect.condition_lookups` (the same keys as `expect.lookups`) says what the condition
  decided and which requests it made. A refused case reads `refused: tool_condition_failed`.

**Context hints and list lookups** (phase 6, P6-CARD-3, D-546, D-547, C-1247; additive in contract 1;
behaviour in `06 §Context hints and lists`). For a request that names a thing no read can fetch by
itself:
```yaml
approvals:
  apply:
    title: Apply a change
    hints:                                  # at most CARD_HINTS_MAX (4)
      box: { pattern: "^[0-9]{1,12}$", description: "the number of the box it is in" }
    lookups:
      item:
        get: "/api/boxes/{hint.box}/threads"     # {hint.<name>}: a declared hint's value
        find:
          each: "/*/notes/*/items/*"             # the elements searched; ends in *
          by: /id                                # compared inside an element
          wanted: { source: body, steps: [ { json: "/ids/*" } ], pattern: "^[0-9]{1,12}$" }
          require_true: [/open]                  # else "no longer open"
          pages: { param: page, size_param: per_page, size: 100 }
        take:
          file: "/*/notes/*/path"                # its * are bound by the element found
          text: "/*/notes/*/items/*/text"
        quoted: [text]                           # shown quoted or as a block, never cut
        large_answer: false                      # true: one answer read up to 2 MiB, not 64 KiB
    lookup_required: true
    fields:
      - { label: File, source: lookup, lookup: item, take: file }
      - { label: Text, source: lookup, lookup: item, take: text }
```
- **`hints`**: what a caller may state in `X-Aurora-Context` (`box=7`). Each has a `pattern` (the same
  closed grammar as a variable's) and a one-line `description` of at most 120 characters, which the
  refusal of a request without it repeats. Every hint is used by a `get` (`lookup_hint_unused`,
  `lookup_hint_invalid`).
- **`find`**: at most one lookup of an entry (`lookup_find_invalid`). `each` ends in `*`; `by` and
  `require_true` (at most 4) are pointers inside an element; `wanted` is one value of the request or,
  as a `body` source with one `json` step ending in `/*`, every element of one list; `pages` names two
  query parameters the `get` does not set, and a size of 1 to 100. A `take` of a `find` lookup goes
  through the same steps as `each` up to its last `*`, and has at least one.
- **Rows.** The fields of a `find` lookup stand together where the first is declared and repeat for each
  value looked for, labelled `<label> (<value>)`; a card with lookups has at most 28 rows, such a field
  counting four. Fixtures assert them by those labels.
- **`quoted`** values are never cut (P6-CARD-4, D-551, C-1253). One line that fits a card value stands between
  quotes with its final line break, tabs, quotes and backslashes escaped, each space of a run written `·`,
  invisible characters written `\u{…}` with `HAS HIDDEN CHARACTERS.` in front; an empty one is `"" (empty)`.
  Several lines, or more than a card value holds, is a **block**: the whole text with its line breaks and
  indentation (one final line break dropped, Windows line endings made plain and noted), invisible characters
  and a lone carriage return written `\u{…}`, and blank space that could push text out of sight written out
  (`·`, `\t`): a gap inside a line wider than 8, indentation past 80, trailing blanks. A card's blocks share
  200 lines and 16 KiB (`02`); a text that does not fit is not shown, reads `not verified: too large` and, with
  `lookup_required`, refuses the request. A card with hidden characters anywhere puts a Warning row first.
  Other looked-up values keep the ordinary card rules.
- **`heading`** (P6-CARD-4; a field with `source: lookup`) is what stands above that field's block: one line of
  at most 120 characters with `{take}` placeholders of the same lookup, e.g.
  `{file}, lines {first_line} to {last_line}` (`lookup_heading_invalid`). A gateway that does not know it
  ignores it.
- **A proposed text in a request.** What a `suggestion` decoder gives is shown the same way: a block when it has
  several lines or is long, `not verified: too large` when it does not fit.
- **`whole: true`** (phase 6, FIX-331, D-555; a field whose source is the request: `body`, `query`, `path`,
  `header`, never `lookup`: `card_whole_invalid`) is for a value the person must read all of, such as a commit
  message: a line, or a block when it has line breaks or is longer than a card value, never cut. One that does
  not fit refuses the request (`card_text_not_whole`, `06 §Card lookups`), and so, on every entry (FIX-331
  review), does a body it cannot be read from for certain: read only in part (the gateway reads 256 KiB for
  such a card), with two readings, or one no `whole` value's decoder reads; with `lookup_required`, also a body
  any value cannot be read from. (FIX-338) A one-line value that the card's text cleaning would change (a run
  of spaces, a character nobody sees) is a block too; and a JSON member read by a `whole` field's single
  `json`, `variables`, `commit_actions` or `content_size` step that is there is never left off: an empty string
  reads `"" (empty)` (a content, its size of nothing), an empty list `(empty list)`, and a list with an entry
  that cannot be shown, or a member of the wrong kind, refuses the request. `null` counts as absent. A gateway that does not know `whole` ignores it.
  (phase 6, P6-GITLAB2, D-572, D-573) **An object or an array** as the value of a `whole` field (GitHub's
  mutation cards show `variables` whole) is shown as **compact JSON text**: the members in the order
  received, strings escaped, no added space; it counts against the card's budget like any text and, when it
  does not fit, refuses the request (`card_text_not_whole`). (FIX-372) A `whole` field whose `json` pointer is
  empty shows the whole body as compact JSON, whatever its kind: `null` as `null`, a string quoted (so `"42"`
  is not `42`), numbers and booleans as JSON.
  GitLab (1.10.0) sets it on the commit message of `apply_suggestion`, `apply_suggestions`, `create_commit` and
  `write_repository_file` (each way it can be sent) and on the merge and squash commit messages of
  `merge_merge_request`; (1.12.0) on every member of the issue, merge request, comment, reply, commit comment
  and pipeline writes and on the comment of `create_merge_request_discussion`, wherever it is sent; (1.14.0,
  FIX-341, when those refuse the query and forms too) on every member of the commit, file-write and branch
  writes;
  GitHub (2.6.0) on the message of `write_contents` and the commit title and message of `merge_pull`.
- **Linter and diff.** A lookup whose declaration differs in any of these, or that uses a hint whose
  pattern changed, is a widening (`Widening::Lookup`); a hint's description is not. An older gateway
  refuses a snapshot with `hints`, `find`, `quoted` or `large_answer` (unknown field).
- **Operations files** (`24 §3.5`) may declare the header parameter `X-Aurora-Context` on an operation
  whose `tool` has an approval with hints, and no other `x-aurora-*` header.
- **Fixtures**: the case's `request.headers` carry the context header; a `find` lookup's mock is
  `{ body: … }` (page 1, later pages empty) or `{ pages: [ { body: … }, … ] }`; a case whose
  `lookup_required` card cannot be verified is refused (`expect.refused: card_lookup_unverified`,
  `expect.lookups` still checked).
- **`file_warnings`** (phase 6, FIX-342; an entry's own key) makes a card point out a change to a file
  that runs CI or says who reviews. It only tells: nothing is refused.
  ```yaml
  file_warnings:
    files: [ { json: /actions/*/file_path }, { json: /actions/*/previous_path } ]
    marked:
      - kind: ci
        say: "Changes CI configuration: this can run code with the project's CI secrets."
        paths: [".gitlab-ci.yml", ".gitlab/**"]
      - kind: review
        say: "Changes who must review."
        paths: ["CODEOWNERS", "docs/CODEOWNERS", ".gitlab/CODEOWNERS"]
  ```
  `files` says where the request names the files it writes, and every one found counts (a move's old and new
  path): `json` (a body pointer, `*` for every element), `segment` and `segments_from` (one path segment, or
  the path from it to the end, percent-decoded) and `looked_up` (`{ lookup, take }`: what the app answered).
  Each name is read without empty and `.` segments, `..` taking back the one before it, and compared
  case-sensitively with `paths`: a file, or `folder/**` for everything below a folder. Each marked file gets
  a Warning row, `<say> File: "<name>"` (quotes, line breaks and invisible characters written out), before
  every other row, kinds in the declared order; when the card has no row left for each, one per kind:
  `<say> <n> files, the first is "<name>"`. A list is written once per app (a YAML anchor serves several
  entries). The linter (`card_file_warning_invalid`) wants a place that can be read, a distinct `kind`, a
  one-line `say` of at most 120 characters, usable paths, and a row left for each kind beside the declared rows
  and the card's four other warnings. A gateway that does not know the key refuses the snapshot. GitLab
  (1.16.0) sets it on `create_commit`, `write_repository_file` (which reaches only files at the repository's
  root: an encoded `/` is refused), `apply_suggestion` and `apply_suggestions` (the file the card looked up);
  the CI list is the default `.gitlab-ci.yml` and `.gitlab/**`: a project's own CI configuration path is not
  read, since a card lookup needs every value it takes and a project with the default path has none. GitHub
  (2.8.0) sets it on `write_contents` of both apps, for `.github/workflows/**`, `.github/actions/**` and
  `CODEOWNERS` at the root, in `docs/` and in `.github/`. **Not covered:** `git_push` (its card cannot see
  the files), merging a merge or pull request, and GitHub's GraphQL mutations, which can commit files.

#### `agent` (what the agent is told / gets in its environment)
```yaml
agent:
  instructions: |               # ≤ AGENT_SNIPPET_MAX; plugin-attributed block in the agent's instructions
    Use the Todoist REST API v2. Task ids are strings.
  env: [ { name: TODOIST_API_BASE, value: "https://api.todoist.com/rest/v2" } ]  # non-secret only
  stubs:
    - { path: ".config/gcloud/application_default_credentials.json", mode: "0600",
        content: '{"type":"authorized_user","client_id":"aurora-managed","client_secret":"aurora-managed","refresh_token":"aurora-managed"}' }
  default_blocklist: [ "registry.npmjs.org" ]   # blocked when a connection of this app exists in scope
```
`env` names match `[A-Z][A-Z0-9_]*` and may not be one of the reserved names
(`PATH`, `HOME`, `USER`, `SHELL`, `TZ`, `LANG`, anything starting with `AURORA_`,
proxy and CA variables, LLM client variables). Stub paths are relative to the
home and confined to it.

(phase 5, P5-GUIDE-1, D-171, SEC-117; P5-APPSKILL-1, D-453) **What an app gives agents.** `agent` has
two optional keys beyond `instructions`, additive in contract 1 (`24 §3` is normative):
```yaml
agent:
  summary: "Tasks, projects and comments over REST v2."     # one line, ≤ AGENT_SUMMARY_MAX
  instructions: |                                           # unchanged; the essentials
    Task ids are strings. Send JSON bodies.
  operations: operations.json                               # (P5-GUIDE-6, D-296) machine-readable operations
```
`summary` says what the app is for and is the one line of plugin text an agent always sees;
`instructions` keeps its limit and becomes the **essentials** (what must be known before the
first request); `operations` (D-296) names the operations file (`24 §3.5`). The **skills** are
the `skills/<app_id>/<name>/` folders of the archive, not listed in the manifest; the old
`guide:` list is still parsed and **ignored** (`agent_guide_ignored`). The core projects the
skills into the harness skills directory of each hosted agent that holds a grant on a connection
of the app, at the lowest tier (P5-APPSKILL-2), and writes `app.md` (accounts, access, the
skills, essentials), `tools.md` and `api.json` into `.aurora/apps/<app_id>/` (`24 §5`, `12 §Home
projection`). The instruction file names the folder and never carries the notes themselves
(D-295, `10 §Agent instructions`). A package without the keys is untouched; a core that does not
know them rejects the package (packages declare `min_core`). A tool's optional `description` is
printed in `tools.md`.

#### `grants` (phase 4, P4-GRANTS, D-123, SEC-67)
```yaml
grants:
  custom_only: true      # default false: `full` grants are not offered and are refused for this app
  block_untooled: true   # default false: a request that matches no catalogue tool is blocked under every grant
  # block_untooled: writes   # (FIX-382, C-1283) only an untooled request that is not GET, HEAD or OPTIONS is blocked
```
Optional, per app; **absent = both `false` = today's behaviour**, so no existing package
must change. For apps whose credential is far broader than their catalogue (Indico's
`full:everything` token), the author can say "only what the catalogue names":

- `custom_only` — `full` mode is not available for this app's connections: the API
  refuses it (422 `full_grant_forbidden`), the dashboard does not offer it, and the
  evaluator never lets a target without `tools` allow a connection of this app
  (`07 §Grants and their compilation`). Custom grants (allow / ask / block per tool;
  new tools arrive blocked; unmatched requests blocked) are the only way to use the
  app. Requires at least one tool in the catalogue (linter error `custom_only_without_tools`).
  **`custom_only: true` implies `block_untooled`** (FIX-085): the tools "are the only way to
  use the app", so a request that matches none is blocked before any rule, a hand-written
  `network` allow for the host included. A manifest that sets `custom_only` with `block_untooled`
  false or absent is refused (`custom_only_needs_block_untooled`); the evaluator applies the
  implication itself, so a snapshot built before the rule is just as strict.
- `block_untooled` — whatever grants exist, a request on which the app's connection
  would be the winning credential but **no catalogue tool matches** (`tool = None`) is
  blocked (403 `blocked_by_policy`, `details.reason = "app_untooled_blocked"`), and
  no hand-written rule can allow it. With `custom_only` it is implied; the flag matters
  for packages that keep `full` available but want it to cover
  *catalogued* tools only (a `full` grant then means "every tool the catalogue names,
  including future ones", never "anything the token can do").
  (FIX-382, D-602, C-1283) **`block_untooled: writes`** is the middle value (`false` | `writes` | `true`; the
  booleans stay booleans): an untooled request whose **method is not `GET`, `HEAD` or `OPTIONS`** is blocked
  under every grant, before any rule, with the same `app_untooled_blocked`; an untooled **read** keeps the rule
  of `false` (a `full` grant allows it; a custom grant does not). The method is the request line's, never a
  header (the gateway refuses `X-HTTP-Method-Override` and `_method` on every request). A manifest that
  sets `writes` is not taken by a core older than 0.3.1: the gateway refuses the new snapshot (the string does not load) and keeps serving its previous one, so the change reaches it only when it is upgraded, and
  `writes` does not satisfy `fallback_needs_block_untooled` or `custom_only_needs_block_untooled`, which keep
  requiring `true`. Another value is refused by the linter naming `grants.block_untooled`. An upgrade that
  goes from `true` to `writes`, or `writes` to `false`, is the `untooled` widening of §9. Built-in `atlassian` sets
  it on `jira` and `jira-dc` (1.15.0): under any grant a Jira agent changes Jira only through the listed
  tools; another account's comment on Cloud, an assignee, a watcher, a link or a board is refused, and a read
  under `full` stays. Built-in `gitlab` sets it (1.14.0,
  FIX-341), so no path, a `.json` suffix included, skips a write's card, and so do `github` and
  `github-ghes` (2.9.0, D-565): what no tool names, GitHub's web pages, dumb-HTTP git and `HEAD`
  requests included, is refused under every grant. Built-in `microsoft-365` sets it
  (1.8.0, D-504, SEC-168): a draft and its send, reply, reply all, forward and event changes or
  cancellations match no tool and are blocked, so mail and invitations leave only through
  `send_mail` and the event tools, which ask first (`§A package's default of Ask`, `07`).
  (phase 6, P6-GITLAB2, D-572, D-573) An app with **fallback tools** keeps `block_untooled`: what no route and
  no fallback takes (web pages, other hosts of the app, a request on an API host that a refused path or a
  near miss ended) is still refused, and the request the fallbacks take is never untooled any more (it is
  "Other reads", off unless named, or "Other changes", always asked about). A fallback is not a way round the
  flag; it is a tool that has a card.
- **The one credentialed request outside the tools** is the skill-library fetch (D-148,
  `§3.4 library`): the gateway's own request for a package's declared `library` templates,
  bounded by those approved templates (exact host, path and method); policy and grants do not
  apply to it, and neither flag changes it. Nothing else a connection's credential signs is
  exempt from `custom_only`.

Both are properties of the manifest the instance admin approves (shown in the
permissions review, `§10`), not of a grant, so a user cannot switch them off.
They sit in contract 1 as an additive key: a core that does not know `grants` rejects the
package (unknown key; packages that use it declare `min_core` of the release that
introduces it), which fails closed. The linter also rejects unknown keys inside `grants` and
non-boolean values. Both flags are copied into the snapshot's `apps[].grants` (`§9`).

#### Git tools and paths that end like git (FIX-341)

A `git` tool is recognised by how a path ends, which a name in a REST path can copy
(`…/repository/files/git-upload-pack`). So a request whose path ends like a git operation and that both a
git tool of that operation and another tool of the app cover (host, path, method) **selects no tool**: it
is neither. Such a request is not an ordinary untooled one: it is **blocked before any rule, under every
grant and whatever credential wins** (the app's connection, a generic secret or none; reason
`app_untooled_blocked`, and the refusal and the simulator's trace name the ambiguity), whether or not the app
sets `grants.block_untooled`, so no rule, ask default or body check of either tool is stepped around. A tool may
also take `except_path`, a path pattern inside `path` that it never matches (the git tools of GitLab and
GitHub Enterprise: `/api/**`).

(FIX-346) A tool may take `number_segments`, the `*` segments of its `path` that match only an unsigned
decimal number (ASCII digits, nothing else), counted from 1 as a card's `segment`, in ascending order
(`path: "/api/v4/projects/*/issues/*", number_segments: [6]`; a diff or message writes such a segment `{n}`).
It is for a server that drops a suffix from a number: GitLab reads `issues/1.json`, `issues/1.txt` and
`issues/1%2Ejson` as issue 1, so on GitLab the address of a tool with a number takes digits only and anything
else matches no tool. An address a tool would take but for that (right host, method and path, something other
than digits where digits are wanted) is refused like one two tools could be: before any rule, whatever
credential wins (`app_untooled_blocked`), so a rule that names the tool is not stepped around. A number is `0`
or digits with no leading zero: a server reads `007` as 7, which is not what the address shows.

GitHub reads a number by its leading digits (checked on api.github.com: `pulls/1abc`, `pulls/1.diff`,
`issues/1.json`, `pulls/1%2Ejson` and `issues/001` all answer for number 1), and drops nothing after a literal
last segment (`pulls/6/merge.json`, `pulls/1/files.json`, `issues.json`, `…/info/lfs/objects/batch.json` are
not found), so the `github` apps do not set `refuse_format_suffix`. From 2.9.0 their writes whose path holds a
number take `number_segments`; their reads do not (a suffixed number selects the same read tool, so no rule
that names it is stepped around).

(FIX-380) `grants.refuse_matrix_params: true` says the app's server reads a `;` parameter on a path segment as part of the address
(Jira Data Center serves `…/issue;x=1/K` and `…/comment;x=1/10` as `…/issue/K` and `…/comment/10`, and `…/K/;x=1` as `…/K`): every request with a
method other than `GET`, `HEAD` or `OPTIONS` whose path has a `;` (or `%3B`) in any segment, a segment of only `;…` included, is refused
(`app_path_refused`, 403 `blocked_by_policy`) under every grant and whatever credential wins; a read is not. Absent = no change to the
package's snapshot hash; a gateway that does not know the key refuses the snapshot; an upgrade that drops it is reported (`refusal`).
Jira Data Center (Atlassian 1.14.0) sets it, with a `refuse.paths` entry for `PUT`, `POST` and `DELETE` on `/rest/api/latest/**`.

(FIX-346) `grants.refuse_format_suffix: true` says the app's server drops a format suffix from the end of an
address (`…/merge.json` merges as `…/merge` does). A request that selects no tool, but would with a suffix of
its last segment taken off (any `.…`, the dot also as `%2E`), is refused the same way, whatever credential wins.
An address a tool takes as it is (a branch or file name with a dot) is that tool's. GitLab (1.17.0) sets it:
its API takes `.json` after a route (some routes, the repository's among them, any extension), and its Rails
routes (Git LFS) any extension. Absent = no change to the package's snapshot hash; a gateway that does not know
the key refuses the snapshot; an upgrade that drops it is reported (`refusal`). The linter
(`tool_path_invalid`) refuses a position that is no `*` segment. It is a field of an app, not path syntax: the
patterns people write in rules are as before.

(FIX-359, D-581) The four Atlassian apps set it from 1.9.0 (not `block_untooled`). Jira Data Center 10.3.28 drops
`.json` from the end of an address: `POST …/issue.json` creates an issue, `…/comment.json` comments, `PUT
…/issue/KEY.json` edits and `GET …/myself.json` reads; `.xml` answers 406, `%2Ejson` is a 404, and a suffix on a
segment that is not the last is a 404. Confluence and both Cloud apps run on the same REST framework, so they could
not be tested here and set it on that ground; on a server that keeps the suffix a suffixed address is a 404, so
refusing it loses nothing. Three limits: (1) a Jira issue key cannot hold a dot, so `…/issue/KEY.json` is taken by
the issue tool as it is: Jira acts on KEY while the card shows `KEY.json`; rules name tools, so block and ask rules
still apply to it. (2) The Confluence writes whose segment is a page or content id (`update_content`, `update_page`)
take `number_segments`, so `…/content/123.json` is refused instead of showing Page "123.json" with no current title.
The upgrade check reports these two narrowed writes as `tool_escape` (Confluence `update_page`, Confluence Data
Center `update_content`), because it counts a tool that stops matching a request on an app without `block_untooled`
as one that lets it go; here the gateway refuses every id that is not plain digits whoever wins (tests: `abc`,
`123x`, `0123`, `123.json` under a whole connection grant, a generic secret and no credential), so nothing is let
through and the two lines are expected on the upgrade review.
(3) A suffixed address that one tool takes as it is while another would take it without the suffix (Confluence
`content/search.json` selecting `get_content`, Jira Cloud `project/search.json` selecting `get_project`) is not
checked; both are reads. A key or a name with a dot that a tool takes as it is (a project or space key) stays that
tool's.

#### `library` (phase 4, P4-GSL, D-148, D-149, SEC-84; **ignored since P5-SKLIB-1, D-448**)

> **Ignored.** A skill library is no longer served through an app: it is an https git URL that the API
> reads itself (`10 §Git skill library`, C-1122..C-1125), so no app, connection or credential is involved
> and the gateway route this block fed (`06 §Library fetch`) is gone. The key stays in contract 1 (an
> existing third-party package that carries it still installs; contract changes are additive), it is still
> parsed and linted as below, and **nothing uses it**; the linter adds the warning `library_ignored`
> (`aurora plugin validate` prints it, `check-builtin.sh` fails a built-in package on it). The built-in
> `github` (2.4.2) and `gitlab` (1.4.3) packages dropped their blocks. The text below describes what the
> block still accepts, for packages that carry it.

```yaml
library:                                  # optional, per app: "this app is a git host that can serve a skill library"
  repo_pattern: "^[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}$"   # what an admin may type as the repository
  request_host: api.github.com            # exactly one host of the app's `hosts[]` (an `{instance}` host for instance-bound apps)
  resolve_ref:                            # ref (branch, tag or sha; empty = the default) → commit sha
    path: "/repos/{repo}/commits/{ref}"
    default_path: "/repos/{repo}"         # used when no ref is set: the default branch is read from the response
    sha: "$.sha"
    default_branch: "$.default_branch"
  list_tree:                              # the files of one commit
    path: "/repos/{repo}/git/trees/{sha}?recursive=1"
    entries: "$.tree[*]"
    fields: { path: "$.path", type: "$.type", mode: "$.mode", blob: "$.sha", size: "$.size" }
    file_type: blob
    truncated: "$.truncated"
    paginate: none                        # none | link_header | page_param (+ max_pages)
  get_blob:                               # one file by blob id
    path: "/repos/{repo}/git/blobs/{blob}"
    content: "$.content"
    encoding: "$.encoding"                # base64 | raw (a `raw` endpoint returns the bytes themselves)
  required_access: read                   # the only accepted value (anything else is refused by the linter); the connection should be read-only
```
Optional, per app; **absent = the app cannot serve a library** (no existing package changes). The
block is **data, not code**: three GET request templates, a ref grammar and JSON-path extractors
(the `json` decoder of `§4`, no hooks, no new mechanism), so the core stays integration-neutral
(SEC-33; the built-in GitHub and GitLab packages were the only users, **GitLab** with the
repository tree endpoint paginated by `link_header` and the blob endpoint `encoding: raw`, a
project path URL-encoded by the template function `{repo|urlencode}`). Rules (the linter enforces
them; ids in the errors are `library_*`):

- `request_host` is **exactly** one of the app's exact `hosts[]` entries (no wildcard, no
  `rewrite_host`; for an instance-bound app the `{instance}` host, `§Instance-bound hosts`), over
  https, and the host rule that covers the request path must have an `inject` stage
  (`library_no_credential`). Every `path` starts with `/` and may contain only the placeholders `{repo}`,
  `{repo|urlencode}`, `{ref}`, `{ref|urlencode}` (D-154), `{sha}`, `{blob}` and a literal query
  (`page` is never templated: the core adds it for paginated trees); each step must use its own
  placeholders (`resolve_ref`: repo and ref, `list_tree`: repo and sha, `get_blob`: repo and blob);
  `{repo}` is substituted only after it matched `repo_pattern` (and the hard grammar: no empty, `.` or
  `..` segment); an optional per-step `method` may only be `GET` (`library_method`); `{ref}` only after matching the ref grammar `[A-Za-z0-9._/-]{1,200}`
  with no `..`, no leading `-`, no `//`; `{sha}` and `{blob}` only after matching `[0-9a-f]{40,64}`.
  Nothing else (no free-form path or query) can reach the request line.
- Only `GET`. No request body, no header templates, no redirects followed. The response must be JSON
  (or raw bytes for `encoding: raw`), at most the size limits of `02 §Limits` (`LIBRARY_FILE_MAX`,
  `LIBRARY_TREE_MAX`); every JSON path is validated at load (anchored, no recursive descent, no
  filters, ≤ 3 segments of wildcards).
- **Credentials are never named or read by the block**: the request is made by the gateway with the
  host entry's ordinary inject stage (`§3.4 hosts`), so the credential, its refresh and the host
  guard are exactly those of an agent's request to the same host (`06 §Library fetch`).
- It is part of the manifest the instance admin approves: the permissions review shows
  "Can serve a skill library: reads repository files from `<request_host>`" and a package update
  that **adds or changes** `library` needs the same re-approval as a widened host claim (`§10`). It
  sits in contract 1 as an additive key; a core that does not know it rejects the package, which
  fails closed, and the linter rejects unknown keys inside `library` and non-conforming values. The
  block is copied into the snapshot's `apps[].library` (`§9`).

#### `database` (phase 2)
```yaml
database: { engine: postgres }
```
Marks a database app reached through the gateway database lane (`21`); its
credentials must include `host`, `port`, `dbname`, `user`, `password`,
optional `sslmode`, `ca_pem` (and, in connection metadata, the audited opt-out `tls_verification = off` of server certificate verification under `require`, `06 §Database lane`). Its tools match the synthetic host `*.db.aurora.internal` (path
`/read`, `/write`, `/ddl`, `/admin`, method `POST`); the linter accepts that host without a
`hosts[]` entry (P2-DBL-2, C-233). Fixtures send a SQL body to `https://<uuid>.db.aurora.internal/`
and expect a `class` and `tool` (`plugins/builtin/postgresql/tests`).

#### `ldap` (phase 5, D-251)
```yaml
ldap:
  server: xldap.cern.ch            # exact public DNS name (no IP literal, wildcard, port, *.internal)
  port: 636                        # LDAPS; default 636
  base_dn: "DC=cern,DC=ch"         # every search is confined to this subtree
  attributes: [uid, mail, displayName]   # 1..64 plain names; the only attributes a request may name
  max_entries: 50                  # 1..500, default 50
hosts:
  - match: { host: <app id>.ldap.aurora.internal }
    inject: []
```
Marks an app reached through the gateway LDAP lane (`06 §LDAP lane`): anonymous, read-only
searches over LDAPS. Linter rules: the server is a plain public DNS name whose last label is not
numeric and that does not end `.internal`/`.local`/`.localhost` (`ldap_server_invalid`); port
1..65535 (`ldap_port_invalid`); `base_dn` 1..256 characters without control characters
(`ldap_base_dn_invalid`); `attributes` 1..64 names of letters, digits and `-` starting with a
letter — no `*`, `+`, options or binary markers (`ldap_attributes_invalid`); `max_entries` 1..500
(`ldap_max_entries_invalid`); no `database` section beside it (`ldap_database_exclusive`); **no
declared credentials** (`ldap_credentials_declared`); exactly one `hosts[]` entry, for
`<app id>.ldap.aurora.internal` (`ldap_host_missing`, `ldap_host_foreign`) with an empty `inject`
(`ldap_host_inject`) — the one host under `*.aurora.internal` a package may claim; tools are
ordinary tools on that host (`POST /search`). The `connect` flow is `kind: fields` with
`fields: []` (nothing to enter). The block is copied into the snapshot's `apps[].ldap` (`§9`) and
is part of what an admin approves: **adding or changing it widens permissions** unless it is the
same server, port and base with a subset of the attributes and no larger `max_entries`
(`Widening::Directory`, `§10`). Fixtures send `POST https://<app id>.ldap.aurora.internal/search`
and expect a `tool` (the reference package `cern-phonebook` lives in `github.com/alexiri/aurora-addons-cern`, `plugins/cern-phonebook/tests`).

**`secret_link`** (phase 5, P5-ICS, D-273, C-843, SEC-107). An app whose person-entered URL is both
the credential and the destination (`06 §Secret-link lane`):

```yaml
secret_link:
  credential: url                  # a declared, required `secret: true` credential
  expect_prefix: "BEGIN:VCALENDAR" # optional (≤ 64): what the link's answer must start with at connect
```
The app has no `hosts[]` entry (and no `database`, `ldap`, `instances` or `token`), and its tools are
`GET` (only) on `*.link.aurora.internal`, path `/`, in the read group. Linter codes:
`secret_link_credential` (not a declared, required secret), `secret_link_hosts`, `secret_link_tool`,
`secret_link_prefix`, `secret_link_exclusive`, `secret_link_host_reserved` (no `hosts[]` entry may
claim the suffix); `tool_host_uncovered` for the host without the section. The connect flow is
`kind: fields` with a `name` (stored as metadata; it becomes the label) and the secret URL. Connect
validates and fetches the URL once (`C-843`) and stores its host as metadata `host`. Connect applies
the destination guard only; the gateway applies the org's and workspace's egress policy on every read,
to the real host of every hop (SEC-107). Fixtures send
`GET https://<uuid>.link.aurora.internal/` (any path) and expect the tool; any other method is
`refused: method_not_allowed` (`aurora-gateway check-snapshot`). The section is copied into the
snapshot's `apps[].secret_link` (absent for other apps, so existing snapshot hashes do not change).
The reference package is `ics-calendar` (`plugins/builtin/ics-calendar`).

**`secret_link` in `send` mode** (phase 5, P5-WEBHOOK-1, D-320, C-909, SEC-127): an *outgoing
webhook*. The URL is still the credential and the destination, but the gateway **posts** a body the
person's template renders from the agent's slot values instead of reading the URL:

```yaml
secret_link:
  credential: url                  # the only declared credential
  mode: send                       # fetch (default) | send
  presets: [slack.json, discord.json]   # send only: archive files presets/<file>.json
```
In `send` mode the app has exactly one tool: in the **write** group, methods `POST` and/or `PUT`,
on `*.link.aurora.internal`, path `/`. `expect_prefix` is refused (nothing is read at connect), and
`presets` is refused in `fetch` mode. The core adds the connection's secret values and signing secret
to the sealed credential JSON (`credential_keys` lists them by name). Linter codes:
`secret_link_mode` (another credential declared beside the URL), `secret_link_send_tool` (not exactly
one write tool of that shape), `secret_link_send_expect_prefix`, `secret_link_presets_mode`, and
`webhook_preset_invalid`: a preset name that is not `<a-z0-9->.json` or is repeated, more than 20
presets, a listed file missing from the archive, a file under `presets/` that no send-mode app lists,
or a preset that is not JSON of the shape below or whose `config` fails `aurora_webhook::validate`
(the one implementation of C-909's rules, used by the API, the gateway and `aurora-agent`; it checks
names, limits, JSON validity of the template with its placeholders, slot types against the content
type, optional slots at the root, the schema subset, headers and sizes, without any secret value).

A preset is the JSON file `{ id, name, suggest_for_hosts?: [host], secret_value_names: [string],
config: WebhookConfig }` (`presets/<file>.json`, ≤ 64 KiB; `id` unique in the app). It holds no secret
value: the names say which ones the person must enter. A receiver's documentation URL belongs in the
package's setup guide, since the shape allows no comment field. Fixtures send
`POST https://<uuid>.link.aurora.internal/` with the slot values as a JSON body and expect the tool;
any other method is `refused: method_not_allowed`. The reference package is `webhook`
(`plugins/builtin/webhook`: nine presets for Slack, Mattermost, Google Chat, Discord, Teams
Workflows, ntfy, Home Assistant, a generic JSON body and IFTTT). Its `send` tool defaults to **Ask**
(D-320(d)); the manifest has no per-tool default yet, which P5-WEBHOOK-2 adds with the `slots`
approval decoder.

**`own_server`** (phase 5, P5-CALDAV, D-275, C-845, SEC-109). An app whose **connection**, not the
package, names the server (a person's own CalDAV server):

```yaml
own_server:
  url_field: url          # declared metadata field: the discovered calendar home
  hosts_field: hosts      # declared metadata field: the exact host:port origins discovery used (≤ 4)
  inject: [ { basic: { user: "{credentials.username}", password: "{credentials.password}" } } ]
```
The app has no `hosts[]` entry (and no `instances`, `database`, `ldap`, `secret_link` or `token`),
its tools use the host `"{connection}"` (any origin the connection pinned) with `path: "/**"`, and
`inject` stages are `basic`, `bearer` or `header` only (no `rewrite_host`, no `tenant`). Linter
codes: `own_server_exclusive`, `own_server_field`, `own_server_inject`, `own_server_tool`,
`connection_placeholder_misuse` (`{connection}` without the section). WebDAV methods (`PROPFIND`,
`REPORT`, `MKCALENDAR`, `PROPPATCH`, `MOVE`, `COPY`, `OPTIONS`) are ordinary tool methods;
`check-builtin.sh` exempts an `own_server` app's read tools from the GET-only rule (as for databases)
and requires the host `{connection}`. Connect (`kind: fields`, `username` and `password` credentials,
`url` metadata) runs discovery (`/.well-known/caldav` ≤ 3 redirects → `current-user-principal` →
`calendar-home-set`) through the destination guard, refuses a claimed host with `server_host_claimed`
before sending anything and stores `url` and `hosts` (`06 §Person-pinned servers`). The section is
copied into the snapshot's `apps[].own_server`, and the snapshot gains `own_server_hosts` (one
synthetic `{connection}` host entry per such app, carrying the `inject` stages; it never takes part in
host lookup); both are absent when no app has the section, so existing snapshot hashes do not change.
Fixtures give the connection's `metadata.hosts` and send the request to a pinned origin. The reference
package is `caldav` (`plugins/builtin/caldav`).

**`send_scheduling_message` asks first by default** (P5-TOOLASK, D-397, C-1042, C-1043): the tool
carries `approval: ask`, so posting to the server's scheduling outbox (it emails the attendees) is
held for a person's approval at every level, **including Act**; only a custom grant that lists the
tool in `allow_tools` (Allowed in the actions table) or an organization/workspace rule that names it
lets the agent send without asking, and any block still wins (`07 §A package's default of Ask`).

**`slots` summary** (phase 5, P5-WEBHOOK-2, C-910): the approval of a send to an outgoing webhook is built
by the gateway from the **checked slot values** (`aurora_summary::slots::summary`), not by a manifest
template: title `Send to <connection name>`, fields `Host`, `Method` and each given slot as `name: value`
(each clamped to 500 characters with the full length shown; a `json` value pretty-printed; slots past the
field limit go to `text`). It shows no fixed template part, header, secret value or URL. The manifest's
`approvals.send` (a title only) exists because the package check requires a template for every write tool;
the gateway's summary replaces it.

**`ical` decoder** (an approval summary step, `§5`): `{ ical: SUMMARY }` yields every value of that
property of the `VEVENT`s in an iCalendar body, joined with `, `. A `DTSTART`/`DTEND`/`DUE` carries its
`TZID` (or `UTC` for a `Z` time) and an `ATTENDEE`/`ORGANIZER` its common name before the address, so an
approval for a `PUT` shows title, time, repeat (`RRULE`), location and **every attendee**: a server
with automatic scheduling emails them as soon as the event is saved.

## 4. Template substitution

Template strings may contain `{namespace.name}` tokens only:

| Namespace | Source | Allowed in |
|-----------|--------|------------|
| `credentials.*` | declared credential fields | inject, finalize, probe auth (via hosts), token |
| `metadata.*` | declared metadata fields | inject, finalize, rewrite_host, links |
| `connection.tenant_host` | stored tenant host | tenant, rewrite_host, token_url template |
| `context.*` | permitted context variables | inject, transform, hooks |
| `fields.*` | form fields | `fields` connect only |
| `request.host`, `path.N`, `query.x`, `field.Label` | the held request / summary | approval links only |

Escaping is by destination: header values reject CR/LF/NUL (substitution that
would introduce them fails the request with `credential_unavailable`); query
values are percent-encoded; path values percent-encoded per segment; hostnames
must remain valid DNS names under the declared zone; JSON contexts are
JSON-escaped. An undefined variable is a validation error at load; an empty
optional value at runtime substitutes the empty string, except in `basic`
user/password and `bearer` where it aborts injection (`credential_unavailable`).

## 5. Mechanisms (core, gateway-implemented)

Adding a mechanism is a core change, versioned with the contract.

| Mechanism | Stage | Parameters | Effect |
|-----------|-------|------------|--------|
| `bearer` | inject | template | `Authorization: Bearer <v>` |
| `basic` | inject | `user`, `password` templates | `Authorization: Basic …` |
| `header` | inject | `name`, `value` template | set header (overwrites agent value) |
| `query` | inject | `name`, `value` template | set/replace query parameter |
| `remove_header` | inject | `name` | remove an agent-supplied header |
| `path_template` | inject | `prefix`, `value` template | replace the remainder of the first segment starting with prefix |
| `path_regex` | inject | `pattern`, `replacement` template | anchored regex rewrite of the path |
| `rewrite_host` | route | template constrained to `zone` | upstream host (and TLS SNI) replaced |
| `tenant` | guard | `field`, `zone` | request host must equal stored host, else 421 `host_mismatch` |
| `aws_sigv4` | finalize | `region`, `service`, `access_key`, `secret_key`, `session_token?` templates | SigV4-sign the final request (payload hash `UNSIGNED-PAYLOAD` for streamed bodies unless the service requires it, in which case the body is buffered up to 8 MiB) |
| `git_commit_trailer` | transform | `trailer` template | on GitHub-style "create commit" JSON bodies (`message` field), append the trailer if absent; body buffered ≤1 MiB, else skipped |
| `oauth_token_endpoint` | intercept | `path`, `method` | answer SDK refresh calls locally with the current access token (JSON `{access_token, token_type: "Bearer", expires_in}`) |
| `registry_token_challenge` | passthrough | — | do not convert upstream 401 `WWW-Authenticate: Bearer realm=…` challenges into guidance; let anonymous registry token flows proceed |

Decoders for summaries: `json`, `form`, `graphql`, `base64url`, `base64`,
`mime_header`, `mime_text`.

(phase 6, P6-GITLAB2, D-572, D-573) Classifiers and card sources added to the core with tools as
capabilities, all keyed from a route and none an extension point: `graphql_fields` (a GraphQL document is
a named route only when read for certain as one mapped field), `push_updates` (a `git push`'s update
list: `plain` or `destructive_or_unreadable`) with the card source `push_updates`, and the raw card.
They belong to principle 1 as it asks: GitLab and GitHub both need them, and they run on the request
path. Limits: `PUSH_UPDATES_PREFIX_MAX`, `CARD_PUSH_REFS_MAX` (`02`).

## 6. Validation (the linter)

`aurora-registry::validate` runs in the API at ingest, in `aurora plugin
validate`, and in CI. A package is **rejected** (status `invalid`, reason shown)
if any of:

- signature missing/invalid/untrusted (unless dev override), publisher mismatch;
- archive rules violated; sizes exceeded; icon not PNG; guide contains raw HTML;
  (phase 5, P5-UX-13, D-334, C-940/C-941) guide contains a `{{aurora.…}}` placeholder outside the
  set `callback_url`, `external_id`, `app_setup`, `page:oauth_clients`, `page:self_hosted`,
  `page:packages` (`guide_unknown_placeholder`); the guide route fills them
  for the viewer. (Builtin packages only, `check-builtin.sh`: no literal `<your Aurora URL>`,
  `<external_url>`, `Admin, Apps,` or "Instances" as a page name. Every builtin tool has a
  `description` (C-939); third-party packages get the warning `tool_description_missing`.)
  (P5-UX-13, C-942) a `connect[].show_context` entry other than `org_external_id`, or one the
  package does not list in `permissions.context`;
- (phase 5, FIX-194, C-1091) a `store: label` field outside a `kind: fields` method
  (`label_field_method`), a second one in the same method (`label_field_duplicate`), or one that is
  not `type: text` (`label_field_type`);
- unknown keys, unknown contract, `min_core` above the running version;
- duplicate ids (apps across *all* active packages; tools within an app);
- host pattern with more than one `*`; a tool host not covered by the app's
  `hosts`; a group wildcard that is not a true superset of its group;
- tenant/rewrite host not constrained to a declared zone; zone broader than
  `*.<registrable domain>` (public-suffix list check);
- token endpoint not https, or templated without a zone or `{instance}`;
- (phase 2, D-74) `{instance}` used as part of a host, in a path, or in an app
  without `instances`; `instances.default_host` that is not a plain DNS name;
- probe URL or approval link host not declared;
- template references to undeclared credentials/metadata or unpermitted
  context variables;
- `hooks.wasm` exports/imports not matching the WIT world; `permissions.hooks`
  not matching hook references (`connect.kind: hook`, `token.kind: hook`,
  `summarize: hook`); `egress` for `approval.summarize`; egress hosts that are
  reserved or private;
- a claim on a **reserved host** (LLM provider hosts, the instance's own
  external host, internal service hosts, `*.aurora.internal`); (phase 5 (D-138, moved from phase 4), P4-LLM) this
  includes any claim whose pattern **matches** an exact configured LLM endpoint host
  (Bedrock `bedrock-runtime.<region>.amazonaws.com`, Vertex `<location>-aiplatform.googleapis.com`,
  an Azure resource host), so a package can never obtain a second, ungoverned way to
  inject on those hosts; the built-in AWS packages (`s3.*`, `ec2.*`) are unaffected
  ((phase 5, P4-LLM spec batch, D-261) Bedrock credentials, including assume-role, are LLM
  secrets and never `aws-keys` connections; the gateway's LLM mint reuses the `aws_sigv4`
  finalizer and the AssumeRole shape of D-95, not the package or its hook);
- unknown mechanism or decoder;
- (phase 4, P4-GRANTS) `grants` with unknown keys or non-boolean values, `custom_only` on an
  app with no tools (`custom_only_without_tools`), `custom_only` without `block_untooled`
  (`custom_only_needs_block_untooled`, FIX-085); a tool `params` list that is empty, longer
  than 4, has an unknown `source` or header name, a `match` without exactly one of `equals` /
  `in` / `prefix`, an over-long or non-conforming value, a `prefix` shorter than 4 characters, a
  `form` condition on a tool that lists no methods or only `GET`/`HEAD` (it must list the
  methods that carry a body), or a `params` tool declared
  **after** a broader tool that would shadow it (the linter proves the order by testing the
  tool's own first example against the earlier tools; (FIX-085) a `params` tool also shadows a
  later `params` tool when every condition of the earlier one is implied by a condition of the
  later one on the same source and name: `equals` within `equals` / `in` / a prefix of it, `in`
  within a superset, `prefix` within a shorter-or-equal prefix); a group wildcard carrying
  `params`; a `params` tool missing any of the required fixtures (`§3.4 tools`), where the
  `positive` fixture counts only if the tool's conditions really hold for the request it
  describes (a claim is not a match);
- (phase 4, P4-GSL) `library` violating the rules of `§3.4 library` (`library_host_not_exact`,
  `library_no_credential`, `library_path_placeholder`, `library_repo_pattern`, `library_json_path`, `library_method`,
  unknown keys or non-conforming values), or `library` on an app without a credential that can
  authenticate requests to `request_host` (and, since P5-SKLIB-1, the **warning** `library_ignored` on any
  package that still carries the block: it is parsed, never used);
- (phase 5, P5-GUIDE-1; P5-APPSKILL-1, C-1130) the agent rules of `24 §3`: `agent.summary` longer
  than `AGENT_SUMMARY_MAX` or not one line (`agent_summary_too_long`, `agent_summary_multiline`),
  no `summary` on an app with skills or an operations file (`agent_summary_required`); the
  operations file: a reserved or malformed name, a missing file, a file that is not text, a file of
  an app the package does not contain (`agent_operations_reserved_name`,
  `agent_operations_file_name`, `agent_operations_missing_file`, `agent_operations_not_text`,
  `agent_unknown_app`, and the `agent_operations_*` rules of `24 §3.5`); **skills**, through the
  shared skill validator: a skill of an app the package does not contain (`app_skill_unknown_app`),
  a name that is not the app id or prefixed by it, is `aurora`-reserved or belongs to a longer
  app id (`app_skill_name`), a name the longest-prefix app of which is an app of **another active
  package** (`app_skill_name_claimed`, FIX-221, D-465; the offline CLI checks the package's own
  apps and the ids given with `--other-app-id`), a `SKILL.md` without valid frontmatter (`app_skill_frontmatter`), a
  body or a skill over its size limit (`app_skill_body_too_large`, `app_skill_too_large`), a file
  path outside the grammar, too deep, or with a `skill.md` segment (`app_skill_path`), too many
  files, a file over `LIBRARY_FILE_MAX` or a text over `SKILL_ENTRY_JSON_MAX` as JSON (`app_skill_too_many_files`, `app_skill_file_too_large`), a file
  that is not UTF-8 text without NUL or byte-order mark (`app_skill_not_text`), more than
  `APP_SKILLS_MAX` skills or `APP_SKILLS_APP_MAX` bytes per app (`app_skills_too_many`,
  `app_skills_app_too_large`). **Warning, never an error:** `agent.guide` or a file under
  `agent/<app_id>/` other than the operations file (`agent_guide_ignored`, once per app). The
  `agent_guide_*` errors and `agent_recipe_not_markdown` are removed;
- (FIX-123, D-214) connect methods: a duplicate method id (`duplicate_connect_method`), a `label`
  over 60 or a `description` over 400 characters, blank or with control characters
  (`method_text_invalid`), more than one `recommended` (`recommended_multiple`), a
  `tools[].connect_methods` entry that names no method (`tool_method_unknown`), a method `token` whose
  `client` is not declared (`unknown_oauth_client`; a method `token` of `kind: hook` counts for
  `permissions.hooks` like the app's), and, for an app whose methods use `token`, a required credential
  that host templates read and a `fields` or `oauth2` method does not produce
  (`method_credential_unproduced`);
- (phase 6, P6-GITLAB2, D-572, D-573, SEC-198..SEC-204) tools as capabilities (`§3.4 Tools as
  capabilities`): `route_id_missing`, `route_id_duplicate`, `route_id_clash`, `route_path_or_tail`,
  `route_outside_tool`, `tool_description_required`; fallback tools `fallback_not_last`,
  `fallback_path_not_family`, `fallback_number_segments`, `fallback_route_kind`, `fallback_write_not_always`,
  `fallback_write_needs_raw_card`, `fallback_read_not_off`, `fallback_needs_block_untooled`; `replaces_repeated`,
  `replaces_current_tool`; `answer_drop_invalid`; `graphql_fields_without_graphql`, `graphql_fields_invalid`;
  `push_updates_without_push`, `push_updates_gap`, `push_updates_overlap`, `push_updates_card_missing`,
  `card_source_route`; `raw_card_with_fields`, `raw_card_on_read`; `refuse_path_invalid`; roles
  `role_duplicate_id`, `role_unknown_tool`, `role_misses_tool`, `role_empty`, `role_text_invalid`, `roles_too_many`, `role_not_nested`;
  `tool_approval_read` for `approval: always` on a `read` tool. The linter also proves what the order of
  tools promises: each fallback route is tested with its own first example against every non-fallback route
  of its group (the example must not match one, or the fallback would be a second spelling of it: reported as
  `fallback_shadows_route`), and every non-fallback route with `number_segments` has fixtures for a number
  with a leading zero, a suffix and an encoded dot that **fail** (the near-miss rule of the app is proven by
  them);
- `env` or stub paths violating the rules above.

A host **conflict** with another active package is not a rejection: the package
waits in `pending_approval` until every conflicting claim has a winner.

## 7. Host claims and conflicts

A **claim** is `(host pattern, path prefix)` from a `hosts[]` entry. Claims
that merely overlap **known LLM hosts** (`08 §6`, e.g. a cloud plugin claiming
`*.amazonaws.com`) are accepted, but the gateway never injects an app
connection on a governed LLM host. Two claims
conflict when some (host, path) could match both. For each conflicting claim the
instance admin picks a winner (`host_claim_decisions`). The losing app's host
entry is compiled as `claim_status: lost`: it never injects, its tools on that
claim are hidden from pickers, rules naming them are flagged inert, and its
connections show "not injecting on <host> (lost to <app>)". Decisions survive
upgrades while `claim_fingerprint` is unchanged; a changed claim requires a new
decision. Reversing a decision is allowed and audited.

**A credential is injected only into a request that leaves over TLS to the port the claim
names (443 when it names none)** (FIX-104, D-180, SEC-04). A request to a claimed host over
plain HTTP, or on another port, is handled as an uncredentialed request to that destination
and is subject to policy as such. A registered instance host (below) is claimed the same
way: TLS to the claimed port. **A wildcard in a host claim must leave a registrable domain
to its right** (public-suffix check, as for zones, SEC-17): `*.herokuapp.com` and
`*.github.io` are refused with `zone_too_broad`, `s3.*.amazonaws.com` is accepted.

(FIX-123, D-195(a)) The built-in packages never conflict with each other: ways to authenticate to one
service are connect methods of one app (`§3.4 connect[]`), so a fresh instance starts with one GitHub
and one AWS app and no host-claim decision to make. A package that a present package supersedes
(`§10`) is not offered to the admin as a conflict.

(phase 2, D-74) A registered app instance host (`§3.4 Instance-bound hosts`) is
a claim of its app. Registration refuses a host that conflicts with an existing
static claim; a static claim activated later that overlaps a registered
instance host is a conflict decided as above. (phase 5, D-231) Both checks are
per host: an instance's base path never narrows the claim it is compared with,
so a static claim on the host refuses a registration with any base path.
Registrations among themselves follow the overlap rule of `§3.4`.

## 8. Hooks

### 8.1 WIT world (`crates/aurora-hook-wit/wit/plugin.wit`)

```wit
package aurora:plugin@1.0.0;

interface types {
  record kv { key: string, value: string }
  record http-request { method: string, url: string, headers: list<kv>, body: option<list<u8>> }
  record http-response { status: u16, headers: list<kv>, body: list<u8> }
  variant fetch-error { denied(string), timeout, too-large, network(string) }
  enum log-level { debug, info, warn, error }
  variant hook-error { unsupported, invalid-input(string), upstream(string), reauth-required(string), internal(string) }

  record authorize-input  { app-id: string, method-id: string, client: list<kv>, redirect-uri: string,
                            state: string, scopes: list<string>, access-level: option<string>,
                            fields: list<kv>, context: list<kv> }
  record authorize-output { url: string, continuation: option<string> }

  variant exchange-source { oauth-callback(list<kv>), form(list<kv>) }
  record exchange-input   { app-id: string, method-id: string, source: exchange-source, client: list<kv>,
                            client-secret: list<kv>, redirect-uri: string, pkce-verifier: option<string>,
                            continuation: option<string>, context: list<kv> }
  record connected        { credentials: list<kv>, metadata: list<kv>, scopes: list<string>, label: string,
                            expires-at: option<u64>, tenant-host: option<string> }
  record continue-with    { url: string, continuation: string }
  variant exchange-output { connected(connected), continue(continue-with) }

  record mint-input       { app-id: string, credentials: list<kv>, metadata: list<kv>,
                            tenant-host: option<string>, client: list<kv>, client-secret: list<kv>, context: list<kv> }
  record mint-output      { credentials: list<kv>, expires-at: u64 }

  record summarize-input  { app-id: string, tool-id: option<string>, method: string, host: string, path: string,
                            query: list<kv>, headers: list<kv>, body-prefix: list<u8>, truncated: bool }
  record summary          { title: string, fields: list<kv>, text: option<string>, link: option<string>,
                            group: option<string> }
}

interface host {
  use types.{http-request, http-response, fetch-error, log-level};
  fetch: func(req: http-request) -> result<http-response, fetch-error>;
  log: func(level: log-level, message: string);
  random-bytes: func(len: u32) -> list<u8>;
  now-unix-seconds: func() -> u64;
}

interface hooks {
  use types.{authorize-input, authorize-output, exchange-input, exchange-output, mint-input, mint-output,
             summarize-input, summary, hook-error};
  connect-authorize: func(input: authorize-input) -> result<authorize-output, hook-error>;
  connect-exchange:  func(input: exchange-input)  -> result<exchange-output, hook-error>;
  token-mint:        func(input: mint-input)      -> result<mint-output, hook-error>;
  approval-summarize: func(input: summarize-input) -> result<summary, hook-error>;
}

world plugin {
  import host;
  export hooks;
}
```

The SDK provides default implementations returning `unsupported`; authors
implement only what `permissions.hooks` declares. A component that imports
anything other than `aurora:plugin/host` (e.g. WASI filesystem or sockets) is
rejected by the validator.

### 8.2 Hook points

| Hook | Caller | When | Sees | Egress |
|------|--------|------|------|--------|
| `connect.authorize` | API | Connect clicked (method `hook` with `authorize: true`) | client non-secret fields, permitted context | none |
| `connect.exchange` | API | OAuth callback or form submit | callback params / form fields, client incl. secret, PKCE verifier, continuation, context | declared |
| `token.mint` | gateway → hook host | credential expired (under the refresh lock) | one connection's credentials + metadata, client, context | declared |
| `approval.summarize` | gateway → hook host | a request is held | tool (the id of the card's key: for a tool with routes, the **route id**; for a tool without, the tool id), method, host, path, safe headers, body prefix (of a multipart body the first part only; not asked at all when the body has more than one reading, `06 §Approval holds`) | **none** |

Outputs are validated against the manifest: credential/metadata keys must be
declared; `tenant-host` must fall in the declared zone; `continue.url` must be
https on a declared host or an `oauth_clients` authorize host; summaries are
clamped to `SUMMARY_LIMITS` (title 120 characters, at most 33 fields, each value 200,
text 1 000; a template `approvals.<tool>` declaring more than 32 fields is refused at load, so
that the Warning row a card may put first never pushes a declared row off the end).

**Reserved key `aurora_access` (FIX-133, D-240).** A hook learns the connection's access
(`read` | `write`, §3.4, `07`) without any WIT change: the API adds `aurora_access` to the
`connect.exchange` form after validating it, and the gateway adds it to the `token.mint` metadata
(overriding anything stored under that name). A hook that can narrow its credential (GitHub App
installation tokens) does so for `read` and treats any value but `write` as `read`. Field names
starting with `aurora_` are reserved (`field_name_reserved`), so a user cannot supply the key.

### 8.3 The hook host (`aurora-hookhost`)

- Stateless internal service (port 4104), no database access and no encryption
  keys. Reads the active registry snapshot and hook modules through the API's
  internal endpoint `GET /internal/v1/registry/active` and
  `GET /internal/v1/registry/blobs/{digest}` (internal secret), refreshing on a
  60 s poll of the active hash (it does not hold a DB connection).
- Endpoint: `POST /internal/v1/hooks/{hook}` with
  `{ "package_id", "package_digest", "app_id", "input": <hook input as JSON>,
  "instance_host"?, "instance_base_path"? }`
  → `{ "ok": <output> }` or `{ "error": { "code", "message" } }`. Auth:
  `Authorization: Bearer <internal secret>`. The egress allow-list is taken
  from the snapshot, never from the caller. `instance_host` (C-249) is what
  `{instance}` in `permissions.egress` resolves to (absent = nothing);
  `instance_base_path` (phase 5, C-731, D-231) is the connection's registered
  base path (absent = none). Egress stays checked per host: the base path
  neither narrows nor widens it.
- Runtime: wasmtime with the component model; modules compiled once per
  digest; a **fresh `Store` and instance per call**; memory limit
  `HOOK_MEMORY`; epoch interruption enforcing `HOOK_WALL` (15 s for connect and
  mint hooks; 1 s for `approval.summarize`); output ≤ `HOOK_OUTPUT`.
- `fetch`: https only; host must be in the package's egress list for this hook;
  public addresses only, by the hook host's own check (a name with any other
  address is denied; `gateway.allowed_private`, the self-hosted app allowance and
  `tls.extra_ca_bundle` do not apply, so TLS verifies against system roots);
  ≤ `HOOK_FETCH_MAX` calls per invocation, 10 s and 1 MiB each;
  redirects not followed; request headers `Host`/`Connection` controlled by the
  host.
- `log`: redacted (credential-looking values masked), ≤100 lines per call,
  ≤1 KiB each, emitted with package/app ids.
- Metrics per package/hook: calls, errors, duration, epoch kills (the runtime uses epoch
  interruption and the memory limit; it does not meter fuel).
- (FIX-107, D-187) A cold module pull and compile is single-flight per digest and holds no
  lock another digest or the snapshot refresh needs; the `connect.authorize` URL host must be
  one the package declared (egress for `connect.authorize` / `connect.exchange`, a claimed
  host of the app, or an OAuth client's authorize host); a hook call fails (`internal`) when
  the OS random source cannot be read; `plugin.yaml` is at most `PACKAGE_MANIFEST_MAX`
  (256 KiB, `manifest_too_large`) and the decompressed package at most 4 × `PACKAGE_MAX`.
- Runs as its own process (second isolation layer). Replicas: any number.

## 9. Registry snapshot

The API compiles all `active` packages into one deterministic JSON document
(canonical: sorted keys and arrays by id), stores it in `registry_snapshots` by
content hash and activates it.

```json
{
  "format": 1,
  "contract": 1,
  "packages": [ { "package_id", "version", "digest", "publisher", "hooks_digest": "sha256|null",
                  "egress": { "connect.exchange": ["…"] }, "context": ["…"] } ],
  "oauth_clients": [ { "package_id", "client_key", "authorize_url", "token_url", "pkce", "client_auth", "body_format", "fields": [] } ],
  "apps": [ { "app_id", "package_id", "about": {}, "credentials": [], "metadata": [], "connect": [],
              "token": {}, "tools": { "read": {}, "write": {} }, "approvals": {}, "agent": {}, "database": null,
              "grants": { "custom_only": false, "block_untooled": false } } ],
  "hosts": [ { "host": "api.todoist.com", "path_prefix": "/rest", "app_id": "todoist", "claim_status": "active",
               "tenant": null, "rewrite_host": null, "inject": [ { "bearer": "{credentials.api_token}" } ],
               "finalize": null, "transform": null, "intercept": null, "passthrough": [] } ],
  "reserved_hosts": [ "api.anthropic.com", "llm.example.org", "aurora.example.org" ]
}
```

**Activation rule**: consumers (gateway, hook host, API replicas) select the
snapshot with the highest `contract` they support (the core supports contract N
and N−1), then the most recent `activated_at`. During rolling upgrades older
replicas keep serving the newest snapshot they understand.

The gateway, the API (catalogue, forms, effective views, simulation) and the
hook host all consume the same snapshot; there is no second copy of any
catalogue or matcher.

(phase 5, P5-GUIDE-1; P5-APPSKILL-1, C-1132) `apps[].agent` gains `summary`,
`skills: [{ name, description, sha256, size, files: [{ path, sha256, size, executable }] }]` and
`operations`, all **omitted when absent** (a snapshot of packages that do not use them is
byte-identical to before; `guide` is no longer emitted). Digests and sizes are computed by the
core from the stored archive, as `hooks_digest` is; the file bytes live in `plugin_blobs`
(`kind = 'agent_file'`, read by digest) and are never in the snapshot. Only the API reads these keys; a gateway or hook host that predates them refuses a
snapshot carrying them and keeps the previous one (`06 §Registry snapshot loading`).

(phase 6, P6-GITLAB2, D-572, D-573) Tools as capabilities add, **all omitted when absent** (a snapshot
of packages that do not use them is byte-identical to before):
- in `apps[].tools.<group>.items[]`: `default` (`"off"`), `approval` (`"ask"` or `"always"`), `fallback`
  (`true`), `replaces` (sorted), `description` as before, and `routes: [ { id, host, path | tail, methods,
  except_path, number_segments, git, graphql, graphql_fields, push_updates, when_body, params, refuse_query,
  body_check, project, scopes, answer_shape, answer_drop, connect_methods } ]`, **in declaration order** (the matching order: tools in an
  array and routes in a tool are not sorted by id as the rest of the snapshot is). A tool without `routes`
  is emitted as before, with no `routes` key and its own matching keys; every consumer reads it as one route
  whose id is the tool's id, so the log, the trace and the approval record never see a tool without a route id;
- `apps[].roles: [ { id, name, description, tools } ]`, in declaration order;
- `apps[].refuse.paths: [ { methods, path, host? } ]`, in declaration order, beside `request_headers`,
  `request_params`, `message` and `token_scopes`;
- `apps[].approvals.<route id>.raw` (`true`) and a card field `{ source: push_updates }`.
A gateway, API or hook host that does not know one of these keys refuses the snapshot and keeps the previous
one, as for every additive key: a rolling upgrade can never run a fallback tool as an ordinary tool, a
`push_updates` route as a plain push, or a refused path as an allowed one.

## 10. Package lifecycle

| Source | Behaviour |
|--------|-----------|
| `builtin` | Packages under `/usr/share/aurora/plugins` in the API image (`plugins.builtin_dir`; the packages of `plugins/builtin`). Signed with the project key; (phase 5, P5-POLISH-3, D-381, C-1032, SEC-136) **activated automatically on first sight and at every later version or digest change, a widening of permissions included**, with the audit row `plugin.auto_approved { version, previous_version, reason: "builtin_release" }`: the packages are part of the release the admin chose to install. With `plugins.allow_unsigned = true` (dev values only; the chart refuses it unless `externalUrl` is a loopback origin) an **unsigned** package in the same directory is treated the same way, audited with `reason: "builtin_dev_unsigned"`; the dev and kind images install their packages there, so a dev install shows them active like a release one. Otherwise an unsigned or other-key package in this directory fails closed (D-75). The holds that protect identity and data still apply to a builtin: `claim_conflict`, `publisher_changed`, `builtin_id_reserved`, `version_downgrade`, `breaks_connections` and `converts_grants`. The organization's switch (D-344) still decides whether people may connect an app. |
| `directory` | `plugins.dir` scanned at startup and every 60 s. Reviewed like an upload (SEC-136). |
| `upload` | `POST /v1/admin/plugins` (multipart). Reviewed by an instance admin (SEC-136). |
| `addon` | (phase 5, P5-ASRC, D-250) ingested from a registered addon source (`09 §10` above; format doc `22-addon-repos.md`): the repo's manifest lists versions, the poll job or "Check now" ingests newer ones; the first version of every addon package is `pending_approval` — third-party permissions are never auto-activated; a version whose `min_core` exceeds the running core is listed but not ingested. |

States: `pending_approval` → `active` (→ `superseded` by a newer active version)
| `rejected` | `disabled` | `invalid`.

- **First install** and any **widening** (new hook, new egress host, new
  context variable, new host claim, new reserved-adjacent zone) require
  instance-admin approval, except for the `builtin` source above (P5-POLISH-3, SEC-136). Upgrades with an identical or narrower permission
  set activate automatically; the previous version stays active until the new
  one is. (FIX-107, D-187) A version is **also a first install** — and needs
  instance-admin approval, with the reason shown on the approval screen — when its
  `package.publisher` differs from the installed package's (`publisher_changed`),
  when it is lower than the highest approved version of that id
  (`version_downgrade`), or when the package id belongs to the built-in source and the
  version does not (`builtin_id_reserved`). Widening includes a new static token-endpoint
  host or `permissions.token_hosts` entry (SEC-17).
- **A dropped protection or a wider tool is a widening too** (FIX-344, SEC-15). Apps and tools
  are compared by id (a renamed tool is one removed and one added), and anything not provably as
  strict counts. Each is one line of the review, with its `widenings[].kind`:
  - the app: `block_untooled` dropped (`untooled`), `custom_only` dropped (`full_grants`), a
    new app, with how many read and write tools it brings (`new_app`), an entry of `refuse`
    removed or `grants.refuse_format_suffix` dropped (`refusal`; (phase 6, P6-GITLAB2, D-572, D-573)
    also an entry of `refuse.paths` removed, its `methods` shortened, or its `path` made to cover
    less, and a `refuse.paths` entry compared by `methods` and `path` together, so one that is
    reworded to cover the same requests is not one), and an `agent.default_blocklist` entry
    removed (`blocklist`);
  - where and how credentials go: a host claim is a rule's `match.host` and, for `{instance}`,
    also the app's `instances.default_host` and every preset, so a new one of those is a
    `host_claim`; a rule over a claim both versions hold whose `inject`, `tenant`,
    `rewrite_host`, `finalize`, `transform`, `intercept` or `passthrough` differs in any way
    (`host_rule`; adding `intercept` answers the agent with the live access token); a changed
    `instances.default_host`, which connections on the default server follow (`default_host`);
  - a tool: new (`new_tool`, saying which group); moved from write to read (`read_group`); no
    longer asking by default (`ask_default`); `body_check` dropped or accepting what it refused
    (`body_check`), `json_only` dropped (`json_only`), `refuse_query` dropped (`query_check`); a
    response `project` dropped or keeping more (`projection`); its `scopes` emptied or gaining
    one, any of which is enough (`scopes`);
  - what a tool matches (`tool_reach`): another host, a path the old pattern does not cover (a segment
    dropped from `number_segments` included), an added method, an `except_path` dropped or excluding less, fewer `params` conditions, a
    `graphql` or `git` kind dropped or changed, one more of the connect methods both versions
    declare, or a place in the matching order ahead of a tool it may share requests with;
  - a tool's `routes` (FIX-343): a route its old routes do not cover (a wider tail or method list, a
    dropped or changed `when_body`, `or_absent` added) and routes taken away are `tool_reach`; routes
    added where there were none, narrowed or removed also count for `tool_escape`. Each new route that
    may take an old route's requests must keep its `refuse_query` (`query_check`), a body check at
    least as strict, `json_only` and `media_type` included (`body_check`, `json_only`), and an
    `answer_shape` keeping no more, and an `answer_drop` dropping no fewer names (`projection`). A card field that gains or changes `at` shows on
    fewer requests (`card_row`);
  - a tool, with or without checks of its own, that now covers fewer requests or is gone
    (`tool_escape`: rules naming it no longer meet them), unless the app blocks untooled
    requests and no other tool can take them (a move to `{instance}` keeps the default server's
    and presets' requests);
  - (phase 6, P6-GITLAB2, D-572, D-573) **tools as capabilities, compared per route.** A tool's
    routes are compared by route id, as tools are by tool id (`§3.4 Tools as capabilities`); a route that
    takes the id of a tool of the old version (a tool that became a route, or a route of a tool listed in
    `replaces`) is compared with that old tool, and a route with a new id counts as added. Each is one line:
    - a route added to a tool both versions hold, or a route that moved into a named tool from a fallback
      tool or another tool: the tool reaches further (`RouteAdded`, kind `route_added`; the line names the
      route and where it came from); a route's own `path`, `methods`, `except_path`, `number_segments`, `params`, `git`,
      `graphql` and `when_body` compare as the same keys of a tool do, and a `graphql_fields` list that
      gains a field, or a `push_updates` that is dropped or goes from `destructive_or_unreadable` to `plain`,
      is `tool_reach` too; a route's `refuse_query`, `body_check`, `json_only`, `answer_shape` and `answer_drop` compare
      as a tool's (`query_check`, `body_check`, `json_only`, `projection`; an `answer_drop` dropped or
      shortened is `projection`), and a route's `scopes` as
      `scopes`;
    - a request that a route of a tool took and no route of that tool takes any more, because the route is
      gone or narrower, is `tool_escape` (a rule that names the tool no longer meets it), also when a fallback
      tool now takes it, since "no other tool can take it" no longer holds once a fallback exists;
    - a tool that stops being `fallback: true`, or is declared earlier among its group, is a place in the
      matching order ahead of tools it shares requests with (`tool_reach`);
    - `default: off` dropped from a tool, which every whole-connection allow now covers, or
      `approval: always` dropped or turned into `ask` or nothing: `DefaultWidened` (kind
      `default_widened`; `ask` dropped stays `ask_default`);
    - a role that gains a tool (`RoleGainsTool`, kind `role_gains_tool`): a tool added to a role is the way a
      grant of that role reaches further; the line names the role and the tool, and the review counts the
      grants of that role. A new role is `RoleAdded` (kind `role_added`: listed so the review shows what
      people can now pick; nobody holds it yet). A role removed is not a widening: its grants convert to
      `custom` (`§10 Activation of a version that changes tool ids`);
    - a new tool is `new_tool` as before and says whether it is a fallback tool, `default: off` or
      `approval: always`; a raw card that is dropped from a route of a write tool is `card_row`.
    Tightening reports nothing, as above. `roles`, a tool's `name` and `description`, and `replaces` are
    presentation or mapping and are not compared (a `replaces` that names more old tools changes what
    a conversion maps, which §10 *Activation of a version that changes tool ids* bounds).
  - an approval card: a row removed or reading another value (`card_row`; a new label over the
    same value is not one, nor is a row over a query or a form the tool now refuses outright), a
    `whole` row cut again (`card_cut`), `lookup_required` dropped (`card_required`), a file warning dropped
    or narrowed (FIX-342, `card_warning`, one per path: a path no warning of the same `kind` takes any more,
    or a place of `files` no longer read; new words are not one);
  - a tool's condition (FIX-380, C-1281, kind `condition`): removed, or a comparison dropped or reading another
    lookup or take (the refusal words are no change); a new or changed read of a condition is a `lookup` like a card's;
  A tightening of a tool or card reports nothing; a changed host rule is reported either way.
  Not compared, so a change in any of these is not reported:
  - an app's `about` (`web_hosts` included), `credentials`, `metadata` and `token`;
  - the `oauth_clients`, beyond their token hosts and zones;
  - a connect method only one version declares;
  - a card's `title`, `link` and `summarize`;
  - the `own_server` block, whose `inject` decides where credentials go;
  - the `secret_link` block (a `mode` going from `fetch` to `send` loosens it);
  - the `database` block;
  - the `agent` block's text, `env` and `stubs`.
- **Trust revocation**: revoking a key disables every package it signed; their
  connections stop injecting and show why; nothing is deleted.
- **App ids and tool ids are immutable**; credential fields may only be added
  (optional) within a major version. A **major** version may change `credentials`
  incompatibly; what that does to live connections is defined next.
- **Major-version upgrade and live connections** (phase 3, RFE-022, D-65).
  Phase 0–2 left this undefined (connections would simply fail at injection time
  with `credential_unavailable`). A *major upgrade* is an activation of version
  *N.x* superseding a previously active *M.y* of the same package with `N > M`
  (semver major). (FIX-107, SEC-57) **The check below runs for every version that
  supersedes an active one, not only for majors**: a minor that renames or repurposes a
  required credential field is held (`breaks_connections`) and flips the failing
  connections on approval exactly as a major does. Upgrades are **not refused** while connections exist (unlike app
  removal). In the **same transaction as the activation**:
  1. For every app of the package present in the new version, every live
     `app_connections` row of that app (any org, any scope; statuses `active` and
     `reauth_required`) is checked: the **required fields** of the new manifest
     (`credentials` entries without `optional: true`) must all be among the
     connection's **stored credential keys** (`app_connections.credential_keys`,
     names only, recorded whenever credentials are sealed; never values — `03 §Planned
     changes`). For a legacy row with unknown keys, the keys are derived from the
     required fields of the manifest of its recorded `app_version` (if that package
     version is still stored), otherwise the row is treated as **not satisfying**
     (fail closed).
  2. A connection that fails the check becomes `status = reauth_required`,
     `reauth_required_at = now()` and `status_reason = "plugin_major_upgrade:
     <package_id> <old_version> -> <new_version>; missing: <field names>"`
     (≤ 300 chars, field *names* only). Its gateway caches are invalidated
     (`connection` scope). A connection that satisfies the check is left `active`
     and keeps its `app_version` until its next reconnect (diagnostics only).
  3. Disabled and `orphaned` connections are not touched.
  4. The count per app and in total goes into the audit row (`plugin.approve`
     metadata `connections_reauth: n`, or the system row `plugin.activate` for an
     automatic activation).
  Effects: the gateway answers 403 `connection_reauth_required` with the
  reconnect URL (`06`), exactly as for a refused refresh; the connections page and
  the connection card show the reason ("`<app>` was upgraded to a version with
  different credential fields — reconnect"); a **reconnect** (§11 *Connect flow*
  step 6) clears the state and records the new `app_version`. Nothing is deleted,
  grants and rules naming the connection keep working after the reconnect.
  Credential *templates* therefore never run against a vocabulary they were not
  connected with: a renamed field cannot surface as a confusing
  `credential_unavailable` at injection time.
- **Approval screen warning.** Every pending version that is a major upgrade shows
  **"N connections will need reconnecting"** (count of connections that fail the
  check right now, per app, no tenant names). `GET /v1/admin/plugins/{id}` returns
  `impact: { major_upgrade: bool, from_version, connections_total, connections_needing_reauth, by_app: [{ app_id, connections, needing_reauth }] }`;
  the dashboard shows it as a banner and as a mandatory section of the permissions
  review (`14`). The count is advisory (connections can change before approval);
  the activation transaction recomputes. **A major upgrade that would put at least
  one connection into `reauth_required` is never activated automatically** — not
  even a `builtin` package whose permissions did not widen: it stays
  `pending_approval` (reason `breaks_connections`) until an instance admin approves,
  so the warning is always seen. A major upgrade with `needing_reauth = 0`
  follows the ordinary rules.
- (phase 4, P4-GRANTS, D-123) **Activation that introduces `custom_only`** for an app that
  has live `full` grants: in the activation transaction every such grant is **converted
  to a custom grant** (`mode = custom`, `allow_tools` = every tool of the new version's
  catalogue, `ask_tools` empty, `ask_timeout_secs` null) and its derived rules are recompiled,
  so what each agent can do with catalogued tools today is unchanged and what it loses is exactly
  what a full grant added: requests matching no tool, and tools added later. One audit row
  `grant.converted_by_app` per grant (security-critical set, atomic). The permissions review
  shows **"N agent grants will be converted from full to custom access"** (counts by app and
  workspace, nothing else), and a built-in or uploaded upgrade with N > 0 is held
  `pending_approval` (reason `converts_grants`) like `breaks_connections`, never auto-activated.
  Activation that introduces `block_untooled` converts nothing (the evaluator applies it at
  once). A later version that drops either flag waits for approval as a widening (above) and
  converts nothing back: custom grants stay custom.
- (phase 6, P6-GITLAB2, D-572, D-573, SEC-202; `07 §Grants`) **Activation of a version that changes tool
  ids** (GitLab 2.0.0, GitHub 3.0.0: many tools became routes of fewer tools). The grants and rules of the
  app name tool ids that no longer exist, so in the same transaction as the activation they are converted
  and their derived rules recompiled; there is no instant at which the old ids are inert and the new ones
  not yet named.
  - **The mapping.** For each tool *T* of the new version, `old(T)` is the set of tool ids of the version it
    supersedes that equal a route id of *T* or are listed in *T*'s `replaces`. (phase 6, P6-GITLAB2, D-572,
    D-573) **An old id may belong to several new tools** (GitHub's old `graphql_mutation` becomes routes of six
    tools; GitLab's old `git_push` is a route of Change code and is in Delete or overwrite's `replaces`): the
    law below stays safe, because a new tool is Allowed only if every old tool mapped to it was. The linter
    refuses only an id twice in one tool's own `replaces` (`replaces_repeated`) and an id that is also a tool
    id of this version (`replaces_current_tool`). A tool with an empty `old(T)` is new: it is in no converted
    grant, as every added tool arrives blocked. An old id that maps to nothing is left as it is (inert, as
    for a removed tool today).
  - **`full` grants** stay `full` (they now cover every tool except those `default: off`, and `approval:
    ask` and `always` tools still ask: `07 §Grants`). Nothing else changes in them.
  - **`custom` grants**, for each new tool *T* with `old(T)` not empty: Allowed if every tool of `old(T)` was
    Allowed; Asks you if at least one was Allowed or Asks you and not all were Allowed; not listed (blocked)
    otherwise. A tool with `approval: always` is never stored as Allowed: it is Asks you at best. The
    exceptions of the level "Ask before changes" (the tools "always allowed") convert by the same rule over
    the same lists. `ask_timeout_secs` is kept. What was blocked stays blocked: no tool is Allowed that
    no tool it replaces was Allowed, so a mixed line asks and never allows (the only way an upgrade
    reaches further is that an Allowed tool now covers routes its old ids did not, which is the release the
    administrator approved).
  - **Rules**: a rule made by "Always allow" (its `tools` target and its conditions) converts like an
    Allowed line: it becomes a rule on each *T* with `old(T)` inside the rule's tools, with its other
    conditions, expiry and owner kept, and an ask rule on each *T* where only part of `old(T)` was in it. Any
    other rule that names an old id (hand-written, an organization's) is **not** rewritten: it matches
    nothing after the upgrade and is listed in the warnings panel (`07`), as for a removed tool. **A block
    rule is the exception** (an inert block would loosen what a person or an organization forbade): a rule
    that blocks and names an old id is rewritten to block every *T* with any tool of `old(T)` in the rule,
    which is the stricter reading, and the review counts these rules.
  - **`role` grants** (`07 §Grants`) name a role id, not tool ids: they are untouched and recompiled from
    the new version's roles. **A role the new version drops:** its grants are converted to `custom`, with
    the tools of the old role that still exist in the new version (each Allowed, or Asks you for a write
    tool when the grant had `ask_changes`; a tool `default: off` or `approval: always` as above), and an
    organization's `max_role_id` that names a dropped role reads as the narrowest role.
  - **One audit row per converted grant or rule**, `grant.converted_by_app` (security-critical set, atomic;
    metadata `{ app_id, from_version, to_version, target: "grant" | "rule", before: counts, after: counts }`:
    ids and counts, never a conversation or a name). The permissions review shows **"N agent grants and M
    rules will be converted to the new tools"** (by app and workspace, nothing else) and, as information,
    **"K grants where an allowed tool now asks first"** (a tool with `approval: ask` or `always` that was a
    plain Allowed before). A built-in or uploaded upgrade with N + M > 0 is held `pending_approval`
    (reason `converts_grants`) like `breaks_connections`, never auto-activated, a built-in included.
  - Proof: SEC-202 (`17 §Invariants`).
- (FIX-134, D-243) **Superseded apps of the same package.** The table also lists apps that became
  **preset instances** or the **registered instances** of another app of their own package
  (`sentry-us` → `sentry` on `us.sentry.io`, `sentry-de` → `sentry` on `de.sentry.io`,
  `sentry-self-hosted` → `sentry`). The same activation step seeds the presets first, moves the old
  app's connections (the region ones are bound to the preset's instance row; `connect_method`,
  credentials, scopes and grants stay) and registrations, and retires nothing at package level.
  **Upgrade path for an install with `sentry` 1.0.x:** 2.0.0 claims no new host and breaks no
  connection; the shipped package activates by itself (D-381), and the step runs in
  that transaction. (As an uploaded package it would be held: its tools moved to the app's
  registered servers, `09 §10` above.) A conflict or a held version waits for approval as usual. Rerunning is a no-op.
- (FIX-123, D-195(a), D-215) **Superseded apps.** A built-in app that became a **connect method of
  another app** is listed in the API's table of superseded apps (`github-app` → `github`/`github_app`,
  `github-app-ghes` → `github-ghes`/`github_app`, `aws-role` → `aws-keys`/`assume_role`). In the
  **same transaction as the activation** of a version that contains the target app with that
  method (approval of `github` 2.0.0 or `aws-keys` 2.0.0, §10 widening applies as usual: the new
  hooks and egress need one instance-admin approval), the API: (1) moves every `app_connections` row
  of the old app (any status, any scope) to the target app, package and version with
  `connect_method` set; connection ids, `credentials_ref`, scopes, metadata and the connection's
  grants and rules are untouched, and tool ids carry over unchanged because the merged apps keep
  the old tool ids; (2) moves `app_instances` (a registration of the old GHES app merges into an
  existing one of the same org and host, whose id the connections then reference),
  `skill_libraries.app_id` and `org_app_availability` (an org that had the old app available gets
  the target available); (3) deletes the `host_claim_decisions` between the old and the new
  package (no longer meaningful); (4) disables the old package (`status_reason: superseded_by_<package>`)
  when it is active, so its apps leave the snapshot; (5) writes one `plugin.supersede` audit row with
  counts per app and a dry-run-equivalent count in the upgrade log. Idempotent: a run with nothing
  to move changes nothing. History (`request_log`, `approvals`) keeps the old app id. A later
  re-enable of the retired package is refused (`superseded`).
- **Removing an app** (upgrade without it, or uninstall) with live connections
  is refused unless `force`; forced removal marks connections `orphaned`.
- **New tools arrive blocked** in custom grants; removed tools make referencing
  rules inert (flagged).
- Each connection records `app_version` for diagnostics.
- (phase 5, P5-GUIDE-1, D-171; P5-APPSKILL-1, D-452(c)) A change of `agent.summary`,
  `agent.instructions`, the operations file or of an app skill (a script included, and the
  executable bit of a file) is **not a widening**: the text and scripts give the package no
  capability (SEC-117, SEC-150): a script runs only when the agent runs it, with that agent's
  access. It is shown and audited instead: the permissions review has a **For agents** section
  that marks what changed against the active version (`24 §9`), and `plugin.approve` / the system
  rows `plugin.activate` and `plugin.auto_approved` carry `agent_changed: [app_id, …]` in their
  metadata. Activation needs no extra step: the new
  snapshot bumps the home sync generation of the affected agents as every snapshot does.

## 11. Connect flow (API)

1. `POST /v1/apps/{app}/connect` with the chosen method, scope and inputs.
   Availability (`07 §App availability`) and permissions are checked.
2. `oauth2`: pick the OAuth client (workspace → org → instance; or the one
   requested); build the authorize URL from the snapshot (scopes, params, PKCE
   challenge); `hook` with authorize: call `connect.authorize`. The **state** is
   AEAD-encrypted (purpose `oauth-state`, TTL `OAUTH_STATE_TTL`) and carries
   `{nonce, app_id, method_id, scope, workspace_id, org_id, user_id, client_id,
   access_level, pkce_verifier, reconnect_connection_id, continuation, scopes (requested), tenant_host, metadata}`; it is
   also set as a `__Host-aurora_oauth` cookie bound to the browser.
3. `GET /v1/oauth/callback`: state must decrypt, be unexpired, match the cookie
   and the session user. Fragment-mode providers land on a bridge page that
   re-submits the fragment as a query. Exchange the code (core `oauth2`) or call
   `connect.exchange`; a `continue` answer re-enters step 3 after a redirect.
4. `fields`: validate the form against the schema (server-side), apply
   `json_map`, call `connect.exchange` if the method is `hook`.
5. Run the probe (if any) → label and metadata.
6. `seal` credentials; insert (or, for reconnect, CAS-update and clear
   `reauth_required`) the `app_connections` row; create blocklist rules;
   invalidate gateways; audit `connection.create`.
7. Compare requested vs granted scopes; report missing scopes in the response
   and on the connection page.

## 12. Developer experience

- `aurora-plugin-sdk` (Rust, `wasm32-wasip2`): generated bindings, a
  `#[aurora_plugin::hooks]` macro with default `unsupported` impls, `fetch` /
  `log` helpers, and test utilities (recorded HTTP cassettes, sample inputs).
- `aurora plugin` (CLI subcommands):
  - `new <id>` — scaffold a package;
  - `build` — compile the guest crate in `hooks/` (`cargo build --release --locked --target
    wasm32-wasip2`; a cdylib on that target already is a component, no `cargo component`) into
    `hooks.wasm`, or take a prebuilt `hooks.wasm`, and assemble (D-77);
  - `validate` — run the linter;
  - `compile` — print the snapshot fragment this package contributes;
  - `test` — run `tests/*.yaml` through `aurora-gateway check-snapshot` and
    hooks through an embedded hook-host runtime against recorded HTTP (`hook:` cases with an
    `http_cassette`; format in `plugins/builtin/README.md`);
  - `sign --key <file>` — write `SIGNATURE`; `keygen` — create an ed25519 pair;
  - `docs` — render setup guide + permissions table to HTML/Markdown;
  - (phase 5, P5-APPSKILL-1, C-1138) `preview [--app <id>] [--access full|custom] [--out <dir>]` —
    replaces `guide`: render what an agent would get for a sample account (`apps/<app_id>/…` and
    `skills/<name>/…` as projected, provenance line and modes included), with the renderers the
    API uses (`24 §5`, `§10`); `new` scaffolds a summary, essentials and one starter skill,
    `build` packs `skills/**` with the executable bit and `agent/**`, `validate` prints the
    warnings, `docs` lists each app's skills;
  - (phase 5, P5-GUIDE-5, C-1138) `import-openapi <file> --app <id> [--host <host>]` — from a
    local OpenAPI 3.0/3.1 document write `agent/<app_id>/operations.json` and print the
    `operations:` key and a `tools:` catalogue skeleton; no reference files, no `guide:` entries;
    deterministic, no network (`24 §10`).

Fixture file format (`tests/*.yaml`):
```yaml
- name: list tasks injects bearer
  connection: { credentials: { api_token: "tok" }, metadata: {} }
  request: { method: GET, url: "https://api.todoist.com/rest/v2/tasks" }
  expect:
    app: todoist
    tool: list_tasks
    upstream: { headers: { authorization: "Bearer tok" }, url: "https://api.todoist.com/rest/v2/tasks" }
- name: close task summary
  request: { method: POST, url: "https://api.todoist.com/rest/v2/tasks/123/close" }
  expect: { tool: close_task, summary: { title: "Complete task", fields: { Task: "123" } } }
- name: token is not sent outside its prefixes
  connection: { credentials: { api_token: "tok" } }
  request: { method: GET, url: "https://api.todoist.com/public/x" }
  expect:
    upstream: { headers_absent: [authorization, x-api-key] }   # fails if any listed header is on the upstream request
```
`expect.upstream.headers_absent` (D-86) lists header names (case-insensitive) that the upstream
request must not carry, whether injected by the package or sent by the client. In a case without a
`connection.instance_host`, the connection of an instance-bound app is its default-host connection
(`{instance}` is the app's `default_host`). (phase 5, D-231, C-731) `connection.instance_base_path`
(optional, next to `instance_host`, normalized and validated as at registration, `§3.4
Instance-bound hosts`) gives the registered instance a base path: requests in the case use the full
URL (`https://its.cern.ch/jira/rest/api/2/myself`), the expected `app`/`tool` and `{path.N}` in
summaries are matched on the app path (`/rest/api/2/myself`), `expect.upstream.url` is the full URL,
and a request on the host outside the base path is injected with nothing. `{instance}` URLs of the
case (refresh `request_url`, cassette entries) resolve to host + base path. (phase 4, P4-GRANTS) `request.body_truncated: true` says
the body is longer than the gateway's condition buffer (the classifier then sees a truncated
prefix; a fixture cannot carry 256 KiB), and `expect.no_tool: true` says the app matches but no
catalogue tool does; the `params` fixtures of `§3.4 tools` use both.

**Token lifecycle cases** (D-82; `token.kind: oauth2_refresh`). A case replays a stale upstream
answer, the refresh exchange against a recorded token endpoint and what the gateway does next. It
drives the gateway's own refresh functions (`build_exchange`, `interpret_exchange`), so the request
the gateway builds, the stale-code match, `reauth_codes` and rotation behave as in production; only
the network and the database are replaced by the recording.
```yaml
- name: refresh after a stale 401
  connection:
    instance_host: gitlab.example.com        # the registered instance (omit for the default-host connection)
    # instance_base_path: /gitlab            # (phase 5, D-231) optional base path of that instance
    credentials: { access_token: "tok-old", refresh_token: "refresh-1" }
    oauth_client: { client_id: "client-fixture", client_secret: "secret-fixture" }   # fake fields of the registered OAuth client
  request: { method: GET, url: "https://gitlab.example.com/api/v4/user" }
  token:
    upstream: { status: 401, body: '{"error":"invalid_token"}' }   # must match token.stale_codes
    http_cassette:                            # each refresh request consumes the first matching entry; an unused entry fails the case
      - request: { method: POST, url: "https://gitlab.example.com/oauth/token",
                   form: { grant_type: refresh_token, refresh_token: "refresh-1" } }   # `form`: subset match on the request parameters
        response: { status: 200, body: '{"access_token":"tok-new","refresh_token":"refresh-2","expires_in":7200}' }
    expect:
      outcome: refreshed                      # | reauth_required | unavailable
      request_url: "https://gitlab.example.com/oauth/token"   # optional: where the refresh was sent
      credentials: { access_token: "tok-new", refresh_token: "refresh-2" }   # subset (rotation)
      retried: { url: "https://gitlab.example.com/api/v4/user", headers: { authorization: "Bearer tok-new" } }
  expect: { app: gitlab, tool: get_current_user }
```
(FIX-216) The runner applies the gateway's step-3 path hygiene (`06` step 3, the same function)
before matching, so a fixture's request path is matched normalized (`//` collapsed, `%2e` decoded)
and a fixture may expect `refused: ambiguous_path` (a `.`/`..` segment, `%2F`, `%5C`, NUL, a
backslash) or `refused: method_override_refused`.

`outcome` is `refreshed` (the retried request carries the new credentials), `reauth_required` (a 4xx
`invalid_grant` or a declared `reauth_codes` error; nothing is retried) or `unavailable` (any other
failure, a request that no cassette entry answers, or a refresh the gateway refuses to build, for
example without a valid instance host: nothing is retried). `retried` is only allowed after
`refreshed`. Refreshed credentials are never echoed into the report.

## 13. Phase 0 fixture packages (`plugins/fixtures/`)

Signed with a test key trusted only in test configurations. Each targets mock
upstreams from `aurora-testkit`. Together they exercise every mechanism and
hook point.

| Package | Exercises |
|---------|-----------|
| `fixture-bearer` | `fields` connect + probe, `bearer`, `static` token, read/write tools with wildcard, path/query summary templates, default blocklist, agent snippet + env + stub |
| `fixture-oauth` | shared `oauth_clients` with two apps, `oauth2` connect (PKCE, access levels, fragment callback variant), `oauth2_refresh` with rotation, stale codes, reauth codes, `oauth_token_endpoint` intercept |
| `fixture-tenant` | tenant-bound suffix host, `rewrite_host`, zone-constrained token URL, `basic` and `header` templates, `host_mismatch` |
| `fixture-hooks` | `hooks.wasm`: `connect.authorize` + `connect.exchange` (with `continue`), `token.mint`, `approval.summarize`; egress enforcement and the no-egress rule |
| `fixture-sigv4` | `aws_sigv4` finalizer (checked against AWS test vectors), `org_external_id` context variable |
| `fixture-graphql-git` | GraphQL query/mutation tools (fail-closed), git push/fetch tools, `git_commit_trailer`, `registry_token_challenge` |
| `fixture-conflict` | a claim overlapping `fixture-bearer` for host-claim decisions |
| `fixture-app-skills` (phase 5, P5-APPSKILL-1) | app skills: one app with `summary`, essentials, an operations file and two skills (one with an executable script and a nested `reference/` file), tool descriptions; tools of all three access states under a custom grant |
| `fixture-legacy-guide` (phase 5, P5-APPSKILL-1) | a package in the old agent-guide format (`agent.guide`, reference files and a recipe): valid, one `agent_guide_ignored` warning, nothing of it reaches an agent |
| `fixture-invalid-*` | one package per linter rule, each expected to be rejected with a specific reason (`fixture-invalid-app-skill-*` for the app-skill codes of `24 §3.2`) |
