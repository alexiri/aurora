# 04 — Identity, Tenancy and Authorization

Phase: **0**. Tables: `03 §1`. (phase 1, RFE-004) From phase 1 **all sign-in is OIDC**: the password, e-mail-verification and password-reset surfaces of phase 0 are removed (marked below); the IdP is responsible for MFA.

## Tenancy model

```
Instance ── instance admins (user flag) · plugins · trusted keys · connectors · host-claim decisions
   └── Organization ── members (role, status) · invitations · org policy · org secrets/connections/OAuth clients
          │             channel integrations · org skills · app availability · org API keys
          │             groups (phase 4: membership · org-role mapping · workspace bindings)
          └── Workspace ── agents · secrets · connections · grants · workspace policy · API keys
                            access bindings (user → owner|member; phase 4: group → owner|approver|member)
                            timezone · memory language
```

- A user may belong to several organizations.
- Resources that support **scope** (`secrets`, `app_connections`,
  `app_oauth_clients`, policy generations, skills) are either org-scoped
  (`workspace_id IS NULL`) or workspace-scoped. Org-scoped credentials are
  *visible* to every workspace in the org but are only *used* by an agent if a
  rule or grant selects them.

## Sign-up and organization creation

Configuration `auth.signup_mode` ((phase 5, SET-4) with `auth.org_creation` an instance setting
edited on Admin › Sign-in unless the configuration sets it; applied from the next sign-in or org
creation):

| Mode | Behaviour |
|------|-----------|
| `open` | Anyone may register (phase 0: email+password or any configured OIDC provider; **from phase 1: by signing in through any configured OIDC provider**, subject to `allowed_email_domains`). A new user gets **their own organization** (`<Name>'s org`) with a default workspace. Joining another org requires an invitation. (phase 4, P4-ONB-1) Where the new user lands is the instance admin's **placement** choice (`§New-user placement`); "own organization" is only the `personal_org` mode. |
| `invite_only` (default) | Registration only by accepting an invitation, or for addresses in `auth.instance_admins`. (phase 1: "registration" is the user's first OIDC sign-in, see below.) |
| `sso_jit` | Only OIDC sign-ins; a provider's `jit` block decides which org/role/workspaces the user joins on first sign-in. Users without a matching JIT rule and without an invitation are refused (`signup_closed`). |

(phase 1, RFE-004) **Sign-up semantics under OIDC-only.** There is no separate
registration form: a user row is created just-in-time at the first successful
OIDC sign-in whose ID token carries a verified e-mail (`email_verified = true`,
or an address in the provider's `trusted_email_domains`, D-118;
`require_email_verified` is no longer configurable, see below). Whether the
sign-in may create a user depends on `auth.signup_mode`:

- `open` → always (provider `allowed_email_domains` still applies); the new user
  gets their own org and default workspace (and, if the provider has a `jit`
  block, also joins that org).
- `invite_only` → only if a **pending invitation** exists for that verified
  e-mail (the invitation is then accepted as part of the sign-in, 
  *Invitations*), or the e-mail is in `auth.instance_admins`, or a pre-provisioned
  user with that e-mail exists (`bootstrap-admin`); otherwise the sign-in is
  refused (`signup_closed`) and **no user row is created**.
- `sso_jit` → only if the provider's `jit` block applies (it decides org, role and
  workspaces) or a pending invitation exists; otherwise `signup_closed`.
- (phase 4, P4-IDP-1, D-143) In `invite_only` and `sso_jit`, a **mapped role claim also
  admits**: the validated claim of the provider that signed the user in maps, under that
  provider's `role_mappings`, to at least one grant (`instance_admin`, an org role or a
  workspace role). Unmapped values, an absent claim, a mapping that grants nothing, or a
  value mapped only under another provider never admit. Every other check above still
  applies first and unchanged (verified e-mail incl. `trusted_email_domains`,
  `allowed_email_domains`, disabled user). The admission is audited (`user.admit_by_claim`,
  provider and matched values, never the token) in the user-creating transaction. `open`
  is unchanged.

An **existing** user (matched by identity or by verified e-mail) can always sign
in, in every mode (unless disabled or suspended everywhere).

**Creating an organization** (automatically at sign-up in `open` mode, or via
`POST /v1/orgs` by users allowed by `auth.org_creation`: `instance_admins`
(default) or `anyone`) runs one transaction:

1. `organizations` row; creator is `owner`.
2. Default workspace `Default` (slug `default`), creator bound as `owner`,
   timezone from `hosted.default_timezone` (default `UTC`), memory language
   `english`.
3. For the org scope and the workspace scope: a published `policy_generations`
   row `number = 1` with no rules and `default_action = none`, plus an empty
   draft `number = 2`.
4. The workspace's **default agent** (`10 §Default agent`).

`POST /v1/orgs/{org}/workspaces` performs steps 2–4 for a new workspace.

## New-user placement (phase 4, P4-ONB-1, D-140, SEC-79)

**Why.** In `open` mode every new user gets **their own organization**, in which they
are owner. The owner's first production sign-in landed in "Alex Iribarren's Org" with a
workspace "Default". On a shared instance that is wrong: users should land where the
instance admin decided, as members, with their own workspace if the admin wants one.

**What an instance admin configures** (Admin → **Sign-up & placement**; dashboard only,
no config key (decided 2026-11-09: roles in Helm values, everything else through the
interface); stored in the database, audited):

| Setting | Meaning |
|---|---|
| **Placement mode** | `shared_org` — new users join one **default organization**; `personal_org` — today's behaviour (own org, owner); `none` — no automatic placement (users enter only by invitation, role claims or JIT) |
| **Default organization** | an existing org, or "create *Users*" with a name the admin types; new users join it as `member` (or `admin`, chosen) |
| **Shared workspaces** | zero or more workspaces of the default org that every new user joins, each with a role (`member` / `approver`) |
| **Personal workspace** | on/off. When on, each user gets **their own workspace** in the default org, created at their first sign-in, with the default agent in it and the user as its `owner` (role selectable: `owner` / `approver` / `member`) |
| **Workspace name template** | e.g. `{sub}`, `{preferred_username}`, `{name}`, `{email_local}`, `{given_name} {family_name}`, `{claim:cern_upn}`; a fallback chain written with `\|` (`{sub}\|{email_local}`, the default) when a value is missing (D-151, D-162). `{sub}` is the provider's unique, never-reassigned subject, so two providers may recycle the same `preferred_username` without colliding; a name collision still gets a numbered slug (SEC-79). Preview shows the result for a typed sample or the admin's own profile — the sample never stands for `{sub}` or `{claim:…}` (Aurora stores no tokens, D-151); exact syntax in `API_CONTRACTS` C-523. (Phase 5, P5-UX-6, D-326, D-353, C-923) This template sets the workspace's **slug** (the form labels it "Workspace address"). The workspace's **name** is the person's own: the given name, else the first word of the full name, else the local part of the e-mail, as **"<First>'s workspace"** (phase 5, P5-REFINE-5, C-1064; a fixed rule with no setting, within the 80-character workspace-name cap), so a personal workspace reads "Bob's workspace" while its URL keeps the `{sub}` slug |
| **Starter grants** | org-scope credentials (LLM keys, secrets, connections with full access) granted automatically to the default agent of every new personal workspace — and, (phase 5, P5-REFINE-5, D-414, C-1061) to **every new hosted agent** of the default organization (a second agent, an agent in a shared workspace) in its creation transaction, and to **every hosted agent that already exists** when a save adds the grant (audited per agent and grant, `via` = `signin` \| `new_agent` \| `placement_save` \| `backfill`; removing a grant removes nothing) — so "bobj signs in → bobj workspace → Daneel can already answer" works with no further step. Each grant goes through the same grant path as any other (D-137, SEC-77), with the system as actor. (Phase 5, P5-UX-6, D-326, C-922) An org LLM key added in the setup wizard is a starter grant by default, and an instance admin can backfill starter grants into existing personal workspaces (`POST /v1/admin/placement/starter-grants/backfill`) |

**Behaviour.**
- Applied once per user at the first sign-in that creates the user, **after** invitation,
  role claims and JIT (§OIDC role claims step 6). In `open` mode it is what admits a new
  user; in `invite_only` and `sso_jit` it applies to users admitted by another rule (so
  invited people also get their personal workspace).
- Example: `bobj` signs in for the first time. He joins org *Users* as `member`, joins
  workspace *General* as `member`, and gets workspace *bobj* (slug `bobj`) with *Daneel*,
  which already holds the org's LiteLLM key. He lands on its Welcome page (`14 §Onboarding`).
- **The personal workspace is tied to the user id, never to its name or slug.** A
  workspace records `personal_owner_user_id`. Later sign-ins find it by that id; renaming
  the user or the workspace changes nothing. A name collision gets a numbered slug
  (`bobj-2`) and never attaches the user to an existing workspace (SEC-79). Empty or
  unusable template results fall back down the chain, then to `user-<short id>`.
- **Existing users** are not moved. When the admin turns personal workspaces on later,
  users without one get it at their next sign-in (idempotent, same rules). Orgs made by
  the old `personal_org` behaviour stay; their owner can delete them (`§Deletion
  semantics`). The admin page lists them ("12 personal orgs from before") so the admin
  can tell people.
- Placement creates an org membership, so it passes the default org's SCIM admission gate
  and seat cap like every other membership-creating path (`§SCIM`, "Admission gate and
  seat cap", D-179): in an `exclusive` org, or one at `max_members`, a new person is not
  placed, the refusal is audited (denied `member.add`, `path = placement`) and the
  sign-in goes on without a membership.
- Under `open`, mode `none` admits only users with an invitation, a mapped role claim or a
  `jit` org; others get `signup_closed`. Starter grants whose credential has gone away are
  skipped and audited; they never fail a sign-in (D-151, `API_CONTRACTS` C-524..C-527).
- A personal workspace is an ordinary workspace of the default org afterwards: its
  person always owns it (FIX-234, D-480 — the placement `personal_role` is retired), and
  only the person adds people to it (C-1161); org owners/admins administer it
  (freeze, delete, suspend) but have no access in it. Leaving the org follows
  `§Deletion semantics` and the offboarding views (RFE-021).
- Defaults: until an instance admin saves a placement, an instance behaves as today
  (`personal_org` under `open`, so nothing changes on upgrade), and the admin page
  shows a warning while that holds. The **instance setup wizard** (`14 §Onboarding`)
  asks for the placement before anything else and proposes `shared_org` with a personal
  workspace. Until a placement is first saved on an instance installed with this release or later, users
  who are not instance admins signing in under `open` are refused with `instance_setup_pending`
  ("This instance is being set up — try again shortly"; no user row is created); an administrator's own
  sign-in does not end that state (a persisted marker, `03 §instance_setup`, not "no organization exists").
  An instance that already had organizations or a placement when this release was installed is not
  pending.

## Instance admins

- `users.is_instance_admin` grants deployment-level powers: plugin packages,
  trusted publisher keys, host-claim decisions, connectors (provision tokens,
  approve manifests), runners (provision tokens), instance overview.
- Bootstrapped by `auth.instance_admins` (list of emails): on every sign-in, a
  user whose *verified* email is in the list gets the flag; removing an email
  from the list does **not** revoke (use `aurora-api admin revoke <email>`).
  (phase 1, RFE-004) "Sign-in" is an OIDC sign-in and "verified e-mail" is the
  ID token's `email` with `email_verified = true`; the flag therefore needs an
  IdP identity (and the IdP's MFA) like every other access.
- `aurora-api bootstrap-admin --email <e>`: phase 0 created a verified user with
  a printed one-time password-set link. **From phase 1** it creates (or updates)
  a **pre-provisioned** user with that e-mail — `email_verified_at` set,
  `is_instance_admin = true`, no password, no identity — and prints the sign-in
  URL `<external>/auth/login`. The person's first OIDC sign-in with that verified
  e-mail binds the identity to the user (*OIDC step 3*); no secret is printed
  and nothing can be used to sign in except the IdP. The command refuses to run
  when no OIDC provider is configured (`no_oidc_provider`).
- (phase 4, P4-IDP-1, D-139) A third source: an IdP role value mapped to
  `instance_admin` in the provider's `role_mappings` (`§OIDC role claims`). Unlike the
  e-mail list, this source **is** revoked by the sync when the value disappears from
  the token, at the next sign-in.
- Instance admin is **not** an org role: it grants no access to org data.
  (phase 5, P5-ADMDEL, D-234) The one exception is **removal**: an instance admin may
  delete any organization or any workspace (session only, the slug typed to confirm;
  (phase 5, FIX-157, D-317) the recent OIDC re-authentication it once required is removed),
  and to choose what to delete sees
  per-organization metadata — name, slug, frozen and ownerless state, member,
  workspace and agent counts — and each workspace's name, slug, personal marker and
  agent count (C-733). Never members' names, conversations, agents' configuration,
  credentials or any other content.
- (phase 5, SPEC-SETTINGS, D-195(b), D-236) **Instance settings**: instance admins edit
  the instance-wide settings on Admin › Settings (`15 §Instance settings`): governance and
  BYO floors, LLM endpoints, sign-in and OIDC providers, e-mail, secret stores, agent and
  operational defaults and limits. Every write needs a **session** (never an API key); (phase 5,
  FIX-157, D-317) the re-authentication within 600 s it once needed is removed, so no write answers
  412 `reauth_required`. It is
  security-critical audited with a before/after diff (§Audit) and is e-mailed to every
  instance admin; a key the deployment configuration sets is locked (409 `setting_locked`,
  SEC-89). **Break-glass** (D-238(b)): this e-mail list (`auth.instance_admins`) stays in the
  configuration and keeps granting the flag at sign-in, a provider defined in Helm keeps
  working whatever the stored settings say, and `aurora-api settings reset` restores any
  section from a shell on the deployment.

## Authentication

Phase 0 supported two sign-in methods: e-mail+password and OIDC. **From phase 1
(RFE-004, D-46) the only interactive sign-in is OIDC**; there is no local
credential at all. Rationale: instance admins approve plugins (arbitrary WASM and
egress), connectors, trusted keys and host claims, so a phished password must not
be enough; the organisation's IdP already enforces MFA, conditional access and
offboarding, and Aurora does not duplicate a weaker second factor. **API keys**
(`auk_`/`auo_`) and the **CLI device login** stay (the device approval step
requires an OIDC-authenticated browser session). Phase 0 subsections that
phase 1 removes are marked *(phase 0 only)*.

### Email and password *(phase 0 only; removed in phase 1, RFE-004)*

From phase 1 the routes `POST /v1/auth/signup`, `/v1/auth/login`,
`/v1/auth/verify-email[/resend]`, `/v1/auth/password/{forgot,reset,change}` answer
404, the dashboard pages `/auth/signup|forgot|reset|verify` do not exist,
the local password column was cleared by the phase-1 migration and dropped by
CONTRACT-001 (`15 §Upgrades`), and the `argon2`/common-password machinery is removed. The
phase-0 behaviour, for reference:

- Passwords: argon2id (m=19 MiB, t=2, p=1), min 12 chars, max 256; checked
  against a bundled top-10k common-password list.
- Email verification: `aui_` token, 24 h. Unverified users may sign in but
  cannot accept invitations, be auto-linked to chat platforms, or be bootstrap
  admins.
- Password reset: `aui_` token, 1 h; using it revokes all sessions.
- Email delivery: SMTP (`email.smtp_*`). When SMTP is not configured, emails
  are written to the API log at `INFO` with the link (dev mode) and the
  dashboard says so. (phase 1, RFE-004) E-mail remains in use for **invitations**
  and, from phase 2, approval notifications (RFE-011a); it is no longer used for
  verification or password reset.

### OIDC (SSO)

Configured per provider (`auth.oidc_providers[]`, see `15`): `id`,
`display_name`, `issuer`, `client_id`, `client_secret` (env reference),
`scopes` (default `openid email profile`), `require_email_verified` (default
`true`; **removed in phase 1** — an ID token without `email_verified = true` is
always refused with `email_unverified`, and a configuration that still sets
`false` fails startup naming the key), `allowed_email_domains` (optional),
`trusted_email_domains` (optional, D-118: exact domains the provider is
authoritative for; an `email` in one of them counts as verified even when the
ID token lacks `email_verified = true`, for IdPs that never send the claim.
Exact, case-insensitive domain match, no subdomains; any other address still
needs the claim. Only list domains whose mailboxes the provider's own accounts
own: a federated IdP that also admits external accounts must not let them
assert an address in the domain), (FIX-108, D-178 Q-R5-12) `link_existing_users`
(optional boolean: may a first sign-in through this provider link to an existing
account that was created through **another** provider with the same e-mail? Unset =
yes, except for a provider that lists `trusted_email_domains`, which is then
refused `email_linked_elsewhere`: its addresses are asserted by the operator, not
proven by an `email_verified` claim, so linking would take that account over;
accounts without any identity — `bootstrap-admin`, SCIM-provisioned — still bind by
the e-mail), `jit`
(optional: `{ org_slug, role: member|admin, workspace_slugs: [] }`; phase 2, RFE-012: optional `workspace_role: member|approver`, default `member`),
(phase 6, P6-PINGS, D-519(g), C-1183) `username_claim` (optional, default `preferred_username`: the
ID-token claim, a string of 1–255 characters after trimming, that holds the person's SSO username;
CERN's provider may name `cern_upn`). At **every** sign-in the value is written to
`user_identities.username` (a missing or invalid claim writes null); it is never used to find, link
or authenticate a user at sign-in. Its only reader is the SSO-username auto-link of a chat integration
(any connector, `13 §5.9`), which matches it case-insensitively against a platform username.
(phase 1, RFE-004) At least one provider MUST be configured, or startup fails
(`no_oidc_provider`) unless the development IdP is enabled
(*Development and end-to-end sign-in* below).
(phase 5, SET-4, D-235(b), D-237) **Providers are an instance setting** (section `sign_in`,
keyed list `auth.oidc_providers` by `id`): providers the configuration defines are locked and
shown "Managed by Helm"; instance admins add, edit and remove others on Admin › Sign-in with
the same fields, the client secret entered once and sealed (`instance_setting`, `08 §1`), never
shown again. "At least one provider" counts both sources: startup refuses a merged view with
none, and a write that would remove the last one is refused (422 `last_oidc_provider`). A
provider's `id` cannot change once saved (`user_identities.provider_id` refers to it; removing
a provider leaves its identities, which cannot sign in until a provider with that id returns);
the preview names the identities affected. The provider registry is rebuilt live. Provider-specific MFA/step-up is
the IdP's concern; Aurora requests `prompt=login&max_age=0` only for
re-authentication (below) and never assumes an `acr`/`amr` claim.

Flow:

1. `GET /v1/auth/oidc/{provider}/start?return_to=…` → 302 to the provider with
   PKCE (S256), `nonce`, and an **encrypted state** (AEAD, purpose `oidc-state`,
   TTL `OAUTH_STATE_TTL`) also set as a `__Host-aurora_oidc` cookie; `return_to`
   must be a same-origin path.
2. `GET /v1/auth/oidc/{provider}/callback` validates state == cookie, exchanges
   the code, verifies the ID token (issuer, audience, nonce, expiry, signature
   via discovery JWKS).
3. Identity resolution: `user_identities (provider_id, sub)` → user. Else, if
   the email is verified by the provider, link to the existing user with that
   email (this also binds a **pre-provisioned** user, e.g. from
   `bootstrap-admin`). Else create a user if the sign-up mode allows (or JIT
   applies). A user created here has `email_verified_at = now()` (the provider
   verified it) and no local password. A disabled user (`users.disabled_at`)
   is refused (`user_disabled`).
   (phase 5, P5-REFINE-5, D-407, C-1064) **The name comes from the sign-in until it is
   edited.** On every sign-in — a new person, an existing identity, and the e-mail bind
   of a bootstrap, invited or SCIM-provisioned account — a non-empty `name` claim
   (trimmed, no control or bidi characters, at most 80) that differs from
   `users.display_name` replaces it while `users.display_name_edited_at` is null; a
   missing `name` never overwrites one, and the e-mail's local part is used only for a
   **new** person who has none. A person's own edit (`PATCH /v1/me`, when the name
   changes) and a name a directory wrote (SCIM `displayName`) set
   `display_name_edited_at`, and the sign-in leaves that name alone from then on.
4. JIT: if the provider has a `jit` block, add membership with the configured
   role and workspace bindings. (FIX-108) JIT membership and bindings are applied
   on the sign-in that creates the user, and later only for an org the user has
   never been a member of: **a membership removed by an admin is not restored by
   JIT.** The mechanism is a removal marker per `(org, user)` (`org_member_removals`),
   written by the admin removal, consulted by JIT, and cleared when anything creates
   the membership again (an accepted invitation, an admin add, a claim, SCIM).
   Removals made before the marker existed leave none.
5. Create a session; 302 to `return_to`.

(phase 4, P4-GRP-2, D-132, SEC-73) **SCIM and sign-in.** SCIM provisions *directory
state* (users, memberships, groups); it never signs anybody in and is never evidence of
identity. A user pre-provisioned by SCIM is linked by step 3 exactly like a
`bootstrap-admin` user — **only** through the provider's verified e-mail (D-118 trusted
domains included) — and `externalId` is stored for the IdP's own correlation and is never
used to find, link or authenticate a user. Steps 3 and 4 also never **create or
reactivate a membership of an org that has a SCIM link for the user in state
`suspended` or `removed`** (the sign-in succeeds for other orgs; JIT and invitation
acceptance for that org are skipped, audited as refused), so a deprovisioned person cannot
re-enter through JIT while their IdP session lingers (*SCIM*).

