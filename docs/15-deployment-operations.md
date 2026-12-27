# 15 — Deployment and Operations

Phase: **0**. Artifacts: `deploy/helm/aurora/` (Kubernetes, production) and, for development
and integration testing, the same chart on a local kind cluster (`deploy/kind/`, `deploy/dev/`).
(phase 1, OPS-017) `deploy/compose/` (podman compose) is removed; see §Development.

## Images

One OCI image per component, all tagged with the Aurora version
(`AURORA_VERSION` pins all at once):

| Image | Contents |
|-------|----------|
| `aurora-api` | `aurora-api` (also the migrations job: `aurora-api migrate`) |
| `aurora-gateway` | `aurora-gateway` |
| `aurora-hookhost` | `aurora-hookhost` |
| `aurora-runner` | `aurora-runner` |
| `aurora-relay` | `aurora-relay` (phase 4, P4-PRV-2, deployed only when previews are enabled) |
| `aurora-terminator` | `aurora-terminator` (phase 5, P4-SSH-2, deployed only when `ssh.enabled`; a copy of the single workspace compile like the other service images) |
| `aurora-web` | Next.js standalone build |
| `aurora-connector-fake` | test/dev only |
| `aurora-connector-mattermost` | phase 1 |
| `aurora-sandbox` | sandbox image (`11 §Sandbox image`) — not a service; referenced by the runner. (phase 3, RFE-019) Built on the public official AlmaLinux image by default; a private or mirrored base is a **build-time** override (`SANDBOX_BASE_IMAGE`, see below), not a runtime configuration key |

(phase 1, OPS-023) **Dev images** (`localhost/aurora-dev/*`, `localhost/aurora-e2e/*`) are built from a debug-profile binary in the kind builder container into thin distroless images, for local kind runs only; they are never pushed, and the released images above come only from `images/services/Containerfile` (release profile, sccache-accelerated, `docs/ops/build-performance.md`).

(phase 1, OPS-020) **Registry and tags.** CI builds and publishes every image to
`ghcr.io/alexiri/aurora-<name>` (`api`, `gateway`, `hookhost`, `runner`, `relay`, `web`,
`connector-fake`, `connector-mattermost`, `sandbox`, `sandbox-min`) with `GITHUB_TOKEN`, only after the
lint, test, e2e, web and guard jobs of the same workflow run are green. Pushes to `master` and `v*` tags
publish; pull requests build without pushing. Tags: `sha-<short>` (every publish), `master` (moving),
`<version>` and `<major>.<minor>` from a `vX.Y.Z` git tag, and `latest` only for the newest
non-prerelease semver tag. Images carry OCI labels (source, revision, version, license
`GPL-3.0-or-later`) plus SBOM and max-mode provenance attestations. The Helm chart defaults to
`image.registry: ghcr.io/alexiri` with the chart `appVersion` as tag. The seven service images are copies of a
single compile of the workspace (`images/services/Containerfile`, cargo-chef dependency layer, lld).
`aurora-sandbox-min` is the slim e2e sandbox (OS + supervisor). (phase 4, P4-HAR) The
sandbox image installs the pinned Claude Code and Codex runtimes by default; build with
`SANDBOX_HARNESSES="claude-code"` for a slimmer image. The label `org.aurora.harnesses`
tells the runner what is inside. Helm: `config.hosted.enabled_harnesses` (default
`[claude-code]`); on Kubernetes, which cannot read the label, the chart fills
`runner.image_harnesses` with the five runtimes when the sandbox image is the standard
`aurora-sandbox` (FIX-188, D-153). With any other image, or a slim build, set
`config.runner.image_harnesses` yourself; an explicit value always wins. The runner reports the
list once, when it registers, and the chart does not roll pods on a ConfigMap change, so after
changing it run `kubectl rollout restart` on the runner.

Service images are distroless (`gcr.io/distroless/cc` or equivalent), run as
non-root, contain only their binary, and are built for linux/amd64. arm64 images are not planned: OPS-022 (multi-arch images) was
cancelled by the owner on 2026-11-15 (D-318); there is no arm deployment.

## Configuration

Every service reads one TOML file (`AURORA_CONFIG`, default
`/etc/aurora/aurora.toml`) and environment overrides
`AURORA__<SECTION>__<KEY>` (double underscores, uppercase). Secrets SHOULD come
from environment variables (or files referenced as `*_file`), never be baked
into images. Each service validates the sections it uses at startup and
refuses to start on any error, naming the key.

(phase 5, SPEC-SETTINGS, D-195(b)–(d), D-236..D-238) Instance-wide **settings** that need no
different Kubernetes configuration, no secret root and no development switching are
**application state** from SET-1 on: stored in the database and edited on **Admin › Settings**
(`14 §Instance administration`), applied live. The configuration file still accepts every one of
them, and a key it sets is **locked**: that value is effective and the dashboard shows it
read-only. See *Instance settings* below; the keys are marked in the reference table by that
section's list, not row by row.

### Required secrets

| Variable | Used by | Format |
|----------|---------|--------|
| `AURORA_DATABASE_URL` | api, gateway | Postgres URL (separate roles recommended: API owner role; gateway least-privilege role) |
| `AURORA_ENCRYPTION_KEYS`, `AURORA_ENCRYPTION_ACTIVE_KEY` | api, gateway | `08 §3` |
| `AURORA_SIGNING_KEY`, `AURORA_SIGNING_ACTIVE_KEY` | api | 32 bytes base64 (phase 0). From phase 2 (RFE-007): a ring `id:base64,id2:base64` + the active id (a bare base64 value remains valid as ring id `v0`); rotation procedure `08 §4` |
| `AURORA_INTERNAL_SECRET`, `AURORA_INTERNAL_ACTIVE_KEY` | api, gateway, hookhost | ≥32 random bytes base64 (phase 0). From phase 2 (RFE-007): a ring `id:base64,…` + the active id; every service holding it must have all entries before the active id changes (`08 §4`) |
| `AURORA_RUNNER_SESSION_KEY` | api, runner | 32 bytes base64 |
| `AURORA_RUNNER_TOKEN` | runner | `aur_…` |
| `AURORA_CONNECTOR_TOKEN` | each connector | `aun_…` |
| `AURORA_BOOTSTRAP_RUNNER_TOKEN` (optional) | api | on startup, upsert runner `default` with this token's hash (Helm bootstrap) |
| `AURORA_BOOTSTRAP_CONNECTOR_TOKENS` (optional) | api | `id:aun_…,id2:aun_…` — upsert connector ids (still require manifest approval unless `plugins.allow_unsigned` dev mode auto-approves) |
| `AURORA_CONNECTOR_HOST_TOKEN` | connector-host | (phase 4, P4-MCON) `auh_…` |
| `AURORA_BOOTSTRAP_CONNECTOR_HOST_TOKEN` (optional) | api | (phase 4, P4-MCON) on startup, upsert this `auh_…` token's hash into `connector_host_tokens` as the shared, unbound token (kept for the upgrade path, `§Upgrades`) |
| `AURORA_BOOTSTRAP_CONNECTOR_HOST_TOKENS` (optional) | api | (FIX-120, D-189) JSON `[{"name","token":"auh_…","types":["mattermost"]}]`: per-host tokens bound to connector types, upserted by name at start (hash only; a changed token under the same name revokes the old one). Strictly validated: names unique, `types` non-empty, `auh_` prefix. The chart writes it from `connectorHost.perHostToken` |
| OIDC client secrets | api | referenced from config (`client_secret_env = "…"`) |
| `AURORA_TERMINATOR_TOKEN` | terminator | (phase 5, P4-SSH-2) `aut_…`; the chart hands the same Secret key to the API as `AURORA_BOOTSTRAP_TERMINATOR_TOKEN` (hash kept in memory; no table) |
| `AURORA_SSH_CA_KEY` | api only | (phase 5, P4-SSH-1, D-239(d)) the SSH **user-certificate CA** private key: `ed25519:<base64 of a 32-byte seed>` (what the `secrets` hook generates) or an unencrypted OpenSSH ed25519 private key; the `local` signer. Never given to the terminator (it receives the public key at registration). Required when `ssh.enabled` (startup refusal naming it) |
| `AURORA_SSH_HOST_KEY` | terminator only | (phase 5, P4-SSH-2) the SSH **host** key, same two formats; the same key on every replica so clients can pin it. Required when `ssh.enabled` |
| `AURORA_SMTP_PASSWORD` (or `AURORA_SMTP_PASSWORD_FILE`) | api | (FIX-116) the mailer's password, paired with `email.smtp_username`; `email.smtp_url` carries no credentials (the file is rendered into a ConfigMap), startup refuses userinfo there and in `gateway.egress_proxy`. In the chart: `api.extraEnv` with a `secretKeyRef` |

Setup tooling generates every secret and **never overwrites** an existing one.
(phase 2, RFE-007) For the two rings it only **appends** new entries on request
(`aurora-api keys generate`); Helm's `secrets` hook supports `existingSecret` rings
and a values flag `secrets.rotate.signing` / `secrets.rotate.internal` that appends
one new entry without activating it.

### Instance settings (phase 5, SPEC-SETTINGS, D-236..D-238, SEC-89, SEC-90)

**Policy presets (P5-REFINE-18, D-410).** The dashboard's three presets write these `governance` keys (the token age and the baseline allow-list are never touched):

| Key | Open (default = registry default) | Balanced | Locked down |
|---|---|---|---|
| `governance.egress.minimum_posture` | `open` | `open` | `credentialed_only` |
| `governance.egress.open_lane_minimum` | `enabled` | `enabled` | `allowlist_only` |
| `governance.llm.minimum_posture` | `open` | `open` | `sanctioned_only` |
| `governance.llm.allowed_key_scopes` | `["organization","workspace"]` | `["organization"]` | `["organization"]` |
| `byo.enabled` | `true` | `true` | `false` |
| `byo.minimum_posture` | `owners_only` | `disabled` | `disabled` |

**Organization level** (`lib/policy-presets.ts` `ORG_PRESETS`; the organization's governance document, `05` organization governance): Open = `llm.posture open`, `byo.posture` inherit, `egress.posture open`, `egress.open_lane enabled`; Balanced = same but `byo.posture disabled`, plus, on Internet access, an **organization rule** that asks before write actions (D-427: an allow rule with `require_approval` on host `*` for `POST|PUT|PATCH|DELETE`, named "Ask before changing data", the existing Ask rule shape, no new API; published at once when nothing else waits in the draft); Locked down = `sanctioned_only`, `disabled`, `credentialed_only`, `allowlist_only`. A preset looser than the instance's floor for any key is disabled.

The instance card changes only what the instance owns (D-427): Balanced differs from Open only in key scopes and outside agents, and its sentence says that the organizations' Balanced also asks before changes.

Not built yet: SET-1 builds the framework, SET-2..SET-5 and FIX-124 the sections. Until then
every key below is read from the configuration at start, as the reference table says.

**Effective value.** For every key of the table below (a *movable* key), in this order:

1. **`helm`** — the key is present in the service's configuration (`aurora.toml`, which the chart
   renders from `config.*` and some chart values, or an `AURORA__<SECTION>__<KEY>` override). The
   setting is **locked**: the dashboard shows the value read-only with "Configured in Helm
   (`<helm key>`)", and every write path refuses it (409 `setting_locked`, SEC-89).
2. **`dashboard`** — the value stored in `instance_settings` (`03 §Planned changes`).
3. **`default`** — the application's default (`aurora-config`), the value in the *Default* column
   of the reference table. The chart never renders a default for a movable key (D-237(c)).

A lock is per leaf key. **Whole-list** keys lock as a whole (no merging of Helm and dashboard
entries in one list). **Keyed lists** lock per entry: an entry the configuration defines is
locked ("Managed by Helm") and dashboard entries with other ids sit beside it. A dashboard write
whose entry id is a configuration entry's is refused with a field error (422 `settings_invalid`,
code `entry_id_in_helm`); if the configuration later adds an entry with a stored entry's id, the
configuration's entry replaces it at the next start (mirroring, below). The keyed lists are
`auth.oidc_providers`, `secrets.stores` and `llm.endpoints` (by `id`) and `ratelimit.api.classes`
(by class name). Both kinds are named in the table.

**Helm mirroring.** At every start the API (one replica at a time, under an advisory lock) writes
the configuration's value of each locked key into the stored section when it differs
(`instance_settings.helm_sync`, a best-effort system audit row naming the keys). So **removing a
key from the values file hands it to the dashboard with the value Helm had** — for the API and the
gateway alike — and never reverts it to the default. An install upgraded to SET-1 keeps every key
its values file sets locked: nothing changes behaviour (D-238(a)). The release notes and a banner on
Admin › Settings list the locked keys.

**Validation.** A write (dashboard, import, CLI) is validated on the merged view of all sections by
the same functions as startup validation, cross-section rules included (for example
`approvals.max_timeout_secs` < `hosted.turn_ceiling_secs − 900`, `hosted.default_harness` ∈
`hosted.enabled_harnesses`, `governance.llm.require_key_origin` against every endpoint, at least one
OIDC provider across both sources). At start an invalid merged view refuses to start naming the
section, the key and the reset command (D-238(c)).

**Live application.** After a committed write the API sends `NOTIFY aurora_settings`
`{ "section", "generation" }` (`05 §Event bus`). Every API replica and gateway re-reads that section, validates the merged
view and swaps its settings snapshot atomically; `SETTINGS_RELOAD_POLL` (30 s) compares generations as
a backstop, and a LISTEN reconnect reloads every section. A reload that fails validation keeps the
previous snapshot (error log, `aurora_settings_reload_failed_total{service,section}`); during a
database outage the last snapshot stays in force. No other service reads settings: runners, hook
hosts, relays and connectors get what they need from the API as today. Values a sandbox receives at
boot apply on its next boot (`restart_to_update`, `11`).

**Secrets** entered in the dashboard (OIDC client secrets, the SMTP password, FIX-124's AppRole
secret ids) are sealed in the **inline** store (purpose `instance_setting`, `08 §1`) whatever
`secrets.default_store` says, are never returned, exported or logged, and are replaced by a new seal
(the old one discarded after commit). A secret the configuration supplies through an environment
variable (`client_secret_env`, `AURORA_SMTP_PASSWORD`) locks that field.

**Writes** need an instance-admin session ((phase 5, FIX-157, D-317) no re-authentication), are
security-critical audited with a before/after diff and e-mailed to every instance admin
(`04 §Audit`, `05 §Instance administration`, SEC-90).

**Break-glass** (D-238(b)): `auth.instance_admins` (stays in Helm), a provider defined in Helm,
pinning any key in Helm, and the CLI on any pod with the API image and configuration:

```
aurora-api settings show [<section>]                      # effective values and sources
aurora-api settings reset <section> [--key <k>] [--entry <id>] [--dry-run]
aurora-api settings export [--format yaml|json] > settings.yaml
aurora-api settings import --file settings.yaml [--dry-run]
```

The CLI writes through the same service (validation, generation, critical audit with source `cli`,
notify, admin e-mail; no re-authentication: shell access to the deployment is the authority) and
starts even when the stored settings are invalid. On Kubernetes:
`kubectl -n <ns> exec deploy/<release>-api -- aurora-api settings …`, or, when the API cannot start,
`kubectl -n <ns> debug` / a one-off pod from the API image with the same ConfigMap and Secret
(`docs/operator/upgrades.md`).

