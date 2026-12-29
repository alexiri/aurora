# Upgrades

How to move an Aurora install to a new version. The rules are in
[docs/15 §Upgrades](../15-deployment-operations.md#upgrades). This page turns them into steps and
notes where the shipped artifacts do not follow them yet.

## Before you upgrade

1. Read the release notes for schema and contract changes.
2. Back up Postgres, the keyring, the signing key and the gateway CA ([backups.md](backups.md)).
3. Check the current state: `curl -i https://<external-url>/v1/instance`, and the pods are healthy.
4. Choose the new version. Set `image.tag` (default: the chart appVersion, `0.3.9`).
5. **External database: give the gateway its own login first** (FIX-106, D-178 Q-R5-11, D-182). From
   this release the chart refuses to render with an external database (`postgres.enabled: false`, the
   default) unless the gateway has its own least-privilege role: create the role and a Secret with key
   `AURORA_DATABASE_URL` that logs in as it, then set `database.gatewayRole` and
   `database.gatewayExistingSecret` (`aurora-api migrate` grants the role exactly what the gateway needs,
   [install-helm.md](install-helm.md) §Database, `03 §Gateway database role grants`). Or, knowingly, set
   `database.allowSharedLogin: true` to keep the gateway on the main login as before. The refusal happens
   while Helm renders, so nothing in the cluster changes until one of the two is set.
6. **Configuration that is now refused** (FIX-116). The API, runner and connector host refuse at startup
   (and the chart at render time): `plugins.allow_unsigned`, `hosted.allow_fake_harness`,
   `runner.dev_allow_external_network`, `connector_host.test_types` and `ratelimit.api.enabled = false`
   unless `server.external_url` is a loopback origin; credentials (`user:password@`) inside
   `email.smtp_url` or `gateway.egress_proxy` (move the SMTP password to `AURORA_SMTP_PASSWORD`, set
   `email.smtp_username`); `scim.token_max_days` above 730; `previews.session_ttl_secs`/`session_idle_secs`
   above their defaults or zero; `approvals.timeout_secs` below 60; `hosted.background_cap_secs` above a
   week; `relay.request_body_max_bytes` above 100 MiB. Log-only mail no longer logs sign-in or invitation
   links (set `email.log_links = true` in development only).
7. **Lock levels of two phase-4 migrations** (REVIEW-5 PLAT-10). `20261130000001_groups.sql` and
   `20261127000001_skill_libraries.sql` validate constraints and build indexes inside the migration
   transaction, which takes `ACCESS EXCLUSIVE` on the touched tables for the duration. On a large instance
   run them in a maintenance window (or ahead of the roll with `aurora-api migrate`); they cannot be
   changed after the fact because they have already shipped.
8. **New migration `20261201000060_instance_setup.sql`** adds the `instance_setup` marker. An instance that
   already has organizations or a saved placement is not "pending": its behaviour is unchanged. A fresh
   instance stays closed to ordinary users until a placement is saved, even after an administrator has
   signed in.
9. **One app per service: approve the new `github` and `aws-keys` once** (FIX-123, D-195(a), D-214..D-216).
   The GitHub App and the assumed IAM role are now connect methods of `github` / `github-ghes` and
   `aws-keys` (the packages `github-app` and `aws-role` are no longer shipped). The new versions (2.0.0)
   add hooks and egress hosts the old packages already used, which is a permission widening: after the
   upgrade each waits in *Administration › Apps & accounts* for one instance-administrator approval (until then the old
   packages keep working). Approving moves every connection of the old apps to the new app in the same
   transaction (connection ids, stored credentials, grants and history are kept; GitHub Enterprise Server
   instances, skill libraries and app availability follow), deletes the host-claim decisions between the
   old pairs and disables the old package (`superseded_by_<package>`, one audit row `plugin.supersede`).
   Rerunning changes nothing; nothing needs reconnecting. The migration `20261201000110_connection_connect_method.sql`
   adds `app_connections.connect_method` and fills it where the package version had a single method; the
   others read as unknown (the app's token, no tool hidden) until the connection is reconnected.

10. **App skills: the gateway and the hook host must roll after the API** (P5-APPSKILL-1/2, D-453,
    migration `20261201000272_plugin_blobs_agent_file.sql`). Every built-in package that had a guide is
    a new version that ships skills, and the compiled registry snapshot carries them
    (`apps[].agent.skills`). The snapshot reader of a gateway or hook host **one release older is
    strict** and refuses a snapshot with a key it does not know: it logs `registry snapshot refused;
    keeping previous` (gateway metric `gateway_snapshot_rejected_total`) and keeps serving the previous
    snapshot. That is safe, because the new built-in versions widen nothing, but until the gateway and
    hook host are upgraded they enforce the *previous* registry state: do **not** approve, reject,
    disable or enable a package, or change a host-claim decision, while the roll is in progress
    (a change made in that window takes effect when the gateway rolls). The rolling order
    (migrate → api → hookhost → gateway) already has this shape and the chart rolls every component of
    one `image.tag` in a single `helm upgrade`, so the window is the length of the roll. The migration
    renames the `plugin_blobs.kind` value `agent_guide` to `agent_file` and replaces its check: a package
    uploaded to an API replica of the previous release *during* the roll, if it carries agent files,
    fails to store its blobs and is refused; retry it after the roll. A newer gateway reads an older
    snapshot without trouble (the new key is optional).

**Runner RBAC: `patch` on Pods and PVCs.** The chart's runner Role in the sandbox namespace gains
`patch` on `pods` and `persistentvolumeclaims` (never on Secrets). The runner uses it to update the
`aurora.installation` label on its own objects after a token change, so that deleting an agent still
removes its home volume ([runners.md §Reconcile and orphans](runners.md#reconcile-and-orphans)). If you
manage the Role yourself, add the verb no later than you roll the runner: without it the runner only
logs a warning per object. Upgrade the chart before (or with) the next token rotation.

**Home volumes are removed only for deleted agents.** Before this release, a runner that had been lost
for more than about 90 s while a start or a turn was pending could, once back, remove the home volume of an
agent that still existed. The API now says which sandboxes exist, and the runner removes a home only for
one that does not. Roll the runner right after the API: an old runner keeps the old behaviour. Until the
API is upgraded, a new runner removes no home volume at all.

*Release-note text:* "Fixed: after a lost runner, cleanup could delete the home volume of an agent that
still existed; upgrade the runners together with the API. The runner's Role in the sandbox namespace now
has `patch` on Pods and PersistentVolumeClaims: after a runner token change the runner relabels its own
sandboxes and home volumes, which were previously left behind when their agent was deleted. A restored or
cloned installation needs its own sandbox namespace."

**An agent keeps its home when it moves to another runner; the runner Role gains `get` on its sandbox
namespace.** The runner reads that namespace's uid (a `get` limited to it by `resourceNames`) and sends
`<namespace>/<uid>` when it registers, so that an agent moves only to a runner that sees its home volume.
If you manage the Role yourself, add the rule no later than you roll the runner; without it the runner
logs a warning and agents stay with the runner that holds their home. The migration records the holder of
every home in use. A Podman agent now **waits** for its runner instead of starting on an empty home on
another one ([runners.md §Homes that wait](runners.md#homes-that-wait)). Upgrade the API first, then the
runners: a runner from before this release can still remove a newer boot of an agent that moved away
from it. An agent whose lost runner was already forgotten at the time of the upgrade is not tied to one,
so its next start can go to any runner.

**A Kubernetes runner that is offline at the upgrade never records where its homes are.** The
migration can record only which runner holds each home; the location arrives when that runner next
registers. Until then only it may start those agents, so they wait ("Waiting for its computer to
come back") even if another runner uses the same namespace. They resume when it returns. If it will
not, and you know its homes are in a namespace another runner serves, set the location yourself.
Take the value from a runner of **that** namespace, and check first that the claims are there
(`kubectl -n <namespace> get pvc home-<sandbox_id>`): a wrong value starts agents on empty homes.

```sql
-- Where each runner says its homes are, and who waits for the offline one.
SELECT name, capabilities->>'home_location' AS location FROM runners;
SELECT s.id AS sandbox_id, s.agent_id, s.state FROM sandboxes s JOIN runners r ON r.id = s.home_runner_id
 WHERE r.name = '<offline runner>' AND s.home_backend = 'kubernetes' AND s.home_location IS NULL;

-- Record the location, and release the sandboxes that are down from the offline runner.
UPDATE sandboxes s SET home_location = '<namespace/uid>',
       runner_id = CASE WHEN s.state IN ('stopped', 'failed') THEN NULL ELSE s.runner_id END,
       owner_replica_id = CASE WHEN s.state IN ('stopped', 'failed') THEN NULL ELSE s.owner_replica_id END
  FROM runners r
 WHERE r.id = s.home_runner_id AND r.name = '<offline runner>'
   AND s.home_backend = 'kubernetes' AND s.home_location IS NULL;
```

**The runner needs `patch` on Pods to start anything.** Every sandbox Pod is created with a
scheduling gate that the runner removes with a patch. The chart's Role has had the verb since the
token-change release; with a Role of your own that lacks it, every start fails as `pod_refused` and
names the permission. Upgrade the chart before, or with, the runner.

**The runner Deployment now rolls without a surge** (`RollingUpdate`, `maxSurge: 0`,
`maxUnavailable: 1`). An old runner Pod is told to stop before its replacement is created, so an
older runner, which neither gates sandbox Pods nor checks for newer boots, takes no new work beside
a newer one. The upgrade needs no extra step.

- **One runner replica** (the default): Kubernetes does not wait for the old Pod to be gone, so the
  new one can start while the old one is still finishing what it was doing (up to about 30 s). The
  two do not act on the same computer: until the old replica retires, the control plane gives the
  new one no lifecycle step on the computers the old one owns.
- **Several runner replicas** are replaced one at a time, so old and new replicas serve side by side
  during the roll. An old one still behaves as before this release.
- **Running sandboxes keep running** while the runner is replaced: their Pods do not belong to the
  runner Deployment, a stopping runner stops none of them, and each supervisor reconnects to a new
  runner by itself (it retries every few seconds, and its session stays valid). With one replica,
  from the old Pod's shutdown until the new one has pulled its image and registered, expect **an
  interruption of everything that goes through the runner**: computers do not start or stop, new
  messages wait, a running agent's platform tool calls and the delivery of its output are
  interrupted until the reconnect, and open terminal, SSH, Files and preview sessions are cut. Its
  calls through the gateway are not affected. Keep it short (have the image pulled): a message still
  waiting after `hosted.sandbox_ready_timeout_secs` (default 300 s) while no runner is connected
  fails.

*Release-note text:* "The runner is now replaced one Pod at a time without a surge: running sandboxes
keep running, and their sessions through the runner are interrupted while it is replaced."

*Release-note text:* "An agent whose runner is lost keeps its files: on Kubernetes another runner in the
same namespace takes over its home volume, and otherwise the agent waits for its runner and the dashboard
says so. The runner's Role in the sandbox namespace now has `get` on that namespace."

**Approval cards for outgoing mail name a recipient that cannot be read.** In 0.3.7 and 0.3.8 the card left
out a recipient whose address contains control characters, so the person approving did not see that the
message had one more recipient. The card now lists it as "(a recipient that cannot be read)". Nothing needs
to be done after the upgrade.

## Rules that make a rolling upgrade safe

- **Migrations are forward-only.** The repository has no down migrations
  (`crates/aurora-db/migrations/*.sql` are forward-only). Migrations run before any new API replica
  serves. Every migration must work with the previous API and gateway that are still running.
  Schema changes use **expand → migrate → contract** over two releases (docs/15).
- **Wire contracts.** The API supports runner, connector and supervisor protocol versions N and
  N−1. Plugin manifest contracts N and N−1 are supported. Registry snapshots use "newest contract
  wins" (docs/09 §9).
- **Rolling order** (docs/15): **migrate → api → hookhost → gateway → runner → relay (when `relay.enabled`) → web → connectors.**
  Gateways and runners of the previous version keep working during the roll.

## Order

### Helm

```bash
helm upgrade aurora deploy/helm/aurora -n aurora -f my-values.yaml --set image.tag=<new>
```

- The `migrate` job is a `pre-install,pre-upgrade` hook. It runs before the upgraded Deployments
  roll out.
- The `secrets` job is also a `pre-install,pre-upgrade` hook. Its Kubernetes API egress is
  allowed by a hook-rendered NetworkPolicy (`<fullname>-hooks`, weight −15, plus the Cilium
  policy with `networkPolicy.cilium.enabled`): on upgrade the release's default-deny policy is
  already in place, and a job pod without an allow rule hangs in `kubectl` until the upgrade
  times out. On a Cilium cluster the NetworkPolicy alone is not enough — the API server is the
  `kube-apiserver` entity, which no `ipBlock` matches (see install-helm §NetworkPolicies).
- The chart uses one `image.tag` for all core components. It does not roll them one at a time,
  so the staged order above is not enforced. Per-component tags do not exist yet
  (**not yet implemented**). `NOTES.txt` tells operators to roll in the documented order, which
  the chart cannot do alone.
- The N and N−1 rule above is what makes this tolerable. The chart does not check it.
- Connector images are set per entry in `connectors[]`, so they can be bumped separately from the
  core images, which follow `image.tag`.

Watch the rollout: `kubectl -n aurora rollout status deploy/aurora-api` (and for the others).

## Rehearse the upgrade

`scripts/e2e/upgrade.sh` (OPS-014) rehearses the order above on one host with podman: it builds a
baseline ref (`UPGRADE_BASE`, default `8ba42973`; there is no release tag yet) and HEAD, starts the
baseline stack, creates an agent with a running sandbox (fake harness), a conversation, a memory and a
schedule, then upgrades in place (`aurora-api migrate`, then api, gateway, runner) without touching the
sandbox container. It checks that:

- the migrations apply over the baseline schema and are all recorded as successful;
- the running sandbox keeps its container and boot, and the old supervisor still completes a turn
  through the new runner and API;
- conversation history, memories and schedules are readable after the upgrade;
- after an agent restart the sandbox runs the new image.

What it does not cover: it runs the services as host processes (as `scripts/e2e/hosted.sh` does), not
as images; the baseline has no schedules API, so the schedule row is seeded with SQL; every protocol
plane is at version 1 on both refs, so the N−1 window cannot be exercised end to end yet.
Defects it finds are printed as `DEFECT` lines (`UPGRADE_STRICT=1` makes them fail the run).

The kind e2e (`scripts/e2e/kind.sh`, OPS-024) rehearses the Helm chart path itself, hooks included:
after the test scenarios, two value-only `helm upgrade` legs (`web.replicas` 1 → 2 → 1, each
`--wait --timeout 4m`) run against the installed release, asserting helm exit 0, release status
`deployed` and the new web pod Ready. On upgrade the `pre-install,pre-upgrade` hooks (the `secrets`
job, its RBAC and its hook-rendered NetworkPolicy / CiliumNetworkPolicy) run before any regular
manifest under the previous release's default-deny policies — the exact condition of the
2026-11-11 production timeouts — so a chart change that breaks a hook's access under those policies
fails the e2e (with the hook jobs, pod logs and NetworkPolicies in `target/kind-logs/`), not a
production upgrade. The host-process script above stays the rehearsal for migration ordering and
the protocol N/N−1 window; `AURORA_E2E_UPGRADE_LEGS=0` skips the legs.

## Running sandboxes

A running sandbox keeps the image it started with until its next boot (docs/15). The dashboard
shows **"restart to update"** when an agent's boot image differs from the runner's. Restarting
an agent is how it picks up the new image. Plan that with your users.

**(phase 1, RFE-002) Upgrading to phase 1 requires restarting running sandboxes; the dashboard
flags them.** The gateway proxy port (4102) becomes TLS-only and has no plaintext fallback, so the
supervisor inside a sandbox booted before the upgrade (which forwards plaintext) can no longer
reach the gateway: its outbound requests fail closed (nothing is sent in the clear). The API
flags every such agent `restart_to_update` (the boot inputs changed: `gateway.tls`). Restart them
(`POST /v1/agents/{agent}/restart` or the dashboard); the next boot works over TLS. Do this
right after the gateway roll, not at your leisure: until then those agents cannot make
outbound calls.

**Not yet implemented as documented:** the API computes `restart_to_update` from the boot's
environment/stub-file hash only, so after an image-only upgrade (and for boots started before that hash
was recorded) it stays `false` while the sandbox still runs the old image (found by
`scripts/e2e/upgrade.sh`). Until the boot image is recorded, restart agents after an image upgrade
without waiting for the flag; `GET /v1/agents/{agent}/sandbox` shows the runner's image, not the
sandbox's.

**(FIX-109) Policy path matching ignores one trailing `/`.** A rule path `/v1/users` now also
matches the request `/v1/users/` (and the reverse). For **block** and approval rules this
tightens: requests with the slash variant that used to slip past are now stopped. For **allow**
rules it loosens by exactly that slash variant (the request `/v1/users/` is now allowed where
`/v1/users` was). Review allow rules on endpoints whose slash form means something else
(rare); the policy simulator shows the new answers. Rollback of a policy now needs the draft
revision (`expect_revision`): custom API clients that call `…/policy/rollback` must send it.

**(phase 6, P6-MODELMIX) Model router.** From this release every hosted agent's model traffic goes through a small
router inside its sandbox (the supervisor's), which sends each request to the key the agent's settings chose for that
model size, single-key agents included. Your users see no difference: they pick a key and a model for each size, and
nothing on the dashboard names the router.
- **Rollout.** A sandbox uses the router only once it runs the new image (its supervisor reports the capability). A
  sandbox still on the old image keeps the direct path; model sizes set on a second key wait for its restart (the
  agent's next turn says so). Restart agents after the image roll to put everyone on one path; nothing else is needed.
- **What to watch.** The turn error
  `model_connection_unavailable` (the supervisor counts requests as
  `aurora_supervisor_model_router_requests_total`, but a sandbox serves no metrics endpoint yet), which means the router could not start or stopped; the turn fails rather than
  sending the request another way. A restart of the agent's computer starts a new router. A rise across many agents
  after an upgrade is a release defect: roll the sandbox image back (docs/15) and the agents return to the direct path
  at their next boot.
- **Rollback.** Rolling the API back below this release sends no router fields; sandboxes on the new image then run
  as before. The `agents.model_roles` migration (`20261201000303`) rewrites the old shape and is not reversed by a
  rollback: an older API reads the new shape as no sizes set, and its writes of sizes are refused by the new
  constraint, until you roll forward (the default model still works).

**(phase 6, P6-MODELMIX) Claude Code and Anthropic keys.** For agents on Claude Code that use an Anthropic key for
any model size, the router keeps Anthropic's own features (such as prompt caching across conversations) and removes
them from requests to other providers' keys; nothing is to be configured. It relies on an undocumented switch of the
pinned Claude Code version. **If you build the sandbox image with another Claude Code version, re-check it** before
rolling out: run the supervisor's conformance tests with `AURORA_CLAUDE_BIN` set to that binary
(docs/12 §Model router). If the switch stops working, Anthropic keys cost more (less is cached) and lose features; if
the version sends something new, other providers may refuse its requests.

## After the upgrade

- `GET /v1/instance` returns the new `version`.
- Check one hosted agent: start a turn, confirm it completes.
- Check the connectors (if any) in `GET /v1/admin/connectors`: they should be `active`.
- Watch the logs and the `/metrics` series listed in docs/15 §Observability on the internal listeners.

## Instance settings: locked keys and break-glass (phase 5, SET-1, D-236..D-238)

Instance-wide settings are edited in the dashboard (Administration › Settings) and applied live. A value
your Helm values set is **locked**: the dashboard shows it read-only and the API refuses to change
it. Upgrading to a release with instance settings changes nothing for an existing install: every key
your values file sets stays locked, and every other key keeps its application default until an
administrator edits it. The first start of the new API mirrors the locked values into the database
(`instance_settings.helm_sync` in Administration › Data › Audit), so **removing a key from your values file later
hands it to the dashboard with the value it had**, never with the default.

*Release-note text:* "N settings in your Helm values are now shown in Administration › Settings as
'Configured in Helm'. To manage one in the dashboard, remove it from your values file and run
`helm upgrade`; it keeps its current value. Administration › Settings lists them under 'Which settings'."

**Break-glass.** Recovery never depends on a stored setting:

1. `auth.instance_admins` (in Helm) still grants the instance-admin flag at sign-in, and a sign-in
   provider defined in Helm works whatever is stored.
2. Setting a key in Helm overrides any stored value at the next start.
3. The CLI works from any pod with the API image and configuration, and starts even when the stored
   settings are invalid:

   ```
   kubectl -n <ns> exec deploy/<release>-api -- aurora-api settings show [<section>]
   kubectl -n <ns> exec deploy/<release>-api -- aurora-api settings reset <section> [--key <k>] [--entry <id>] [--dry-run]
   kubectl -n <ns> exec deploy/<release>-api -- aurora-api settings export [--format yaml|json]
   ```

   When the API cannot start (invalid stored settings stop it, naming the section, the key and the
   reset command), run the same commands from a one-off pod built from the API image with the API's
   ConfigMap and Secret mounted (`kubectl -n <ns> debug` on an API pod, or a `Job` with the API
   Deployment's pod template and `command: ["aurora-api", "settings", "reset", "<section>"]`). The
   CLI writes through the same service as the dashboard (validation, an `instance_settings.reset`
   audit row with source `cli`, `NOTIFY`, an e-mail to every instance admin) and needs no
   re-authentication. Exit codes: 0 done, 2 refused by validation, 3 a Helm-locked key, 4 the
   database is unreachable.

## Skill libraries by address (P5-SKLIB-1)

The release that adds `20261201000270_skill_library_git_url.sql` changes how skill libraries are read
(D-448): a library is an https git address read by the **API**, no longer a GitHub/GitLab app connection
read through the gateway.

- **The migration** gives every GitHub and GitLab library its clone address: on the host of its connection's
  registered instance (host and base path) when it has one, else `github.com` / `gitlab.com`. A GitLab library
  whose connection was deleted, a library of any other app, and the later duplicate of two libraries of one
  organization with the same repository, branch and folder get **no address**: they show the error "Enter the
  repository's git address" and an organization admin sets it once. Pinned skills are untouched everywhere.
- **Private repositories**: the old reads used the connection's credential; the new ones use an optional read-only
  token saved on the library. After the upgrade a library of a **private** repository shows "The repository needs
  an access token" until an organization admin adds one (Libraries › Edit › access token); skills already added
  keep working. Libraries of public repositories need nothing.
- **The API pods need egress to the git hosts** (a server on a private network: `gateway.allowed_private`).
  Library reads go through the API's **own guarded client** (https only, public addresses only), **not** through
  `gateway.egress_proxy`: a deployment that forces all outbound traffic through that proxy must allow the git
  hosts from the API pods directly (D-448(b)).
- **Libraries migrated from a GitHub Enterprise or self-managed GitLab instance** whose registered base path was an
  *API prefix* (for example `/api/v3`) may need their address entered again: the migration builds the clone address
  from `host || base_path`, and such an address is not a repository. It fails safely: the library shows "The
  repository was not found" and an organization admin sets the address once (Libraries › Edit).
- **Rolling upgrade**: a new API replica never calls the gateway's old `POST /internal/v1/library-fetch`; an
  old API replica talking to a new gateway gets 404 and records a transient refresh error that the next pass of
  the new release clears. The gateway route and the `aurora_gateway_library_fetch_total` metric are gone; the
  built-in `github` 2.4.2 and `gitlab` 1.4.3 packages drop their `library` blocks (no re-approval: nothing widens).
- **Audit**: the plugin supersede audit row no longer has a `skill_libraries` key (libraries no longer belong to an app).

## GitLab 2.0.0 and GitHub 3.0.0 (P6-GITLAB2)

GitLab 2.0.0 and GitHub 3.0.0 replace 57 and 75 tools by 14 and 15; roles; raw card; Merge asks first even under Change without asking; the upgrade is held for approval and converts access. Hand-written rules that name old tools stop matching.

The two packages ship with Aurora and arrive by themselves on upgrade, but a version that would convert someone's access is **held** (`pending_approval`, reason `converts_grants`) until an **instance administrator** approves it in Admin › Apps › the package ("Approve and convert"). Until then the old version stays active and nothing changes. A fresh install, or one with no GitLab or GitHub grants, is not held.

- **What the review shows**, in words and counts: how many agents' access will be converted; how many of those will ask first where they did not (the tools are named); how many block rules are rewritten; how many rules you wrote stop matching; how many requests the tools now also cover (routes added); how many waiting approvals will expire. Read it before you approve: the counts are exact (the lane's check against a hand count of the seeded state matched on every number).
- **What happens to access.** A **full** grant stays full. A **custom** grant is judged per new tool: a new tool is Allowed only if every old tool it replaces was Allowed, it Asks you if at least one was Allowed or asked and not all were Allowed, otherwise it is blocked. So **nothing becomes allowed that was not**, and a mixed line asks. **Merge** and **Delete or overwrite** now ask first, even for a full grant and even under "Change without asking" (they ask unless a person chose Always allow for them). An agent's Access tab says "Access for GitLab changed with an update" until someone changes it.
- **Waiting approvals** of the app's accounts are expired in the same step; the agent is told the app was updated and asks again, and the new question is about the new tool. Old rows in the approvals history and the request log still read (the request's own title and the tool it belongs to now).
- **Rules.** A block rule that names an old tool is rewritten to block every new tool that old tool maps to (at least what it blocked). A hand-written allow or ask rule that names an old tool matches nothing afterwards: write it again against the new tools. (The spec says the policy warnings panel lists such rules; the lane found that it does not yet, see the P6-GL2-7 report.)
- **Templates** whose `apps` entry gives GitLab or GitHub a `tools` split with old ids are offered as **Read only** with a note ("detailed access no longer fits"); the person chooses the access, and the agent is still created.
- **Roles.** Nobody is given a role by the upgrade. A person who wants one chooses it on the agent's Access tab; an organization can set "Agents may at most: <role>" on its account, which lowers agents above it (the dialog lists them first).
- **Rolling back is one way.** Rolling the binaries back to the previous release does not undo the conversion: grants and rules stay in the new tool ids, and the old version has no tools of that name. To go back, restore the database from the pre-upgrade backup (see Rollback below), or re-grant access by hand on the old version. Take the backup before you approve the held version.
- **Order.** Migration `20261201000314_role_grants.sql` (and `20261201000315` for "lowered by the limit") is additive and runs before the API serves roles; the conversion itself runs inside the activation of the version, in one transaction, and runs once (restarting the API afterwards changes nothing). The new snapshot declares keys an older gateway does not know, so an old gateway **refuses** it and keeps its previous snapshot: during a rolling upgrade it still judges requests with the old tool ids while the grants are already converted. Approve the held version only when the gateways are on the new release. The rolling case was not run (`scripts/e2e/upgrade.sh` not run by the lane).


Rolling back the binaries is safe only inside the N and N−1 window above. Forward-only migrations
do not roll back. If a release must be undone after its migration ran, restore the database from the
pre-upgrade backup (see [backups.md](backups.md#restore-order)), then run the previous version.