**Re-authentication** (phase 1, RFE-004). `GET /v1/auth/oidc/{provider}/start?
return_to=…&reauth=1` sends `prompt=login` and `max_age=0`; on the callback the
core requires the same user, and a re-authentication is accepted only when the ID
token carries `auth_time` within 60 s (allowing clock skew, so a value up to 60 s in
the future passes and further ahead is refused); a missing claim is refused
`reauth_stale` (OIDC Core requires the claim once `max_age` is sent, so an IdP that
ignores `prompt=login` cannot let a stolen session stamp it). (Phase 5, FIX-152, D-305, C-890) The
`user.login` denial audited for `reauth_stale` records `auth_time_age_s` or `auth_time_missing`, so
an operator can tell a stale claim, a missing one and clock skew apart. Once the state has opened,
every failure of a re-authentication returns to `return_to` with `reauth_error=<code>`, where the page
shows it. The person is still signed in, so it does not go to the sign-in page. Then it stamps `sessions.reauth_at = now()`.
(Phase 5, FIX-157, D-317) **No operation requires a re-authentication any more.** Operations that
once required `reauth_at` within 10 minutes (account deletion, admin organization and workspace
delete, SCIM enable and token creation, instance settings writes and import, secret stores) no
longer check it and never answer 412 `reauth_required`; the dashboard shows no "Sign in again" step.
The cause: CERN SSO (Keycloak) sends no `auth_time` claim, even when `max_age=0` is asked
for, so the check could never pass. The flow above, `sessions.reauth_at` and C-890 stay, unused by
any operation, so a later step-up can reuse them.

**Session and IdP lifetime.** Aurora sessions are independent of the IdP session
(no back-channel logout in phase 1). Offboarding is therefore: disable/suspend in
Aurora (`users.disabled_at` or org suspension kills sessions and keys at once,
`SEC-21`/`SEC-29`) and/or shorten `auth.session_absolute_secs`; see `17 §Residual
risks`.

### OIDC role claims (phase 4, P4-IDP-1, D-139, SEC-78)

**Why.** The organization's IdP already knows who administers what: the owner's
production IdP (CERN SSO) assigns application roles to e-groups and puts them in the
token. Aurora should read those roles instead of having someone re-enter them in the
dashboard. Mapping groups to roles is the IdP's job; Aurora maps **role values** in
the token to **Aurora roles**.

**Configuration** (per provider in `auth.oidc_providers[]`, `15`; set in the **Helm
values** (`config.auth.oidc_providers`) like the rest of the provider, never editable in
the dashboard, because it can create instance admins and owners; the dashboard only
shows it, read-only — (phase 5, SET-4, D-235(b), D-237(g)) superseded: the mappings are part
of a provider and editable with it on Admin › Sign-in for providers not defined in Helm. Because
a mapping can create instance admins and owners, a change that adds or widens a mapping to
`instance_admin` or an org `owner`, or widens a JIT block, is flagged as a loosening in the
preview and confirmed before saving, and SEC-90's critical audit and admin
e-mail apply ((phase 5, FIX-157, D-317) its re-authentication is removed); the values a mapping grants are validated as today):

```yaml
auth:
  oidc_providers:
    - id: cern
      # ...issuer, client_id, ...
      role_claim: cern_roles            # dot path into the ID token, e.g. roles, groups,
                                        # resource_access.aurora.roles (Keycloak)
      role_claim_source: id_token       # id_token (default) | userinfo
      require_role: false               # true: a sign-in whose claim maps to nothing is refused
      role_mappings:
        - value: aurora-admins          # exact, case-sensitive match on one claim value
          instance_admin: true
        - value: aurora-users
          org: { slug: users, role: member }
        - value: it-ai-team
          org: { slug: it, role: owner }
          workspaces: [{ slug: infra, role: owner }, { slug: research, role: approver }]
```

- The claim may be an array of strings or a single string with space- or
  comma-separated values; anything else counts as no values (logged once per
  provider).
- One value may grant several things. Targets: `instance_admin`, an org role (`owner` |
  `admin` | `member`), and workspace roles (`owner` | `approver` | `member`) in that
  org's workspaces. An org or workspace named in a mapping that does not exist is created
  at the first sign-in that needs it (an org with the default workspace and default agent,
  `§Sign-up and organization creation`; a workspace with its default agent), so a fresh
  instance needs no hand-made orgs.
- Startup validation: unknown keys, duplicate values, an invalid role or slug, and
  `require_role: true` without `role_mappings` refuse startup naming the key.

**Behaviour at every sign-in** (not only the first):

1. Aurora computes the user's **claim-derived** assignments from the validated token
   (after step 2 of the flow, never from unvalidated data) and **syncs** them. Missing
   ones are added. Claim-derived ones whose value is gone are removed. Removing an org
   role drops the user to the strongest role they still hold from another source. If
   they have no other source, the membership is removed: it was the claim that admitted
   them. The sync never lifts a suspension, of a **suspended** workspace binding (FIX-261,
   D-501) or of a **suspended** org membership (FIX-256, D-492). When the claim behind a
   suspended row lapses, the row stays, still suspended, and becomes an ordinary manual
   row: it goes back to its base role, or to `member` when the claim had created it
   (audited like any other lapse, and logged with ids only). A claim that only weakens
   leaves a suspended row as it is. A returning claim never reactivates a suspended row.
   Only a person lifts a suspension (*Suspended in one workspace*). One exception to the
   conversion: a claim-sourced binding in a personal workspace is never unbound or lowered
   by the sync (FIX-244), so a suspended one there stays claim-managed.
2. Each assignment remembers its source (`idp:<provider>:<value>`). Roles given by hand
   (invitation, dashboard, JIT, SCIM, `bootstrap-admin`, `auth.instance_admins`) are
   **never** changed or removed by the sync, and the strongest source wins (as for
   groups, `§Groups`).
3. In the dashboard a claim-derived role shows a badge "From IdP role `aurora-admins`" and
   cannot be edited or removed there (the IdP is the source of truth). Org owners can
   still add a manual role on top.
4. **Last owner**: a sync never removes an org's last owner; it keeps the role, audits
   `org_role.idp_sync_blocked`, and shows a notice to instance admins.
5. `require_role: true` refuses a sign-in whose claim maps to nothing (`no_mapped_role`,
   no user row created). This lets an operator say "only people the IdP gave an Aurora
   role may enter".
6. Precedence when the user is new: invitation → role claims → provider `jit` →
   new-user placement (`§New-user placement`). They add up and never subtract.
7. **Owner-integrity floor** (FIX-050, D-165, C-630): after the sync's org
   step, an organization that any org-role mapping of the signing-in provider
   created or touched must not end the sign-in transaction without an active
   owner. If it would, the syncing user is promoted to `owner` (their
   claim-derived `idp_role`/`idp_source` stay; audited `member.update` with
   `reason: "ownerless_org"`). A suspended or absent membership is never
   promoted. The last-owner rule (4) then protects the floor like any other
   owner, and once the claim grants a real owner the sync demotes the floor
   member back to the claim's role. (Found as: org created by a `member`
   mapping, audit `member.add … "created_org": true`, and every gateway
   request of the org refused 407 — the gateway's credential lookup requires
   an active owner, `06 §Credential authentication`.)

**Timeliness.** Claims are read at sign-in, so a role removed in the IdP takes effect
at the user's next sign-in (bounded by `auth.session_absolute_secs`). For immediate
deprovisioning use SCIM (`§SCIM`) or disable the user; `17 §Residual risks` records it.

**Visibility.** The account page shows "Roles from your sign-in" (value → what it
granted). Instance admins see per user the last synced claim values and what they
mapped to. That is the claim debugger an operator needs when "it doesn't work".

**Audit** (security-critical): `instance_admin.grant|revoke`, `org_member.add|update|remove`
and `workspace_access.set|remove` rows written by the sync carry `actor_kind = service`,
`actor_label = idp:<provider>` and `metadata.claim_value`. (FIX-108) The admission of a
new user by a role claim (`user.admit_by_claim`, D-143) is security-critical too.

### Development and end-to-end sign-in (phase 1, RFE-004)

With OIDC-only there must be a way to sign in without a corporate IdP:

- **Dev IdP** — the existing mock IdP of `aurora-testkit` (`aurora_testkit::oidc`:
  discovery, JWKS, PKCE, nonce, configurable claims) is packaged as a tiny
  binary/image `aurora-dev-idp` (development and tests only; never in the Helm
  chart's default values). The kind dev stack runs it as the chart component `devIdp`
  (`deploy/kind/values-dev.yaml`, served through the Ingress at `/dev-idp`); `just dev`
  starts it as a host process on `:4107`. It serves a login page listing the users of a
  fixture file (`deploy/dev/dev-idp-users.json`, in the chart `devIdp.users`:
  `{ sub, email, name, email_verified }`) and signs in non-interactively when the
  authorize request carries `login_hint=<email>` of a listed user (used by Playwright and
  scripts). The dev stacks also set `AURORA_DEV_IDP_ALLOW_ANY_HINT=1` / `devIdp.allowAnyHint`,
  which accepts an unlisted hint (the e2e suites mint their own e-mails). `GET
  /v1/auth/oidc/{provider}/start` forwards an optional `login_hint=<email>` to the provider.
- **Wiring** — `auth.dev_idp.enabled = true` (default `false`) registers the extra
  provider `id = "dev"`, `display_name = "Development sign-in"`,
  `issuer = auth.dev_idp.issuer`, with a fixed development client. Startup logs a
  prominent warning, the dashboard login page shows a banner, and startup
  **refuses** the combination when `server.external_url` is https on a
  non-loopback host or is not one of `localhost`, `*.localhost`, `127.0.0.1`,
  `[::1]` — the dev IdP can never be exposed by accident.
- **Tests** — unit/service suites use the in-process `aurora_testkit::oidc` mock
  and a helper `sign_in(email)` that drives the real start/callback and returns
  the session cookie; **headless suites authenticate with API keys** and never
  touch OIDC. e2e (Playwright, `scripts/e2e/*`) signs in through the dev IdP with
  `login_hint`. The IdP mock can issue `email_verified = false`, wrong
  nonce/audience, expired tokens and `auth_time` values to prove the refusals.

### Sessions

- Cookie `aurora_session` = `aus_` token; `HttpOnly`, `SameSite=Lax`,
  `Path=/`, `Secure` when the external URL is https. Stored hashed in
  `sessions`. (phase 4, P4-PRV-2) It is **host-only: it never has a `Domain`
  attribute** (an invariant, `§Preview access`), so no other host, preview hostnames included, ever receives it.
- (phase 5, SET-4) `auth.session_idle_secs` / `auth.session_absolute_secs` are instance
  settings: a shorter value applies to existing sessions at their next request
  (the expiry is the earlier of the stored one and the one the new value gives), a longer one
  only to sessions created afterwards.
- Idle expiry `SESSION_IDLE`, absolute `SESSION_ABSOLUTE`. Revocation is
  immediate (every request reads the session row; a 30 s in-process cache keyed
  by token hash is allowed, flushed on sign-out by `NOTIFY`).
- "Sign out other sessions" revokes all of the user's sessions except current.
- **CSRF**: every cookie-authenticated request with an unsafe method MUST carry
  an `Origin` header equal to the external origin (or one of
  `auth.trusted_origins`); otherwise 403 `csrf_rejected`. JSON bodies only
  (`Content-Type: application/json`) except multipart upload routes, which are
  covered by the same Origin check.

### API keys

- `auk_` workspace key: confined to its workspace; workspace routes infer the
  workspace from the key.
- `auo_` org key: acts with its owner's rights (FIX-234, C-1160: the owner's
  **own** workspace access — an organization role grants the key nothing);
  workspace routes require `X-Workspace-Id` (or the workspace in the path)
  and answer 403 `workspace_access_required` when the owner has no own
  access. The administer routes work with an org key of an org owner/admin,
  except a self-grant (C-1161 needs a session).