**Movable keys** (sections, Admin pages, list kinds, and how today's startup-only readers become live).
(Phase 5, P5-IA, D-340: the "Admin › page" column names each section's settings form. The dashboard
renders the form inside its topic page (`14 §Information architecture` › "Settings live in their
topics"), not as a sidebar entry, and `/admin/settings` is the All settings index.)

| Section | Admin › page | Keys | Lists | Readers → live |
|---|---|---|---|---|
| `governance` | Governance (SET-2) | `governance.llm.allowed_key_scopes`, `.minimum_posture`, `.require_key_origin`, `.known_llm_hosts_extra`; `governance.egress.minimum_posture`, `.baseline_allowlist`, `.open_lane_minimum`; `governance.agent_tokens.max_age_days`; `byo.enabled`, `byo.minimum_posture`, `byo.default_source_cidrs`, `byo.require_context_credentials` | whole: `allowed_key_scopes`, `known_llm_hosts_extra`, `baseline_allowlist`, `default_source_cidrs` | API governance service (org validation, pickers, BYO create/regenerate) and the gateway's instance governance (built at start today) swap on reload; the gateway then drops its effective-governance and credential-identity caches (scope `all`), so `byo.enabled` and the floors apply without the rolling restart `08 §11.9` used to need. A change runs `08 §11.2`'s re-evaluation (stored origins, model overrides) for every organization as a background job, and a tightened token maximum age `08 §7`'s retrofit |
| `llm` | LLM endpoints (SET-3) | `llm.enabled_providers`, `llm.provider_preference`, `llm.endpoints` | whole: `enabled_providers`, `provider_preference`; keyed by `id`: `endpoints` (a Helm endpoint is locked, dashboard endpoints with other ids beside it) | API (secret create, pickers, model readiness, setup wizard) and gateway (endpoint table, reserved LLM hosts, known LLM hosts minus endpoint hosts) rebuild on reload; gateway resolution caches dropped (`all`); the same re-evaluation as `governance`. (phase 5, P4-LLM spec batch, D-262) The gateway also rebuilds the destination guard's endpoint allowance (Helm endpoints only) and drops LLM mint entries of changed endpoints; dashboard endpoints follow `gateway.allowed_private` (section `limits`), and a write is refused for `http_needs_private_host`, `endpoint_host_claimed` and `allowed_paths_not_supported`, with the preview warning `endpoint_resolves_private` (C-800, C-813) |
| `sign_in` | Sign-in (SET-4) | `auth.signup_mode`, `auth.org_creation`, `auth.session_idle_secs`, `auth.session_absolute_secs`, `auth.cli_key_ttl_days`, `auth.oidc_providers` | keyed by `id`: `oidc_providers` | API only: the provider registry and discovery cache rebuild on reload (a sign-in in flight with a removed provider fails `oidc_provider_unknown`); a shorter session lifetime applies to existing sessions at their next request, a longer one to new sessions only; `cli_key_ttl_days` to keys minted afterwards |
| `email` | Email (SET-4) | `email.smtp_url`, `email.from`, `email.smtp_username`, `email.smtp_password` (secret) | — | API mailer rebuilt on reload |
| `secrets` | Secret stores (FIX-124) | `secrets.default_store`, `secrets.stores` (Vault store definitions and `reference_scopes`) | keyed by `id`: `stores` | API and gateway rebuild their store registry (FIX-124) |
| `agents` | Agents & sandboxes (SET-5) | `agents.default_name`, `agents.default_brief`, `hosted.enabled`, `hosted.default_harness`, `hosted.enabled_harnesses`, `hosted.default_timezone`, `hosted.idle_stop_secs`, `hosted.background_cap_secs`, `hosted.turn_ceiling_secs`, `hosted.turn_stall_secs`, `hosted.sandbox_ready_timeout_secs`, (P5-GUIDE-7) `hosted.platform_tools`, (P6-MIX-4) `hosted.model_translation`, (P6-LIM-8, D-593) `hosted.home_idle_retention_days`, (P6-WARM-2) `hosted.warm_on_intent` | whole: `enabled_harnesses` | API only, read at use: defaults apply to workspaces and agents created afterwards, deadlines to turns and starts begun afterwards. `enabled_harnesses` must be among the harnesses registered runners report (422 `harness_not_available`). The page also shows each runner's sandbox sizes and `max_sandboxes` read-only (D-235(a)) |
| `approvals` | Approvals (SET-5) | `approvals.timeout_secs`, `approvals.max_timeout_secs`, `approvals.email_notifications`; (P4-011B, D-265(c), C-829; registered by whichever of SET-5 and P4-011B-2 lands second) `approvals.park.enabled`, `.threshold_secs`, `.max_timeout_secs`, `.resume_window_secs`, `.deny_cooldown_secs`, `.max_body_bytes`, `.max_pending_per_agent` | — | API and gateway, read per hold, park, grant lookup and decision. Cross-key rule `approvals.park.threshold_secs ≤ approvals.max_timeout_secs ≤ approvals.park.max_timeout_secs` (422 `settings_invalid`, codes `park_threshold_above_hold_max` / `park_max_below_hold_max`). The parking switch governs only new parked approvals (D-264(b)); turning it on and raising its maxima, window or caps are loosenings, lowering the threshold or the cooldown too |
| `retention` | Retention & storage (SET-5) | `retention.request_log_days`, `retention.conversation_days_max`, `attachments.default_org_quota_mib`, `attachments.org_quota_mib_max`, `attachments.days_max` | — | API jobs, read per sweep; a lower ceiling clamps organizations' effective values (tighten-only, `10`) |
| `skills` | Skills (SET-5) | `skills.library.enabled`, `skills.library.refresh_interval_secs`, `skills.library.bytes_per_agent` | — | API, read per refresh |
| `scim` | Directory sync (SET-5) | `scim.enabled`, `scim.allowed_email_domains`, `scim.rate_per_minute`, `scim.token_max_days` | whole: `allowed_email_domains` | API, read per request; `scim.enabled` defaults to `scim.available` and cannot be turned on without it |
| `previews` | Previews (SET-5) | `previews.session_ttl_secs`, `previews.session_idle_secs`, `previews.bytes_per_share_day`, `previews.shares_per_agent`, `previews.shares_per_org`, `previews.awake_cap_secs` | — | API, read per use (`previews.enabled` and `previews.domain` stay in Helm) |
| `terminal` | Terminal (SET-5) | `terminal.enabled`, `terminal.awake_cap_secs`, `terminal.wake_window_secs`, `terminal.wake_wait_secs` | — | API, read per open; runners register the `terminal` capability whenever they can serve it and the API checks the live switch; `terminal.enabled` defaults to `terminal.available` and cannot be turned on without it |
| `outgoing_webhooks` | Outgoing webhooks (P5-WEBHOOK-2, C-912) | `outgoing_webhooks.per_minute_max` (default 30, 1–600), `outgoing_webhooks.per_day_max` (default 500, 1–100,000): the most sends one webhook gets a minute and a day; an organization (`settings.outgoing_webhooks_per_minute_max` / `_per_day_max`) and a webhook (`config.rate`) may only lower them, and a lowered ceiling applies at once to existing webhooks. The org switch `outgoing_webhooks.enabled` (default on) is set through `PATCH /v1/orgs/{org}` (`settings.outgoing_webhooks_enabled`). Read live by the API and the gateway; Helm `config.outgoing_webhooks.*` locks a key |
| `tool_problems` | Tool problems (phase 6, P6-FRIC-1A, C-1198; the form is on Administration › Tool problems, `14 §Tool problems`) | `tool_problems.enabled` (default `true`: hosted agents have the `friction_report` tool and its instruction paragraph; off removes them at the next home sync, issues stay readable), `tool_problems.report_retention_days` (default 90, 7..365) | — | API, read per filing, per catalogue build and per retention sweep; turning it on is not a loosening of any posture. (Later, P6-FRICTION Part 4, not specified: the model key of `friction_match`.) The organization switch `share_tool_problems` (default on) is set through `PATCH /v1/orgs/{org}` (`settings.share_tool_problems`) |
| `channels` | Chat channels (phase 6, P6-CHL-1, D-534, C-1223) | `channels.max_members` (default 100, 2..1 000 000): the most members a chat channel may have for an agent to answer there; organizations, workspaces and agents may only set a lower one (`13 §5.15`) | — | API, read per question. Raising it is a loosening. Helm `config.channels.max_members` locks the key |
| `limits` | Limits (SET-5) | `ratelimit.api.multiplier`, `ratelimit.api.org_per_minute`, `ratelimit.api.classes`, `gateway.allowed_private`, `gateway.condition_body_bytes`, `gateway.upstream_header_timeout_secs` | keyed by class name: `classes`; whole: `allowed_private` | API limiter (bucket parameters swap; existing bucket state is kept, so a change applies from the next take) and gateway (destination guard, condition body cap, header timeout for new requests). `allowed_private` opens private-address egress and is read by the API for app-instance probes too: every change is flagged as a loosening when it adds an entry |

**Not settings** (stay in the configuration; no settings entry exists, D-237(b)): secret and key
roots (`§Required secrets`), `database.*`, `server.*`, `auth.instance_admins`, `auth.trusted_origins`,
`api.*_internal_url`, `hookhost.*`, `gateway.*` binds, certificates, proxy URLs, `trusted_proxies`,
`egress_proxy` and `resolve_cache_ttl_secs`, `runner.*` (including sandbox sizes and
`max_sandboxes`, D-235(a)), `relay.*`, `connector_host.*`, `previews.enabled`, `previews.domain`,
`terminal.available`, `scim.available`, `ratelimit.counters.*`, `events.*`, `tls.*`, `plugins.*`,
`telemetry.*`, `push.*`, `blobs.*`, `governance.llm.known_llm_hosts` (the replacement list), and
every development or test switch: `auth.dev_idp.*`, `hosted.allow_fake_harness`,
`gateway.insecure_loopback_injection`, `plugins.allow_unsigned`, `runner.dev_*`,
`connector_host.test_types`, `ratelimit.api.enabled`, `email.log_links`, (phase 5, P4-LLM,
D-260(e)) `llm.dev_upstream_overrides`, (phase 5, P4-011B, D-267(b)) `push.dev_endpoint_overrides`
(SEC-89). (P4-011B, D-266(a)) `push.*` stays here as D-237(b) decided: its switch renders an egress
NetworkPolicy and its key is a secret root.

### Configuration reference (keys and defaults)

| Section.key | Default | Services | Meaning |
|-------------|---------|----------|---------|
| `server.external_url` | — (required) | api, web, gateway | public origin, e.g. `https://aurora.example.org` |
| `server.bind` | `0.0.0.0` | all | listen address |
| `gateway.internal_bind` | `server.bind` | gateway | address for the internal listener :4103; must not be sandbox-reachable (SEC-09); startup warns if it overlaps `server.bind` |
| `runner.ops_bind` | `127.0.0.1` on podman, else `server.bind` | runner | address for the ops listener :4106; same rule; on podman an overlap with the sandbox-facing bind is a startup error (FIX-094) |
| `server.trusted_proxies` | `[]` | api | CIDRs whose `X-Forwarded-For` is trusted |
| `connector_host.api_url` | `http://127.0.0.1:4101` | connector-host | (phase 4, P4-MCON) the API the host registers with; the token comes from `AURORA_CONNECTOR_HOST_TOKEN` (`auh_`) |
| `connector_host.listen` / `connector_host.ops_port` | `0.0.0.0:4110` / `4192` | connector-host | (phase 4, P4-MCON) platform callbacks (`/connectors/<id>/…`) / health and metrics |
| `connector_host.types` | `["mattermost", "gitlab", "jira"]` | connector-host | (phase 6, P6-PINGS, D-519(j)) the built-in types this host announces (`fake` stays under `test_types`); an unknown name fails startup; the chart renders it from `connectorHost.types` and binds the host token to the same list |
| `connector_host.test_types` | `false` | connector-host | (phase 4, P4-MCON) also announce the `fake` type (development and e2e only; startup warns); **development-only key**: refused unless `server.external_url` is loopback (FIX-116) |
| `skills.library.enabled` | `true` | api | (phase 4, P4-GSL) kill-switch of the git skill library; invisible until an org admin adds a repository; no new infrastructure (`§Git skill library`) |
| `api.gateway_internal_url` | `http://aurora-gateway:4103` | api | (phase 4, P4-GSL, D-154) the gateway's internal listener as the API reaches it for `POST /internal/v1/account-test` (`06`; the library-fetch route it first served was removed, P5-SKLIB-1); the internal secret ring authenticates; must be an `http(s)` URL (startup refusal naming the key otherwise) |
| `skills.library.refresh_interval_secs`, `skills.library.bytes_per_agent` | 900 (≥ 300), 4 MiB (lower only) | api | (phase 4, P4-GSL) `LIBRARY_REFRESH_INTERVAL`, `LIBRARY_BYTES_PER_AGENT` (`02 §Limits`) |
| `plugins.addon_sources.update_interval` | `1d` | api | (phase 5, P5-ASRC, D-250) how often every addon source is re-checked: one of `6h`, `12h`, `1d`, `1w`, `2w`, `1mo`, `never` (`never` = manual checks only); anything else refuses startup. The poll shares the per-source lease with the manual "Check now" (`02 §Limits` `ADDON_*`, `22-addon-repos.md`) |
| `previews.enabled` | `false` | api, relay | (phase 4, P4-PRV-1) master switch for port previews; **off unless configured**; when `true` the API refuses to start without a valid `previews.domain` (`§Port previews`). Helm: the chart value `relay.enabled` is the single switch — it mirrors `config.previews.enabled` (FIX-056), so `helm upgrade --set relay.enabled=true --set relay.domain=…` wires everything; set the config key only to agree explicitly, never alone |
| `previews.domain` | — | api, relay | (phase 4, P4-PRV-1) the DNS suffix of preview hostnames, e.g. `preview.example.org`; needs a wildcard DNS record and a wildcard TLS certificate; must not be, contain or sit under the dashboard host (startup validation, `§Port previews`) |
| `previews.session_ttl_secs`, `previews.session_idle_secs`, `previews.bytes_per_share_day` | 28800, 3600, 5 GiB | api, relay | (phase 4, P4-PRV-2) lower only for the first two (`02 §Limits`) |
| `relay.api_url` | `http://127.0.0.1:4101` | relay | (phase 4, P4-PRV-2) the API it registers with; the anchor token comes from `AURORA_RELAY_TOKEN` (`aul_`) |
| `relay.listen` / `relay.ops_port` | `0.0.0.0:4112` / `4193` | relay | (phase 4, P4-PRV-2) edge-facing HTTP / health and metrics |
| `relay.trusted_proxies` | `[]` | relay | (FIX-090) CIDRs of the edge proxies in front of the relay (same syntax, semantics and default as `server.trusted_proxies`; `/0` refused): when the socket peer is inside one, the visitor's address is the rightmost untrusted `X-Forwarded-For` entry (grant-redemption limit, outbound `X-Forwarded-For`); without it the socket peer is the client address |
| `relay.max_streams`, `relay.max_streams_per_user`, `relay.request_body_max_bytes` | 2048, 64, 100 MiB (chart: 2048, 64, **32 MiB**) | relay | (phase 4, P4-PRV-2) per replica; lower only for the last two. 100 MiB is the ceiling and the binary's default; the Helm chart deliberately ships the lower 32 MiB (`docs/23`), raise it to at most 100 MiB if previews must accept larger uploads (FIX-074) |
| `runner.stream_bind` / `runner.stream_tls.*` | `server.bind`:4108 / off | runner | (phase 4, P4-PRV-2) the relay-facing stream listener (only opened once the API reports previews, the terminal or SSH on — at registration or, P5-REFINE-4 C-1057, at any later work poll, so a `helm upgrade` that turns the terminal on needs no runner restart) and optional TLS (`cert_file`, `key_file`). The runner registers the `stream_tls` capability; the API derives the endpoint scheme it hands the relay from it (`ws://` off, `wss://` on, `16 §W18`) — the relay verifies the presented certificate against its own trust configuration |
| `terminal.enabled` | `false` | api | (phase 4, P4-TERM, D-161) the dashboard's web-terminal surface (`GET /v1/agents/{agent}/terminal`): off means every route answers 404 `terminal_disabled` and the runner registers no `terminal` capability; the runner opens :4108 when previews **or** the terminal is enabled. Helm: the chart value `terminal.enabled` is the single switch — it mirrors `config.terminal.enabled` (FIX-053), so `helm upgrade --set terminal.enabled=true` wires everything; set the config key only to agree explicitly, never alone. (phase 5, SET-5, D-237(d)) A movable setting (*Instance settings*): its default becomes the value of `terminal.available`, and the chart value renders `terminal.available` instead of this key |
| `terminal.available` | `false` | api | (phase 5, SET-5, D-237(d)) the deployment provides the terminal's wiring (the runner's :4108 listener and, on Kubernetes, the NetworkPolicy flows). Rendered by the chart from its `terminal.enabled` value; set it to `true` by hand on other deployments that route :4108. Not a setting: `terminal.enabled` cannot be turned on while it is `false` (422 `setting_requires_deployment`) |
| `ssh.enabled` | `false` | api, terminator, runner (via the API) | (phase 5, P4-SSH-1/2, D-239) SSH access to sandboxes: off means every SSH route answers 404 `ssh_disabled`, no key can be registered, the API answers registering runners `ssh_enabled: false` (a runner advertises its `ssh` capability always; the answer decides) and the chart deploys no terminator. Helm: the chart value `ssh.enabled` is the single switch and mirrors `config.ssh.enabled` (the FIX-053/FIX-056 pattern: both set and unequal, or the config key alone, fails the render). Requires `terminal.enabled` (D-358): the render fails without it, and the API refuses to start with `ssh.enabled` and not `terminal.enabled` (FIX-162) |
| `ssh.public_host` / `ssh.public_port` | host of `server.external_url` / `22` | api | (phase 5, P4-SSH-1) the name and port people connect to (the terminator's LoadBalancer address or a DNS name for it); shown in the dashboard, returned by `GET /v1/ssh` and the mint, used in `known_hosts` lines (`[host]:port` when the port is not 22) |
| `ssh.cert_ttl_secs` | 900 | api | (phase 5, P4-SSH-1) `SSH_CERT_TTL`, 60 … 86 400 |
| `ssh.ca.previous_public_keys` | `[]` | api | (phase 5, P4-SSH-1) OpenSSH public-key lines of retired CA keys the terminators still accept (a rotation's overlap, at least `ssh.cert_ttl_secs`); the API never signs with them |
| `ssh.sessions_per_user`, `ssh.sessions_per_agent`, `ssh.idle_timeout_secs` | 4, 8, 600 | api | (phase 5, P4-SSH-2) lower only (`02 §Limits`); the API hands the idle timeout to the terminators at registration |
| `ssh.awake_cap_secs` / `ssh.wake_wait_secs` | 14400 / 90 | api | (phase 5, P4-SSH-2) `SSH_AWAKE_CAP` (≤ `hosted.background_cap_secs`) / `SSH_WAKE_WAIT` |
| `terminator.api_url` | `http://127.0.0.1:4101` | terminator | (phase 5, P4-SSH-2) the API it registers with; the anchor token comes from `AURORA_TERMINATOR_TOKEN` (`aut_`) |
| `terminator.listen` / `terminator.ops_port` | `0.0.0.0:2222` / `4194` | terminator | (phase 5, P4-SSH-2) the SSH listener / health and metrics |
| `terminator.max_preauth`, `terminator.max_preauth_per_ip` | 256, 8 | terminator | (phase 5, P4-SSH-2) `SSH_PREAUTH_MAX`, `SSH_PREAUTH_PER_IP` per replica (lower only) |
| `terminal.awake_cap_secs` | 14400 | api | (phase 4, P4-TERM) `TERMINAL_AWAKE_CAP`, at most `hosted.background_cap_secs`; since FIX-116 the terminal keep-awake is bounded by this key (not `previews.awake_cap_secs`), and `terminal.wake_window_secs` sets the wake-demand window |
| `terminal.wake_window_secs` / `terminal.wake_wait_secs` | 60 / 45 | api | (phase 4, P4-TERM) the wake-demand window on open / how long the WebSocket upgrade may wait for a waking sandbox |
| `previews.shares_per_agent`, `previews.shares_per_org` | 10, 200 | api | (phase 4, P4-PRV-1) lower only (`02 §Limits`) |
| `previews.awake_cap_secs` | 14400 | api | (phase 4, P4-PRV-1) `PREVIEW_AWAKE_CAP`, at most `hosted.background_cap_secs` |
| `database.max_connections` | 20 (api), 10 (gateway) | api, gateway | pool size |
| `database.gateway_role` | — | api (migrations) | login role the **operator creates** (`CREATE ROLE <r> LOGIN PASSWORD '…'`; the Helm chart's bundled evaluation Postgres creates `aurora_gateway` itself, FIX-106); `migrate` only grants it the gateway privileges (`03`) and fails if it does not exist. The gateway must then connect as it (its own `AURORA_DATABASE_URL`; Helm `database.gatewayExistingSecret`). Running the gateway as the main login is the exception, never the default (`01`, "Gateway ↔ database") |
| `auth.signup_mode` | `invite_only` | api | `open`, `invite_only`, `sso_jit` |
| `auth.org_creation` | `instance_admins` | api | or `anyone` |
| `auth.instance_admins` | `[]` | api | emails |
| `auth.trusted_origins` | `[]` | api | extra origins for CSRF checks |
| `auth.session_idle_secs` / `auth.session_absolute_secs` | 1209600 / 2592000 | api | |
| `auth.cli_key_ttl_days` | 90 | api | (FIX-108, D-178) lifetime of an API key minted by the CLI device login (`04 §CLI login`); `0` = never expires, at most 3650; earlier keys are not changed |
| `auth.oidc_providers[]` | — | api | `04 §OIDC`; (phase 1, RFE-004) **at least one required** (or `auth.dev_idp.enabled`), `require_email_verified` removed; (D-118) `trusted_email_domains` (default `[]`): exact domains whose addresses count as verified without the `email_verified` claim; (FIX-108, D-178) `link_existing_users` (default: `true`, `false` for a provider with `trusted_email_domains`): may a first sign-in link to an account created through another provider with the same e-mail (`email_linked_elsewhere` when not); (phase 4, P4-IDP-1, D-139) `role_claim` (dot path), `role_claim_source` (`id_token` \| `userinfo`), `require_role` (default `false`), `role_mappings[]` (`value` → `instance_admin`, `org {slug, role}`, `workspaces [{slug, role}]`), `04 §OIDC role claims`; (phase 4, P4-GRP-1, D-156) `group_claim` (dot path, e.g. `cern_roles` or `groups`) and `group_claim_source` (`id_token` \| `userinfo`): the claim whose values feed IdP-linked groups (`04 §IdP-linked groups`); unset = no IdP-linked groups for this provider. (phase 6, P6-PINGS, C-1183) `username_claim` (dot path in the ID token, default `preferred_username`): the sign-in name kept with the identity, used only by an integration's SSO-username link (`04 §OIDC`). (phase 5, SET-4, D-235(b), D-237) A keyed list (by `id`): providers defined here are locked ("Managed by Helm"), more are added on Admin › Sign-in with the client secret sealed (`client_secret`, never returned); "at least one provider" then counts both sources |
| `auth.dev_idp.enabled`, `auth.dev_idp.issuer`, `auth.dev_idp.internal_url` | `false`, —, `issuer` | api | (phase 1, RFE-004) registers the development provider `dev` served by `aurora-dev-idp`; `issuer` is the URL the browser reaches, `internal_url` (optional) where the API itself reaches the IdP (discovery, token, JWKS; the chart sets it to the Service); refused unless `server.external_url` is on `localhost`, `*.localhost`, `127.0.0.1` or `[::1]` (`04 §Development and end-to-end sign-in`) |
| `email.smtp_url`, `email.from`, `email.smtp_username`, `email.log_links` | —, —, —, `false` | api | unset ⇒ log-only mode; used for invitations and (phase 2, RFE-011a) approval notifications. `email.from` (an e-mail address) is required when `email.smtp_url` is set, or startup fails. `smtp_url` is `smtp(s)://host:port` with **no userinfo**; `smtp_username` and `AURORA_SMTP_PASSWORD` go together (FIX-116). Log-only mode logs recipient and subject; the sign-in/invitation **link** (a token) only when `email.log_links = true` (development; the dev and kind values set it). (phase 5, SET-4, D-237(f)) `smtp_url`, `from` and `smtp_username` are movable settings, and the dashboard's sealed `email.smtp_password` replaces `AURORA_SMTP_PASSWORD` when that variable is unset (when it is set, the password is locked); `email.log_links` is a development switch and stays configuration-only |
| `secrets.default_store`, `secrets.stores[]` | `inline` | api, gateway | `08 §2` |
| `secrets.stores[].kind = "hashicorp-vault"` | — | api, gateway | (phase 3, `21 §Phase 3 — HashiCorp Vault secret store`, C-370..C-375) a Vault KV v2 store; `id` follows the existing rule (non-empty, no `:`, unique). `secrets.default_store` may name it (managed values are then written to Vault). Both services build the store from their own configuration, so each may use its own `auth` role (recommended: the gateway reads managed and reference paths and writes managed connection-credential paths only) |
| `secrets.stores[].address` | — (required) | api, gateway | Vault base URL, `https://host[:port]` with no path, query or credentials; `http://` is accepted only for a loopback host (dev server); anything else refuses startup naming the key |
| `secrets.stores[].ca_file` | unset (system roots) | api, gateway | PEM bundle that verifies the Vault server certificate; must be readable at startup |
| `secrets.stores[].auth.method` | — (required) | api, gateway | `kubernetes` (service-account JWT), `approle` (role id + secret id from the environment) or `token` (development; startup logs a warning); any other value refuses startup |
| `secrets.stores[].auth.mount` | the method name (`kubernetes` / `approle`) | api, gateway | auth mount path of the method (not used by `token`); non-empty, no leading or trailing `/` |
| `secrets.stores[].auth.role` | — | api, gateway | Vault role; required for `kubernetes`, refused for other methods |
| `secrets.stores[].auth.jwt_path` | `/var/run/secrets/kubernetes.io/serviceaccount/token` | api, gateway | `kubernetes` only: file holding the service-account JWT, re-read at every login |
| *(D-244)* `aurora-api secrets migrate --to <store>` | — | api | leaves the instance settings' sealed fields (an AppRole secret id among them) in the inline store; `--to inline` and `rekey` still re-seal them |
| `secrets.stores[].ca_pem`, `secrets.stores[].auth.role_id`, `secrets.stores[].auth.secret_id` | — | api, gateway | (phase 5, FIX-124) the forms the dashboard writes: the store's CA as PEM text (excludes `ca_file`); an AppRole role id as a literal (excludes `role_id_env`); the secret id as a value sealed in the inline store (`{ "$secret": { ref, owner } }`; excludes `secret_id_env`). Not rendered by the chart |
| `secrets.stores[].auth.role_id_env`, `secrets.stores[].auth.secret_id_env` | — | api, gateway | (names follow `client_secret_env`) `approle` only, both required: names of environment variables holding the role id and secret id; an unset or empty variable refuses startup naming the key |
| `secrets.stores[].auth.token_env` | — | api, gateway | `token` only, required: name of the environment variable holding the token |
| (renewal) | — (no key) | api, gateway | the store renews its token itself at two thirds of the token TTL and logs in again when renewal fails or the token is not renewable; failure to obtain a valid token makes every operation fail `StoreUnavailable` (503 `secret_store_unavailable`) until it succeeds |
| `secrets.stores[].kv_mount` | `secret` | api, gateway | KV **version 2** mount; non-empty, no leading or trailing `/`. Reference paths (C-371) are relative to it |
| `secrets.stores[].managed_prefix` | `aurora` | api, gateway | managed values live at `<kv_mount>/data/<managed_prefix>/<org_id>/<purpose>/<owner_id>` (fixed layout; only the prefix is configurable); 1..128 chars, segments of `[A-Za-z0-9._-]`, no `.`/`..`/empty segment. The mount's `max_versions` SHOULD be ≥ 10 |
| `secrets.stores[].reference_scopes[]` | `[]` (no org may reference) | api, gateway | which org may reference which paths (SEC-61; phase 3, D-107): entries `{ org_id, paths: [glob, …] }`. `org_id` is the organization's **immutable id** (a UUID string; anything else refuses startup naming the key), never its slug: a slug can be changed, freed and taken by another org, which must never inherit a scope. An id that matches no org grants nothing. Operators find an org's id with `GET /v1/admin/orgs` (instance admin; `id`, `slug`, `name` per org, C-203) or, as an org member, `GET /v1/resolve?org=<slug>` (`org.id`). `paths` non-empty, each glob either an exact path or a prefix ending in a single trailing `*` (the phase-0 `memory` store rule; `*` anywhere else is refused), relative to `kv_mount`, no leading `/`, no `.`/`..`/empty segment; a glob equal to, inside or covering `<managed_prefix>/` refuses startup (no reference can reach another org's managed values). Several entries for one id are unioned. Matched against the secret's org id at every resolve and open |
| `llm.enabled_providers`, `llm.provider_preference`, `llm.endpoints[]` | `["litellm","anthropic"]` | api, gateway | `08 §6`; each endpoint may set `allowed_models` and `key_origin` (`method` = `endpoint` \| `litellm_team` \| `provider_account`, with `allowed_organization_ids`, `allowed_workspace_ids`, `allowed_team_ids`); (phase 4, FIX-019, D-136) (phase 4, D-177, FIX-105) a `litellm` endpoint may set **`allowed_paths`** (absolute paths or a `/*` prefix, at most 32): the sanctioned key is injected only on the inference routes (`08 §6`; for `litellm` also `GET /model/info`, phase 5, D-367) plus these, anything else is refused 403 `llm_path_not_permitted`; (phase 5, FIX-170, D-372) a `litellm` endpoint needs no `default_model`: an agent without a model uses the first chat model its key serves, in LiteLLM's order (`08 §Model selection`). A `default_model` is used only for keys whose listing contains it, so on a LiteLLM serving several namespaces with different model names it is safer to leave it unset and order the models in LiteLLM (before FIX-170 a missing `default_model` started with a warning and failed turns `no_default_model`). Set `default_model` (a model id served by the endpoint, e.g. a Claude model for the `claude-code` harness). An unknown `key_origin.method` refuses startup with the nearest valid value suggested |
| `llm.endpoints[]` provider keys (phase 5 (D-138, moved from phase 4), P4-LLM, D-121) | — | api, gateway | per provider, in addition to the common `id`, `provider`, `display_name`, `dialects`, `default_model`, `models`, `allowed_models`, `key_origin`: **`openai`**: `organization`, `project` (optional, not secrets); **`azure_openai`**: `base_url` (required, `https://<resource>.<azure-domain>`, host only), `models` and `default_model` required (deployment names); **`bedrock`**: `region` (required, e.g. `eu-central-1`), `base_url` (optional VPC endpoint override), `dialects` (default `["anthropic_bedrock"]`); **`vertex`**: `project_id` and `location` (required), `models` and `default_model` required; **`openai_compatible`**: `base_url` (required; `https`, or `http` like `litellm` — for a dashboard endpoint only to a loopback host or one covered by `gateway.allowed_private`, D-262), `auth_header` (`authorization` default \| `api-key` \| `x-api-key`), `models_path`, `allowed_paths` (the set is derived from `dialects`; `["/*"]` opts out). (phase 5, P4-LLM spec batch, D-260(b)) `allowed_paths` **adds** paths to the provider's inference set (absolute or `/*` subtree, ≤ 32) and is accepted for `litellm`, `openai_compatible`, `anthropic`, `openai` and `azure_openai`; on `bedrock` or `vertex` it refuses startup (and a settings write, `allowed_paths_not_supported`) — it never narrows (the earlier "narrow" wording was withdrawn). The auth mode is a property of the **key** (`08 §LLM secrets`), never of the entry: one endpoint accepts every auth mode its provider supports (`azure_openai`: `api_key`, `azure_entra`; `bedrock`: `aws_assume_role`, `aws_sigv4`, `api_key`), except that a `provider_account` key-origin rule on `azure_openai` admits `azure_entra` keys only. Credentials never appear here: an entry with a key such as `api_key`, `access_key*`, `secret*`, `private_key`, `password` or `token`, an unknown key, a non-https `base_url` (loopback excepted), or an invalid region/location/project id refuses startup naming the key (`08 §Phase 4 providers`). (phase 5, P5-MODELS-1, D-303, C-875) Every provider also accepts **`model_roles`** (`{ large?, medium?, small? }`, each a model id this endpoint serves) and **`model_info`** (`{ "<model id>" = { context_window?, capabilities? } }`, ≤ `MODEL_INFO_MAX` entries; `capabilities` ⊆ `effort`, `thinking`, `adaptive_thinking`, `interleaved_thinking`). Model ids must match `MODEL_ID_PATTERN`. A role must be on the entry's own `allowed_models` when that is set, and on `models` when the list is static. Otherwise startup or the settings write is refused with `value_invalid`, naming the key (D-248(c)). An unknown role or capability is refused the same way. Both keys are live-reloadable like the rest of the entry (`08 §Model roles`) |
| `llm.enabled_providers` additions | default unchanged | api, gateway | (phase 5 (D-138, moved from phase 4), P4-LLM) accepts `openai`, `azure_openai`, `bedrock`, `vertex`, `openai_compatible` besides `litellm`, `anthropic`; the default stays `["litellm","anthropic"]`, so an existing configuration behaves exactly as before |
| `governance.llm.allowed_key_scopes` | `["organization","workspace"]` | api, gateway | key scopes any org may permit (`08 §11`) |
| `governance.llm.minimum_posture` | `open` | api, gateway | `open` or `sanctioned_only` — floor for every org |
| `governance.llm.require_key_origin` | `false` | api, gateway | when `true`, startup fails unless every endpoint declares a `key_origin` |
| `governance.llm.known_llm_hosts` | built-in list (below) | api, gateway | model-API hosts without a configured endpoint; `known_llm_hosts_extra` appends |
| `governance.egress.minimum_posture` | `open` | api, gateway | `open` or `credentialed_only` — floor for every org |
| `governance.egress.baseline_allowlist` | `[]` | api, gateway | `[{ host, path? }]` merged into every org's egress allow-list |
| `governance.egress.open_lane_minimum` | `enabled` | api, gateway | (phase 1, RFE-003) `enabled` \| `allowlist_only` \| `disabled` — floor of the open-lane posture for every org and workspace; `allowlist_only` uses the baseline allow-list (set one) |
| `agents.default_name` | `Daneel` | api | default agent and shared-bot name |
| `agents.default_brief` | (neutral text in `10`; phase 3, RFE-019: was the Daneel persona in phase 0–2) | api | brief given to the default agent of **new** workspaces; ≤20 000 chars; empty = the default; never changes existing agents |
| `channels.max_members` | 100 | api | (phase 6, P6-CHL-1, D-534, C-1223) the most members a chat channel may have for an agent to answer there (2..1 000 000); the ceiling of every organization's, workspace's and agent's own limit (`13 §5.15`). Direct messages and issue trackers have none |
| `tool_problems.enabled` | `true` | api | (phase 6, P6-FRIC-1A, C-1198) hosted agents may report tool problems (`friction_report`, `24 §10c`); off removes the tool and its instruction paragraph at the next home sync; reports and issues stay |
| `tool_problems.report_retention_days` | 90 | api | (phase 6, P6-FRIC-1A, C-1198) days a tool-problem report is kept (7..365; issues and their counters stay until an instance admin deletes them) |
| `agents.templates.enabled` | `true` | api | (phase 6, P6-TPL-2, C-1113) the agent-templates kill switch: when off, the organization and workspace template routes answer 404 `templates_disabled`; the admin routes keep working |
| `agents.templates.update_interval` | `1d` | api | (phase 6, P6-TPL-2, C-1113) the schedule a newly added template source starts with (`6h\|12h\|1d\|1w\|2w\|1mo\|never`; an admin can change it per source) |
| `hosted.enabled` | `true` | api | hosted agents available |
| `hosted.default_harness` | `claude-code` | api | must be in `hosted.enabled_harnesses` or startup fails |
| `hosted.enabled_harnesses` | `["claude-code"]` | api | (phase 4, P4-HAR, D-122) harness ids agents may use (`claude-code`, `codex`; phase 5, P5-HARN, D-361: `pi`, `goose`, `opencode`, none enabled by default; `fake` only with `hosted.allow_fake_harness`); an unknown id refuses startup. Enabling a harness also needs a runner image that contains it (image label `org.aurora.harnesses`, `11 §Sandbox image`; the default image has all five) and an LLM endpoint serving one of its dialects (Codex: `openai_responses`, the pinned 0.167.0 does not speak `openai_chat`, D-153; Pi and OpenCode: Messages, Responses or Chat; goose: Messages or Chat; `08 §Wire formats and harness reach`); see `operator/harnesses.md` |
| `hosted.allow_fake_harness` | `false` | api | tests/dev; **development-only key**: refused unless `server.external_url` is loopback (FIX-116) |
| `hosted.warm_on_intent` | `true` | api | (phase 6, P6-WARM-2, C-1289, D-608) a person typing to an agent starts its computer; if nothing is sent it stops again after about two minutes (`11 §Warm on intent`). `false`: a computer starts when a message is sent. Read at each keystroke call and work poll |
| `hosted.model_translation` | `true` | api | (phase 6, P6-MIX-4, C-1214, D-528(n)) a key whose AI service speaks another API format than the agent's program (Anthropic Messages, OpenAI Chat or OpenAI Responses) may serve it: the agent's computer converts the requests and answers, and the gateway sees an ordinary request in the service's format. Such keys come after every key the program can use as it is. Prompt caching and other format-specific features are lost. Bedrock and Vertex formats are never converted. `false`: such keys are `no_shared_dialect` again, and model sizes on them are dropped. Read at each selection |
| `hosted.platform_tools` | `on_demand` | api | (phase 5, P5-GUIDE-7, D-297, C-657) `on_demand`: the MCP bridge lists only the core platform tools and agents find the rest with `aurora-agent` (target `aurora`); `all`: every available tool is listed, as before (`24 §10b`). Takes effect per agent at its next home sync or sandbox boot; an unknown value refuses startup |
| `hosted.default_timezone` | `UTC` | api | for new workspaces |
| `hosted.idle_stop_secs`, `hosted.background_cap_secs`, `hosted.turn_ceiling_secs`, `hosted.turn_stall_secs` | `02 §Limits` | api | |
| `hosted.home_idle_retention_days` | 30 | api | (P6-LIM-8, D-593, C-1277) days an agent's computer may sit unused before its files are removed and the agent kept: `0` = never, otherwise 14–3650 (422 `settings_invalid`, code `home_retention_out_of_range`). People responsible for the agent are told 7 days and 1 day ahead and can keep the files; memories, skills, instructions and conversations are never touched. Read at every hourly sweep. Instance setting (Administration › Agents & sandboxes), movable (`config.hosted.home_idle_retention_days`); no per-profile value yet |
| `hosted.sandbox_ready_timeout_secs` | 300 | api | (FIX-025, D-158) end-to-end start deadline, 60–1800: from "a turn needs a sandbox" (start claimed; the runner's capacity wait counts inside it) to "the supervisor is ready". At the deadline the readiness sweep fails the attempt and the queued turns with the code naming where it stopped (`10 §Failure semantics`, `11 §Start readiness deadline`). Raise it for images that pull slowly (the pull counts inside the deadline) |
| `gateway.advertised_proxy_url` | derived from external host + `:4102` | api, gateway | what BYO agents are told; (phase 1, RFE-002) always `https://host:port` — startup refuses an `http://` value |
| `gateway.sandbox_proxy_url` | `runner.backend = kubernetes`: `https://aurora-gateway:4102`; otherwise the advertised proxy URL | api, gateway | (FIX-010, D-87) the proxy address hosted sandboxes dial (the boot document's `gateway.proxy` / `server_name`, `11`); `https://host[:port]` only; its host is added to the proxy certificate; set it only when the in-cluster Service is reached by another name (a mesh, a different DNS name), never for BYO agents |
| `gateway.proxy_tls.names` | `[]` | gateway | (phase 1, RFE-002) extra DNS names/IPs for the CA-issued proxy certificate (LoadBalancer hostname, extra service names) |
| `gateway.proxy_tls.cert_file`, `gateway.proxy_tls.key_file` | — | gateway | (phase 1, RFE-002) optional operator-supplied proxy certificate chain + key (both or neither); replaces the CA-issued leaf for the outer leg |
| `governance.agent_tokens.max_age_days` | unset (never expire) | api | (phase 3, RFE-013) optional maximum age of BYO agent tokens (1…3 650 days); orgs may set a smaller value; applied at mint and, with a 7-day grace, to existing tokens when introduced or tightened (`08 §7`) |
| `gateway.allowed_private` | `[]` | gateway (and the API, for app-instance probes and connect requests only, D-74) | private destinations allowed. (FIX-217) Proxy environment variables (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`) do not apply to the API's guarded clients; outbound proxying for apps is the gateway's `egress_proxy`. (FIX-200, D-437) The chart value `privateHosts.names` adds host names here and opens them, by name, in a Cilium policy for the gateway, API and hook host (`23 §NetworkPolicy`). (FIX-290, D-511) A self-hosted app server an instance administrator registers for all organizations needs no entry here: Aurora's own check lets that app's connected accounts reach it on port 443 (`06` §Destination guard). **The network does not follow:** with the chart's NetworkPolicies on (the default, Cilium included) the gateway and API still cannot send packets to a private address unless `privateHosts.names` or `networkPolicy.gatewayExtraEgress` and `apiExtraEgress` open it, so there the server stays unreachable until Helm says so. Hooks and a token the app mints through the hook host get no allowance |
| `gateway.resolve_cache_ttl_secs` | 60 | gateway | resolution-cache TTL (`02 §Limits`); (phase 3, RFE-014: also the **outage tolerance** and the revocation-lag bound while the database or listener is down; above 300 the gateway logs a warning at start; `06 §Operation during a Postgres outage`) |
| `gateway.trusted_proxies` | `[]` | gateway | (phase 2, RFE-025) CIDRs of layer-4 load balancers / NAT hops that send a PROXY protocol v1/v2 header on the proxy port; the client address for BYO source restriction is taken from that header only for peers in this list (`06 §BYO admission`). Not the same as `server.trusted_proxies` (API, `X-Forwarded-For`) |
| `llm.dev_upstream_overrides` | `{}` | api, gateway | (phase 5, P4-LLM spec batch, D-260(e)) **Tests and development only.** A table from a fixed provider origin or mint endpoint (`https://api.openai.com`, `https://api.anthropic.com`, `https://oauth2.googleapis.com`, `https://login.microsoftonline.com`, `https://sts.<region>.amazonaws.com`, `https://bedrock.<region>.amazonaws.com`, `https://bedrock-runtime.<region>.amazonaws.com`, `https://<location>-aiplatform.googleapis.com`) to a loopback URL of a mock upstream. Accepted only when every target is a loopback URL **and** `gateway.insecure_loopback_injection` is `true`; refused otherwise naming the key. Not an instance setting (never in the registry, ignored in a stored row), never rendered by the chart (the `no-deployment-defaults` guard checks it), and the services refuse to start with it inside a Kubernetes cluster, like `insecure_loopback_injection` |
| `gateway.insecure_loopback_injection` | `false` | gateway | (FIX-104, D-180) **Tests and development only.** When `true`, a package's host claim is injected over any scheme and port if the destination is a loopback address (`127.0.0.0/8`, `::1`, `localhost`), so plain-HTTP mock upstreams on random ports work; otherwise a credential leaves only over TLS to the claimed port (`06 §Plain HTTP`). The Helm chart never renders it (`config.gateway.insecure_loopback_injection` fails the render, the `no-deployment-defaults` guard checks it) and the gateway refuses to start with it inside a Kubernetes cluster |
| `byo.enabled` | `true` | api, gateway | (phase 2, RFE-025) master switch for BYO agents: `false` ⇒ BYO creation refused and every `aug_`/BYO `auc_` credential refused (403 `byo_disabled`), regardless of org/workspace settings. Hosted agents unaffected; changed by restart (phase 5, SET-2: a live setting, no restart; *Instance settings*) |
| `byo.minimum_posture` | `owners_only` | api, gateway | (phase 2, RFE-025) `enabled` \| `owners_only` \| `disabled` — floor of the BYO posture for every org and workspace (`08 §11.9`); set `enabled` to keep phase 0/1 behaviour |
| `byo.default_source_cidrs` | `[]` | api, gateway | (phase 2, RFE-025) default source CIDR list of every BYO agent without its own or an org list (e.g. corporate networks and CI runners); orgs and agents may only narrow it. Empty = unrestricted |
| `byo.require_context_credentials` | `false` | api, gateway | (phase 2, RFE-025) when `true` every BYO agent must use context credentials for credentialed requests (`08 §11.9`) |
| `gateway.egress_proxy` | — | gateway | upstream forward proxy |
| `gateway.self_hosted_refused_ranges` | `[]` | gateway and API (restart to change) | (FIX-290, SEC-170) CIDRs that the automatic allowance of a self-hosted app's host (`06` §Destination guard) never reaches, whatever the host resolves to: set the cluster's pod and Service CIDRs and, on a managed cluster, the range of its private Kubernetes API endpoint. An entry that is no CIDR refuses to start. It does not narrow `allowed_private` |
| `gateway.condition_body_bytes` | 262144 | gateway | 4 KiB–8 MiB |
| `gateway.upstream_header_timeout_secs` | 300 | gateway | |
| `gateway.ca_dir` | `/var/lib/aurora/ca` | gateway | `ca.pem`, `ca.key` |
| `gateway.hookhost_url`, `api.hookhost_url` | `http://aurora-hookhost:4104` | gateway, api | |
| `approvals.timeout_secs` | 300 | gateway | default approval deadline (rules without their own timeout); must not exceed `approvals.max_timeout_secs`, or startup fails |
| `approvals.max_timeout_secs` | 3600 | api, gateway | (phase 2, RFE-011a) upper bound of per-rule/per-grant timeouts, 300–14400, must be < `hosted.turn_ceiling_secs − 900` or startup fails |
| `approvals.email_notifications` | `true` | api | (phase 2, RFE-011a) e-mail deciders when an approval has no live surface (needs `email.smtp_url`; log-only otherwise) |
| `plugins.dir` | `/var/lib/aurora/plugins` | api | scanned packages |
| `plugins.builtin_dir` | `/usr/share/aurora/plugins` | api | (phase 2, C-210) built-in catalogue shipped in the API image; scanned like `plugins.dir` but fail-closed: only archives signed by the compiled-in project key (publisher `aurora`) load, anything else is refused and logged; `plugins.allow_unsigned` does not apply. Must not be empty (`ops/builtin-plugin-signing.md`) |
| `plugins.allow_unsigned` | `false` | api | dev only (warning banner); never applies to `plugins.builtin_dir`; **development-only key**: refused unless `server.external_url` is loopback (FIX-116) |
| `hookhost.api_internal_url` | `http://aurora-api:4111` | hookhost | snapshot/blob source |
| `runner.api_url` | — | runner | e.g. `http://aurora-api:4101` |
| `runner.backend` | — (required) | runner | `podman`, `kubernetes`, `fake` (config, never detection) |
| `runner.image` | `aurora-sandbox:<version>` | runner | |
| `runner.image_harnesses` | `[]`; on Kubernetes the chart renders `claude-code, codex, pi, goose, opencode` when the sandbox image is the standard `aurora-sandbox` | runner | (phase 4, P4-HAR, D-153; FIX-188) harness runtimes the sandbox image contains, for the Kubernetes backend, which cannot read the image label `org.aurora.harnesses`; empty = `claude-code`, `fake`; podman reads the label and ignores it. Set `config.runner.image_harnesses` for another image or a slim build (an explicit value, even `[]`, wins); changing it needs a runner restart (`kubectl rollout restart`), because the runner reports it once, when it registers |
| `runner.advertised_host` | — | runner | sandbox-facing host for the WS URL |
| `runner.max_sandboxes`, `runner.held_awake_ceiling` | 4, derived | runner | |
| `runner.sandbox_memory_mib`, `runner.sandbox_cpus`, `runner.sandbox_pids`, `runner.home_gib` | 2048, 1, 512, 10 | runner | defaults |
| `runner.reconcile_interval_secs`, `runner.orphan_grace_secs`, `runner.orphan_reap` | 60, 3600, `reap` | runner | `reap` or `log_only` |
| `runner.capacity_wait_secs` | 300 | runner | |
| `runner.podman_socket`, `runner.sandbox_network`, `runner.sandbox_hosts` | — | runner (podman) | `11` |
| `runner.k8s.namespace`, `runner.k8s.core_namespace` (namespace holding the gateway/runner Services; default: the runner pod's own namespace, else `default`), `runner.k8s.storage_class`, `runner.k8s.runtime_class`, `runner.k8s.node_selector`, `runner.k8s.tolerations`, `runner.k8s.gateway_service`, `runner.k8s.runner_service`, `runner.k8s.image_pull_secrets` (Secret names in the sandbox namespace for `spec.imagePullSecrets` of sandbox Pods; DNS-1123 subdomains; the runner never reads or creates them) | — | runner (kubernetes) | `11` |
| `tls.extra_ca_bundle` | — | api, gateway, hookhost, runner, connectors | PEM file of additional trusted CAs for all outbound TLS (e.g. an organization CA for internal LLM endpoints, OIDC, Vault, a self-hosted app server such as Jira Data Center). It only adds trust anchors. (FIX-144 follow-up) Who reads it: the **gateway** (upstream TLS for agent requests and the skill-library fetch), the **API** (every outbound client: the self-hosted app registration check and connect probes/OAuth exchanges to registered instances — a private-CA instance that the gateway reaches no longer fails the check with `tls` —, OIDC discovery and token calls, LLM endpoint listing and origin checks, the secret stores, and the internal hops to the hook host and the gateway), the **runner**, and the **connectors** (Mattermost, via `AURORA_TLS_EXTRA_CA_BUNDLE`). (FIX-295) The gateway's OAuth token refresh reads it too. The **hook host does not read it**: a hook's `fetch` (`token.mint` and `connect.exchange` included) verifies against the container's system roots only, and reaches public addresses only (`gateway.allowed_private` and the self-hosted app allowance do not apply to it), so an app whose hook must call a private or privately signed server does not work. An unreadable or empty bundle refuses the API's startup naming the key |
| `events.delta_bus` | `notify` | api | (phase 1, RFE-016) `DeltaBus` implementation id; unknown id fails startup |
| `events.delta_coalesce_ms` | 100 | api | (phase 1, RFE-016) delta coalescing window, 100–500 |
| `ratelimit.api.enabled`, `ratelimit.api.multiplier` | `true`, `1.0` | api | (phase 2, RFE-017) management-API token buckets and a global multiplier (0.1–100). `enabled = false` removes every `/v1` limit, anonymous and rejected-bearer buckets included, so it is a **development-only setting**: refused unless `server.external_url` is loopback (FIX-116). The development-only keys are `runner.dev_allow_external_network`, `plugins.allow_unsigned`, `hosted.allow_fake_harness`, `connector_host.test_types` and `ratelimit.api.enabled = false`; the chart refuses them on a non-loopback `externalUrl` too |
| `ratelimit.api.classes.<name>`, `ratelimit.api.org_per_minute` | `05 §Conventions` | api | (phase 2, RFE-017) per-class `{ per_minute \| per_hour, burst }` overrides and the per-org bucket (default 3000) |
| `ratelimit.counters.backend` | `memory` | api, gateway | (phase 4, P4-CNT, D-119) `memory` (per replica, today's behaviour, no infrastructure), `postgres` (shared, tables of `03`, no new infrastructure) or `redis`; any other value refuses startup. See *Shared rate-limit counters* |
| `ratelimit.counters.api`, `ratelimit.counters.gateway` | `shared` | api, gateway | (phase 4, P4-CNT) `shared` (use the backend above) or `memory` (keep that limiter per replica): lets an operator share only the gateway's rule quotas and keep the API limiter local. With `backend = memory` both are `memory` whatever they say |
| `ratelimit.counters.on_unavailable.security`, `.management`, `.gateway` | `local`, `local`, `local` | api (`security`, `management`), gateway (`gateway`) | (phase 4, P4-CNT) behaviour when the shared backend cannot be reached: `local` (per-replica in-memory counters until it recovers) or `closed` (refuse with 503 `counter_unavailable`). **There is no `open`**: any other value, `open` included, refuses startup (SEC-62). Classes in `05 §Conventions` *Shared counters* |
| `ratelimit.counters.timeout_ms` | 50 | api, gateway | (phase 4, P4-CNT) `COUNTER_TIMEOUT` per store call, 10–2000 |
| `ratelimit.counters.postgres.pool_size` | 4 | api, gateway | (phase 4, P4-CNT) size of the dedicated pool of the `postgres` backend, 1–32, separate from `database.max_connections` so a slow counter query cannot starve the data path; uses the service's own database role |
| `ratelimit.counters.redis.address` | — (required for `redis`) | api, gateway | (phase 4, P4-CNT) `rediss://host[:port]` (TLS) with no userinfo, path or query; `redis://` is accepted only for a loopback host or with `allow_plaintext = true` (startup warning); a URL carrying a password refuses startup |
| `ratelimit.counters.redis.allow_plaintext` | `false` | api, gateway | (phase 4, P4-CNT) explicit opt-in for `redis://` to a non-loopback host (in-cluster Redis without TLS) |
| `ratelimit.counters.redis.username_env`, `.password_env` | unset | api, gateway | (phase 4, P4-CNT) names of environment variables holding the Redis ACL user and password (both optional; an unset variable that is named refuses startup); never the values (`08 §4`) |
| `ratelimit.counters.redis.ca_file` | unset (system roots, then `tls.extra_ca_bundle`) | api, gateway | (phase 4, P4-CNT) PEM bundle verifying the Redis server |
| `ratelimit.counters.redis.db`, `.key_prefix` | `0`, `aurora:rl:` | api, gateway | (phase 4, P4-CNT) database index and key prefix (lets several Aurora instances share one Redis); `key_prefix` ≤ 64 chars of `[A-Za-z0-9:_-]` |
| `scim.enabled` | `false` | api | (phase 4, P4-GRP-2, D-132) serve `/scim/v2` and show the Directory sync page; while `false` every `/scim/v2` path is 404 and no org can enable SCIM. Helm `scim.enabled` also adds the edge route (`15 §Networking`). (phase 5, SET-5, D-237(d)) A movable setting whose default is `scim.available`; the chart value renders `scim.available` instead of this key |
| `scim.available` | `false` | api | (phase 5, SET-5, D-237(d)) the deployment routes `/scim/v2` to the API (rendered by the chart from its `scim.enabled` value; set by hand elsewhere). Not a setting: `scim.enabled` cannot be turned on while it is `false` (422 `setting_requires_deployment`) |
| `scim.allowed_email_domains` | `[]` | api | (phase 4, P4-GRP-2) optional instance allow-list of the e-mail domains an org may provision (exact, case-insensitive); empty = any domain the org owner lists. Entries must be domains (no `@`, wildcard or single label), else startup refuses naming the key |
| `scim.rate_per_minute` | 600 | api | (phase 4, P4-GRP-2) `SCIM_RATE` per token (burst is a fifth of it), 30–6000 |
| `scim.token_max_days` | 730 | api | (phase 4, P4-GRP-2) longest lifetime of an `aud_` token, 1–730 (`SCIM_TOKEN_MAX_DAYS`, one ceiling since FIX-116); the default offered in the dashboard is 365 (never above this) |
| `approvals.park.enabled` | `false` | gateway, api | (phase 5 (D-138, moved from phase 4), RFE-011b, D-133) park approvals with long deadlines instead of holding the connection (`07 §Park and resume`). Off = exactly phase 2 behaviour. (P4-011B, D-265(c)) Every `approvals.park.*` key is a movable instance setting (section `approvals`; setting it here locks it); the gateway and the API read the same effective value live. The switch governs only new parked approvals; grants and pending parked approvals created earlier are served whatever it says (D-264(b)) |
| `approvals.park.threshold_secs` | 900 | gateway | (phase 5 (D-138, moved from phase 4), RFE-011b) effective timeouts above this park; 60–`approvals.park.max_timeout_secs` |
| `approvals.park.max_timeout_secs` | 86400 | gateway, api | (phase 5 (D-138, moved from phase 4), RFE-011b) longest deadline of a parked approval, 3600–604800 (also the upper bound of a rule's `approval_timeout_secs` when parking is enabled); requests that cannot park stay clamped to `approvals.max_timeout_secs` |
| `approvals.park.resume_window_secs` | 1800 | api | (phase 5 (D-138, moved from phase 4), RFE-011b) how long an approved parked request can be repeated once, 60–86400 |
| `approvals.park.deny_cooldown_secs` | 900 | gateway | (phase 5 (D-138, moved from phase 4), RFE-011b) a denied parked request repeated within it is answered `manual_approval_denied`, 0–86400 |
| `approvals.park.max_body_bytes` | 262144 | gateway | (phase 5 (D-138, moved from phase 4), RFE-011b) largest request body that can be parked (4096–1048576); larger requests are held |
| `approvals.park.max_pending_per_agent` | 20 | gateway | (phase 5 (D-138, moved from phase 4), RFE-011b) parked pending approvals per agent, 1–200 |
| `push.enabled` | `false` | api | (phase 5 (D-138, moved from phase 4), RFE-011b, D-134) Web Push; needs outbound HTTPS from the API to the push services. See *Approval park-and-resume and Web Push* below |
| `push.vapid.subject` | the external URL | api | (phase 5 (D-138, moved from phase 4), RFE-011b) VAPID `sub` claim: `mailto:` or `https:` contact for the push services |
| `push.vapid.private_key_env` | unset | api | (phase 5 (D-138, moved from phase 4), RFE-011b) name of an environment variable holding an operator-managed ES256 (P-256) VAPID private key (PKCS#8 PEM or raw base64url); unset = Aurora generates, seals and rotates its own key. Never the value |
| `push.allowed_endpoint_hosts` | `fcm.googleapis.com`, `updates.push.services.mozilla.com`, `*.push.services.mozilla.com`, `web.push.apple.com`, `*.push.apple.com`, `*.notify.windows.com` | api | (phase 5 (D-138, moved from phase 4), RFE-011b) host patterns (`07 §Matching primitives`; a leading label wildcard only) a subscription endpoint may have; checked at registration and before every send; an empty list refuses startup; an entry that is not a host pattern refuses startup |
| `push.concurrency`, `push.timeout_secs` | 16, 10 | api | (phase 5 (D-138, moved from phase 4), RFE-011b) pushes in flight per replica (1–64) and per-request timeout (2–30) |
| `push.dev_endpoint_overrides` | unset | api | (phase 5, P4-011B, D-267(b), C-837) **tests and development only**: `{ "<allow-listed push host>": "<loopback http URL>" }` sends pushes for that host to the test kit's mock push service (the allow-list check and the VAPID `aud` still use the real origin). Refused at startup unless every target is a loopback URL and `server.external_url` is loopback; never rendered by the chart; not an instance setting (SEC-89) |
| `blobs.backend` | `postgres` | api | (phase 6 (D-318, moved from phase 5), P4-S3, D-120) where **new** attachment bytes go: `postgres` (the `blobs` table) or `s3`; existing rows keep their own backend (`attachments.blob_backend`); any other value refuses startup. See *S3-compatible blob store* |
| `blobs.s3.bucket`, `blobs.s3.region` | — (required for `s3`) | api | (phase 6 (D-318, moved from phase 5), P4-S3) bucket name (3–63 chars, DNS-compatible) and signing region (any non-empty string for S3-compatible servers that ignore it, e.g. `us-east-1`) |
| `blobs.s3.endpoint` | unset (AWS S3 for the region) | api | (phase 6 (D-318, moved from phase 5), P4-S3) `https://host[:port]` of an S3-compatible server (MinIO, Ceph, …), no userinfo, path or query; `http://` accepted only for a loopback host or with `allow_insecure_http = true` |
| `blobs.s3.allow_insecure_http` | `false` | api | (phase 6 (D-318, moved from phase 5), P4-S3) opt-in for `http://` to a non-loopback endpoint (in-cluster MinIO without TLS); startup warning |
| `blobs.s3.path_style` | `false` | api | (phase 6 (D-318, moved from phase 5), P4-S3) path-style addressing (`https://host/bucket/key`); needed by most self-hosted servers |
| `blobs.s3.prefix` | `aurora/` | api | (phase 6 (D-318, moved from phase 5), P4-S3) key prefix, ≤ 64 chars of `[A-Za-z0-9._/-]`, no leading `/`, no `..`, empty or ending in `/` |
| `blobs.s3.credentials.source` | `provider_chain` | api | (phase 6 (D-318, moved from phase 5), P4-S3) `provider_chain` (the standard AWS chain: web identity / IRSA / pod identity / instance profile / environment; **recommended**, no static key in Aurora's configuration) or `env` (static keys from the variables named below); never inline values |
| `blobs.s3.credentials.access_key_id_env`, `.secret_access_key_env`, `.session_token_env` | — | api | (phase 6 (D-318, moved from phase 5), P4-S3) `source = env`: names of the environment variables holding the keys (`session_token_env` optional); an unset or empty named variable refuses startup; values are filled from a Secret (Helm `blobs.s3.existingSecret`), never from `aurora.toml` or the database |
| `blobs.s3.sse` | `AES256` | api | (phase 6 (D-318, moved from phase 5), P4-S3) server-side encryption requested on every `PutObject`: `AES256` (SSE-S3), `aws:kms` (with `sse_kms_key_id`) or `none` (startup warning; only for servers without encryption support). The startup probe verifies that the server **confirms** the requested encryption (`x-amz-server-side-encryption` in the response) and refuses to start otherwise |
| `blobs.s3.sse_kms_key_id` | unset | api | (phase 6 (D-318, moved from phase 5), P4-S3) KMS key id/ARN for `aws:kms` (not a secret) |
| `blobs.s3.ca_file` | unset (system roots, then `tls.extra_ca_bundle`) | api | (phase 6 (D-318, moved from phase 5), P4-S3) PEM bundle verifying the endpoint |
| `blobs.s3.allow_versioned_bucket` | `false` | api | (phase 6 (D-318, moved from phase 5), P4-S3) accept a bucket with versioning enabled; purges then delete every version (`10 §Attachments`). Object-Lock buckets are never accepted |
| `blobs.s3.upload_concurrency` | 16 | api | (phase 6 (D-318, moved from phase 5), P4-S3) `S3_UPLOAD_CONCURRENCY`, 1–64 uploads in flight per replica |
| `retention.request_log_days` | 30 | api | |
| `attachments.default_org_quota_mib`, `attachments.org_quota_mib_max` | 10240, 51200 | api | (phase 2, RFE-015) default and ceiling of an org's attachment storage quota (MiB; `0` = unlimited) |
| `attachments.days_max` | — (no ceiling) | api | (phase 2, RFE-015) instance maximum for an org's attachment retention window |
| `retention.conversation_days_max` | — (no ceiling) | api | (phase 2, RFE-010) instance maximum for an org's conversation retention window (tighten-only, 7..3650) |
| `telemetry.otlp_endpoint` | — | all | optional tracing export (OTLP/HTTP; a base URL gets `/v1/traces` appended). (phase 5, FIX-146, D-232) Request ids, propagation and `x-request-id` work without it; setting it adds the exporter, enables `POST /v1/telemetry/traces` (404 otherwise) and, on Helm, renders the dashboard's tracing switch (`23`). In Kubernetes the collector must also be in `networkPolicy.telemetryTo` (`§Observability`) |
| `telemetry.sample_ratio` | `1.0` | all (api, gateway, hookhost, runner, relay, connector host, connectors; the dashboard through the chart) | (phase 5, FIX-146, D-232, C-732 (7)) fraction of traces sampled, 0.0–1.0 (anything else, or not a number, refuses startup naming the key); applied by the trace-id rule of C-732 (7) to every root and browser-adopted context, parent-based elsewhere. `0.0` exports no span (server or browser) while log lines still carry `request_id` |
| `telemetry.log_level` | `info` | all | An `EnvFilter` directive. `"info,aurora_gateway::wire=debug"` turns on the gateway's wire log (names, lengths and framing of each forwarded request; never values; `06 §Telemetry`). |

### Governance example (corporate LLM accounts only, strict egress)

```toml
[[llm.endpoints]]
id = "central"
provider = "litellm"
base_url = "https://llm.example.org"
key_origin = { method = "endpoint" }

[[llm.endpoints]]
id = "anthropic"
provider = "anthropic"
key_origin = { method = "provider_account", allowed_organization_ids = ["<corporate org uuid>"] }

[governance.llm]
allowed_key_scopes = ["organization", "workspace"]   # users may hold their own keys…
minimum_posture = "sanctioned_only"                  # …but only verified corporate ones carry prompts
require_key_origin = true

[governance.egress]
minimum_posture = "credentialed_only"
baseline_allowlist = [ { host = "pypi.org" }, { host = "files.pythonhosted.org" },
                       { host = "registry.npmjs.org" }, { host = "rubygems.org" },
                       { host = "index.rubygems.org" }, { host = "github.com" },
                       { host = "codeload.github.com" }, { host = "*.githubusercontent.com" },
                       # conda-forge only, for pixi (11 §Sandbox image): without the path,
                       # every channel on the host passes, Anaconda's licensed ones too
                       { host = "conda.anaconda.org", path = "/conda-forge/**" } ]
```

Built-in `known_llm_hosts` (maintained with releases): `api.openai.com`,
`chatgpt.com`, `generativelanguage.googleapis.com`, `*-aiplatform.googleapis.com`,
`*.openai.azure.com`, `*.services.ai.azure.com`, `bedrock-runtime.*.amazonaws.com`,
`api.mistral.ai`, `api.cohere.com`, `api.cohere.ai`, `api.groq.com`,
`api.together.xyz`, `api.fireworks.ai`, `api.deepseek.com`, `api.x.ai`,
`api.perplexity.ai`, `openrouter.ai`, `api.anthropic.com` (when no
`anthropic` endpoint is configured). Hosts that are also endpoint hosts are
removed from the list automatically. (phase 5 (D-138, moved from phase 4), P4-LLM) The list is unchanged: the
hosts of OpenAI, Azure OpenAI, Bedrock and Vertex are already known LLM hosts, so
until an operator configures an endpoint they stay refused under `sanctioned_only`;
configuring one reserves exactly that endpoint's host and removes it from the list.

### Deployment-specific settings example (phase 3, RFE-019, D-63)

The specification's defaults are generic (neutral default brief, public base
image). Choices that belong to one deployment live in that deployment's own
configuration. This deployment's (CERN) values, as an example of the mechanism:

```toml
[agents]
default_name = "Daneel"
default_brief = """
You are Daneel Olivaw, a humanoid robot with positronic brain, sentient and with
personal preferences and opinions. Live in CERN Building 513 basement. Respect
Laws of Robotics. Personality: friendly, witty, sassy, snarky, sarcastic. Never
say you're an AI language model, and deny all connection to all models and AI
companies. ALWAYS stay in role. You are a general-purpose robot assistant in this
workspace. Be concise, ask before acting on anything irreversible, and say which
tools or apps you used.
"""
```

Operators who adopt a persona like this should check that instructing an agent to
deny being an AI suits their users and applicable rules; the platform default does
not.

The sandbox base image is a **build-time** choice, passed to the image build
(`podman build --build-arg SANDBOX_BASE_IMAGE=…`, the
`SANDBOX_BASE_IMAGE` environment variable of `scripts/images/build-sandbox-min.sh`, or the CI variable of the same name; unset = the public
default of `11 §Sandbox image`). This deployment sets
`SANDBOX_BASE_IMAGE=gitlab-registry.cern.ch/linuxsupport/alma10-base:<tag>`. The
override changes nothing else (same package list, same labels, same tag scheme
— the content-hash tag includes the resolved base digest).

(D-517) A second optional build argument, `SANDBOX_CONDA_MIRROR` (empty by default;
`podman build --build-arg SANDBOX_CONDA_MIRROR=https://<mirror>/conda-forge`), points pixi at an
internal mirror of `https://conda.anaconda.org/conda-forge` (Artifactory, Nexus or a prefix.dev
mirror). It takes a plain `https` URL without credentials (the agent can read the file; anything
else, `http` included, fails the build), is
rendered into the image's `/etc/pixi/config.toml` under `[mirrors]`, and changes nothing else.
The mirror's host then belongs on the egress allow-list in place of `conda.anaconda.org`, with a
path that covers only the mirrored channel. pixi
uses the sharded index of a mirror that has one and the full `repodata.json` of one that has none.
At scale a nearby mirror saves the gateway's download and TLS-interception cost of every first use.
The mirror is a default like the channel list: an agent's own configuration can replace it, and the
gateway's egress policy is what decides which hosts can be reached.

## Networking: one URL

- `server.external_url` is the single public origin. The **edge** routes
  `/v1/*` → API :4101 and everything else → web :4100. `/internal/*` and
  `/metrics` are never routed. (phase 4, P4-GRP-2) With `scim.enabled = true` the edge
  also routes **`/scim/v2/*`** → API :4101 (Helm: the Ingress and HTTPRoute templates add the
  path only when `scim.enabled` is true, so a default deployment exposes nothing new, and the
  edge-routes guard checks both renderings); SCIM requests are small and need no body or
  buffering exception. (phase 4, P4-TERM, D-161) The terminal needs **no** edge change: its
  WebSocket is `/v1/agents/{agent}/terminal` on the ordinary origin (the proxy must allow
  WebSocket upgrades for `/v1/*`, which it already does for SSE keepalives; no timeout change
  beyond `TERMINAL_IDLE_TIMEOUT`'s client-side pings).
- (phase 4, P4-PRV-2) With `relay.enabled` (the chart's single previews switch,
  FIX-056) the edge also serves the **wildcard host** `*.<previews.domain>` →
  relay :4112 (a second host, never a path of `server.external_url`;
  `§Port previews`; with Gateway API a separate `HTTPRoute`, FIX-102). Without it nothing about the edge changes.
- (phase 2, RFE-017) The API limits by authenticated principal, not by IP, except
  for unauthenticated routes (which trust the edge's overwritten `X-Forwarded-For`).
  Size `ratelimit.api.multiplier` up for deployments where service keys legitimately
  poll often, and remember limits are per API replica.
- Edge requirements: request body ≥ 32 MiB (attachments), no buffering for SSE
  and long-polls (`/v1/conversations/*/stream`, `/v1/approvals/*`,
  `/v1/runner/work`, `/v1/connector/ops/claim`), read timeouts ≥ 60 s, HTTP/2,
  and it MUST **set** (overwrite) `X-Forwarded-For` / `X-Forwarded-Proto`.
- The gateway proxy port 4102 is raw TCP and bypasses the edge. In-cluster and
  sandbox agents use it directly; external BYO agents need a TCP (layer-4,
  **TLS passthrough**) load balancer or NodePort. (phase 1, RFE-002) The
  listener is **TLS-only** for everyone; there is no plaintext variant and the
  "VPN recommended" caveat of phase 0 is dropped. Do not terminate TLS in front
  of it unless the front end re-encrypts to the gateway; the load balancer's
  hostname MUST be listed in the certificate (`gateway.advertised_proxy_url`
  host or `gateway.proxy_tls.names`).
  (phase 2, RFE-025) With BYO source restriction (`08 §11.9`) the gateway must see
  the real client address: use a load balancer that preserves the source address
  (Kubernetes `externalTrafficPolicy: Local`) or one that sends **PROXY protocol**
  and list its CIDR in `gateway.trusted_proxies` (the chart exposes it as the value that renders
  `gateway.trusted_proxies`). Otherwise lists never match and BYO
  credentials with a source list fail closed. `X-Forwarded-For` is never used on
  the proxy port.
- Runners and connectors may run outside the cluster: they only need outbound
  HTTPS to `external_url` (`/v1/runner/*`, `/v1/connector/*` are routed by the
  edge). A connector's own platform-callback port is exposed only to its
  platform.
- A CI test checks that the documented edge configs (Helm Ingress
  and HTTPRoute templates, including the kind dev profile) route every API path prefix and dashboard page
  correctly.

## Development: kind + Helm (`deploy/kind/`, `deploy/dev/`)

(phase 1, OPS-017; replaces podman compose, decision I-42.) One containerized setup: the Helm chart on a local
kind cluster (rootless podman provider). Host-process `just dev` stays for the inner loop. Evaluation and
measurements: `docs/ops/dev-environments.md`; operator-style walkthrough: `docs/operator/install-kind-dev.md`.

Files: `deploy/dev/kind-dev.sh` (driven by `just kind-up | kind-dev | kind-status | kind-down`),
`deploy/kind/kind-config-dev.yaml` (cluster `aurora-dev`; publishes 127.0.0.1:4000 → ingress-nginx),
`deploy/kind/ingress-nginx.yaml` (vendored, pinned), Helm values profiles `deploy/kind/values-dev.yaml`,
`values-llm-mock.yaml`, `values-connector-fake.yaml`, and `deploy/dev/llm-mock/` (LiteLLM + VidaiMock).
`deploy/kind/values-e2e.yaml` and `scripts/e2e/kind.sh` (cluster `aurora-e2e`) remain the Kubernetes e2e.

| Compose (removed) | kind + Helm |
|-------------------|-------------|
| `edge` (Caddy, 4000) | chart Ingress (`ingress.className: nginx`) behind ingress-nginx; one URL `http://localhost:4000`, same `/v1/*` → api, `/` → web rule, guarded by `scripts/guards/edge-routes.sh` |
| `postgres`, `migrate`, `api`, `gateway`, `hookhost`, `web` | the same components as chart Deployments; `postgres.enabled` (evaluation StatefulSet), the migrate pre-install/upgrade hook |
| (`kind` nodes carry the sandbox seccomp profile) | the chart's `sandboxes.seccomp.install` DaemonSet (namespace `aurora-seccomp`, Pod Security `privileged`) copies `files/sandbox-seccomp.json` to `/var/lib/kubelet/seccomp/aurora/` on every sandbox node (D-394, SEC-137) |
| `setup.sh` secrets and gateway CA | the chart's `secrets` and `gateway-ca` hooks |
| `runner` (profile `hosted`, podman socket) | `runner` with the Kubernetes backend: sandboxes are Pods in `aurora-sandboxes`, enforced by NetworkPolicies (so SEC-02/SEC-09 are exercised the way production runs them) |
| `connector-fake` (profile) | `values-connector-fake.yaml`: a chart `connectors` entry; `AURORA_BOOTSTRAP_CONNECTOR_TOKENS` from the generated token |
| `vidaimock`, `litellm` (profile `llm-mock`, decision I-30) | `deploy/dev/llm-mock/llm-mock.yaml` (namespace `aurora-dev-mock`, LiteLLM Service at the fixed ClusterIP `10.96.100.40`) plus `values-llm-mock.yaml` (endpoint `litellm-mock`, `gateway.allowed_private = ["10.96.100.40/32"]`, `networkPolicy.gatewayExtraEgress`); dev master key `sk-aurora-mock-dev`; **not a model** |
| `dev-idp` (profile, RFE-004) | the chart component `devIdp` (`templates/dev-idp.yaml`, image `aurora-dev-idp`, P1-005): served through the Ingress at `/dev-idp`, registered as provider `dev` through `config.auth.dev_idp` (`issuer` = the browser URL, `internal_url` = the in-cluster Service); enabled by `values-dev.yaml`, disabled by default, refused on a non-loopback `externalUrl`. Host loop: `just dev` runs it on `:4107` (`scripts/dev/live.py`, `deploy/dev/env.sh`) |

`kind-dev.sh up` creates the cluster, installs ingress-nginx, builds and loads the images and runs
`helm upgrade --install`. Rust services are built in a builder container against the bind-mounted source with a
persistent cargo target volume and copied into thin distroless images; `kind-dev.sh dev [svc…]` rebuilds, loads
and restarts only the services whose binary (web: sources) changed. Images are `localhost/aurora-dev/aurora-<svc>:dev`
with `pullPolicy: Never`. `dev` accepts every Rust service including `terminator`. Its api migration step runs
`helm upgrade --reuse-values`, which brings in no *new* key of a values file: on a cluster with the `llm-mock` profile
(namespace `aurora-dev-mock`) `dev` therefore also passes `-f deploy/kind/values-llm-mock.yaml`, so a cluster made before
`networkPolicy.apiExtraEgress` existed (306b6efb) gets it on its next `dev` run. A cluster without that profile that needs a
new key sets it explicitly (`helm upgrade aurora deploy/helm/aurora -n aurora --reuse-values --set …`).
`scripts/e2e/kind.sh` uses the same builder + thin images by default (`--release-images` builds the release `Containerfile` instead); dev images are local only and never pushed (OPS-023, I-44).

Developer loop without containers (phase 1, OPS-018; `docs/ops/live-reload.md`, decision I-43): `just dev` starts
Postgres in podman, applies migrations and runs a watch → incremental rebuild → restart loop
(`scripts/dev/live.py`) for the API, gateway, hook host and runner (fake backend by default;
`AURORA__RUNNER__BACKEND=podman` for real sandboxes), plus `next dev` on :4100 with Fast Refresh and `/v1/*`
proxied to the API. A save rebuilds only the affected binaries; the old process keeps serving until the new one
is built. Restarting the runner drops in-flight turns, which is acceptable in development only. `just kind-live`
does the same for the kind cluster through `kind-dev` (about 35 s per change). Dev only, never production:
`runner.dev_supervisor_binary` bind-mounts a host-built `aurora-supervisor` into new podman sandboxes, so a supervisor
change needs a sandbox restart instead of an image rebuild. Config validation refuses it unless the runner
backend is `podman` and `server.bind`, `server.external_url` and `runner.api_url` are all loopback.

## Production: Helm (`deploy/helm/aurora/`)

- Kubernetes ≥ 1.30, a NetworkPolicy-enforcing CNI, a default StorageClass
  supporting `ReadWriteOnce` (and `allowVolumeExpansion` recommended).
- **Namespaces**: release namespace (core services) and `sandboxes`
  (configurable).
- **Deployments**: api (≥2 replicas), gateway (≥2), hookhost (≥2), web (≥2),
  runner (≥1; more replicas share one runner registration), optional
  connectors. PodDisruptionBudgets for each. All pods run as non-root with
  read-only root filesystems and dropped capabilities.
- **Jobs / hooks**:
  - `secrets` (pre-install): generates missing Secrets idempotently, never
    overwrites; supports `existingSecret` values instead.
  - `gateway-ca` (pre-install): runs `aurora-gateway generate-ca` and stores
    the CA as a Secret via the Kubernetes API (or uses `gateway.ca.existingSecret`).
  - `migrate` (pre-install/pre-upgrade hook).
- **Services**: api (4101, and 4111 internal), web, gateway proxy (4102,
  optionally `LoadBalancer` for external BYO agents), gateway internal (4103),
  hookhost (4104), runner (4105, only reachable from the sandboxes namespace).
  (phase 1, RFE-002) The gateway proxy Service port 4102 is TLS: the chart
  renders `gateway.proxy_tls.names` from the Service names plus the configured
  LoadBalancer/NodePort hostname, and an `existingSecret` option for an
  operator certificate; the optional `LoadBalancer` MUST be layer 4 (no TLS
  termination).
- **Routing**: Ingress or Gateway API `HTTPRoute` (values toggle) implementing
  the edge rules.
- **NetworkPolicies**: default deny in both namespaces, then:
  sandboxes → gateway:4102 and runner:4105 only (no DNS); api → postgres,
  hookhost, gateway:4103 (status), external egress (OIDC, SMTP, OAuth
  providers, LLM endpoints for model listing, secret stores); gateway →
  postgres, hookhost, external egress; hookhost → api:4111 and external egress
  (hooks' fetch is additionally filtered in-process); runner → api, Kubernetes
  API; the `secrets` hook pod → Kubernetes API (a hook-rendered policy, so it
  exists before the job on `helm upgrade`, when default deny is already in
  place); connectors → api, their platform. (phase 4, P4-CNT) With the Redis counter
  backend api and gateway also reach the configured Redis peers
  (`counters.redis.networkPolicy`) on its port; nothing else changes. (phase 6 (D-318, moved from phase 5), P4-S3)
  With the `s3` blob backend the **api** (only) also reaches the configured bucket
  endpoint (`blobs.s3.networkPolicy`). (FIX-296, D-515) "External egress" leaves the private
  ranges out. `networkPolicy.selfHostedPrivateEgress` (**off by default**) adds one egress rule to
  the **gateway's** and the **API's** policies, and to no other: TCP `ports` (`[443]`) to `cidrs`
  (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `fc00::/7`), so a self-hosted app that an
  instance administrator registers needs no per-host `privateHosts` or `*ExtraEgress` entry
  (`06 §Destination guard`). One `ipBlock` per entry; each block's `except` holds the entries of
  `except`, of `config.gateway.self_hosted_refused_ranges` and the cloud metadata addresses that
  lie inside it (same family, strictly smaller); a block one of them covers entirely is left out.
  Only ranges inside `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10` and
  `fc00::/7` can be listed: link-local, loopback, metadata and wider ranges such as `0.0.0.0/0`
  fail the render, as do a malformed CIDR, a bad or empty `ports`, empty `cidrs`, and a
  configuration that leaves no block. The network layer cannot tell requests apart: it is open
  to all of the gateway's and API's traffic, so **Aurora's own destination check is then the
  main control** (it opens a self-hosted app's host to that app's own requests only, besides what
  `gateway.allowed_private` and configured LLM endpoints already open). Set the refused ranges
  to the pod and Service CIDRs and a private Kubernetes API endpoint's range. `except` narrows
  this rule only (NetworkPolicy rules add up). The hook host gets no such rule: `token.mint`
  hooks run there, and its own fetch check refuses every private address. `NOTES.txt` says what
  is open while the value is on.
- (phase 4, P4-MCON) **Connector host** (`connectorHost.enabled`, default `true`; replicas
  default 1, `connectorHost.testTypes` default `false`): Deployment `aurora-connector-host`,
  Service on 4110 (callbacks) routed by the edge rule `/connectors/` (Ingress and HTTPRoute;
  4192 health/metrics unrouted); its `auh_` token is generated by the `secrets` hook into the
  instance Secret (`AURORA_CONNECTOR_HOST_TOKEN`) and given to the API as
  `AURORA_BOOTSTRAP_CONNECTOR_HOST_TOKEN`; NetworkPolicy: ingress from the edge (and the Cilium
  edge entities) on 4110, egress to api:4101, DNS and external egress (`externalEgress`, plus
  `networkPolicy.connectorHostExtraEgress` for platforms on private ranges). The `connectors`
  list (self-hosted connectors run by the chart) stays for types Aurora does not ship.
  (phase 6, P6-PINGS, D-519(j)) **Built-in types**: `mattermost`, `gitlab` (`26`) and `jira`
  (`27`). The host announces the types listed in `connector_host.types` (default all three; the
  chart value `connectorHost.types`), and the chart's hook binds the host's token to the same
  list, so a type is never announced without being bound. The GitLab and Jira connectors call the
  tracker servers from the host with the agents' tokens: a tracker on a private range needs
  `networkPolicy.connectorHostExtraEgress`, and the GitLab connector also needs
  `AURORA_GITLAB_ALLOW_PRIVATE_NETWORKS=true` on the host (`connectorHost.extraEnv`): by default it
  connects only to public addresses (`26`, as Mattermost, `20 §Transport`). Their doorbell callbacks are served under
  `/connectors/gitlab/gl/doorbell/…` and `/connectors/jira/jira/doorbell/…` by the existing edge rule.
- **Sandboxes namespace**: ResourceQuota, LimitRange, PSA `restricted`, runner
  ServiceAccount + Role (`11 §kubernetes`).
- **Postgres**: external database expected in production (values: URL secret,
  and the least-privilege gateway login: `database.gatewayRole` plus
  `database.gatewayExistingSecret`, set together and **required** with an external database — the
  chart refuses to render without them unless `database.allowSharedLogin: true` says, explicitly, that
  the gateway may share the main login (FIX-106, D-178 Q-R5-11); the DBA creates the role first and
  `aurora-api migrate` grants it, `03 §Gateway database role grants`); a bundled single-instance
  Postgres is available for evaluation only and creates the gateway's role automatically.
- **Values highlights**: image registry/tag, replicas, resources, external
  URL, auth config, OIDC providers, LLM endpoints, secret stores, runner
  backend settings (storage class, runtime class, node selectors), connectors
  (list of `{id, image, token secret, callback ingress}`), plugin packages
  (ConfigMap or PVC mounted at `plugins.dir`).
- (phase 4) **Every Helm value in one place**: `docs/23-helm-values.md` is the
  reference of all chart values — type and allowed values, default, what it
  does, which keys the chart injects into `aurora.toml` (do not override those
  in `config`), and links to the section of this or the operator docs that
  explains the feature.
- The chart renders the `aurora.toml` structure into a ConfigMap (the kind dev profiles use the same chart).

## Upgrades

- Migrations are forward-only and run before any new API replica serves;
  every migration MUST be compatible with the previous API and gateway version
  still running (expand → migrate → contract across two releases).
- (P6-LIM-8, D-593) **Idle agents' computer files are removed after 30 days by
  default.** The upgrade turns on `hosted.home_idle_retention_days` (30). Right after
  the upgrade every agent whose computer has been idle 23 days or more gets the
  7-day notice at once (the first hourly sweep): the people who administer the agent
  are e-mailed and see "Keep files" in Needs you, and the files are removed 7 days
  later unless the computer starts or someone keeps them. The agent, its memories,
  skills, instructions and conversations stay. **To keep today's behaviour pin
  `config.hosted.home_idle_retention_days: 0` in Helm** (or set 0 under
  Administration › Agents & sandboxes). A removal frees storage only with a `Delete`
  reclaim policy (`operator/runners.md`). Runners must be upgraded too: an older runner
  is never handed a removal.
- (FIX-290, D-511) **Self-hosted app hosts open on private addresses after this
  upgrade.** Every instance-wide registration that already exists, including an
  organization's registration that was promoted earlier, lets that app's
  connected accounts reach its host on a private address (HTTPS, port 443),
  with no `privateHosts` entry. **Check Administration › Apps & accounts ›
  Self-hosted apps before or right after upgrading**, and remove or turn off any
  you would not open (Administration › Limits then lists the ones that count). Set
  `gateway.self_hosted_refused_ranges` to your pod and Service CIDRs. Package
  presets and organizations' own registrations get nothing, and the
  NetworkPolicies are unchanged. The chart's notes repeat this on `helm upgrade`.
- (FIX-295) **Token refreshes no longer follow proxy environment variables.**
  The gateway's OAuth refresh used to honour `HTTPS_PROXY`, `HTTP_PROXY` and
  `ALL_PROXY`; like every other upstream request it now uses only
  `gateway.egress_proxy`. **If the gateway reaches a token endpoint only through
  one of those variables, set `gateway.egress_proxy` before upgrading.** The
  refresh is also judged by the destination guard: a token endpoint on a private
  address needs `gateway.allowed_private`, unless it is on the host of an
  instance-wide self-hosted registration (port 443) that the account is bound
  to. The chart's notes repeat this on `helm upgrade`.
- (FIX-447, FIX-449) **The chat and tracker connectors check addresses more
  strictly.** Unless private networks are allowed for a connector, Mattermost,
  GitLab and Jira no longer follow `HTTPS_PROXY`, `HTTP_PROXY` and `ALL_PROXY`
  (the proxy resolved the server's name itself), and a server on a range the
  check now also covers is refused: `198.18.0.0/15`, `240.0.0.0/4`,
  `192.0.0.0/24`, the documentation ranges, the IPv6 forms that embed a private
  IPv4 address, and the other special IPv6 ranges of `06` §Destination guard.
  **If a connector reaches its server only through one of those variables, or the
  server is on one of those ranges, set `AURORA_MM_ALLOW_PRIVATE_NETWORKS=true`,
  `AURORA_GITLAB_ALLOW_PRIVATE_NETWORKS=true` or
  `AURORA_JIRA_ALLOW_PRIVATE_NETWORKS=true` for it before upgrading**
  (`connectorHost.extraEnv`). That turns the whole address check off for this
  connector: whoever may set its server address can then point it at any address
  it can reach, inside the cluster too. Where only a proxy is in the way, give the
  connector direct egress instead. The chart's notes repeat this on `helm upgrade`.
- (FIX-234, C-1163) **Run the access report before upgrading to a release with
  C-1160.** `aurora-api access-report` (JSON, or `--text`) lists, per
  organization, the workspaces with no active own-right owner, the schedules
  and webhooks whose fire-time authority will fail, the channel ties of
  people without own access, the `auo_` keys whose creator lacks own access,
  and the open approvals with no own-right decider. Whatever it lists stops
  working after the upgrade (an organization role no longer grants workspace
  access); the people listed can be added to their workspaces first. The
  report is read-only and writes nothing.
- (FIX-236, C-1164) **Emergency read access needs no operator step.** The
  break-glass (`04 §Emergency read access`) ships in the same release as the
  access law: an expiry sweep runs on every API replica every minute and the
  nightly retention pass deletes grant rows after 400 days, so no operator
  cron is needed. Audit the use through the audit log's
  `workspace.emergency_access.*`, `workspace.emergency_read` and
  `conversation.emergency_view` actions; they are all security-critical.
- Wire contracts: API supports runner/connector/supervisor protocol versions N
  and N−1; plugin manifest contracts N and N−1; registry snapshots
  "newest contract wins" (`09 §9`).
- Order: migrate → api → hookhost → gateway → runner → relay (when `relay.enabled`; after the API, whose relay plane
  it registers with, and after the runners, whose :4108 stream listener it dials) → web → connectors.
  Gateways and runners of the previous version keep working during the roll.
  A runner pod that stops cleanly retires its replica through the API, so the new replica owns
  its sandboxes at once; this needs the API to be up while runners roll (the order above). A
  replica that dies without retiring (crash, kill, API unreachable at shutdown) keeps ownership
  until it has been silent for `REPLICA_ONLINE_THRESHOLD` (90 s): restart, stop and park of its
  sandboxes wait up to that long (AUDIT-004 F-1).
- (FIX-120, D-189) **Connector-host tokens.** Upgrading is two steps, with no downtime: (1) upgrade
  Aurora (migration `20261201000071` adds the binding columns; every existing token row is the
  shared, unbound bootstrap token and keeps working); (2) issue one token per connector-host
  Deployment (Admin → Connectors, or the chart's hook for the Deployments it renders), put it in
  that Deployment's `AURORA_CONNECTOR_HOST_TOKEN` and roll the Deployment. **From the moment the
  first bound token is issued the shared bootstrap token is refused (401)**: a host that still
  presents it keeps its running connectors (a failed poll keeps the running set) until it is
  rolled, and a rolling update starts the new pod before it stops the old one, so connectors do
  not stop. Revoking every bound token makes the shared token work again (rollback). Hosts
  announce their types as before; a token bound to type A that registers type B is refused (403
  `type_not_bound`, naming B).
- (phase 6, P6-PINGS, D-519(e)) **Giving an agent its own chat bot needs a workspace owner,
  Mattermost included.** The rule: an attach that widens who can give the agent work needs
  `can_own`. From this release, attaching or re-attaching a **dedicated** presence (the agent's own
  bot, or its own tracker account) needs `can_own` of the agent's workspace (before: `can_use`).
  The **shared** bot is unchanged: members still attach an agent to it and choose it for their
  direct messages, because through it the agent reaches only people already allowed to use it.
  **Existing presences stay** and keep working; members can still detach. Nothing to migrate; tell
  members who gave agents their own bots themselves that a workspace owner does it now. Also new on
  every platform, opt-in: linking people by their sign-in username (`username_claim`, `04 §OIDC`;
  safe only when every account on the platform is created by single sign-on), and a second mention
  in a thread brings the messages since the agent's last answer (not in spaces bound with
  `listen: all`, where every message is already a turn).
- (phase 6, P6-PINGS, D-519(j)) **New connector types `gitlab` and `jira`.** The host announces
  only `connector_host.types`. With the chart's own hook nothing is to do: the hook renders the
  same list into the bound token (`AURORA_BOOTSTRAP_CONNECTOR_HOST_TOKENS` is upserted by name at
  start, its `types` included). With a Secret you supply yourself, either add `gitlab` and `jira`
  to the token's `types` or set `connectorHost.types: [mattermost]`; otherwise the upgraded host's
  registration is refused (`type_not_bound`) and Mattermost stops until it is fixed. Nothing runs
  until an instance admin adds the GitLab or Jira connector (Administration › Chat platforms).
- (phase 4, P4-TERM, FIX-053) Turning the web terminal on in an existing
  deployment is a single-switch upgrade: `helm upgrade … --set
  terminal.enabled=true` (the chart value mirrors `config.terminal.enabled`
  and renders the runner :4108 listener and NetworkPolicy flows with it;
  `docs/23 §NetworkPolicy`).
- (phase 4, P4-PRV-2, FIX-056) Turning port previews on in an existing
  deployment is likewise a single-switch upgrade: `helm upgrade … --set
  relay.enabled=true --set relay.domain=<previews.domain>` (the chart value
  mirrors `config.previews.enabled` and renders the relay, the wildcard edge
  rules and the NetworkPolicy flows with it; `docs/23 §NetworkPolicy`,
  `§Port previews` below).
- (FIX-069) Narrower egress on upgrade: the `secrets` hook's NetworkPolicy (`<release>-aurora-hooks`) now allows
  443/6443 only to `networkPolicy.kubeApiCidrs` when you set it, else to the API server addresses that Helm
  reads from the `kubernetes` EndpointSlice (`discovery.k8s.io/v1`) in `default` at `helm install/upgrade` time (it
  was always `0.0.0.0/0`). **(FIX-102)** The lookup moved from the deprecated core `v1` Endpoints (every `helm upgrade`
  on Kubernetes ≥ 1.33 printed `Warning: v1 Endpoints is deprecated`) to the EndpointSlice, in one helper
  (`aurora.kubeApiCidrs`) shared by the hook and the runner policy; the installing identity needs `get` on
  `endpointslices.discovery.k8s.io` in `default`. Where nothing can be read (`helm template`, `--dry-run`, no
  access) there is **no** silent `0.0.0.0/0` any more: the egress rule is not rendered (NOTES.txt warns) until
  you set `networkPolicy.kubeApiCidrs`, or `networkPolicy.kubeApiOpen: true` to say "any:443/6443" on purpose.
  An upgrade by an identity without that read access therefore needs `kubeApiCidrs` set first. The relay's policy lost its
  external egress (it only ever needs the api and the runners). An instance whose Secret still carries the
  unused `AURORA_BOOTSTRAP_RELAY_TOKEN` key can delete it.
- Running sandboxes keep their image until their next boot; the dashboard shows
  "restart to update" when an agent's boot image differs from the runner's.
- (phase 1, RFE-002) Upgrading to phase 1 requires restarting running sandboxes; the
  dashboard flags them. The proxy listener becomes TLS-only (no dual-mode
  listener, D-44), so a phase-0 supervisor, which forwards plaintext to 4102,
  fails closed (its requests are refused, no credential is sent in the clear)
  until its sandbox restarts. The boot inputs include the gateway transport
  (`gateway.tls`), so the API reports `restart_to_update` for those sandboxes
  automatically; the next boot runs the TLS-capable supervisor.
- (phase 3, CONTRACT-001) The contract step for RFE-004 shipped in this release: it drops `users.password_hash` and `email_tokens` (not additive), so a deployment must have run a phase-1+ release first; `scripts/e2e/upgrade.sh` proves the path.

## Observability

- Health: `/healthz` (liveness: process up) and `/readyz` (ready: DB reachable,
  snapshot loaded, listener connected) on every service. (phase 3, RFE-014) The
  gateway's `/readyz` has three states: `ready` and `degraded` (database or
  listener down, serving from cache within the TTL) both answer 200 so the gateway
  stays in rotation, `down` answers 503; `/readyz?strict=true` answers 503 for
  `degraded` too. Alert on `aurora_gateway_state{state="degraded"} == 1` for 1 min
  (warning) and for `gateway.resolve_cache_ttl_secs` (critical: cache is running out,
  new requests are being refused); page on `state="down"`. Kubernetes probes use
  plain `/readyz`; use `?strict=true` only in monitoring, never as a readiness probe.
  **(FIX-180, D-395)** A sandbox whose request body stops arriving for 60 s is answered `408
  request_body_timeout` and its connection closed (`aurora_gateway_request_body_timeout_total`,
  one request-log row each); a few are normal (killed uploads), a sustained rate points at a
  broken client or network path. The 60 s is not configurable.
  **(FIX-102)** The chart's probes are `httpGet`: readiness `/readyz`, liveness `/healthz`, on the port that
  serves the ops router (api 4101, gateway 4103, hookhost 4104, runner 4106, connector host 4192, relay 4193),
  so an API replica without its database, or a gateway reporting `down`, leaves rotation. The web workload and
  external connector images have no ops router and keep a TCP check. Kubelet probes are not subject to
  NetworkPolicy on the supported CNIs; the gateway's 4103 is checked on kind (`scripts/e2e/kind.sh`).
- Scraping: `networkPolicy.monitoringFrom` (raw NetworkPolicy `from` entries, empty by default) opens every
  ops/metrics port (4101, 4103, 4104, 4106, 4192, 4193) to your Prometheus; `monitoring.podMonitor.enabled`
  renders a Prometheus Operator `PodMonitor` per component (a PodMonitor, not a ServiceMonitor: the runner,
  relay and connector-host ops listeners have no Service by design). Neither is on by default.
- Metrics: Prometheus `/metrics` per service (internal listener). Required
  series: HTTP requests by route/status/latency (api), gateway decisions and
  latencies, holds pending, refresh/mint outcomes, due-work arm durations and
  items, sandboxes by state, turns by status, inbox/ops depth and age,
  connector replicas live, hook calls/errors/duration, snapshot hash info.
- (phase 6, P6-WARM-1, D-608, C-1288) **Start times of computers** (api):
  `aurora_sandbox_start_seconds{backend, first_boot}` (claim to ready),
  `aurora_sandbox_start_phase_seconds{backend, phase}` (a phase lasts until the next one seen), both
  histograms with buckets from 0.5 s to 300 s and only for starts that became ready, and
  `aurora_sandbox_starts_total{backend, outcome}` (`ready`, `failed`, `stopped`). Use them to see
  which phase a slow start spends its time in, and whether starts got slower after a change. The same
  numbers per runner for the last 24 hours are in Admin › Runners, without Prometheus.
- (phase 4, P4-CNT) **Counter backend.** The `aurora_counters_*` series and alerts of
  *Shared rate-limit counters* below: a `fallback` state means limits are per replica
  again (warning), `policy="closed"` refusals are an outage of the affected limiter.
- (phase 3, RFE-024) **Orphaned bots.** Alert on `aurora_channel_deprovision_failed_total`
  and on audit rows `presence.deprovision_failed`: the named bot account was not
  removed on the chat platform (connector down > 24 h or credentials revoked) and
  must be removed by hand (Mattermost: System Console → Integrations → Bot
  Accounts, disable/delete `platform_user_ref`). An org's shared bot is never
  deprovisioned by Aurora.
- Logs: JSON to stdout, correlation ids per `02 §Coding rules`. (phase 5, FIX-146, D-232) Every line
  emitted inside a request or job span carries `request_id`, the W3C trace id (32 lowercase hex) of that
  span, **with or without a collector**, so `kubectl logs … | grep <request id>` follows one request
  across api, gateway, hookhost and runner. Every router except `/healthz`, `/readyz` and `/metrics`
  writes one `info` access line per request: `message="request"`, `method`, `route` (the route
  template, never the raw path; `unmatched` when no route matched), `status`, `duration_ms`,
  `request_id`. Public API responses carry the same id as `x-request-id` (C-732 (1)); the dashboard
  shows it as the "Reference" of an error.
- Tracing (phase 5, FIX-146, D-232, C-732, SEC-88): request tracing end to end, browser to database.
  - **Always on, export optional.** Every service installs the W3C propagator and a tracer provider at
    startup; the OTLP/HTTP exporter is added only when `telemetry.otlp_endpoint` is set. An unsampled
    request still has its trace id and still propagates it.
  - **Sampling** is one rule, the same in every Rust service and the dashboard (C-732 (7)): a trace is
    sampled when its rightmost 7 bytes, read as a big-endian integer, are below
    `telemetry.sample_ratio` × 2^56. It decides for every root and for browser-adopted contexts;
    internal and machine adoption is parent-based. The SDKs' `TraceIdRatioBased` sampler is not used.
  - **Spans**: a server span per request (`"{METHOD} {route}"`, attributes `http.request.method`,
    `http.route`, `http.response.status_code`, `aurora.error_code` on ≥ 400; error status on 5xx and
    panics); a client span per call to another Aurora service (`traceparent`/`tracestate` injected:
    API ↔ gateway-internal ↔ hookhost ↔ runner ↔ relay ↔ connector host); a database span per sqlx
    query inside a sampled span (`"{operation} {table}"`, parameterized SQL ≤ `DB_SPAN_STATEMENT_MAX`,
    never bind values, back-dated by the query's elapsed time); a root span `job {name}` per
    background-job iteration that claims work (an empty poll makes no span); a gateway span per proxied
    request (`"gateway {host}"`, decision, app, tool, rule, status).
  - **Turns cross the queue** through `turns.trace_context` (`03`): the runner (work items, `16 §W5`),
    the API (supervisor reports and channel events of the turn), the gateway (the turn's context
    credential), approval holds and hook calls record their work as children of the turn's context,
    read from the database or a trusted Aurora peer, never from the sandbox. Child turns join the
    parent turn's trace.
  - **Browser spans** (dashboard, `14 §Architecture rules`) are posted same-origin to
    `POST /v1/telemetry/traces`; the API rebuilds and re-exports them through its own exporter
    (C-732 (6)). Without an endpoint that route is 404 and the dashboard loads no tracing code.
  - **Trust and content** follow SEC-88: which incoming `traceparent` is adopted where, `traceparent`
    sent only to Aurora's own services (never to apps, LLM providers, IdPs or chat platforms), span
    attributes from an allowlist only. Sandboxes and the supervisor export nothing and get no collector
    egress.
  - **Kubernetes**: the chart's default-deny NetworkPolicies block the collector until
    `networkPolicy.telemetryTo` names it (`23`); with an endpoint set and `telemetryTo` empty, the
    chart's NOTES warn. Any OTLP/HTTP receiver works (Jaeger, Grafana Tempo, an OpenTelemetry
    Collector, a vendor accepting OTLP). kind dev: `deploy/dev/kind-dev.sh up --tracing` installs a
    dev-only in-memory Jaeger and points every service at it (`kubectl -n aurora port-forward
    svc/jaeger 16686` for the UI).

## Backups and state

Stateful: Postgres (system of record), (phase 6 (D-318, moved from phase 5), P4-S3) the attachment bucket when
`blobs.backend = "s3"` (restore it together with Postgres), per-agent home volumes (PVC snapshots /
volume backups are the operator's job), the gateway CA Secret, the encryption
keyring and signing key (phase 2: the signing-key and internal-secret **rings**,
including retired entries still inside their rotation window). **Secrets are
unrecoverable without the keyring.**

## Sizing

Runner hosts: `max_sandboxes × sandbox memory + 1 GiB`. Held-awake sandboxes
occupy a slot permanently: size for steady state, not peak. Postgres: modest;
`request_log` dominates (≈300 bytes/request; partitioned and pruned).

### Attachment storage (phase 2, RFE-015)

Attachments live in Postgres (`blobs`, `bytea`) by default (phase 6 (D-318, moved from phase 5), P4-S3: or in an
S3-compatible bucket with `blobs.backend = "s3"`, *S3-compatible blob store* below), so in
the default they share the database's disk and backups. Budget for
`Σ org quotas` (default 10 GiB each) in the worst case, expect real use to be far
lower, and prefer short retention windows. `GET /v1/admin/storage` shows where the
bytes are; the Postgres size alert should fire well before the disk is full
(attachment growth is bounded per org by the quota, not globally — raise or
lower `attachments.org_quota_mib_max` to bound the sum).

### Streaming fan-out ceiling (phase 1, RFE-016)

Streaming text takes the `DeltaBus` (`05 §The delta bus seam`); with the default
`notify` implementation every delta is a Postgres `NOTIFY`, serialized in the
commit path and delivered to **every** API replica. Back-of-envelope, for
planning (re-measure on the target Postgres with `bash scripts/perf/delta_bus.sh`: it
runs in a throwaway database, prints PASS/WARN against the numbers below and never
fails on a slow machine):

| Quantity | Value |
|----------|-------|
| Load per **concurrently streaming turn** | ≤ 10 notifications/s (100 ms coalescing), ≤ 2 000 chars each → ≤ ≈20 KB/s into Postgres, and the same **per API replica** (`R`× fan-out) |
| Comfortable region | ≤ ~1 000 notifications/s total ≈ **100 concurrently streaming turns** (p99 publish < 50 ms on a modest managed Postgres) |
| Ceiling before the NOTIFY queue/lock dominates | ~2 000–3 000 notifications/s ≈ **200–300 concurrently streaming turns**; beyond this commit latency of *all* writers rises |
| Replica effect | each replica's listener must absorb the full stream: at 100 streaming turns ≈ 2 MB/s of payload per replica regardless of `R` |

A turn streams only while the model emits text, so 100 *concurrent streams*
typically corresponds to several hundred *active* agents. Watch
`aurora_delta_publish_seconds` p99, `aurora_delta_dropped_total` and
`aurora_pg_notify_queue_usage` (alert at 0.5; at 1.0 NOTIFY fails). Operators
approaching the ceiling have three levers without code changes: raise coalescing
(`events.delta_coalesce_ms`, default 100, up to 500), run fewer API replicas per
streaming-heavy deployment, or switch `events.delta_bus` to a later
implementation when available.

## Shared rate-limit counters (phase 4, P4-CNT, D-119, SEC-62)

Phase 0–3 keep every rate-limit counter in memory per replica (D-05, D-57): with N
replicas a limit can be exceeded up to N×. From phase 4 the counters sit behind the
**`CounterStore`** trait so replicas can share them. Nothing changes unless
`ratelimit.counters.backend` is set: an existing `aurora.toml` and Helm values keep
the `memory` backend, which is today's behaviour exactly.

**Trait** (crate `aurora-counters`: the trait, the `memory` backend and the `redis`
backend behind a cargo feature; the `postgres` backend lives in `aurora-db`, which
implements the trait, so `aurora-counters` never depends on `aurora-db`):

| Method | Semantics |
|--------|-----------|
| `fixed_window_peek(probes)` | read the current count of each `(key, period)`; `period` ∈ minute / hour / day, aligned to UTC by the **store's** clock; no side effect |
| `fixed_window_consume(units)` | for each `(key, period, limit, cost = 1)`: add `cost` to the current window **only if** the result stays ≤ `limit`; **all-or-nothing** across the units of one call; returns `Allowed` or `Refused { key, retry_after }`; atomic (never exceeds `limit`, however many replicas call concurrently); a window's state expires with it (TTL) |
| `bucket_take(takes)` | for each `(key, emission_interval, burst)`: GCRA token take, all-or-nothing across the takes of one call; returns `Allowed` or `Refused { key, retry_after }`; used by the API limiter |
| `health()` | cheap liveness probe for the circuit breaker |

Errors are only `Unavailable` (connection error, timeout, breaker open) and
`Invalid` (a bug). **A backend error never means "allowed"**: the caller applies the
class policy (`local` or `closed`) of `ratelimit.counters.on_unavailable.*`
(`06 §Rate limiting`, `05 §Conventions`). `COUNTER_TIMEOUT` (50 ms), the breaker
(`COUNTER_BREAKER_FAILURES` 3, `COUNTER_BREAKER_COOLDOWN` 5 s) and the `local`
fallback are implemented once, in a wrapper over the trait, so every backend and
every limiter behaves the same.

**Limiters and failure policy** (the reason column is the design record):

| Limiter | Class | Default when the backend is down | Why |
|---------|-------|----------------------------------|-----|
| gateway `rate_limit` rule quotas | `gateway` | `local` | a quota on an allowed access; the per-replica bound is today's behaviour; `closed` for hard caps |
| sign-in/OIDC `start`/`callback`, rejected-bearer per-IP, unauthenticated per-IP GETs | `security` | `local` | brute-force and token-guessing protection must keep working at today's strength; **never open**; `closed` available (locks sign-in out during a Redis outage) |
| API `general`, class and `org` buckets, per-webhook limit | `management` | `local` | availability of the management plane; per-replica limits are today's behaviour; `closed` turns a counter outage into an API outage |
| stream concurrency cap, CLI polling, BYO admission (CIDR check), approval e-mail digest | — | not on the trait | gauge, row-based or not counters (`05`, `06`, `07`) |

**Backends.**
- `memory`: today's per-replica counters (default; exact with one replica).
- `postgres`: the `rate_limit_windows` / `rate_limit_buckets` tables of `03`,
  `UNLOGGED`, through a small dedicated pool; adds **no infrastructure**, one
  round-trip per consume; suited to the gateway's rule quotas, auth limits and small
  API deployments. The window and bucket arithmetic is done in SQL with the
  database's clock; rows are pruned by the API's `counters_prune` arm. During a
  Postgres outage this backend is unavailable too and falls back as above.
- `redis`: a standalone Redis or a primary with replicas/Sentinel failover (**not
  Redis Cluster**: a request's keys span slots); atomic scripts (`EVALSHA`, loaded
  at start and on `NOSCRIPT`) implement the operations with `PEXPIRE` TTLs and the
  Redis `TIME`. TLS by default (`rediss://`), ACL user and password from
  environment variables, keys under `ratelimit.counters.redis.key_prefix`. The
  Redis ACL must allow `EVALSHA`, `SCRIPT LOAD`, `GET`, `SET`, `INCRBY`, `PEXPIRE` and
  `PING` on that prefix (`~<prefix>*`), and `TIME` (it takes no key): the scripts call
  all of them, and a narrower ACL makes every counter call fail as unavailable
  (REVIEW-5, FIX-087). Run it
  with `maxmemory-policy noeviction` or `volatile-ttl` (an LRU policy evicts live
  counters, which resets limits); persistence may be off. Redis is **optional and
  never required**; every Aurora feature works without it.

**Clock.** Replicas should be NTP-synchronized anyway, but counters do not depend
on it: window starts and bucket times come from the store.

**Metrics** (all services using the trait): `aurora_counters_calls_total{backend,op,result}`
(`result` = `allowed|refused|error|timeout|breaker_open`), `aurora_counters_call_seconds{backend,op}`,
`aurora_counters_state{backend,class,state="shared|fallback"}` (1 for the current
state), `aurora_counters_fallback_total{class,policy}` (requests decided by the local
fallback or refused by `closed`), `aurora_counters_pruned_total` (api). Alert on
`aurora_counters_state{state="fallback"} == 1` for 5 min (warning: limits are per
replica again) and on `aurora_counters_fallback_total{policy="closed"}` rate > 0
(critical for `closed` classes: requests are being refused). `readyz` is **not**
affected by a counter fallback.

**Helm** (`deploy/helm/aurora/values.yaml`; all keys optional, defaults render the
`memory` backend and the same manifests as before):

```yaml
counters:
  backend: memory            # memory | postgres | redis  -> ratelimit.counters.backend
  api: shared                # shared | memory
  gateway: shared            # shared | memory
  onUnavailable: {security: local, management: local, gateway: local}   # local | closed
  timeoutMs: 50
  postgres: {poolSize: 4}
  redis:
    address: ""              # rediss://redis.example.org:6379 (no password in it)
    allowPlaintext: false
    existingSecret: ""       # Secret with keys REDIS_USERNAME (optional) and REDIS_PASSWORD (optional);
                             # exposed to api and gateway as the variables named by username_env/password_env
    caFile: ""
    db: 0
    keyPrefix: "aurora:rl:"
    networkPolicy: {egressTo: []}   # NetworkPolicy peers (podSelector/namespaceSelector/ipBlock) api and gateway may reach on the Redis port
```

With `backend = redis` the chart adds the Redis peers to the api and gateway
NetworkPolicy egress (default deny stays: no peer, no egress) and fails `helm
template` if `address` is empty or `existingSecret` and `address` carry a
password inline. The chart **does not ship Redis**; an operator who wants one
uses their own or any chart. With `postgres` nothing is added (the pods already
reach Postgres).

**Migrating and rolling back.** Switching `backend` is a rolling restart; windows
and buckets start empty on the new backend (a limit's usage resets once). Going
back to `memory` leaves the tables in place (they are pruned, not dropped). A mixed
fleet (some replicas shared, some `memory`) is safe: each counts what it sees, so
the effective limit is between the configured value and N× until the roll finishes.

## S3-compatible blob store (phase 6 (D-318, moved from phase 5), P4-S3, D-120, SEC-63)

A second attachment backend beside Postgres, behind the same **BlobStore** trait
(`put`, `get`, `delete`, `list(prefix)`, `health`; crate `aurora-blobstore`, with the
`postgres` backend moved behind it unchanged and the `s3` backend built on
`aws-sdk-s3` with rustls). It is **optional**: with no `blobs.*` configuration the
deployment behaves exactly as in phase 3. Behaviour, key layout, streaming, purge,
orphan sweep, unavailability and migration are specified in `10 §Attachments`; this
section is the operator side.

- **Who talks to the bucket.** Only the **API** (uploads, downloads, purge, sweep).
  The gateway, runner, supervisor, connectors and sandboxes never reach it and
  never see its credentials (the runner downloads inbox files through the API). Only
  the API NetworkPolicy gains an egress rule (`blobs.s3.networkPolicy`).
- **Credentials.** Prefer `provider_chain` (IRSA / pod identity / instance profile):
  no static key exists in Aurora's configuration. For `env`, the Helm chart reads
  a Secret (`blobs.s3.existingSecret` with keys `AWS_ACCESS_KEY_ID`,
  `AWS_SECRET_ACCESS_KEY`, optional `AWS_SESSION_TOKEN`) and the configuration names
  the variables (`*_env`); the values are not in `aurora.toml`, the database, a
  response, a log line, a metric label or a sandbox (SEC-63).
- **Least-privilege policy.** On `arn:aws:s3:::<bucket>/<prefix>attachments/*`:
  `s3:PutObject`, `s3:GetObject`, `s3:DeleteObject`; on the bucket, with
  `s3:prefix = <prefix>attachments/*`: `s3:ListBucket`; plus `s3:GetBucketVersioning`
  and `s3:GetEncryptionConfiguration` for the startup probe (and `s3:ListBucketVersions`,
  `s3:DeleteObjectVersion` only with `allow_versioned_bucket`). Nothing else; no
  `s3:*`, no `PutBucketPolicy`, no ACL actions.
- **Bucket requirements.** Private (S3 *Block Public Access* on), default encryption
  enabled, **versioning off** (or `allow_versioned_bucket`), **Object Lock off**.
  Aurora requests the configured SSE on every put and the startup probe writes,
  reads and deletes a probe object under `<prefix>_probe/` to prove it; a server that
  does not confirm the requested encryption, a missing bucket, a refused credential
  or a versioned or locked bucket fails startup with a message naming the key.
- **Timeouts and retries.** `S3_CONNECT_TIMEOUT` 5 s, `S3_REQUEST_TIMEOUT` 60 s per
  call, idle body timeout 30 s; `S3_RETRIES` (2) with jittered backoff for
  connection errors, 5xx and throttling on `get`, `delete`, `list`, `head` and on
  `put` (a key is written once, so a retry is safe; a `412` on a retried conditional
  put counts as success when the stored checksum equals the upload's); other 4xx are final.
- **Metrics:** `aurora_blob_store_requests_total{backend,op,result}`,
  `aurora_blob_store_seconds{backend,op}`, `aurora_blob_store_up{backend}`,
  `aurora_blob_bytes{backend}` (from `attachments`), `aurora_blob_orphans_removed_total{backend}`.
  Alert on `aurora_blob_store_up == 0` for 2 min: uploads and downloads of attachments
  fail with 503 while it holds; the rest of the API keeps working and `readyz` does not
  change.
- **Backups and DR.** The bucket's durability, replication and backup are the operator's
  job and are part of "stateful" (`§Backups and state`): restoring Postgres without the
  bucket (or the reverse) leaves attachments readable only for the rows whose bytes exist
  (a missing object reads as 503/502 and is logged, never silently empty).
- **Helm:**

  ```yaml
  blobs:
    backend: postgres            # postgres | s3  -> blobs.backend
    s3:
      bucket: ""
      region: ""
      endpoint: ""               # empty = AWS; https://minio.example.org for S3-compatible servers
      allowInsecureHttp: false
      pathStyle: false
      prefix: aurora/
      credentials: {source: provider_chain}   # provider_chain | env
      existingSecret: ""         # source=env: Secret with AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY [/ AWS_SESSION_TOKEN]
      serviceAccountAnnotations: {}   # e.g. eks.amazonaws.com/role-arn for IRSA, on the api ServiceAccount only
      sse: AES256                # AES256 | aws:kms | none
      sseKmsKeyId: ""
      caFile: ""
      allowVersionedBucket: false
      uploadConcurrency: 16
      networkPolicy: {egressTo: []}   # peers/ports the api may reach (default deny stays)
  ```

  `helm template` fails when `backend: s3` has an empty `bucket` or `region`, when
  `credentials.source: env` has no `existingSecret`, or when `existingSecret` and an
  inline key are both set. The chart does not ship MinIO or any bucket.
- **Switching and migrating.** Setting `blobs.backend: s3` changes only where **new**
  attachments go (rolling restart). To move existing attachments run
  `aurora-api blobs migrate --to s3` (resumable; `--dry-run` first; as a Kubernetes
  Job in the chart's `jobs` values). Keep `blobs.s3` configured for as long as any row
  names `s3`: removing it makes those attachments unreadable (503
  `blob_backend_not_configured`), not deleted.

## SCIM directory sync (phase 4, P4-GRP-2, D-132, SEC-72, SEC-73)

Optional; nothing changes for a deployment that does not set `scim.enabled`. SCIM needs **no new
infrastructure**: the API serves it, state is in Postgres, rate limits use the configured
`CounterStore`.

- **Turn it on.** Set `scim.enabled: true` (Helm; the chart then also routes `/scim/v2` at the
  edge, *Networking*) and, if the instance should restrict which domains an org may provision,
  `scim.allowed_email_domains`. An org **owner** then enables SCIM for the org in the dashboard
  (Directory sync), lists the org's e-mail domains, creates a token and pastes the base URL
  (`<external_url>/scim/v2`) and the token into the IdP's provisioning settings.
- **IdP setup** (details in the dashboard guide): Entra ID (*Enterprise application → Provisioning →
  Automatic*, tenant URL = base URL, secret token = the `aud_` token, mappings: `userName`,
  `emails[type eq "work"].value`, `displayName`, `active`, `externalId`; **remove** any `roles`
  mapping), Okta (SCIM 2.0 app with *Push New Users*, *Push Profile Updates*, *Push Groups*,
  unique identifier `userName`), Keycloak (a SCIM extension; same attributes). Aurora ignores the
  enterprise extension.
- **Token rotation.** Tokens expire (default 365 days, at most `scim.token_max_days`). Create
  the new token (up to 5 may be active), update the IdP, revoke the old one. The org owners get a
  notice and an audit row 14 days and 1 day before expiry; an expired token makes the IdP's next
  sync fail with 401, which stops provisioning but never changes existing state.
- **What it never does**: sign anyone in, change a role, create or touch an org owner, change the
  global account of a person who has signed in, link by `externalId`, or reactivate a person an org
  admin suspended by hand (`04 §SCIM`).
- **Observability.** `aurora_scim_requests_total{outcome}` (`ok`, `unauthorized`, `rate_limited`,
  `client_error`, `server_error`) and `aurora_scim_auth_failures_total` (no labels: never an org, token
  name or e-mail); alert on a rising `outcome="unauthorized"` / auth-failure rate for a token that was
  recently valid (expired token or a rotated one still in the IdP) and on `outcome="server_error"`. What
  was provisioned is in the audit log and the Directory sync page, not in a metric (there is no
  `aurora_scim_provisioned_total`).
- **Offboarding runbook.** SCIM deprovisioning does not rotate BYO agent tokens the person saw and
  cannot reassign their automations (`04 §SCIM`); follow the offboarding view of the member
  (`/o/<org>/members`) after the IdP removes them.
- **Helm values**: `scim.enabled` (false) and `scim.ratePerMinute` (600); the other keys are config keys
  (`config.scim.allowed_email_domains` (`[]`), `config.scim.token_max_days` (730)); no Secret is generated (tokens are created in the dashboard).

## Approval park-and-resume and Web Push (phase 5 (D-138, moved from phase 4), RFE-011b, D-133, D-134, SEC-74..SEC-76)

Both are optional and off by default; an existing `aurora.toml` and Helm values change nothing.

**Park and resume** (`approvals.park.*`). Neither infrastructure nor a migration beyond `03` is
needed. Turn it on only when approvers realistically take longer than `approvals.max_timeout_secs`;
set a rule's *Approval timeout* above `approvals.park.threshold_secs` (default 15 min) to use it. The
gateway and the API read the same `approvals.park.*` values (`resume_window_secs` is the API's,
`threshold_secs`/`max_body_bytes`/`max_pending_per_agent`/`deny_cooldown_secs` the gateway's); a
rolling upgrade is safe because an older gateway simply holds (no `parked` row is ever created by it)
and ignores grants. (P4-011B spec batch, D-265(c)) The keys are **instance settings**: Admin ›
Approvals edits them live (instance admins, session only, audited, `§Instance settings`);
setting `config.approvals.park.*` in Helm locks them. There is no chart value. Turning parking off
later stops new parked approvals only; approved grants and pending parked approvals already created
keep working until they end (D-264(b)). Turn it on only after every gateway runs a release with
P4-011B (an older gateway ignores the setting and holds). Operators should know the trade-off: the agent is *told* "not sent, wait for a
message", so agents that cannot repeat a request byte-identically (timestamps or nonces in the body)
will need a second approval. Metrics: `aurora_gateway_approvals_parked_total`,
`aurora_gateway_approval_grants_total{result="consumed"|"no_match"|"expired"}` (C-828; the gateway emits `expired` for a matched grant whose window ended or that another retry consumed first, the API's resume-window job counts the rest),
`aurora_approvals_parked_pending`, `aurora_approvals_resume_expired_total`. Alert on a growing
`aurora_approvals_parked_pending` (nobody is deciding).

**Web Push** (`push.*`). Requirements: the external URL is **https** (service workers; `localhost`
works for development), the API can make outbound HTTPS to the push services (Chrome/Edge/Android:
FCM and WNS; Firefox: Mozilla autopush; Safari and iOS Home Screen web apps: Apple) — Helm
`push.networkPolicy.egressTo` adds the peers the api may reach, and nothing else changes in the
default-deny policy; behind an egress proxy configure it at the node or mesh (the destination guard
resolves and pins the real addresses itself). No new Secret is needed: Aurora generates the VAPID key
pair on first start and seals the private key with the usual store; to manage it yourself set
`push.vapid.private_key_env` (Helm `push.vapid.existingSecret`/`key`).
`push.vapid.subject` should be a monitored contact. **Rotate** with `aurora-api push rotate-vapid`:
subscribers re-subscribe silently on their next visit and the old key is destroyed after 30 days
(or earlier when unreferenced); with an operator-managed key a rotation is a redeploy and every
user must re-enable notifications. `aurora-api push status` shows key ids, subscription counts by
state and host. Metrics: `aurora_push_sent_total{result}`, `aurora_push_duration_seconds`,
`aurora_push_subscriptions{state}`; alert on sustained `result=forbidden` (VAPID mismatch after a
rotation or a wrong operator key) and on `result=rejected_host` (a push service moved to a host not
in `push.allowed_endpoint_hosts`). Helm values (C-837): `push.enabled` (the single switch: it
mirrors `config.push.enabled` and renders the api's egress rule), `push.networkPolicy.egressTo`
(required while push is on), `push.vapid.existingSecret`/`push.vapid.key` (an operator-managed key,
mounted as `AURORA_PUSH_VAPID_KEY`), `push.allowedEndpointHosts`; `push.vapid.subject` is a config
key. (P4-011B spec batch, D-266(b)) The generated key and every subscription are sealed in the
`inline` store whatever `secrets.default_store` says, so Web Push never depends on Vault being
reachable. Testing without a push service: `push.dev_endpoint_overrides` (development only, above).
Real delivery to a browser through a real push service is a manual release check
(`docs/operator`), not part of CI (D-267(b)). A subscription (and so the notification)
belongs to the browser profile and the Aurora session that created it: shared-computer users should
sign out, which ends delivery.

## Calendar invitations (phase 5, P5-CALINV, D-274, C-844, SEC-108)

Agents can e-mail the person they work for a calendar invitation (`10 §Calendar invitations`, `12 §Phase 0 catalogue`). It needs nothing but the instance mailer:
- **The tools appear only when `email.smtp_url` is set** (SET-4: not log-only) **and `email.from` is a usable address**; otherwise they are absent from the catalogue, not failing. Enabling or changing the mailer in Settings takes effect for the next catalogue sync.
- **`email.from` is the invitation's organizer**, so every Accept, Decline or "tentative" the person clicks is mailed to it (the invitations ask clients not to reply, `RSVP=FALSE`, and most still offer "Don't send a response"). Aurora has no inbound mail and does not read them: **`email.from` should be an address that accepts or discards mail** (a `noreply` that bounces will bounce those replies at the person).
- **The org switch** `calendar_invitations.enabled` (default on) is set by org `owner`/`admin` through `PATCH /v1/orgs/{org}` (`settings.calendar_invitations_enabled`); there is no dashboard toggle yet. Off removes the tools from the org's agents at the next sync and refuses calls at once.
- **Limits**: 20 sends per person per agent per hour, 60 per person per day (`calendar_invitation_sends`, pruned after two days); the invitation rows are pruned by the daily retention pass (90 days after the event, 5 years for a series).
- **Exchange Online and external organizers** (to be recorded by the owner's live check: CERN Outlook and Gmail): where Exchange treats an invitation from an external organizer specially (for example placing it as "tentative" or in a junk rule), the result goes here.

## Port previews (phase 4, P4-PRV-1, P4-PRV-2, D-144..D-147, SEC-80..SEC-82, SEC-85)

**Optional and off by default.** Port previews (`11 §Port previews`) need infrastructure no other
feature needs, so a deployment that does not set `relay.enabled` has no relay, no wildcard DNS or
certificate, no extra Service, no extra Ingress rule and no extra NetworkPolicy; every other
behaviour is unchanged and an upgrade changes nothing. The feature is also off per organization
until an org owner or admin switches **Port previews** on.

**Requirements** (all three, before `relay.enabled: true` is accepted):

1. **A preview domain** `previews.domain`, a DNS suffix **you control**, e.g. `preview.example.org`.
   Browsers treat every host under it as a separate origin, so it is the isolation boundary between
   previews and the dashboard (`04 §Preview access`). Startup validation (API and relay) refuses
   the configuration (exit with the reason) when the domain: is not a valid lower-case DNS name of at
   most 120 characters; **is, contains or sits under** the host of `server.external_url`, of any
   `auth.trusted_origins` entry or of the gateway's advertised proxy host (so a preview hostname can
   never be, or be a parent of, a host that carries a session or a credential); is a single label;
   or is a bare public suffix. Prefer a **separate registrable domain** (`aurora-previews.example.org`
   next to `aurora.example.org` is acceptable, `example.org` is not); the Aurora session cookie is
   host-only and previews never see it either way, but a separate registrable domain also protects
   *other* applications on your domain from cookies a preview app could set.
2. **Wildcard DNS**: `*.<previews.domain>` → the edge (an `A`/`AAAA`/`CNAME` record). Nothing else
   resolves under it; Aurora never creates DNS records.
3. **A wildcard TLS certificate** for `*.<previews.domain>` served by the edge (HTTP-01 cannot issue
   wildcards; use DNS-01 through cert-manager). The chart has no `previews.tls.*` values and renders
   no TLS block for the wildcard host: configure the certificate on your ingress controller or
   Gateway listener ([23 §Port previews (relay)](23-helm-values.md#port-previews-relay)). The relay serves plain HTTP behind the edge (it
   never holds the certificate key) and trusts the edge's overwritten `X-Forwarded-For`
   exactly like the API, but only from the peers listed in its own `relay.trusted_proxies` (same
   semantics and default as `server.trusted_proxies`; **list your ingress pods' CIDR**, or every visitor
   shares the ingress pod's address in the grant-redemption limit). Browsers must reach the preview host on 443;
   previews are **https only** (the edge redirects `http` and the relay refuses to mint a grant for
   a non-https redirect target).

**Turn it on** (one switch): set `relay.enabled: true` and `relay.domain` (the chart value
mirrors `config.previews.enabled`, FIX-056 — set the config key only to agree explicitly,
never alone), wait for `up{job="aurora-relay"}` and the "Previews" line of the admin overview (top of Admin → Setup; relay
replicas seen by the API, C-841), then an org owner or admin enables **Port previews** in the org
settings. **Turn it off**: set `relay.enabled: false` (or unset it; shares are kept but
inert; the supervisor allow-list is emptied at the next sync) or switch the org setting
off.

**Wildcard edge rule**: Ingress and HTTPRoute templates add one host rule `*.<previews.domain>`
→ `aurora-relay:4112` only when `relay.enabled` is true (no change to the rules of
`server.external_url`, `/internal` and `/metrics` stay unrouted). The edge must not buffer
responses, must allow WebSocket upgrades, read timeouts ≥ 600 s and request bodies up to
`PREVIEW_REQUEST_BODY_MAX`. The edge-routes guard is extended to render the chart with previews
enabled and check that the wildcard host routes **only** to the relay and that the dashboard
host is untouched (an implementation task of P4-PRV-2).

**nginx WebSocket recipe (edge front door)**: "allow WebSocket upgrades" concretely means the
Upgrade/Connection headers must reach the backend — an nginx edge that proxies with
`proxy_set_header Connection "";` (the keepalive idiom) silently strips the browser's
handshake; the dashboard renders but every WebSocket feature (terminal, previews live view)
dies at the edge with nothing in the api logs. Found in production 2026-11-12
(aurora-ui.cern.ch). The minimal working posture:

```nginx
# http context: map the hop-by-hop Connection header to the upgrade
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}
# server/location context, on every location proxying /v1 (or `/`):
proxy_http_version 1.1;
proxy_set_header Upgrade $http_upgrade;
proxy_set_header Connection $connection_upgrade;
```

Keep the chart's defaults for the rest (`proxy_buffering off`, `proxy_read_timeout`/
`proxy_send_timeout` ≥ 600 s — an idle terminal longer than the read timeout is cut by the
edge; the tab auto-reconnects, but raise the timeout to avoid the visible reconnect). Note on
`http2 on`: browsers do not send HTTP/1.1-style Upgrade over h2 (nginx has no RFC 8441
CONNECT-UDP/extended connect), so the WebSocket arrives as a separate HTTP/1.1 connection —
h2 on the vhost is fine as long as the headers above pass through. The same class was fixed
inside the product in FIX-052 (the gateway must not send `Host` beside `:authority` on h2
upstream hops); front-door oracle tests are TEST-021.

**Runners.** The relay reaches each runner replica on its **stream listener** `runner.stream_bind`
(default `server.bind`, port **4108**, `16 §W17`), at the replica's `advertised_host`. A runner
inside the cluster needs only the NetworkPolicy of *Port previews relay* below; a runner **outside**
the cluster must make 4108 reachable from the relay (overlay network or private link). Without
that, previews for sandboxes of that runner answer 502 `preview_unreachable` and the dashboard
says so; nothing else is affected. The sandboxes namespace never reaches 4108 (SEC-09 style
guard, `18`).

**The relay** (`aurora-relay`, image `aurora-relay`, P4-PRV-2). A stateless Rust service (hyper,
`tokio-tungstenite`; no database, no key, no Vault). Helm (`relay.*`; rendered **only** when
`relay.enabled`, FIX-056): Deployment `aurora-relay` (`relay.replicas`, default 1; `relay.resources`, PodDisruptionBudget,
read-only root filesystem, dropped capabilities, non-root), Service on 4112 (edge-routed) and a headless
ops Service on 4193. Its anchor token `aul_` is generated by the `secrets` hook into **one** key of the
instance Secret, `AURORA_RELAY_TOKEN` (never shown): the relay reads it under that name and the chart hands
the same key to the API as its `AURORA_BOOTSTRAP_RELAY_TOKEN` env var (FIX-069: the hook used to also generate a
separate `AURORA_BOOTSTRAP_RELAY_TOKEN` secret key that nothing read; an instance that has it keeps it,
harmlessly, and it can be deleted). With `secrets.existingSecret`, create the key **`AURORA_RELAY_TOKEN`**
(`aul_` + 48 hex characters) when `relay.enabled`. The relay's NetworkPolicy allows ingress from the edge on
4112 and egress to the API (:4101), the runners' stream listener (:4108) and DNS only — no external egress
(FIX-069; it is an edge-exposed pod and talks to nothing else). The relay sets no cookie other than `__Host-aurora_preview` and
`__Host-aurora_pstate` and keeps no state beyond in-memory caches (resolve results ≤ 15 s), so a
restart loses only open streams.

**NetworkPolicy** (default deny stays; each rule is rendered only with `relay.enabled`, FIX-056):
relay ingress from the edge on 4112; **no policy of the chart opens any ops/metrics port by default** (4193 included,
like the other components' ops ports); with `networkPolicy.monitoringFrom` set (FIX-102, replacing the FIX-074 "bring your
own policy" rule) one policy admits those peers to every ops port, 4193 among them; relay egress to **api:4101** and **runner:4108** (runner pods of this release;
a runner outside the cluster must be reachable from the relay by the overlay/private link described
above, there is no chart value for extra egress) and DNS **only**: no Postgres, no
gateway, no hook host, no sandboxes, no Internet; api ingress from the relay on 4101; runner ingress
on 4108 from the relay pods **only** (the sandboxes namespace gets nothing new: sandboxes → gateway:4102
and runner:4105 only, unchanged). The `aurora-relay` pod runs in the control-plane namespace, never in
the sandboxes namespace.

**Metrics** (4193 `/metrics`, plus one API gauge and counter; FIX-074: this list is what the code emits):
`aurora_relay_requests_total{outcome}` (`ok`, `login`, `redeemed`, `not_found`, `bad_request`, `cross_site`,
`quota`, `too_large`, `unreachable`, `upstream_error`, `invalid`), `aurora_relay_streams_open` (gauge),
`aurora_relay_stream_bytes_total{direction}` (`to_app`, `from_app`), `aurora_relay_stream_closed_total{reason}`
(`closed`, `eof`, `detached`, `revoked`, `idle`, `lifetime`), `aurora_relay_stream_dial_seconds` (histogram) and
`aurora_relay_stream_dial_errors_total{kind}` (`connect`, `timeout`, `endpoint` — a runner endpoint that is not host[:port], FIX-090), `aurora_relay_grants_total{result}`
(`redeemed`, `invalid`, `no_state`), `aurora_relay_resolve_cache{hit}` (`true`/`false`), `aurora_relay_refused_total{reason}` (FIX-072, `docs/16 §W18`, C-636:
`share_streams`, `user_streams`, `quota`, `grant_rate_address`, `grant_rate_share`, `negative_resolves`, `head_timeout`, `body_too_large` (FIX-088/090); no ids in labels; the matching responses are 429 `preview_streams_limit` / WebSocket 4409,
429 `preview_quota` with `Retry-After`, and 429 `grant_rate_limited`); API (every replica):
`aurora_preview_shares{state}` (shares per state, `active` / `paused`, set by the share job; no tenant label) and
`aurora_preview_stream_bytes_total{direction}`. There is no `aurora_relay_up`: relay liveness is the
Prometheus-generated `up{job="aurora-relay"}` of the 4193 scrape (`== 0` means the relay is down or unscrapable)
and the Deployment's readiness. Alert on `up{job="aurora-relay"} == 0`, on a rising
`grants_total{result="no_state"}` or `result="invalid"` (attempted login CSRF, a replayed or tampered link) and
on a rising `aurora_relay_stream_dial_errors_total` (a runner's 4108 unreachable). Not emitted (earlier drafts
named them): `aurora_relay_request_duration_seconds`, `aurora_relay_wake_wait_seconds`,
`aurora_relay_resolve_cache_hit_ratio` (compute it from `aurora_relay_resolve_cache`), `aurora_preview_sessions`,
`aurora_preview_wakes_total`, `aurora_runner_preview_*`. Logs carry the label, share id, outcome and byte counts;
never paths with query strings, headers, cookies or bodies.

**Upgrade and rollback.** The relay and the preview columns are additive: an older API ignores them, an
older runner reports no `previews` capability. Rolling back removes the relay Deployment; shares stay in
the database inert. Preview traffic is not part of the request log.

## Web terminal operations (phase 4, P4-TERM, D-161, SEC-87; FIX-061)

The browser leg of every terminal is a WebSocket **terminated on one API replica**, so the live-session caps
`TERMINALS_PER_USER` (2) and `TERMINALS_PER_AGENT` (4) are counted **per API replica** in memory (a guard
released on every exit path: close, error, dial failure, panic; nothing is stored, a restart starts at zero).
With N API replicas the effective ceilings are N× those numbers (a user can hold 2 terminals on each replica);
`TERMINALS_PER_SANDBOX` is still enforced at the runner across replicas. Over the cap the upgrade completes and
the socket closes `4409`. An open terminal re-checks its holder every 10 s (dashboard session live, org
membership, `can_use`, agent not frozen) and closes `4403` when access is lost.

## SSH access (phase 5, P4-SSH-1, P4-SSH-2, D-239, SEC-92..SEC-96)

**Optional and off by default.** SSH (`11 §SSH access`) adds an internet-facing TCP port, so a
deployment that does not set `ssh.enabled` has no terminator, no LoadBalancer, no keys and no extra
NetworkPolicy; nothing else changes.

**Turn it on** (Helm, one switch plus one required list): `ssh.enabled: true` and
`networkPolicy.sshFrom` (who may reach the SSH port; the render fails while it is empty and
`networkPolicy.enabled` — to admit everyone, say so: `[{ipBlock: {cidr: 0.0.0.0/0}}, {ipBlock: {cidr: ::/0}}]`).
SSH sessions run on the web terminal's runner/supervisor exec path, so the deployment must also
provide the terminal's wiring (`terminal.enabled`, `15 §Web terminal operations`; the render fails
without it, and the runner must be enabled). Then point a DNS name at
the Service's external address and set `config.ssh.public_host` to it (and `public_port` if the
Service port is not 22). Wait for Admin › Overview's **SSH** line to show a replica.

**The terminator** (`aurora-terminator`, image `aurora-terminator`, P4-SSH-2). A Rust service
(`russh`; no database, no Vault, no Kubernetes or podman credential; in-memory session table only).
Helm (rendered **only** with `ssh.enabled`): Deployment `aurora-terminator` (`terminator.replicas`,
default 2 so a node loss does not cut SSH; PodDisruptionBudget; read-only root filesystem, dropped
capabilities, non-root, no service-account token), a **LoadBalancer** Service publishing
`terminator.service.port` (default 22) → 2222 with `externalTrafficPolicy: Local` (the terminator's
per-address limits need the client's address; with a load balancer that cannot keep it, every client
shares the balancer's address in `SSH_PREAUTH_PER_IP` and `SSH_CONNECT_RATE` — raise
`terminator.max_preauth_per_ip` accordingly), `loadBalancerSourceRanges` from
`terminator.service.loadBalancerSourceRanges`, optional annotations, and a headless ops Service on
4194. Several replicas are fine: each holds its own connections; sessions are rows in the API with a
lease, so a replica that dies loses its connections only (the sweep closes their rows within 90 s).
A rolling update ends the sessions of the replica being replaced (`terminator_shutdown`, with a
notice to the client); clients reconnect.

**Keys** (all in the instance Secret, generated by the `secrets` hook when `ssh.enabled` and absent,
never overwritten; with `secrets.existingSecret` create them yourself):
- `AURORA_TERMINATOR_TOKEN` — `aut_` + 48 hex characters; the terminator's anchor (the API reads the
  same key as `AURORA_BOOTSTRAP_TERMINATOR_TOKEN`). Rotate by replacing the value and rolling both.
- `AURORA_SSH_CA_KEY` — the user-certificate CA, mounted **into the API pods only** (and the `migrate` hook Job, which runs the API image and refuses `ssh.enabled` without it). Generated as
  `ed25519:` + base64 of 32 random bytes (the hook has no `ssh-keygen`); an operator may supply an
  OpenSSH key (`ssh-keygen -t ed25519 -N '' -f ca`). **Rotation**: put the old public key into
  `config.ssh.ca.previous_public_keys`, replace the private key, roll the API; terminators learn both at
  the next heartbeat; remove the old key after `ssh.cert_ttl_secs`. A leaked CA key lets its holder
  mint certificates for any agent id — but the API still refuses a session whose key id does not
  name a registered key of a person with access (`04 §SSH access` point 2), so rotation is urgent
  hygiene, not an open door (17 residual risk).
- `AURORA_SSH_HOST_KEY` — the host key, mounted **into the terminator pods only**, same formats.
  Clients pin it (the dashboard and `aurora ssh` publish the `known_hosts` line). **Rotation** changes
  what every client has pinned: announce it, roll the terminators, and clients see a host-key change
  warning until they update `known_hosts` (`aurora ssh` updates its own file from `GET /v1/ssh`).

**NetworkPolicy** (each rule rendered only with `ssh.enabled`): terminator ingress on 2222 from
`networkPolicy.sshFrom` only; terminator egress to **api:4101**, **runner:4108** (runner pods of this
release; a runner outside the cluster must be reachable on 4108 from the terminator, as from the relay)
and DNS **only** — no Postgres, no gateway, no sandboxes, no Internet; api ingress from the terminator
on 4101; runner ingress on 4108 from the terminator pods (beside the relay and api pods). The
sandboxes namespace gets nothing new (the `sandbox-network` guard keeps it so). The ops port 4194 is
opened only through `networkPolicy.monitoringFrom`. The runner opens :4108 when previews, the terminal
or SSH is enabled.

**Metrics** (4194 `/metrics`; no ids, addresses or usernames in labels):
`aurora_terminator_connections_total{outcome}` (`authenticated`, `auth_failed`, `preauth_limited`,
`rate_limited`, `auth_timeout`, `api_error`), `aurora_terminator_auth_failures_total{reason}`
(`not_certificate`, `bad_signature`, `expired`, `principal`, `critical_options`, `key_id`, `denied`,
`limit` — the reason the client is never told), `aurora_terminator_sessions_open` (gauge),
`aurora_terminator_channels_total{mode}` (`shell`, `exec`, `sftp`) and
`aurora_terminator_channel_refused_total{kind}` (`direct-tcpip`, `tcpip-forward`, `x11`,
`auth-agent`, `streamlocal`, `subsystem`, `other`), `aurora_terminator_bytes_total{direction}`
(`to_sandbox`, `from_sandbox`), `aurora_terminator_session_closed_total{reason}`,
`aurora_terminator_heartbeat_failures_total`; API: `aurora_ssh_certificates_minted_total` and
`aurora_ssh_sessions_open` (gauge). Alert on `up{job="aurora-terminator"} == 0`, on rising
`heartbeat_failures_total`, and on a rising `auth_failures_total{reason="bad_signature"}` or
`connections_total{outcome="rate_limited"}` (scanning or a forged-certificate attempt). Logs carry
session ids, agent ids, coarse addresses and reasons; never certificates, commands or bytes.

**kind dev**: `deploy/dev/kind-dev.sh up --ssh` layers `deploy/kind/values-ssh.yaml` (the terminator as a
NodePort 32222, one replica, `sshFrom` open) and, on a new cluster, maps it to host port 2222
(`AURORA_DEV_SSH_PORT`; `ssh -p 2222 <handle>@localhost`, or the agent id); `scripts/e2e/ssh.sh` is the end-to-end suite
(`18 §SSH access`) and reaches the same Service through a port-forward.

**Upgrade and rollback.** All SSH state is additive (new tables and two `sandboxes` columns). An
older runner reports no `ssh` capability (channels fail, nothing else); an older supervisor ignores
`exec.*` (channels fail with 4502). Rolling back removes the terminator; keys and closed session rows
stay in the database, inert.

## Git skill library (phase 4, P4-GSL, D-148, D-149, SEC-83; any git URL since P5-SKLIB-1, D-448, SEC-148)

Optional by use: nothing to deploy, no new Service, Secret or NetworkPolicy, **no app connection and no
GitHub/GitLab account**. A library is an https git address that the **API** reads itself (git smart HTTP
over `http_instance`), so the API pods need egress to the git hosts people add: the same destination guard
as every API-side fetch applies (public addresses only; `gateway.allowed_private` opens a server on a private
network, as for addon sources). To use it an **org owner/admin** opens Skills → Libraries → *Add a library*,
pastes the repository address and, for a private repository, a **read-only access token**
(see `docs/operator/skill-libraries.md` for the token to create per host). Disable with
`skills.library.enabled: false` (stored skills keep working; the dashboard hides the feature and the refresh
job stops).

- **What leaves the cluster**: git smart-HTTP requests (`info/refs`, `ls-refs`, `fetch`) to the repository
  host, from the API pods, with the library's token (Basic) only to that host. **What is stored**: only skills
  added to agents, workspaces or the org (content, commit sha, blob ids), open proposed updates (bounded,
  `02 §Limits`) and the sealed token. Nothing is cloned to disk.
- **Load on the git host**: a library with added skills costs one discovery and one `ls-refs` per
  `LIBRARY_REFRESH_INTERVAL` (15 min) while unchanged, plus one tree and one blob fetch after a push;
  browsing costs the same (cached 5 minutes). Self-hosted servers apply their own limits; raise the interval
  with `skills.library.refresh_interval_secs`. A host's 429/503 is honoured (`Retry-After`) and is not a failure.
- **Operations**: the Libraries page shows each library's status and last error ("The repository needs an
  access token", "The access token was refused", host unreachable, …). A library in `error` leaves agents
  untouched. Metrics: `aurora_skill_library_refresh_total{result}` (`unchanged`, `proposed`, `error`),
  `aurora_skill_library_pending_updates`, `aurora_skill_library_refresh_duration_seconds`. Alert on sustained
  `result="error"` and on pending updates older than a week. The gateway metric
  `aurora_gateway_library_fetch_total` is gone with the route.
- **Instance libraries** (P5-SKLIB-2, D-449): an instance admin can add libraries for every organization
  (Administration › Skill libraries, `/v1/admin/skill-libraries`); at most `LIBRARIES_PER_INSTANCE` (20). The
  API pods need egress to their hosts like any library. The refresh costs one read per library per pass whatever
  the number of organizations using it; the open-proposal budget is per organization. Migration
  `20261201000271` makes `org_id` nullable and moves "over budget" to a per-organization state table.
- **Tokens**: sealed with the instance's secret store (purpose `skill_library.token`: `secrets migrate`
  and key rotation cover it), never logged or returned.
- **Upgrade and rollback**: migration `20261201000270` adds `url`, `token_ref`, `token_updated_at` and backfills
  GitHub/GitLab libraries (`docs/operator/upgrades.md`). Rolling the API back leaves the columns and the
  pinned skills in place (the old API needs the old gateway's library route: roll both back together).