- `Authorization: Bearer <key>`. A request that presents an Aurora bearer
  prefix commits to key auth: failure is 401, never a fall-through to cookies.
- Liveness: a key is dead when revoked, expired, or its owner is no longer an
  *active* org member (checked on every request; cached ≤30 s).
- A key acts with **the owner's** current permissions intersected with the key's
  scope. Service keys (`kind = service`) are minted by platform features
  (none in phase 0 beyond tests) and hidden from personal key lists.
- Session-only routes (refuse API keys with 403 `session_required`): delete
  account, change password *(phase 0 only)*, sign out other sessions, accept
  invitation, create API keys, approve a CLI login. (phase 1, RFE-004) Delete
  account additionally needed a recent re-authentication; (phase 5, FIX-157, D-317) that
  requirement is removed (above).

### CLI login (device flow)

1. `POST /v1/auth/cli` → `{ device_code, user_code, verification_url, interval, expires_in }`.
2. The person opens `<external>/auth/cli?code=ABCD-EFGH`, signs in (phase 1:
   through OIDC, returning to this page), chooses a workspace, approves.
   (FIX-108) The approval screen first shows what the code asks for, read with
   `GET /v1/auth/cli/pending?code=` (session only): the requesting **hostname**
   (as reported by the program: unverified), the **start time** and a **coarse
   address** (IPv4 /24, IPv6 /48, from the request to `POST /v1/auth/cli`), and it
   states that approval creates a key that acts as the approver and when it expires.
3. CLI polls `POST /v1/auth/cli/token { device_code }` → `authorization_pending`
   | `{ api_key, workspace }` once (status → `consumed`). The key is a `user`
   workspace key named `CLI on <hostname>`. (D-178, Q-R5-16) It **expires** after
   `auth.cli_key_ttl_days` (default 90; `0` = never). Keys minted before the setting
   have no expiry and keep working until revoked (no migration).

### Rate limits (auth)

In-memory token buckets per API replica, keyed by client IP (from
`X-Forwarded-For` as **set** by the edge proxy; the edge MUST overwrite, not
append) and by email: sign-in 10/min/IP and 5/min/email; sign-up 5/h/IP;
reset 3/h/email *(all phase 0 only)*; CLI token polling governed by `interval`
(`slow_down` error). (phase 1, RFE-004) Replaced by: OIDC `start` and `callback`
`OIDC_AUTH_RATE` (20/min/IP each) and CLI token polling as before. The general
per-principal API limiter of phase 2 (RFE-017, `05 §Conventions`) applies to every
authenticated request on top of these and returns the same 429 + `retry-after` shape.
(phase 4, P4-CNT, D-119) These per-IP and per-e-mail buckets are **in memory per
replica by default** and **shared across API replicas** with
`ratelimit.counters.backend = postgres | redis`; they are the class `security` of
`05 §Conventions` *Shared counters*: if the backend is unreachable they fall back
to the per-replica bucket (`local`, the default) or refuse with 503
`counter_unavailable` (`closed`), and never fail open (SEC-62). IP and e-mail
values are stored only as keyed hashes.

## Authorization

### Roles

| Layer | Values | Notes |
|-------|--------|-------|
| Org role | `owner` > `admin` > `member` | Always enforced. |
| Membership status | `active`, `suspended`, `pending` (phase 4, D-175) | Suspended = non-member for **every** check including API keys, channel clicks, schedules. `pending` (SCIM prepared it for an existing account; becomes `active` only in that person's next verified sign-in) is the same: a non-member for every check, but it counts against the seat cap and may sit in SCIM groups. An admin can neither set nor leave `pending` (409 `member_pending`), only remove the member. (Phase 5, FIX-185, D-401) Suspending a member (`PATCH /v1/orgs/{org}/members/{user}`) ends their queued and live speaker turns in every workspace of the org in the same transaction: `aborted`, `error_code = user_suspended`, notice "This turn was stopped: the person was suspended in this organization." Restoring starts nothing. |
| Workspace access | `owner`, `member` — phase 0/1. **From phase 2 (RFE-012): `owner` > `approver` > `member`** | An organization role grants **no** workspace right (FIX-234, D-477): org owners and admins *administer* every workspace of their org (`can_administer` below), they do not *use* it. `approver` is one deliberate notch between chatting and owning: it adds the authority to decide approvals. |
| Group (phase 4, P4-GRP-1) | member of zero or more org groups | A group can hold workspace roles (`owner`, `approver`, `member`) and map to an org role (`admin`, `member`; never `owner`). The **effective** role is the strongest of the direct and group-derived ones, see *Groups* below. A group never creates membership. |
| Freeze state (phase 2, RFE-006) | not frozen / `frozen` — per **agent**, **workspace** and **organization** | A reversible, audited emergency switch, see *Freeze* below. |

### The access law

`can_use(user, workspace)` is true iff: the workspace exists **and** the user
has an `active` membership in its org **and** an access row exists in their own
right — an active direct `workspace_access` row or an active group binding (the
`own_workspace_access` view). An org role is not a row (FIX-234, D-477).
`can_own(user, workspace)` is the same with the binding's role `owner`.

`can_administer(user, workspace)` (FIX-234, D-477) is the narrow right an
organization role keeps: true with own-right `owner` on the workspace, or as an
active effective org owner or admin of its org. It covers managing the
workspace's people (personal workspaces excepted, see *Workspace access by
e-mail*), freezing, deleting the workspace, reassigning its automations, reading
its metadata, and the organization's own accounts. On every other workspace
route an administrator without own access gets 403 `workspace_access_required` —
an org role never substitutes for a binding.

**Suspended in one workspace** (phase 5, P5-APIGAP-4, D-399, C-1051, SEC-138). A
workspace owner can suspend a person's direct binding in that workspace
(`workspace_access.status = suspended`; `PATCH /v1/workspaces/{ws}/access/{user}`). The
organization-wide suspension (*Roles*), scoped to one workspace: the person is a
non-member of **that** workspace for every check, so "a `workspace_access` row exists"
above means an **active** row, and a suspended person also derives nothing from their
groups' bindings on that workspace. An org role is no protection (FIX-234, D-477): an
administrator's *real* binding suspends like anyone's, and there is no `implicit_access`
refusal any more; nobody can suspend themselves, an IdP-claimed binding
or the last active owner. A personal workspace's person is never suspended there
(409 `personal_workspace_person`). The suspension ends at once: the person's queued and live
speaker turns in the workspace end `aborted` (`user_suspended`), gateways drop their
identities (`user` scope) and their open streams re-authorize; terminal, SSH, Files and
preview sessions end at their next access re-check. It keeps the binding and role, their
sessions (other workspaces and orgs are unaffected), API keys (refused, not revoked),
and everything they own. Restoring sets the row `active` again. Only a person lifts a
suspension, through the restore or remove routes and their rules (D-501): the sign-in claim
sync leaves the row alone, and removing the person from the organization keeps it, so it
still applies if they join again. While the person is not an active member of the org, the
binding is not addressable: `PATCH` and `DELETE` answer 404 before any change, like an
unknown binding (FIX-256, D-492).

**The same rule for the organization** (FIX-256, D-492). A suspended org membership is
lifted only by a person through the API's rules, never by the identity provider's sync:
the sign-in claim sync neither removes nor reactivates it (*OIDC role claims*, step 1),
and a SCIM `DELETE`, or a SCIM link moved to another account, keeps a membership whose
suspension SCIM did not make, suspended (*SCIM*, Deprovisioning). An administrator can still restore or remove such a
member.

**Current behaviour at the edges** of both rules:
- a stronger claim still raises the role stored on a suspended **workspace binding** (it
  grants nothing until someone restores it, and the restore then gives the raised role);
  a suspended org membership's role is not changed by a returning or stronger claim;
- a suspension does not follow a person to a **new user row** (the account deleted and
  made again, or a SCIM link moved to another user). The **old** account keeps it: a move
  leaves a membership SCIM did not suspend in place, suspended, as a `DELETE` does, so a
  link moved back finds it still suspended;
- account deletion's "sole personal workspace" check counts a kept binding like any other
  person's binding.

Audit:
`workspace_access.suspend|restore` (critical). The single SQL definition is the
`effective_workspace_access` view; the gateway role's `can_use` restates it, and a
source-scan guard (`aurora-db` `membership_queries`) lists every other raw reader of the
binding tables.

**Access in one's own right** (FIX-230, D-473, C-1157; the whole law since FIX-234). The view
`own_workspace_access (workspace_id, org_id, user_id, role)` is the single definition of the
access a person holds themselves: an active direct binding (manual or IdP-claimed) or an active
group binding (the strongest role), while an active org member and not suspended in the
workspace. Since FIX-234 (D-477) `effective_workspace_access` is exactly this view — one
migration replaced its definition; both names stay, and an IT pins them equal. An org role or
an `admin` group mapping is not a workspace-access source anywhere.
`authz::own_access(user, ws)` reads it. It decides what **chat offers or
picks by itself** (the DM agent, the `agents`/`use` commands, the link and account pages' lists
and their server rule, the binding picker): "your agents" — and, since FIX-234, every
authorization check (`can_use`, `can_own`) with it. The view joins people tables: only API code
reads it, never a shared function the gateway runs (the gateway's `can_use` restates it).

**The turn's person** (phase 5, P5-PERSON, D-402, C-1052, SEC-139). The person a turn runs
for is its person speaker (doors `web`, `api`, `thread`), or on a schedule turn the
schedule's creator; webhook, watch, peer, eval and system turns and creator-less schedules
have none. They count only while not disabled, an active org member **and** holding
`can_use` on the agent's workspace (so a workspace suspension, SEC-138, ends it). One
function (`domains/people/turn_person.rs`) serves the turn context block, `send_message`
to `"me"` and calendar invitations (SEC-108). Three rules follow from it:
- **The block names no one but the turn's person.** The turn context block (`10 §Turn
  context`, C-1053) is built at dispatch from server rows only (the person's account, the
  schedule, the link, the binding), never from the message text or anything the agent
  wrote, and never stored. Its `Working for` line exists only when there is a person, and
  is that person's own display name, verified e-mail and cached handle; a thread author
  without a link is a `Speaker` label only. Every value is one clamped line with `<`/`>`
  removed, so no name can close the block or forge another line.
- **No e-mail in a group space.** The e-mail is left out whenever the turn's conversation
  is a group space (the conversation's kind, or its door's/latest thread link, is
  `group`), because other readers of that space may not be workspace members. It is also
  left out while unverified.
- **`me` reaches only that person.** `send_message` `to: "me"` resolves to the turn's
  person's own `user_links` row on the chosen integration and nothing else; with no person
  it is refused (`no_person`), with no link `not_linked`. The usual reach check and the
  `ask` approval are skipped for it (the person is the one the turn runs for and holds
  `can_use`); `proactive_messaging = off` still refuses outside the person's own DM thread.
  Every other `to` form keeps reach and approval.

**`can_approve`** (phase 2, RFE-012, D-55): `can_approve(user, workspace)` is the
same with workspace role `owner` **or** `approver` — in their own right since
FIX-234 (D-477): an organization role no longer decides. The
hierarchy is `can_own ⊂ can_approve ⊂ can_use`. A plain `member` chats with the
agents, reads what `can_see_conversation` allows and operates agents (memory,
skills, schedules, …) but **cannot decide gateway approvals, action approvals or
agent-link requests** — approval authority is the crown jewel of the product and
no longer comes with the cheapest role. `can_approve` is implemented once in
`aurora-db::authz` with the others and used by every decision surface: HTTP
routes, channel clicks and `approve <code>` commands, batch decisions, long-polls
and SSE feeds. There is no separation-of-duties rule: an approver may decide a
request their own turn caused.

The access law is implemented once (`aurora-db::authz`) and used by every
surface: HTTP routes, channel speakers and clickers, approvals, schedule and
webhook fire-time checks, peer messaging.

(phase 4, P4-GRP-1, D-130) **Groups extend the law without changing its shape.** In
the three definitions above, "the user's org role" means the **effective org role**
and "a `workspace_access` row exists / workspace role" means the **effective
workspace role**, both defined in *Groups* below (the strongest of the direct and the
group-derived value). With no groups in the database the result is exactly the
phase 0–3 result. Nothing else in this section changes: `can_approve`,
`can_see_conversation` and every other predicate are built from `can_use` / `can_own`.

**Conversation visibility** (phase 1, RFE-009, D-47). Phase 0 gated transcript
reads by `can_use` alone, so every workspace member could read every other
member's `direct` (1:1) conversation with an agent, including DMs sent from a
chat platform. From phase 1, `can_see_conversation(user, conversation)` — also in
`aurora-db::authz`, applied by every surface that names or returns a
conversation — is true iff:

- the conversation's kind is **not** `direct`, and `can_use(user, workspace)`
  (unchanged); or
- the kind is `direct` and **either** `user = conversation.direct_user_id` **and**
  `can_use(user, workspace)` (a person who lost access to the workspace stops
  seeing even their own direct conversation), **or** `can_own(user, workspace)`
  (workspace owners in their own right, who need repair access; FIX-234, D-477:
  an organization role is no longer an owner).

Writing into a `direct` conversation (posting messages, uploading attachments for
it) is the direct user's alone: a workspace owner who is not that user can
**read** it and can **abort/send-now** its turns and (from phase 2, RFE-010)
archive, delete or redact it, but cannot post as that person (403
`direct_conversation_forbidden`). An owner reading another person's direct
conversation writes an audit row `conversation.owner_view` (once per actor,
conversation and hour; best-effort).

(phase 1, RFE-009, D-47 clarification C) Conversation visibility is evaluated within
the conversation's own workspace. A row in another workspace that merely references the
conversation (the target side of a cross-workspace action approval, `07 §Action
approvals`) is governed by its own workspace's law and carries the reference redacted
(`null` + `conversation_hidden: true`); its decider never receives the conversation id or
the frozen payload.

### Permission matrix

| Action | Required |
|--------|----------|
| Org settings, delete org, transfer ownership | org `owner` |
| Members, invitations, role changes (admins cannot touch owners or grant `owner`) | org `owner`/`admin` |
| Org policy, org secrets/connections/OAuth clients, org skills, app availability, **org governance** (LLM and egress), org API keys, channel integrations | org `owner`/`admin` |
| Org LLM keys | org `owner`/`admin`, **and** org governance permits `organization`-scoped keys for that endpoint (`08 §11`) |
| Read effective governance | any active org member |
| Org audit log | org `owner`/`admin` |
| Create workspace | org `owner`/`admin`, or any member if `organizations.settings.members_can_create_workspaces` (default `true`) |
| Workspace settings (name, timezone, memory language) | own `can_own`; `GET /v1/workspaces/{ws}` answers for `can_administer` too (`my_role` null, `administers: true`, `audience`); **delete workspace** `can_administer` (FIX-234, C-1160; the typed slug confirms) |
| Workspace secrets, connections, grants, workspace policy (incl. the workspace uncredentialed default), workspace API keys | own `can_own` (FIX-234: an organization role grants none; org-scope connections' grants and limit-preview are the org's owners/admins) |
| Add a person to the workspace by e-mail, list and remove the people waiting for their first sign-in (`POST …/access/by-email`, `GET …/access/pending`, `DELETE …/access/pending/{id}`; P5-UX-5, C-919, C-920, SEC-128): never lists or searches the organization's people, never creates an invitation or a membership | `can_administer` (FIX-234, C-1160); **personal workspace:** only its person adds, while they hold own `can_own` — anyone else gets 403 `personal_workspace_owner_only` (C-1161). **Self-grant (C-1161):** an administrator giving *themselves* access or a raise needs a session (403 `session_required` with a key), writes the critical `workspace_access.self_grant` row and notifies the other owners |
| Workspace access bindings: list, bind, change a binding, suspend/restore, remove (phase 2, RFE-012: including granting `approver`) | `can_administer` (FIX-234, C-1160); a personal workspace's adds and raises are its person's alone and the person is never lowered, suspended or removed there (409 `personal_workspace_person`) |
| Read the **published** Internet access of the workspace (rules and defaults of the active generation; `GET /v1/workspaces/{ws}/internet-access`, FIX-164, D-365; read-only, an exception to the row above) | `can_use` |
| Workspace LLM keys | `can_own`, **and** org governance permits `workspace`-scoped keys for that endpoint, **and** the key's origin complies (`08 §11`) |
| Space bindings for an agent of the workspace | `can_own` |
| (phase 6, P6-CHL-1, D-534, D-536, C-1224, C-1225, SEC-184) **Where agents answer**: the instance's allow and deny entries and member limit (setting `channels.max_members`) | instance admin (session only) |
| The organization's allow and deny entries and member limit (`/v1/orgs/{org}/channel-space-rules`, `PATCH /v1/orgs/{org}` `settings.channel_max_members`) | org `owner`/`admin` |
| A workspace's or an agent's allow and deny entries and member limit (`/v1/workspaces/{ws}/channel-space-rules`, `/v1/agents/{agent}/channel-space-rules`, `channel_max_members` on both `PATCH`es); the agent's effective rule (`GET /v1/agents/{agent}/channel-rules`) | `can_own` in the workspace's own right (D-473); an organization role grants none, and the rest of the agent's `PATCH` stays `can_use` |
| The picker of those lists (`GET /v1/integrations/{id}/spaces?for=rules`) | anyone who may edit one of them for the integration: instance admin; org `owner`/`admin` of an organization it serves; own `can_own` on a workspace of one |
| Attach a chat presence to an agent, re-attach it (`POST /v1/agents/{agent}/presences`, `POST /v1/presences/{id}/reattach`); detach it (`DELETE /v1/presences/{id}`) | (phase 6, P6-PINGS, D-493(e), D-519(e), C-1182) **An attach that widens who can give the agent work needs `can_own`** of the agent's workspace in their own right (FIX-234); one that does not stays `can_use`; the same on every integration, Mattermost included. A **dedicated** presence (the agent's own channel bot or tracker account: anyone who reaches it can ask) widens it: attach and re-attach need `can_own` (phase 0–5: `can_use`), else 403 `presence_attach_owner_only`. A **shared** presence (the integration's shared bot, which reaches only people for whom the agent is their own, and spaces an owner bound) does not: `can_use`, through the attach route and the implicit attach of the link page's agent choice and `PUT /v1/me/dm-defaults` (FIX-220, unchanged). **Presences attached before the change stay**; only new attaches and re-attaches are checked. A connection-backed attach also passes the C-504 give check for an existing connection, and its grant goes through the one grant writer. Change a presence's `setup` (`PATCH /v1/presences/{id}`, the Jira projects): the attach rule. Detach: `can_use`. **Never an agent tool** |
| Turn on the SSO-username auto-link of a chat integration (any connector, D-519(e)) and choose its identity provider (`config.sso_username_autolink`, `config.identity_provider`; phase 6, P6-PINGS, C-1183) | org `owner`/`admin` (critical audit `channel_integration.username_autolink_enable\|disable`); (phase 6, P6-INSTCHAT) instance admin on an instance integration |
| (phase 6, P6-INSTCHAT, D-532, D-533, C-1216..C-1219) Connect a chat platform tenant or tracker server for every organization or selected ones, change which organizations it serves, promote an organization's integration, edit or delete an instance integration, create or delete links on it | instance admin |
| (phase 6, P6-INSTCHAT, C-1217) Switch an instance integration off (or back on) for the organization ("Use in <Org>"; tighten-only) | org `owner`/`admin` |
| Create/edit/delete agents, brief, model, avatar; memory; agent-tier skills; helper files of an agent (list, read, remove — P6-TPL-6, C-1143); schedules; webhooks; restart sandbox | `can_use` |
| Create an agent **from a template** (`POST /v1/workspaces/{ws}/agents/from-template`); read its template provenance (`GET /v1/agents/{agent}/template`), apply an offered update (`POST …/template/apply`), detach (`DELETE …/template`) (phase 6, P6-TPL-3, C-1111/C-1112) | `can_use` of the workspace; the create's account choices additionally pass the C-504 give check (only connections the caller may give, and `active`) |
| Create/edit/delete **workspace-tier skills** (phase 3, RFE-020); read them | `can_own` to write (own right, FIX-234); read: `can_use` |
| Create a **BYO** agent; regenerate a BYO agent's token (phase 2, RFE-025) | phase 0/1: `can_use`. **From phase 2: by the effective BYO posture** (`08 §11.9`): `enabled` → `can_use`; `owners_only` (default) → `can_own`; `disabled` → nobody |
| Edit a BYO agent's source CIDR list and "require context credentials" setting (phase 2, RFE-025) | `can_own` |
| Workspace BYO posture (phase 2, RFE-025) | `can_own` (tighten-only) |
| Org BYO posture, org default source CIDRs, org require-context default (phase 2, RFE-025) | org `owner`/`admin` (through governance, `governance.update`) |
| List BYO agent tokens (expiry, last use, stale) of a workspace / of an org (phase 3, RFE-013) | workspace: `can_administer` (FIX-234, C-1160) / org: org `owner`/`admin`; org maximum age of agent tokens: org `owner`/`admin` through governance (`governance.update`, which records the retrofit) |
| Chat with agents, read transcripts, upload attachments | `can_use`; (phase 1, RFE-009) for `direct` conversations: the direct user (read + write) and `can_own` (read, abort/send-now only) — `can_see_conversation` |
| **Emergency read access**: open it on a workspace (reason, 1–24 h), end it, read its history (phase 5, FIX-236, D-478, C-1164, `§Emergency read access`) | open and end: a **session** of an active effective org **owner** of the workspace's organization (an org admin, a member, an instance admin who is not an org owner and every API key are refused); history lists: own access or `can_administer` (workspace), org `owner`/`admin` (org) |
| **Read through an active emergency grant** (the C-1165 list: the workspace, its agents, the conversation lists and content reads, attachments, export, search, activity, memory, schedules, webhooks, skills, the people list) (phase 5, FIX-236, C-1165) | the caller's own access, **or** an active emergency grant in a session (`ReadAuth`); every other workspace route refuses an emergency session, and every conversation content read is recorded before the body |
| Decide gateway approvals, action approvals and agent-link requests for agents of the workspace; read the approvals feed (pending, history, long-poll, SSE) | phase 0/1: `can_use`. **From phase 2 (RFE-012): `can_approve`** (a plain member sees an approval waiting inline in their own visible conversation, read-only, but not the feed and cannot decide); (phase 1, RFE-009) an approval that names a `direct` conversation is visible and decidable only by callers who `can_see_conversation` it (so: the direct user and `can_own`) |
| Archive/unarchive a conversation (phase 2, RFE-010) | `can_see_conversation` and, for non-direct kinds, `can_use` |
| Delete a conversation; redact transcript events; export a conversation (phase 2, RFE-010) | `direct`: its user or `can_own`; other kinds: `can_own` (redaction also: the event's turn author; export: not the turn author); always subject to `can_see_conversation` |
| Org retention settings (phase 2, RFE-010/015) | org `owner`/`admin` (`retention.update`, security-critical) |
| Read activity (request log) of the workspace | `can_use`; (phase 1, RFE-009) rows whose conversation is a `direct` conversation the caller cannot see are **omitted** (owners see all) |
| Reassign a schedule/webhook creator, set its anchor, bulk reassign; read the offboarding view of a workspace binding (phase 2, RFE-021) | `can_administer` (FIX-234, D-477; the offboarding view of an **org** member: org `owner`/`admin`) |
| Freeze / unfreeze an **agent** (phase 2, RFE-006) | `can_administer` (FIX-234, D-477); lifting a freeze imposed by a higher authority needs that authority (below) |
| Freeze / unfreeze a **workspace** (phase 2, RFE-006) | `can_administer` (FIX-234, D-477: own-right owner or org owner/admin); same lifting rule |
| Freeze / unfreeze an **organization** (phase 2, RFE-006) | org `owner`, or instance admin |
| Delete any **organization** or **workspace**; list organizations with their counts and an organization's workspaces (phase 5, P5-ADMDEL, D-234, C-733) | instance admin (session only; the typed slug confirms the deletes; (phase 5, FIX-157, D-317) no re-authentication) |
| Create, rename, delete a group; add/remove members of a `manual` group; set or clear a group's org-role mapping (phase 4, P4-GRP-1) | org `owner`/`admin` (a mapping to `admin` is as powerful as granting `admin` by role change, which admins may already do; `owner` can never be mapped) |
| List groups with names, source and member counts; read a group's members (phase 4, P4-GRP-1) | members and the impact view: org `owner`/`admin`; names and counts only (for the binding picker): `can_own` of any workspace of the org; a member sees only the groups they belong to (`/v1/me`) |
| Bind / unbind / change the role of a **group** on a workspace, read the workspace's group bindings and the group-derived members (phase 4, P4-GRP-1) | `can_own` of the workspace (the same authority as user bindings, including granting `owner`); the group must belong to the workspace's org |
| Register a Web Push subscription for the caller's browser, list, pause, remove one's own, send oneself a test (phase 5 (D-138, moved from phase 4), RFE-011b) | any signed-in user, own subscriptions only; session only (an API key cannot register a browser); a push is delivered only to the live session that registered it; (P4-011B spec batch, D-266(c)) revoking a session deletes its subscriptions, and a silent re-bind to a new session works only for an endpoint already registered to the same person |
| Enable SCIM and set its e-mail domains / `exclusive`; create, list, revoke SCIM tokens; read Directory sync status (phase 4, P4-GRP-2) | org `owner` only; session only; (phase 5, FIX-157, D-317) no re-authentication (enabling and token creation once needed one) |
| Switch **Port previews** on or off for the org (`settings.previews_enabled`, default off) (phase 4, P4-PRV-1) | org `owner`/`admin` (`org.previews.update`, security-critical) |
| Switch **calendar invitations** (the agent tools that e-mail the person an invitation) on or off for the org (`settings.calendar_invitations_enabled`, default on) (phase 5, P5-CALINV, C-844) | org `owner` (`org.update`, `10 §Calendar invitations`) |
| Create, pause/resume, change the start command of, delete a preview share; list the agent's shares; start the app now (phase 4, P4-PRV-1) | `can_use` of the agent's workspace, session or API key; **never an agent tool**; BYO agents have none; frozen agent: 423 |
| Open a preview in the browser (phase 4, P4-PRV-2) | a **live dashboard session** of a user for whom `can_use(workspace)` holds, re-checked at least every `PREVIEW_AUTH_CACHE` (15 s); never an API key, never an agent credential, no other visibility (`04 §Preview access`) |
| Register, rename, delete one's own **SSH public keys** (phase 5, P4-SSH-1, D-239) | any signed-in user, own keys only; **session only** (403 `session_required` for API keys, like creating an API key); no re-authentication (the terminal needs none either) |
| Mint an **SSH user certificate** for an agent; connect to its sandbox over SSH (phase 5, P4-SSH-1/2, D-239) | the web terminal's rule, unchanged: `can_use` of the agent's workspace, hosted agents only, agent not frozen, instance `ssh.enabled`; session or the user's own API key for the mint (never a service key or an agent credential), re-checked by the API at session open, channel open and every heartbeat (`§SSH access`); **never an agent tool** |
| Browse, download, upload, create, rename, delete and edit files under the agent's `/workspace` (**Files** page; phase 5, P5-FILES-1, D-316) | the web terminal's rule, unchanged: `can_use` of the agent's workspace, hosted agents only, agent not frozen (423, no read access either), instance `terminal.enabled`; **session only**, re-checked at every request; `/workspace/.aurora` read-only; **never an agent tool** |
| Read, create, edit and delete one's eval questions and eval schedules, read results, start and cancel eval runs (phase 5, P4-EVAL, D-289) | `can_use` of the agent's workspace (session or API key); hosted agents only; frozen agent: 423 for starts; **never an agent tool**; expected answers and answers are agent-audience data (SEC-116); deleting a run `can_own` (`10 §Evals`, Q-EVAL-1) |
| Set or clear an agent's eval **judge key** and the regression notice setting (phase 5, P4-EVAL, D-292, C-863) | `can_own` of the agent's workspace; the key must be granted to the agent and admitted by governance (SEC-115); session only |
| List and disconnect SSH sessions (phase 5, P4-SSH-2) | one's own: the session's person; all sessions of an agent: `can_own` of its workspace; terminator replicas: instance admin |
| Create, edit, pause, delete a **skill library**; "Check now"; read library settings and status; check an address before saving (phase 4, P4-GSL; P5-SKLIB-1: no connection, any https git address, an optional sealed token) | org `owner`/`admin` for the organization's own libraries |
| Create, edit, pause, delete an **instance skill library**; "Check now"; set or change its token; list them with totals (`/v1/admin/skill-libraries`, `/v1/skill-libraries/{id}`) (phase 5, P5-SKLIB-2, D-449, SEC-149) | **instance admin, session only** (an API key never, not even an instance admin's); org owners/admins and everyone else get **404** for an instance library (never 403: ids are not confirmed). An org owner/admin may *read* an instance library's view for their own organization with `?org=` (that organization's numbers only) |
| Browse a skill library's catalogue and read one skill at a commit (phase 4, P4-GSL) | any user who `can_use` a workspace of the org (names, descriptions and content an agent could be told; nothing is stored). An **instance library** is browsed *as* an organization (`?org=`, required): the caller must be able to use a workspace of it, else 404; `added` lists only that organization's skills the caller can see |
| Add a library skill to an agent / a workspace / the org; approve, reject a proposed library update; detach; remove (phase 4, P4-GSL) | the **tier's write authority**, unchanged from manual skills (SEC-56): agent `can_use`, workspace `can_own`, org `owner`/`admin`; **never an agent tool**; session or API key for adds, **session only** for approve/reject/detach |
| Plugins, trusted keys, host claims, connectors, runners | instance admin |
| Tool problems (phase 6, P6-FRICTION, D-472(c), D-526, D-527, C-1196..C-1205, SEC-181): read the instance's issues, triage them on the instance dashboard, edit, merge, split, delete, export; publish a known issue | instance admin (publishing: session only). Report **text** only from organizations that share (`settings.share_tool_problems`, at filing and now); never an organization's content otherwise |
| Tool problems of the organization: read the issues its agents reported with its own reports and the instance's status, export (no triage since FIX-363, D-584, C-1274) | org `owner`/`admin` (own right; an instance admin without that role: 404). Never another organization's text or name, never the instance's notes; never triage, merge, split, delete, edit or publish |
| Share the organization's tool-problem report text with instance admins (`settings.share_tool_problems`, default on) | org `owner`/`admin` (critical audit `org.tool_problems_sharing.update`) |

Org admins/owners can therefore always repair a workspace; members of a shared
workspace can operate its agents but not change what credentials they hold.

### Fire-time authority

Schedules, webhooks, peer tasks and reach decisions store their **creator**.
At every fire the access law is re-checked for that creator on the agent's
workspace; if it fails the item is disabled with `disabled_reason =
authorization` and the origin conversation receives a notice.

(phase 6, P6-XORG-1, D-543, D-549, SEC-190) A peer task between agents of **two organizations** re-checks, at every fire
(when it opens, when a queued one is promoted, at every wake), more than this: both organizations still allow links with each
other (`cross_org_allowed`), the receiving side's governance gate still passes, and the requester (the creator) still has
access **in their own right** to **both** workspaces; an organization role is never a substitute. A failure closes the task
with the platform's close line (`07 §Agent links across organizations`).

**Keeping automations alive across offboarding (phase 2, RFE-021, D-58).** Phase 0
was correct as a default but destructive in practice: when an employee left, every
schedule and webhook they had set up silently died, with a conversation notice as
the only warning and no way to re-anchor an item except recreating it. From
phase 2, for **schedules and webhooks** (peer tasks are 24 h-bounded and reach
decisions are not automations; both are unchanged):

- **(a) Reassignment.** A `can_administer` user of the agent's workspace (FIX-234,
  D-477: an own-right workspace owner or an org owner/admin) may change an
  item's `creator_user_id` to any **active org member who `can_use` the
  workspace** (422 `new_creator_unauthorized` otherwise); the new creator is the
  fire-time authority from then on. Reassigning an item disabled for
  `authorization` can re-enable it in the same call (`re_enable: true`, clears
  `disabled_reason`, recomputes `next_fire_at`). Audited `automation.reassign`
  (security-critical, `04 §Audit`: kind, id, old and new creator). Bulk form for
  offboarding: all items of one creator in a workspace in one transaction.
- **(b) Offboarding view.** Before removing or suspending a person, an owner can
  ask *what would break*: `GET /v1/orgs/{org}/members/{user}/offboarding` (org
  `owner`/`admin`; every workspace of the org) and
  `GET /v1/workspaces/{ws}/members/{user}/offboarding` (`can_administer`, FIX-234;
  for removing the
  person's workspace binding). It lists the enabled schedules and webhooks whose
  fire-time authority is that user (`would_disable`), plus open peer tasks and a
  count of API keys that would die. The removal routes accept `reassign_to`
  (a user id or `"workspace"`) to reassign everything **atomically** in the same
  transaction as the removal; the dashboard shows the list and offers the
  reassignment before it confirms (*"Removing Alice disables these N schedules and
  webhooks — reassign?"*).
- **(c) Workspace-anchored automations.** A schedule or webhook has an `anchor`:
  `creator` (default; the rule above) or **`workspace`**, whose authority is
  **"an active own-right owner exists"**: at every fire/delivery the check is that the
  workspace has at least one active user with `can_own` in their own right
  (FIX-234, D-477: an organization role is not an owner — a workspace whose only
  owners were implicit loses its anchored automations at their next fire). An
  anchored item still survives any individual offboarding and dies only with the
  org's or workspace's existence, a suspension of every owner, or a freeze. Only a
  `can_administer` user may create an anchored automation or switch an item's anchor; **an
  agent can never create or anchor one through its tools** (a prompt-injected agent
  must not be able to mint immortal automations) — tool-created items are always
  `creator`-anchored to the turn's speaker. `creator_user_id` stays on anchored
  items as provenance only. The dashboard labels them "Workspace" and the audit row
  records the anchor change (`automation.reassign`, `to: workspace`).

## Groups (phase 4, P4-GRP-1, D-130, D-131, SEC-71)

Until phase 3 every grant of access names one person: a workspace binding per user,
a role per member. An organization with an IdP wants "everyone in *Platform Team* may
use workspace *Infra*", maintained in one place. A **group** is a named, flat set of
an organization's members (no nesting) that can hold workspace access and, optionally,
an org role. Tables: `03 §Planned changes` (`groups`, `group_members`,
`group_workspace_access`). Groups are **manual** (created and filled in the dashboard or
API, this section), **IdP-linked** (created in the dashboard, membership synced from a
sign-in claim, *IdP-linked groups* below, D-156) or **SCIM** (created and filled by the IdP,
`§SCIM`); everything else is identical. Nothing changes for an organization that has no groups: the access law
returns the phase 0–3 answers and no new row is read on a path that finds none.

**Membership.** A group lists users who already have an `org_members` row of the group's
org (the table's composite foreign key makes removal from the org remove the user from
every group, and a member can be added only if the org knows them). A group **never
creates, reactivates or removes an org membership**: admission stays with invitations,
JIT and SCIM user provisioning, so a group cannot be used to put a stranger into an
organization. A `suspended` member stays listed but derives nothing from any group
(suspended = non-member for every check, *Roles*). Limits (`02 §Limits`): 500 groups per
org, 5 000 members per group, 100 groups per user, 200 workspace bindings per group.
Names are unique per org, case-insensitively, 1–80 characters, sanitized.

**What a group can hold.** Only two things:

1. **Workspace bindings**: `(group, workspace, role)` with the same vocabulary as a user
   binding, `owner` > `approver` > `member`. A group may hold `owner`; binding it needs
   `can_own` on the workspace exactly as for a user, and the group must belong to the
   workspace's org.
2. **An org-role mapping** (optional): `admin` or `member`. `owner` cannot be mapped,
   so ownership, ownership transfer, the last-owner invariant and `instance admin`
   remain direct, human decisions and no directory change can create an owner.
   (phase 4, D-139) The one exception is operator configuration: a provider's
   `role_mappings` (`§OIDC role claims`) may name `owner` and `instance_admin`, because
   the operator who writes the config file already controls the instance. Groups and SCIM
   still cannot.

**Effective roles** (the single definition; implemented once in `aurora-db::authz` as
`effective_access(user, workspace)` by one query, and no other code reads
`workspace_access` or the group tables to authorize):

- *Effective org role* = the strongest of `org_members.role` and the `org_role` of every
  group the user belongs to in that org, **only while the membership is `active`**
  (a user without an active membership has none, whatever groups say).
- *Effective workspace role* = the strongest of the direct `workspace_access` row and
  the role of every `group_workspace_access` row whose group contains the user
  (FIX-234, D-477: an org role contributes nothing). Strongest, never a
  sum or an intersection: a group can raise a person above their direct binding and can
  never lower it, and removing a direct binding leaves what groups give.
- `can_use`, `can_own` and `can_approve` are the phase 2 predicates evaluated on those
  effective values (*The access law*). The effective result carries its **sources**
  (`direct`, `group <id>`; only own-right sources, FIX-234) so the dashboard can
  explain it; sources are informational and never an input to a decision.

Consequences that need no special case: API keys act with the owner's *current* effective
permissions (a group change reaches keys on the next request); `can_see_conversation`,
approval decider sets and the e-mail/push recipient set (`07 §Approvals`) are built from
`can_use`/`can_own`/`can_approve`; schedules and webhooks re-check their creator at every
fire, so a creator whose only access came through a group stops firing when removed
(`disabled_reason = authorization`, notice, *Fire-time authority*); anchored automations
survive as before. The offboarding views (RFE-021) are computed from effective access
and add `via_groups` to each row (the groups that currently give the person access), so
"what would break" is accurate for people who have no direct binding. A **group impact
view** (`GET /v1/groups/{id}/impact`, optional `?remove_member=<user>` and `&unbind_workspace=<workspace>`) answers the same
question for deleting a group, unbinding it, or removing one member: per workspace the
users who would lose all access (at most 200 listed, with the total), the automations
that would be disabled, and the API-key count; the dashboard shows it before it confirms.

**Policy identities** (`07 §Rule anatomy`): a rule may name `{ "kind": "group", "id" }`.
It matches only when the request has a **speaker** who is in the group (the evaluator's
principal set gains the speaker's group ids; no speaker, no group ids), consistent with
the `user` identity binding of RFE-005 (SEC-44). That is the only place a group is
visible to the gateway.

**Recomputation and invalidation.** The access law reads the database on every
request: there is **no per-user authorization cache** in the API (the 30 s caches of
sessions and key liveness hold the session or key row, not roles), so a group change is
effective for the next request of every user it touches. The slow consumers are told:

| Change | Signals (after commit, `05 §Gateway cache invalidation`) |
|--------|--------------------------------------------------------|
| Member added/removed (manual route or SCIM) | `aurora_gateway_invalidate` scope **`user`** (new, id = the user: gateways drop every cached identity whose speaker is that user and re-resolve their group set and `can_use`); `aurora_auth_revoked { kind: "access", id: user }` |
| Group binding added/changed/removed; group deleted | scope `workspace` for each affected workspace (`org` when a deletion touches more than 20); `aurora_auth_revoked { kind: "access", org_id, id: null }` (every user of the org) |
| Org-role mapping changed; group deleted with a mapping | scope `org`; the same `access` notification |
| User removed from the org / suspended | unchanged (`org`/`workspace` scopes of the existing rules) |

`aurora_auth_revoked` with `kind = "access"` makes every API replica **re-authorize the
live SSE streams and long-polls** of that user (or of the whole org when `id` is null):
a stream the user may no longer open is closed with a final `access.changed` event and
the client reconnects and gets 403/404 (`05 §Conventions`). Sessions are **not** revoked:
a session is an identity, not an access grant, and the user may still hold other orgs.
**Running turns** are not aborted by a group change (exactly as a membership change does
not abort them today); the speaker binding of the turn's context credential is
re-resolved at the next gateway request, so a person who lost `can_use` stops matching
`user`/`group` rules from then on (`06 §Credential authentication`, RFE-005), and a held
approval can only be decided by someone who passes the decider check at decision time.
Bulk changes (SCIM) deduplicate notifications per user within a transaction; above 1 000
users in one transaction a single org-wide notification is sent instead.

**Audit** (security-critical, `§Audit`): `group.create|update|delete`,
`group_member.add|remove`, `group_access.set|remove`. A mapping change is a
`group.update` with `metadata.change` (`org_role: member → admin`). One row per member
and per binding changed (a SCIM group `PUT` writes one row per added or removed member).
Rows written for the IdP carry `actor_kind = service`, `actor_label = scim:<token name>`
and `metadata.via = "scim"`; there is no new `audit_log.source` value (the column is
checked, `03 §1`) — SCIM rows use `source = api`.

**Deletion.** Deleting a group deletes its memberships and bindings in one transaction
and invalidates as above. Policy rules that name the group are **not rewritten**: a
rule whose identities are all dead groups must keep matching nobody rather than become
an "anyone" rule (`07 §Rule anatomy`, SEC-71). Deleting a workspace deletes its group
bindings; deleting a user or removing an org member deletes their memberships; org
deletion deletes the org's groups after their children (the foreign key is `restrict`).
There is no nesting, no import and no export in phase 4; JIT (`§OIDC` step 4) assigns
org membership and workspace bindings only, never groups.

### IdP-linked groups (phase 4, P4-GRP-1, D-156)

Many IdPs already maintain the groups an organization cares about (CERN: e-groups). An
**IdP-linked group** is an Aurora group whose membership the IdP decides, so nobody
maintains the list twice.

- **Link.** An org owner/admin creates a group with `source = idp` and names one
  **provider id** and one **claim value** (`idp_provider`, `idp_value`; exact,
  case-sensitive match, ≤ 256 chars). The provider's claim path is configured per provider
  as `group_claim` (and `group_claim_source`: `id_token` (default) or `userinfo`, with the
  P4-IDP-1 rules: a userinfo answer counts only if its `sub` equals the ID token's) in
  `auth.oidc_providers[]` (`15`). For CERN SSO the recommended claim is `cern_roles` (an
  application role the owner assigns to e-groups in the Application Portal; CERN expands
  nested e-groups), or `groups` once CERN has enabled that claim for the application
  (ServiceNow request; CERN discourages it as the default). One value links at most one
  group per org (unique `(org_id, idp_provider, idp_value)`).
- **Sync.** At every sign-in through that provider, in the sign-in transaction after the
  P4-IDP-1 role sync, the user's memberships in that provider's IdP-linked groups of each
  org they are an **active member** of are set to exactly the groups whose value the
  validated claim contains: added if present, removed if absent (an absent claim removes
  them all). Only rows with `group_members.source = idp` of that provider are touched;
  values that link no group are ignored and stored nowhere. **When a person's
  membership of an org leaves `active`** (suspended or removed, in the dashboard or by
  SCIM), their IdP-linked rows in that org are deleted in the same transaction, and the
  next sign-in after reactivation adds back whatever the claim then says: access the IdP
  took away during a suspension never returns with the reactivation (SEC-71; REVIEW-5,
  FIX-083). A provider whose `group_claim` is removed from the configuration syncs as an
  absent claim. A group never creates or
  reactivates an org membership (above): a user who is not a member of the org gains
  nothing from the claim, and admission stays with invitations, JIT, D-143 role claims,
  placement and SCIM. **A group bound to a personal workspace takes only that workspace's
  person** (D-480, D-503, FIX-263): for anyone else holding the claim the add is skipped
  and logged (org and group ids, no names) and the sign-in goes on, as SCIM refuses the
  same add.
- **Read-only.** Members of an IdP-linked group cannot be added or removed by hand, by
  API or by SCIM (409 `managed_by_idp`); the dashboard shows "Members come from your
  sign-in provider (claim value `…`)" and each member's last sync time. Name, description,
  workspace bindings, org-role mapping and policy use are edited like any group.
- **Freshness (residual risk, `17`).** Membership changes at the IdP take effect at the
  person's next sign-in through that provider. Until then an Aurora session keeps the
  memberships of its last sign-in, bounded by `auth.session_absolute_secs` and the idle
  limit. An org that needs faster removal shortens those limits; a live query of the IdP
  (CERN Authorization Service API) is not part of phase 4.
- **Unlinking.** Changing a group's `source` is not allowed; deleting an IdP-linked group
  deletes it like any group. Removing `group_claim` from a provider's configuration stops
  the sync and leaves existing members until an admin deletes the group (startup logs a
  warning naming the orphaned groups).
- **Audit.** `group.member_add|remove` with `actor_kind = service`, `actor_label =
  idp:<provider>`, the claim value, in the sign-in transaction (security-critical).

## SCIM (phase 4, P4-GRP-2, D-132, D-135, SEC-72, SEC-73)

SCIM 2.0 (RFC 7643/7644) lets an organization's IdP (Entra ID, Okta, Keycloak) create,
update, deactivate and delete **users** and maintain **groups** and their membership
without anyone touching Aurora. It feeds `§Groups` and org membership and **nothing
else**. Wire details (endpoints, filter and PATCH subset, errors): `16 §W15`; tables:
`03 §Planned changes`; routes: `05`. Invisible until used: the surface answers 404
unless the operator sets `scim.enabled = true` *and* an org owner enables SCIM for the
org and creates a token.

**Enabling and tokens.**

- Instance `scim.enabled` (default `false`; `15`): while false `/scim/v2/**` answers 404
  to everyone and the dashboard shows no SCIM page. An optional instance allow-list
  `scim.allowed_email_domains` caps which domains any org may provision.
- An org **owner** enables SCIM (`organizations.settings.scim = { enabled, email_domains,
  exclusive }`, no new column) and **must list at least one e-mail domain**
  (`email_domains`, exact and case-insensitive like D-118, no subdomains, each also in
  the instance allow-list when that is set). Every provisioned e-mail must be in one of
  them (*Users*). Only an org owner creates or revokes tokens and changes these
  settings: the token can provision accounts and fill groups, so it is as sensitive as
  an owner role. Session only; (phase 5, FIX-157, D-317) creating a token and enabling SCIM
  no longer need a recent re-authentication (it is removed, `§OIDC`; no 412 `reauth_required`).
- **Token** `aud_` + 43 base64url characters (`00`), shown once, stored hashed
  (`scim_tokens.token_hash`) with a display prefix, per organization (at most 5 active),
  with an expiry (default 365 days, maximum `scim.token_max_days` = 730; no "never"), a
  name, `last_used_at` (churn column), `revoked_at`. It authorizes `/scim/v2/**` of its
  **one** org and is refused with 401 everywhere else (a request that presents an `aud_`
  bearer commits to it: no fall-through to cookies, and the SCIM routes ignore cookies and
  `Origin` entirely). A token is **dead** when revoked, expired, its org's SCIM switch is
  off, the instance switch is off, or the org no longer exists; every failure is the same
  401 SCIM error (no oracle). Creating, revoking and expiring are audited
  (`scim_token.create|revoke`, critical; `scim.update` for the settings, critical).

**Scope of authority (the whole list).** A SCIM token may: create, update, suspend,
reactivate and remove **members it manages** (below) and fill, rename, and delete
**SCIM groups** of its org. It may **not**: set or read any role (there is no `roles`
attribute; SCIM-created members are always org role `member`), create or change an
`owner` (owners are never touched: every SCIM mutation of an owner is refused 403, see
below), touch **manual** groups, any org-role mapping or workspace binding (those stay
human decisions in the dashboard), touch another org, read or write any other Aurora
data, or change a global attribute of a person who has signed in (*Users*).

**Users.** A SCIM user is a **link** `scim_users` (`03`) between the org and a global
`users` row, with its own SCIM id (not the Aurora user id, which would leak across orgs).
`POST /Users` (all of it in one transaction, critical audit):

1. The Aurora e-mail is the primary (else first) `emails[].value`, else `userName`;
   lower-cased, syntactically valid, ≤ 254 chars, and **its domain must be in the org's
   `email_domains`** — otherwise 400 `invalidValue`. `externalId` ≤ 256 chars. A second
   user with the same e-mail or `externalId` in the org → 409 `uniqueness`.
2. Resolve the global user **by e-mail only**: (a) none → create a **pre-provisioned**
   user: `email_verified_at = NULL` (Aurora has verified nothing; SCIM is the org's claim,
   not proof), no identity, no password, `display_name` from SCIM (sanitized, truncated to
   80); it can do nothing until its first OIDC sign-in binds it (*OIDC step 3*); (b) a user
   exists → link it and leave the `users` row **untouched**; (c) an unremoved link of this
   org exists → 409.
3. Create the `org_members` row (role `member`; `active: false` → `suspended`), or adopt an
   existing membership as it is (an invited admin keeps their role). Its status depends on
   who the user is (D-175, REVIEW-5; implemented by FIX-082): for a **new pre-provisioned
   user** (2a) it is `active`, and inert until the first sign-in; for an **existing account
   that is not yet a member of this org** (2b) it is **`pending`** — it counts against the
   seat cap and can be placed in SCIM groups, but confers no access of any kind (every
   check treats `pending` as a non-member) until that person's **next verified OIDC
   sign-in**, which makes it `active` in the sign-in transaction and writes the
   `member.add` audit row (`via: "scim"`). The directory's assertion prepares a membership;
   only the person's own sign-in grants it (SEC-73). `active: false` or `DELETE` before
   that sign-in removes the pending membership. SCIM responses carry the IdP's own
   `active` value throughout. The seat
   cap `max_members` applies (403 with `detail` `member_limit_reached`). Group membership
   comes from SCIM groups, never from the user resource. No e-mail is sent, no session or
   key is created, a pending invitation is left alone.

Updates (`PUT`, `PATCH`): `userName`/`emails` re-validated as above; `displayName` and
`name.*` are stored on the link; **Aurora never changes `users.email` or
`users.display_name` of a user who has an identity or a verified e-mail** (the org's IdP
must not be able to rewrite a global account that other orgs and other IdPs use), and
changes them only for a still-unbound pre-provisioned user. `active` drives *Deprovisioning*.
An attempt to change the e-mail of a signed-in user is accepted into the link
(`userName`) and ignored for the account (`200`, the response shows the link's value).
**An update never moves a link to another account** (D-167, FIX-062): the link's user is
fixed, so deprovisioning always reaches the person who signed in (an owner's link is treated
the same way). The one exception is a still-unbound pre-provisioned user (no identity, e-mail
unverified): a new e-mail that is free globally renames it in place **only when no other org
has a membership or a SCIM link (any state) for it**; otherwise — the address belongs to another
user, or the placeholder is shared with another org — the link moves exactly as a `POST` of the
new address would link it (to that user, or to a new pre-provisioned user; membership adopted
or inserted under the seat cap), the placeholder's membership in this org is removed (its SCIM
group memberships follow the link) and the placeholder's `users` row stays as it is (SCIM never
deletes a user). A `POST` that revives a removed link keeps the link's person (the e-mail is not
re-resolved).

**Members it manages.** SCIM may act on a membership only through a link. Where a person was
already a member before SCIM (invited, JIT) and the IdP later `POST`s them, the membership
is **adopted** with its role, and `owner` memberships can be linked (so they can be placed in
SCIM groups) but are **never mutated by SCIM**: `PATCH active=false`, `PUT`, `DELETE` of an
owner answer 403 (`detail`: "Organization owners are managed in Aurora"), so a compromised
IdP cannot lock out the owners or touch the last-owner invariant. Admins (direct role) can be
deprovisioned: that is the point of offboarding.

**Groups** (`/Groups`, `source = scim`). `displayName` is the group name (unique per org, also
against manual groups: 409 `uniqueness`), `externalId` is stored, `members[].value` are SCIM
user ids of **this org's links** (an unknown id, a removed link, or a user of another org →
400 `invalidValue`); a suspended link may be a member (it derives nothing, `§Groups`).
Replacing or patching members writes one critical `group_member.add|remove` row per change,
within the limits of `02 §Limits` (`GROUP_MEMBERS_MAX`, `GROUPS_PER_USER`; exceeding →
400 `invalidValue` / `detail`). A SCIM group **grants nothing until an org admin maps or
binds it** in the dashboard; renaming and deleting it in the dashboard is refused while SCIM
is enabled (`group_managed_by_scim`), the mapping and the bindings are editable. Deleting a
group in the IdP (`DELETE /Groups/{id}`) deletes it in Aurora with its bindings, which is how a
compromised IdP can remove access — an availability, not a confidentiality, risk, and audited.

**Deprovisioning** (D-135). Link states: `active` → `suspended` (IdP `active=false`) →
`removed` (`DELETE /Users/{id}`); `POST` of a removed user re-provisions it. All in one
transaction with critical audit rows (`member.update|remove`, `metadata.via = "scim"`), then
invalidation (`org` and `user` scopes, `aurora_auth_revoked` kinds `access` and `session`):

| Effect | Suspend | Remove |
|--------|---------|--------|
| Org membership | `suspended` (role kept; "non-member for every check", *Roles*) | row deleted; workspace bindings and group memberships go with it, except **suspended** workspace bindings, which stay and grant nothing (FIX-261, D-501: a re-join must not lift a suspension; every removal of a membership does the same). (FIX-256, D-492) A membership **someone other than SCIM suspended** (`suspended_by_scim = false`) is not deleted: it stays `suspended` (audited `member.update`, `reason: "suspension_kept"`), everything else in this column happens, group memberships and non-suspended bindings included, and a later `POST` adopts it still suspended |
| Sessions | revoked **only if the user has no other active membership** in any org (they would be signed into nothing); otherwise kept: the org's data is already 404 | same |
| API keys (`auk_`, `auo_`) of this org owned by the user | **revoked** (`revoked_at`; not merely dormant: a reactivation never revives a key that may have leaked); keys of other orgs untouched | same |
| Running work | turns spoken by the user in this org and `joining` follow-ups: queued ones `aborted`, live ones get `turn.abort` and end `aborted` with `error_code = user_deprovisioned`; their speaker binding is gone from the next gateway request | same |
| Schedules, webhooks, peer tasks they created | disabled at their next fire by the creator re-check (`disabled_reason = authorization`, notice), anchored ones survive (RFE-021); directory sync cannot reassign, so the dashboard lists them in the org's offboarding view and a notice tells the owners | same |
| BYO agents they created, agents and workspaces | nothing is deleted or rotated (agents belong to workspaces, a BYO token rotation would break a live service on an IdP hiccup); the audit row lists the BYO agents whose token the person saw (`agents.created_by`) and the dashboard shows "N BYO agents created by <user>: regenerate their tokens" to the owners | same |
| Direct conversations, authored content | kept; owners still read them (`§The access law`); the content keeps its label | kept |
| Pending invitations of this org for the link's `userName` or the account's e-mail | cancelled | cancelled |
| JIT / invitation / sign-in re-entry | refused for this org while `suspended` or `removed` (*OIDC* note) | same |
| Reactivation (`active=true`) | membership `active` again **only if SCIM suspended it** (`scim_users.suspended_by_scim`): a membership an org admin suspended by hand is never reactivated by the IdP; revoked keys stay revoked, aborted turns stay aborted, disabled automations stay disabled (owners re-enable) | `POST` re-adds a member (a kept, suspended membership stays suspended) |

SCIM never deletes a `users` row or an account and never touches other orgs: a person in two
orgs deprovisioned by one remains a user of the other.

**`exclusive` mode** (org setting, default `false`). When on, JIT, invitation acceptance,
new-user placement and IdP role-claim sync for this org are refused for people without an
`active` SCIM link: the IdP is then the only way in. It never changes existing members.

**Admission gate and seat cap (D-179, FIX-080).** *Every* path that creates an `org_members`
row — invitation acceptance, JIT, new-user placement and IdP role-claim sync — passes the
admission gate of that org (a `removed` or `suspended` link refuses, `exclusive` without an
`active` link refuses, SEC-73) and then its seat cap (`max_members`), decided under the org
lock the SCIM writers take, so a directory removal that has committed is always seen and one
that has not waits. A refusal writes a denied `member.add` audit row (`metadata.path` =
`invitation` | `jit` | `placement` | `idp_sync`, `metadata.reason` = `scim_removed` |
`scim_suspended` | `scim_exclusive` | `member_limit_reached`) **on its own connection**, so it
survives a rolled-back request or an abandoned savepoint. A refused role claim, placement or
seat-capped JIT never fails the sign-in itself (the person signs in without that
membership); a JIT refused by the directory gate (`removed`, `suspended`, `exclusive`) still
fails it with `scim_refused`, and a refused invitation answers 403 `scim_refused` (seat cap:
422 `member_limit_reached`) and stays pending.

**Rate limits and size.** Per token `SCIM_RATE` (600 requests/min, burst 120) through the
`CounterStore` (class `management`, `05 §Conventions`), request bodies ≤ `SCIM_BODY_MAX` (1 MiB),
`SCIM_MAX_PATCH_OPS` (100) operations per PATCH, `SCIM_MAX_MEMBERS_PER_REQUEST` (1 000),
list pages ≤ `SCIM_PAGE_MAX` (100, default 50) — a list pages **in SQL** (count plus `OFFSET`/`LIMIT`), with no bound on the size of the directory (`totalResults` is the true count; FIX-081). Requests with a rejected `aud_` bearer fall
under the existing 30/min/IP rejected-bearer limit (class `security`, never fails open). A refusal
is `429` in SCIM error format with `retry-after`.

**Audit.** `scim_token.create|revoke`, `scim.update`, and the membership and group rows above;
SCIM rows have `actor_kind = service`, `actor_label = scim:<token name>`, `source = api`,
`metadata.via = "scim"`. The dashboard shows "Directory sync" status (last request, counts,
last 20 sanitized errors, token expiry, a warning 14 days before expiry).

## Preview access (phase 4, P4-PRV-2, D-146, SEC-81, SEC-85)

How a browser proves, on a preview hostname (`<label>.<previews.domain>`, `11 §Port previews`), that
a person with a live dashboard session who can use the workspace is asking, **without a
credential of the dashboard ever reaching a preview** and without a preview ever being able to act
as the dashboard. Applies only when `previews.enabled`; otherwise none of it exists.

**Origin isolation (the rules that make previews safe to host next to the dashboard).**

1. **Separate origins, enforced at startup** (`15 §Port previews`): `previews.domain` is never the
   dashboard host or a parent or child of it, of any `auth.trusted_origins` entry, or of the
   gateway host; and no `auth.trusted_origins` entry may sit under `previews.domain` (a preview
   origin is never a trusted origin for the CSRF `Origin` check above).
2. **The session cookie is host-only.** `aurora_session` (and `__Host-aurora_oidc`,
   `__Host-aurora_oauth`) never carry a `Domain` attribute: that has always been the rule
   (`§Sessions`) and is now an invariant tested by SEC-81. A browser therefore never sends
   them to a preview host, whatever the DNS layout. The API never sets a cookie for any host
   under `previews.domain`, and the relay never sets, reads or forwards `aurora_session`.
3. **Previews get their own credential**, valid for one preview host only: the cookie
   `__Host-aurora_preview` (prefix `__Host-`: `Secure`, `Path=/`, **no `Domain`**, so it
   cannot be set by, or shared with, another preview hostname or a parent domain), `HttpOnly`,
   `SameSite=Lax`, value `auv_` + 43 characters, stored hashed in `preview_sessions` (`03`), bound
   to **one share** and **one dashboard session**. It is not accepted anywhere but the relay and
   the relay **removes it from the `Cookie` header** before forwarding to the app: the app inside
   the sandbox never sees an Aurora credential of any kind.
4. **The relay refuses cross-site use of a preview**: it answers 403 `preview_cross_site` to a
   request whose `Sec-Fetch-Site` is `same-site` or `cross-site` unless it is a top-level
   navigation (`Sec-Fetch-Mode: navigate`, `Sec-Fetch-Dest: document`, method `GET`), so another
   preview (a sibling under `previews.domain` is *same-site*), the dashboard or any other web page cannot make
   credentialed subrequests, form posts or fetches to a preview. A WebSocket upgrade must carry
   an `Origin` equal to the preview's own origin. A request without Fetch Metadata headers is
   accepted only if it carries no `Origin` or one equal to the preview's own origin
   (non-browser callers hold the cookie anyway). The relay also strips upstream `Set-Cookie`
   attributes `Domain` (the cookie is made host-only), and drops upstream cookies named
   `__Host-aurora_*` or `aurora_*`, so an app cannot toss cookies onto its siblings or shadow the
   preview credential.
5. **The dashboard side is tightened, never loosened** (only when `previews.enabled`): a
   cookie-authenticated API request whose `Sec-Fetch-Site` is `same-site` or `cross-site` is
   refused with 403 `csrf_rejected` unless it is a top-level `GET` navigation (the existing
   `Origin` rule for unsafe methods stays), so a page served from a preview cannot read or change
   anything through the visitor's dashboard session even where the browser would send the cookie
   (a preview domain that is *same-site* with the dashboard). The API sends no CORS headers (unchanged).

**Authorization flow** (grant exchange; the OAuth `state` pattern, login-CSRF safe):

1. The browser opens `https://<label>.<previews.domain>/<path>`. The relay finds no valid
   `__Host-aurora_preview`, so it answers (for a top-level `GET`/`HEAD` navigation only; any other
   request gets 401 `preview_login_required` and no redirect) `302` to
   `<external_url>/v1/previews/authorize?host=<label>&state=<nonce>`, after setting
   `__Host-aurora_pstate` (`HttpOnly`, `Secure`, `SameSite=Lax`, `Max-Age=300`, `Path=/`, value `nonce.base64url(path)`,
   the path limited to 2 KiB, starting with `/` but not `//`, never under `/_aurora/`).
2. `GET /v1/previews/authorize` is a **session-only** route on the dashboard origin. Without a
   session it redirects to sign-in with a same-origin `return_to` of itself. With one it checks, in
   this order and answering the **same 404 page** for every failure (unknown label, previews
   off, org off, share paused, no access: the existence of a share is never revealed to someone
   who cannot use its workspace): the label names a share, previews are on for instance and org,
   the user `can_use(workspace)`, the share is `active`. A frozen agent answers the 423 page. On success it mints a
   **grant**: AEAD-sealed (`08 §4` key ring, purpose `preview-grant`) `{ jti, share_id, user_id,
   session_id, nonce, exp = now + PREVIEW_GRANT_TTL (60 s) }`, and redirects to
   `https://<label>.<previews.domain>/_aurora/grant?g=<grant>` — a URL **constructed from the
   share's own label**, never from the request (no open redirect, no host injection), https only.
3. The relay's `/_aurora/grant` requires the `__Host-aurora_pstate` cookie, calls the API
   (`POST /v1/relay/grants/redeem`, `16 §W17`) with `{ grant, label, nonce }` (`nonce` from the
   cookie) and the API verifies: seal and expiry, `label` matches the share, `nonce` equal, the
   grant **unused** (`jti` insert-on-conflict into `preview_grant_uses`, single use), the dashboard
   session still live, the user still `can_use`. It creates the `preview_sessions` row and returns
   the `auv_` token **once** (never stored in clear). The relay sets the preview cookie, deletes the
   state cookie and redirects (`302`) to the stored path. A grant replayed, expired, for another host, or
   redeemed without the matching state cookie (a *login-CSRF* attempt: an attacker feeding a victim
   a grant for the attacker's session) fails with 400 `grant_invalid` and no cookie.
4. Every later request carries only the preview cookie. The relay calls `resolve` with its
   SHA-256 (never the token); the answer is cached at most `PREVIEW_AUTH_CACHE` (15 s; 5 s for
   a negative answer). The API recomputes access on each uncached resolve: session row live,
   not past `PREVIEW_SESSION_TTL` (8 h absolute) or `PREVIEW_SESSION_IDLE` (1 h without use), user
   still an active member with `can_use`, share active, agent not frozen, previews on. Failing any →
   `login` (when the session expired but a dashboard session may exist: the flow restarts silently
   from step 1 and needs no click) or `deny`.
5. **Revocation**: signing out or revoking the dashboard session deletes that session's preview
   sessions (cascade); suspending or removing a member, losing `can_use` (including through a
   group, `§Groups`), deleting the share, pausing it, freezing (`§Freeze`) or turning previews off
   all end access at the next resolve; **open streams** (WebSockets, long polls) are
   re-validated by the relay every `PREVIEW_AUTH_CACHE` through `POST /v1/relay/validate` and
   closed with 4403 when no longer allowed. Worst-case latency 15 s + one round trip.
6. **API keys, agent credentials, connectors and instance admins as such have no preview access**:
   only a user session whose user passes `can_use(workspace)`. The preview credential grants
   nothing on any other route (it is accepted by no route of the API).

**Audit.** `preview.session.create` (first redemption of a session: actor, share, label; best
effort, not security-critical), `preview.session.revoked` is not written (it is a consequence).
Denials are metrics only (`aurora_relay_requests_total{outcome}`), never audit rows (volume,
unauthenticated sources).

## SSH access (phase 5, P4-SSH-1, P4-SSH-2, D-239, SEC-92..SEC-96)

Who may SSH into which sandbox is **the web terminal's rule** (`11 §Web terminal`, SEC-87), applied
by the API at four points. No new role, no org toggle: the instance switch `ssh.enabled` (default
off) is the deployment's choice, like `terminal.enabled`, and requires it (D-358): SSH without the
web terminal is refused at startup and by the chart.

**The SSH access predicate** `can_ssh(user, agent)`: `ssh.enabled` **and** the user is not
disabled **and** `can_use(user, agent.workspace)` (active membership, effective role, groups —
*The access law*) **and** the agent is hosted (BYO: 422 `ssh_not_supported`) **and** no freeze
applies to the agent, its workspace or its org (423 `frozen`). It is implemented once in
`aurora-db::authz` beside `can_use` and evaluated:

1. **at certificate mint** (`POST /v1/agents/{agent}/ssh-certificate`, session or the person's own
   API key; an `auk_` key only for agents of its workspace): additionally the presented public key
   must be one of the caller's registered `ssh_keys` (422 `ssh_key_not_registered`) and the mint
   counter must allow it (429 `ssh_mint_rate_limited`);
2. **at session open** (the terminator's `POST /v1/terminator/sessions`, after the client proved
   possession of the certified key): the API re-verifies the certificate against its own CA keys
   (signature, `user` type, validity window, principals `[agent id]` or `[agent id, handle]` with the
   terminator's `username` = the first principal = the key id's agent (SEC-147), no
   critical options, key id naming this user, key and agent), requires the certified key to be
   **still registered** to that user with the same fingerprint, re-runs `can_ssh` and the session
   caps; any failure is a refusal the client sees as a plain authentication failure;
3. **at every channel open** (grant mint, `POST /v1/terminator/sessions/{id}/channels`): the session is
   open and lease-current and `can_ssh` still holds;
4. **at every heartbeat** (30 s): for each open session `can_ssh` still holds, the key is still
   registered, no disconnect was requested and the lifetime is not exceeded; a failure closes the
   row server-side at detection (so keep-awake drops even if a hostile terminator keeps
   heartbeating) and answers the session revoked; the terminator ends the connection.

Revocation therefore takes effect within one heartbeat (≤ 30 s) plus the terminator's close —
slower than the terminal's 10 s re-check, by design of the pull-shaped lease (the API cannot dial
the terminator); a freeze, a removed membership, a deleted key, `ssh.enabled: false` and a
disconnect all use it. Deleting the agent, its workspace or org closes its sessions (`agent_deleted`)
and cascades the rows.

**Certificates.** A user certificate is the proof that the access law passed recently for one
person, one key and one agent, not a standing credential: type `user`, key
`ssh-ed25519` (the registered key), CA `ssh-ed25519` (the API's signer), `valid_principals = [<agent id>, <handle>]`
(D-445, C-1121: the person types `<handle>@host`, or the id; the session always opens the key id's agent),
`key_id = "aurora:u=<user id>:k=<ssh key id>:a=<agent id>:w=<workspace id>"`, a random non-zero
64-bit `serial`, `valid_after = now − 60 s`, `valid_before = now + ssh.cert_ttl_secs` (default 900 s),
**no critical options**, and the single extension `permit-pty` (no `permit-port-forwarding`,
`permit-agent-forwarding`, `permit-X11-forwarding` or `permit-user-rc`; the terminator refuses those
whatever a certificate says, `12 §SSH channels`). The CA private key lives in the API only (a signer
seam: `local` loads it from `AURORA_SSH_CA_KEY`; a KMS signer is a later registry entry); the
terminator receives only the CA **public** keys (active and `ssh.ca.previous_public_keys`).

**Hint-free refusal.** Unknown agent, wrong principal, expired or foreign certificate, a plain key,
an unregistered or deleted key, no access, frozen, BYO, a session cap: the client sees the same
`Permission denied (publickey)`, after the same delay, with no banner and no reason. The reason is
recorded only in the terminator's metrics (no ids in labels) and, for refusals the API made, in the
API's debug log (never the certificate itself).

## Freeze (phase 2, RFE-006, D-50)

An emergency, **reversible** switch that stops an agent, every agent of a
workspace, or every agent of an organization from acting, while keeping every
byte of state for forensics. It exists because the phase-0 options (delete the
agent, regenerate a token, restart, hand-edit policy) are destructive or partial.

**State.** `agents`, `workspaces` and `organizations` each gain `frozen_at`,
`frozen_by_user_id`, `frozen_reason` (1..500 chars, sanitized, required) and
`frozen_authority` (`workspace_owner` < `org_admin` < `instance_admin`) — see
`03 §Planned changes`. An agent is **effectively frozen** when it, its workspace
or its organization is frozen. The flags are independent: unfreezing an agent does
not unfreeze its frozen workspace.

**Who.** Freezing an agent or a workspace needs `can_administer` (FIX-234, D-477: a
workspace owner in their own right, or an org owner/admin — the person closest to the agent
decides to pull the plug, and freezing is safe to do fast). Freezing an
**organization** needs org `owner` or an instance admin (an instance admin
receives no org data access by this: the switch is an operator kill-switch for
an incident such as a compromised org account, and lifts only as described
next). **Lifting** requires at least the authority that froze (`frozen_authority`
= the caller's highest applicable authority at freeze time): a workspace owner
cannot unfreeze what an org admin froze, an org owner cannot lift an
instance-admin freeze. All of it is idempotent and returns 200. (FIX-109) **Freezing a
scope that is already frozen by a lower authority raises the record to the caller's
authority** (who, reason, authority; `frozen_at` stays; audited as `*.freeze` with
`escalated: true` and `previous_authority`), so a higher authority's freeze is never
reversible by a lower one (D-50, SEC-45); freezing by an equal or lower authority changes
nothing and says so (`outcome: "unchanged"`; the response always carries the resulting
record and authority).

**Effects** (all effective at the next gateway cache refresh ≤ 5 s, by
`aurora_gateway_invalidate` scope `agent`/`workspace`/`org`, except where noted):

1. **Gateway** refuses every credential of a frozen agent (403 `frozen`,
   `details.level`), closes its live tunnels/WebSockets, and answers held
   requests 403 `frozen` (their approvals become `abandoned`) — `06`, `07`.
2. **Turns**: no turn starts. Creating one (any door) is refused: API 423
   `frozen`; channel doors reply once per (space/thread, person) per
   `FREEZE_REPLY_INTERVAL` (10 min) "*<Agent> is paused by an administrator.*"
   and create nothing (`13 §5.1`); peer messaging says the same. `queued` and
   `joining` rows are `aborted` (`error_code = frozen`); `dispatched`/`running`
   turns get `turn.abort` and end `aborted` (`error_code = frozen`).
3. **Due work**: the start, dispatch, steer, schedule and watch arms skip
   effectively frozen agents (`05 §The due-work engine`); a running sandbox is
   **parked** (`stop_reason = frozen`: container removed, home volume kept for
   forensics, processes `parked`, armed watches kept but never fired). Reconcile
   never destroys a frozen agent's home. The home is kept until the idle retention
   removes it (P6-LIM-8, D-593, D-523 (a); `11 §Homes`): a frozen agent's computer
   has not started for the whole period like any other, so it gets the same notices
   (to the people who administer the agent and to whoever may lift the freeze) and is
   removed on the same terms; a person cannot delete a frozen agent's files by hand
   (423 `frozen`). Copy or snapshot the volume if the evidence must last longer.
4. **Webhooks** answer 410 `frozen` and record a `webhook_deliveries` row
   `paused`; **schedules** are not fired and not disabled — `next_fire_at`
   advances (missed fires coalesce, no catch-up burst) and a `schedule_runs` row
   `skipped_frozen` is written; **presences** reply "paused" as above;
   BYO `GET /v1/agent/container-config` and `POST /v1/agent/context-credentials`
   answer 423 `frozen`.
5. **Not frozen**: the management plane. Owners and admins can still read
   transcripts, activity, audit, change policy/grants, rotate tokens, edit the
   agent and unfreeze — only actions that *start agent work* are refused.
   Credentials are **not revoked** (so unfreezing needs no redistribution);
   boot/context credentials end with their boot/turn as usual.
6. **Audit and notice**: `agent.freeze|unfreeze`, `workspace.freeze|unfreeze`,
   `org.freeze|unfreeze` are in the security-critical set (written in the same
   transaction, *Audit*). Each effectively frozen agent's direct conversations get
   a platform `notice` (`code: "agent_frozen"`), and the dashboard shows a banner
   at the scope. (FIX-244, D-486) After the commit the workspace's other own-right owners —
   or, when there is none, the organization's other effective owners — are told of a
   freeze or unfreeze of the workspace, and the organization's other effective owners of a
   freeze or unfreeze of the organization: what happened, who (an instance administrator is
   not named), when and what it means; never the actor, and a failed send never undoes the
   freeze. (FIX-285) These notices, the deletion ones below and the default-store one are
   sent off the request path, spawned right after the commit: the request does not wait for
   the mail server, and a dropped request loses none. A stopping server and the settings
   command wait for the sends in flight; they are not stored, so a process that dies first
   loses them.
   (phase 4, P4-PRV-1/2) **Previews** of an effectively frozen agent answer 423 `frozen`, never
   wake or start anything, and their open streams close within `PREVIEW_AUTH_CACHE`; the shares
   and preview sessions are kept (`11 §Port previews`, `§Preview access`).
   (FIX-097) **Retention is suspended** for a frozen agent, workspace or organization: the
   conversation retention sweep (`§Deletion semantics`, `10`) skips every conversation of an
   effectively frozen scope, because freeze keeps every byte of state for forensics; the
   sweep resumes at unfreeze and then deletes what has aged out meanwhile.
7. **Reversal**: unfreezing clears the flags, invalidates the gateway and wakes due
   work. Nothing is replayed: aborted turns stay aborted, schedules resume at
   their next occurrence, sandboxes start on demand.

## Emergency read access (phase 5, FIX-236, D-478, C-1164, C-1165, SEC-154)

Break-glass: the one controlled exception to the access law above. An
organization **owner** — never an org admin, never an instance admin by the
flag — can open time-limited, read-only access to **one** workspace of their
organization, with a reason, for 1–24 hours (default 4). It exists because
freezing, suspending and deleting stop harm without reading anything, while
legal and incident work sometimes needs the content.

- **Opening it** needs a session (an API key can never open or use it) and
  writes the security-critical `workspace.emergency_access.open` audit row in
  the grant's transaction. One active grant per workspace and person (a
  partial unique index backs the 409). It is never extendable: a new grant
  notifies again.
- **Everyone is told at once.** The workspace's people in their own right
  (for a personal workspace, its person) and the organization's other
  **effective** active owners are notified by e-mail and Web Push — the same
  `effective_org_members` view the open check uses, so a group- or
  IdP-derived owner is told like a direct one (review MEDIUM-7); never the
  opener. The notices go out from a spawned task after the grant's commit
  (a failing recipient is logged and never stops the others). The workspace
  shows a banner naming the owner, the reason and the end time while it is
  open and for 7 days after. Labels are display names, never e-mail
  addresses.
- **Read-only.** The grant satisfies only the C-1165 read routes through
  `ReadAuth`; it never satisfies `can_use`, `can_approve`, `can_own`,
  `can_administer` or `can_ssh`, and every write, approval, terminal, SSH,
  files, preview and grants route refuses it. The reader sees every
  conversation of the workspace, direct ones included.
- **Every read is recorded.** Each response carrying a conversation's content
  writes `conversation.emergency_view` before the body is sent; every other
  read of workspace content under the grant (memory, schedules, webhooks,
  skills, agents, activity, the timeline) writes `workspace.emergency_read`
  (FIX-262, D-502, C-1165), a list's row naming whose list it was (FIX-285);
  a failed write refuses the read (503). The open,
  list and end responses carry metadata only.
- **It ends.** At `expires_at`, evaluated on every use (never only by the
  sweep); early, by the opener or any active org owner (critical audit row,
  idempotent); with `access_lost` when the opener stops being an active org
  owner (a person's, a claim's or SCIM's change) or their account is
  disabled, in the same transaction as that change. An ended grant never
  comes back. Rows are kept 400 days for the history views, then the nightly
  sweep deletes them.

## Invitations

- Created by org owners/admins: email, role (`admin`|`member`), optional
  workspace bindings (role `member`; phase 2, RFE-012: each binding may instead be
  `approver`, never `owner`). Email contains `<external>/join?token=aui_…`.
- Accepting requires a signed-in user whose **verified** email equals the
  invitation email (case-insensitive). The membership and bindings are created;
  the invitation becomes `accepted`.
- Pending invitations for the same (org, email) are unique; re-inviting rotates
  the token.
- Seat cap: if `organizations.settings.max_members` is set, active members +
  pending invitations must stay ≤ cap (422 `member_limit_reached`).
- (phase 5, P5-REFINE-6, D-418, C-1069, SEC-140) **Invitation links in the dashboard.** The link
  is a password: the token is stored only hashed and cannot be read back. It is in plaintext only
  in the response of the call that made it, to an organization owner or admin of that
  invitation's organization: the `201` of the create (`link`), and `POST /v1/invitations/{id}/link`,
  which **re-issues** it (a new token replaces the old one, which stops working at once; the expiry
  is reset to 7 days; `Cache-Control: no-store`). `POST /v1/invitations/{id}/resend` re-issues and
  e-mails it, and is `409 mail_disabled` when the instance's mail is log-only. Both are audited
  (`invitation.link`, `invitation.resend`: the invitation id and e-mail, never the token), limited
  to 20 per organization per hour, and refused (409 `invitation_not_pending`) for an accepted,
  cancelled or expired invitation. A link is no use to anyone but the invited person: acceptance
  still needs a signed-in user whose verified e-mail equals the invitation's.

## Workspace access by e-mail (phase 5, P5-UX-5, D-325, SEC-128)

A workspace owner (`can_own`) can give a person access by e-mail without being an org admin
(`POST /v1/workspaces/{ws}/access/by-email`, C-919):

- **An active member of the org** whose verified e-mail equals the address gets the
  `workspace_access` row at once (role `member`, `approver` or `owner`).
- **Anyone else** gets a **pending access** row (`workspace_pending_access`, C-920; role `member`
  or `approver`, never `owner`). It is applied at that person's sign-in once they are an active
  member of the org and hold that verified e-mail. The same rule as invitations: the e-mail must be
  verified and equal, compared case-insensitively. The row is then deleted. Unused rows expire after
  `PENDING_ACCESS_TTL` (30 days); at most `PENDING_ACCESS_MAX` (50) per workspace.
- **A pending row never makes anyone an org member.** Entering the org stays with placement (open
  sign-up into the default org) and org invitations by owners/admins. A workspace owner who is not
  an org owner/admin can never let a non-member into the organization (owner, D-328: Q-UX-1 answered no,
  with no org setting to allow it).
- One exact address per request, rate-limited (`invite` class) and audited; there is no member
  search for workspace owners. The answer says whether that one address was added or is pending
  (owner, D-328: Q-UX-2 answered yes).
- The API accepts the roles above. The dashboard's **Add people** offers **Member** and **Owner**
  (Owner only for someone already in the organization), and **Approver** only in a workspace that
  already has an approver (D-352; `14 §Agents, accounts and access` §10).

This replaces the sentence of §Personal workspaces that the user "can invite others into it":
personal-workspace owners add people this way.

## Deletion semantics

- **Conversation deletion** (phase 2, RFE-010) is a separate, explicit operation
  (`10`); deleting a workspace or agent still cascades as below.
- **Account deletion** (session-only; phase 1, RFE-004: needed a recent OIDC
  re-authentication, (phase 5, FIX-157, D-317) removed, no re-authentication is required): refused while the user is the last owner of any org
  (409 `last_owner`). Removes memberships, bindings, (phase 4) group memberships, sessions, keys, identities;
  conversations of kind `direct` with that user are deleted; authored content
  keeps a denormalized label. (FIX-097) The `direct` conversations go through the
  **conversation-deletion path** in the same transaction (the harness session file is
  queued for purge, SEC-47; one content-free `conversation.delete` audit row each), never by
  the SQL cascade alone. The person's **personal workspace** (`§New-user placement`) is
  deleted with the account when they are its only member (no other binding, direct or
  through a group); otherwise it stays, keeps its `personal` marker after its owner id is
  cleared, and is **never offered as a shared workspace** (placement choices) nor accepted by
  `PUT /v1/admin/placement`.
- **Workspace deletion**: cascades; agents' sandboxes are destroyed through
  runner reconciliation (`11`); channel presences on platforms are
  deprovisioned through connector operations enqueued before the delete.
  (FIX-097) The managed secret values of the workspace's secrets, connections and OAuth
  clients are discarded in their store after the commit (`08 §Secret stores`) and the
  gateways are invalidated (`workspace` scope); deleting an **agent** also removes the
  compiled rules of its grants. (FIX-244, D-486) The workspace's other own-right owners —
  or, when there is none, the organization's other effective owners — are told after the
  commit (the recipients are read before the cascade removes their rows); the notice names
  what happened, who (an instance administrator is not named) and when, never the actor,
  and links to the organization.
- **Org deletion**: owner only, typed confirmation; hand-written service deletes
  children in dependency order (including directory groups, SCIM tokens and SCIM links,
  which restrict the organization row), enqueues connector deprovisioning, then deletes
  the org; the managed secret values of every secret, connection and OAuth client of
  the org are discarded after the commit and the gateways invalidated (`org` scope).
  (FIX-244, D-486) The organization's other effective owners are told after the commit;
  the notice never names an instance administrator and carries no link.
  Ledgers (`audit_log`, `request_log`, `runtime_*`) remain.
- **Deletion by an instance admin** (phase 5, P5-ADMDEL, D-234): `DELETE
  /v1/admin/orgs/{org}` and `DELETE /v1/admin/workspaces/{ws}` (C-733) run **the same
  services** as the owner paths above (same order, deprovisioning, secret discard,
  gateway invalidation, sandbox teardown); nothing is skipped and there is no second
  implementation. They also work on a frozen organization (freeze stops use, not
  removal). Both remove the deleted workspaces from `instance_placement.shared_workspaces`
  in the same transaction (the owner paths do too from this phase); deleting the
  placement's default organization leaves `default_org_id` null as before. Audit:
  `admin.org.delete` / `admin.workspace.delete`, security-critical, written as
  instance-level rows (`org_id` null, so the instance Audit page shows them by default)
  with the target and its slug, name and the counts in `metadata`; the deleted
  organization's own ledgers remain as for an owner delete. No e-mail is sent.
- **Deprovision ordering and content (phase 3, RFE-024).** For agent, workspace and
  org deletion the connector `presence.deprovision` operations are **inserted in
  the same transaction as the delete, before the cascade**, and are
  **self-contained**: each snapshots the presence's `platform_user_ref`, handle, the
  integration's tenant and non-secret config, and a sealed, op-bound copy of the
  credentials needed (`13 §4.2`, *Self-contained deprovision operations*), with
  `integration_id = NULL` so neither the presence nor the integration (nor the
  org) deleting can take the op with it. A failed or impossible deprovision
  (connector down beyond 24 h, credentials revoked) leaves the bot on the
  platform: an accepted, documented residual with an audit row
  (`presence.deprovision_failed`) so operators can remove it by hand.

## Audit

Every state-changing management action writes an `audit_log` row. Actions are
dotted names `<entity>.<verb>`. Secret values, tokens and credential JSON are
never written to `metadata`. The dashboard shows each row's recorded detail (FIX-171, D-373), and an
instance-settings change as before/after.

**Two classes (phase 2, RFE-008, D-52).** Phase 0: every audit write was
best-effort and never failed the action. That is right for high-volume, low-stakes
rows and wrong for the actions SEC-32 exists for: a database hiccup — or an
attacker timing one — must not silently lose the trail of a policy publish or a
role change. From phase 2 actions are classified:

- **Security-critical**: the audit row is written **in the same database
  transaction as the change** (same `Transaction`, committed or rolled back
  together). If the audit insert fails, the whole action fails and nothing is
  changed (503 `audit_unavailable`, fail closed). The service function that owns a
  critical change commits it only through `audit::commit_critical` (which writes
  the row with `insert_tx`); the audit coverage test scans the sources, so a
  critical action written through the best-effort writer or outside a
  transactional writer fails the build's tests (D-83).
- **Best-effort** (everything else): written after the change, failures logged and
  counted (`aurora_audit_dropped_total`), never failing the action — as in phase 0.

**The security-critical set** (defined once as `SECURITY_CRITICAL_ACTIONS` in
`aurora-core` and listed here; `audit_log.critical` is set for these rows,
`03 §audit_log`). The table names the actions descriptively; the emitted action
strings are the ones the API already used and are listed in `SECURITY_CRITICAL_ACTIONS`
(D-83): `grant.put\|delete` is emitted as `grant.create\|delete`, `org_member.*` as
`member.add\|update\|remove` (role changes and ownership hand-over are `member.update`),
`workspace_access.put\|delete` as `workspace_access.set\|remove`, `runner.*` as
`admin.runner_create\|rotate\|delete`, `connector.*` as `admin.connector_create\|rotate\|approve\|delete` (phase 4, P4-MCON: managed create and PATCH are `connector.created` and `connector.updated`, field names only),
`secret.value_replace` as `secret.value_update`, `trusted_key.add\|remove` as `trusted_key.create\|revoke`,
`reach.decide` as `reach_grant.decide`, `agent_link.decide` as `agent_link.policy`,
`app_availability.update` as `org.app_availability.update`, `host_claim.decide` as
`plugin.host_claim.decide`, `user.instance_admin_grant\|revoke` and `user.disable\|enable` as
`admin.user_update`, `approval.batch_decide` as one `approval.decide` row per approval
(`batch: true`); also critical: `invitation.accept` (including first sign-in),
`connection.reconnect`, `cli_login.consume`, `member.add` (SSO provisioning),
`push.vapid_rotate` (the Web Push signing key rotated by the CLI, C-833):

| Area | Actions |
|------|---------|
| Keys and credentials | `api_key.create`, `api_key.revoke` (personal, workspace, org), (phase 5, P4-SSH-1) `ssh_key.create`, `ssh_key.delete`, (phase 5, P4-UTOK) `user_token.revoke`, `agent.token_regenerate`, `agent.byo_settings.update` (source CIDRs, require-context; RFE-025), `workspace.byo_posture.update` (RFE-025), `cli_login.approve`, `secret.create`, `secret.update`, `secret.value_replace`, `secret.delete`, `secret.accept`, `connection.create`, `connection.update`, `connection.delete`, (phase 5, P5-WEBHOOK-2, C-909) `connection.webhook.update`, `oauth_client.create\|update\|delete`, `app_instance.create\|update\|delete` (D-74), `runner.provision\|token\|delete`, `connector.provision\|token\|approve\|delete` |
| Grants | `grant.put`, `grant.delete` (connection and secret grants) |
| Policy | `policy.publish`, `policy.rollback` (org and workspace) |
| Plugins and registry | `plugin.approve\|reject\|disable\|enable\|uninstall`, `plugin.supersede` (FIX-123: connections of a superseded app moved to its successor, counts only), `trusted_key.add\|remove`, `host_claim.decide`, (phase 5, P5-ASRC, D-250, C-608; all security-critical) `addon_source.add\|update\|remove\|check`, `addon.ingest` |
| Approval decisions | `approval.decide`, `approval.batch_decide`, `action_approval.decide`, `reach.decide`, `agent_link.decide` (whatever the door: dashboard, API, channel click); (phase 5, P5-REFINE-10, C-1085, SEC-142) `agent_link.create\|direction\|delete` (a person links two agents, changes who may hand tasks to whom, or removes the link; emitted as written); (phase 6, P6-XORG-1, C-1248..C-1251, SEC-190; all critical) for a link across organizations the same rows are written **once in each organization's log** with `cross_organization`, `other_organization` (its name), `agent` and `other_agent`, and add `agent_link.pause\|resume` (system), `peer_task.cross_org.open\|report\|close` (actor kind `agent`, one row per organization, never the task text) and `org.agent_links_cross_org.update` (the organization's setting, before and after; `07 §Agent links across organizations`) |
| Roles and membership | `org_member.add\|role_change\|suspend\|reactivate\|remove`, `org.transfer_ownership`, `invitation.create\|accept\|cancel`, `workspace_access.put\|delete`, (phase 5, P5-APIGAP-4) `workspace_access.suspend\|restore` (emitted as written), `user.instance_admin_grant\|revoke`, `user.disable\|enable`, `user.delete` |
| Previews (phase 4, P4-PRV-1) | `preview.share.create\|update\|delete`, `org.previews.update` (emitted as written; `11 §Port previews`) |
| Calendar invitations (phase 5, P5-CALINV, D-274, SEC-108) | `calendar.invitation.sent\|updated\|cancelled` (best-effort rows, actor kind `agent`; metadata is ids only: `agent_id`, `person_id`, `conversation_id`, `sequence`; no title, address, description or location; `10 §Calendar invitations`) |
| Skill per agent (phase 5, P5-SKILLS-1, D-499) | `skill.agent_off`, `skill.agent_on` (critical, in the change's transaction; target the skill, metadata `name`, `scope`, `agent_id`; written only when the switch actually changed) |
| Skill library (phase 4, P4-GSL) | `skill_library.create\|update\|delete`, `skill.library.add`, `skill.library.update_apply`, `skill.library.update_reject`, `skill.library.detach` (emitted as written; the proposal row `skill.library.update_proposed` is a best-effort system row; `10 §Skills`). (P5-SKLIB-2, D-449) The create, update and delete of an **instance** library are **instance rows** (`org_id` null, actor kind `instance_admin`, C-638's instance audit log); deleting one also writes one `skill_library.delete` row in **each organization whose skills were detached**, with `{ library_label, label, repo, skills_detached }` (that organization's count). Adds, approvals, rejections and detaches stay organization rows. A token change is recorded as `token: set\|replaced\|removed`, never the value |
| Freeze (RFE-006) | `agent.freeze\|unfreeze`, `workspace.freeze\|unfreeze`, `org.freeze\|unfreeze` |
| Groups (phase 4, P4-GRP-1) | `group.create\|update\|delete`, `group_member.add\|remove`, `group_access.set\|remove` (emitted as written; `§Groups`) |
| SCIM (phase 4, P4-GRP-2) | `scim_token.create\|revoke`, `scim.update`; membership and group changes made by the IdP are the ordinary `member.add\|update\|remove` and `group*` rows with `metadata.via = "scim"` (`§SCIM`) |
| Governance and tenant settings | `governance.update`, `app_availability.update`, `org.update`, `org.delete`, `workspace.delete`, `retention.update` (RFE-010/015); (phase 5, D-234) `admin.org.delete`, `admin.workspace.delete` |
| Instance settings (phase 5, SET-1, D-236, C-777) | `instance_settings.update` (dashboard), `instance_settings.import`, `instance_settings.reset` (CLI, source `cli`); instance-level rows (`org_id` null), `metadata.change` = per key `{ key, entry_id?, before, after }` with secret fields as `"(secret changed)"` and each value truncated at `SETTINGS_AUDIT_VALUE_MAX`. The Helm mirroring row `instance_settings.helm_sync` is a best-effort system row (it never changes an effective value) |
| Channels | `channel_integration.create\|update\|delete\|autolink_enable\|autolink_disable` (RFE-001), `user_link.create\|delete`; (FIX-300, C-1190) `channel_integration.doorbell_rotate` (security-critical; never the secret); (phase 6, P6-PINGS, C-1183) `channel_integration.username_autolink_enable\|username_autolink_disable` (metadata: the identity provider id) and `user_link.create` with `via: "sso_username"` (metadata: the integration, the platform user reference and the provider; never a token); (phase 6, P6-INSTCHAT, C-1217, C-1219) on an **instance integration** the integration's own events and its admin links go to the instance log (`org_id` null), plus `channel_integration.promote` (security-critical; instance log and the former organization's), `channel_integration.serve\|unserve` (instance log and each affected organization's; metadata: the organization ids) and `channel_integration.org_use_off\|org_use_on` (the organization's log); events naming an agent go to the agent's organization's log (`13 §5.14`) |
| Connector-written credentials (phase 6, P6-PINGS, D-494, C-1186) | `connection.credential_rotate`: actor kind `connector` (the connector id), target the connection, metadata `{ presence_id, integration_id, from_version, to_version, expires_at }` (ids and dates only, never a value), written in the transaction of the compare-and-set write-back (`08 §8.1`). A write-back refused by the compare-and-set is not audited (nothing changed) |
| Data erasure and reassignment | `conversation.delete`, `transcript_event.redact`, `memory.redact`, `automation.reassign` (RFE-021) |
| Channel lists (phase 6, P6-CHL-1, C-1224, C-1225) | **not** security-critical (a rule only narrows): `channel_space_rule.create\|delete` (target the entry; metadata `{ level, integration_id, space_ref, space_kind, effect }`, plus `space_label` for a public channel only (never a private one's) and `agent_id` at the agent level) in the level's log: the instance's (`org_id` null, actor kind `instance_admin`), the organization's, or the workspace's or agent's organization's; best-effort. `channel_limits.update` (target the organization, workspace or agent; metadata `{ level, before, after }`, `null` = inherit), written in the transaction of its change. The instance limit is audited as an instance setting |
| Tool problems (phase 6, P6-FRICTION, D-527(l), C-1198..C-1205) | critical: `org.tool_problems_sharing.update` (`{ share }`), `tool_problem.delete` (`{ issue, reports }`), `tool_problem.known_issue_publish\|unpublish` (`{ issue, length }`, the text in `metadata.text`); best-effort: `tool_problem.resolve\|ignore\|unresolve\|review\|undo` (one row per issue of a bulk action, `{ issue, action_id, scope, how? }`, never the note's text), `tool_problem.update`, `tool_problem.merge`, `tool_problem.split`, `tool_problem.export` (`{ issue, included, omitted, scope }`). Instance-dashboard rows are instance-level (`org_id` null); an organization's are its own. Filing a report writes none (the report is the record) |
| Evals (phase 5, P4-EVAL, C-873) | `eval.question.create\|update\|delete`, `eval.settings.update` (the judge key by id only, never a value), `eval.run.start\|cancel\|delete`, `eval.schedule.create\|update\|delete`; metadata carries ids and counts only, never an expected answer, an answer, a rationale or a token; `eval.run.start` also records `trigger` and `fingerprint_hash`. Not security-critical (best-effort), except `eval.settings.update`, which is critical on every write (one action name has one class; `metadata.judge_changed` says whether the judge key changed, `metadata.change` carries the ids) |

Critical rows record `metadata.change` — the changed field names and, where
non-secret, old → new values (e.g. `role: member → admin`) — and use `outcome =
success`. Attempts refused by authorization (`outcome = denied`) are written
best-effort (there is no transaction to join). Rows for the gateway's own writes
(`approval.expire`, `approval.abandon`) stay best-effort system rows. Everything
not listed — draft policy edits, agent and brief edits, memory and skill writes,
schedules, webhooks, conversation reads, `conversation.owner_view`,
`agent.sandbox_wake` (P5-APIGAP-1: waking a sleeping computer, metadata: the
previous sandbox state), `agent.sandbox_retry` (FIX-029: retrying a failed sandbox start, metadata: the
previous `failure_code`; the start failure itself is not an audited action, the
`sandbox_start_failures` row is its record), `agent.terminal.open` (P4-TERM:
opening a web-terminal session, metadata: agent and workspace) and
`agent.terminal.close` (D-178: its end, metadata: agent, workspace, close code and duration in seconds); the terminal's
bytes are never recorded anywhere, the `terminal_stream_grants` row is its
record), (phase 5, P4-SSH, D-239) `agent.ssh_certificate.mint` (metadata: agent, workspace, key
fingerprint, serial, `valid_before`), `agent.ssh.open` (agent, workspace, key fingerprint, serial,
coarse client address, terminator replica), `agent.ssh.close` (agent, workspace, close reason, duration,
channel counts per mode, byte totals; written once by the close-exactly-once transition) and
`ssh_session.disconnect` (a person or owner ended a session; metadata: session, agent, `by`) — is
best-effort. SSH channel bytes and `exec` command lines are never recorded anywhere.
(phase 6, P6-TPL-3, C-1111/C-1112) The template routes are ordinary best-effort rows too:
`agent.create` made from a template carries metadata `template: "<id>@<version>"` (the grants it wrote
are the critical `grant.create` rows of the one writer), `agent.template_apply` (metadata: `from`, `to`,
`parts`), `agent.template_detach` and `agent.helpers_remove` (metadata: paths).
(phase 5, P5-FILES-1, D-316, C-906) `agent.files.download` (agent, workspace, path, bytes, `via`:
`download`|`editor`), `agent.files.write` (path, bytes, `created`), `agent.files.mkdir` (path),
`agent.files.rename` (from, to) and `agent.files.delete` (path, entries deleted) are best-effort; paths
are truncated to 1,024 bytes; file contents are never recorded anywhere and listings are not audited.
(phase 5, P4-SSH-1) `ssh_key.create` and `ssh_key.delete` (metadata: name, fingerprint; never the key
blob) are **security-critical** (Keys and credentials).
(phase 5, P4-UTOK, D-284(b), C-858) A person's chat-platform token: `user_token.revoke` is
**security-critical** (Keys and credentials; written in the transaction of every end of standing, one row per
token: metadata `reason` (`owner`, `link_removed`, `owner_deleted`, `scim_deprovision`, `integration_deleted`,
`org_deleted`), the integration id and the counts of cancelled approvals and sends). The rest are best-effort:
`user_token.create`, `user_token.grant` and `user_token.ungrant` (also written, in the deleting transaction, when an
agent or workspace goes), `user_token.invalid` (system, after a platform `401`) and `user_token.send` (one per
attempted send: outcome `sent` or `failed`, error code, agent id, conversation id and approval id). None of them
carries the message text, the token or a platform user id by value.
