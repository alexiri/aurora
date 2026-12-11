# Runners

A runner hosts agent sandboxes. The runner registers with the API, takes work from
it, and starts sandboxes on its backend. The design is in
[docs/11 §Registration](../11-runner-sandboxes.md#registration-replicas-ownership) and
[docs/15 §Sizing](../15-deployment-operations.md#sizing).

Hosted agents need at least one runner. Compose and Helm set one up for you (see the
bootstrap notes below), but a runner that uses the `fake` backend does not run real
sandboxes.

## Add a runner

1. **Sign in as an instance administrator.** Use the dashboard, or `aurora login --url https://aurora.example.org`
   (device flow, `services/aurora-cli`).
2. **Create the runner.** Send `POST /v1/admin/runners` with an instance-administrator
   session and the body `{"name": "runner-a"}` (the name is 1 to 64 characters). The
   response is `201` with `{ "runner": …, "token": "aur_…" }`. **The token is shown once.**
   Store it as `AURORA_RUNNER_TOKEN` in the runner's secret store.
3. **Configure the runner** (`aurora.toml` plus environment, see below) and start it with
   `aurora-runner serve` (the image's default command).
4. **Check it appears.** `GET /v1/admin/runners` lists runners with replicas and capacity.

Other admin actions:

| Action | Route | Result |
|--------|-------|--------|
| List | `GET /v1/admin/runners` | Runners, replicas, capacity (`max_sandboxes`, `running_sandboxes`, live replicas, versions, last seen) |
| Rotate token | `POST /v1/admin/runners/{id}/token?grace_secs=600` | `200` with a new `aur_` token, shown once; the replaced token keeps working for the grace (0 to 86400 s, default 600) |
| Delete | `DELETE /v1/admin/runners/{id}` | `204`. `409` while sandboxes run on it. |

Every change is audited (`admin.runner_create`, `admin.runner_delete`, `admin.runner_rotate`
with the grace in its metadata).

Adding and removing runners is Helm/CLI work, not a dashboard action (D-211). **Administration ›
Platform › Runners** shows the capacity table and has a **Rotate token** action.

### Rotate a runner's token (D-211)

1. Rotate: Administration › Platform › Runners › **Rotate token** (choose the grace, default 10 minutes), or
   `POST /v1/admin/runners/{id}/token?grace_secs=…`. Copy the new token; it is shown once.
2. Put the new token where the runner reads `AURORA_RUNNER_TOKEN` (Helm: update the runner
   token Secret, e.g. `kubectl -n aurora create secret generic … --dry-run=client -o yaml | kubectl apply -f -`,
   or the value behind `api.bootstrap.runnerToken` for the `default` runner) and roll the
   runner Deployment (`kubectl rollout restart`).
3. The old token works until the grace ends (the runners list shows "old token valid until");
   after that it gets `401`. A second rotation inside the grace replaces the first old token.
   Roll within the grace. Each sandbox object carries `aurora.installation`, the hash of a runner
   token. Once a runner runs the **new** token, its next reconcile pass sets that label on its own
   volumes and Pods (those the API assigns to it), so cleanup, restarts and the
   `max_sandboxes` count keep seeing them (docs/11 §Reconcile and orphan reaping). Until a
   runner is rolled, it does not recognise objects labelled with the other hash.
   **Kubernetes: upgrade the Helm chart first, or in the same rollout**, so the runner's Role has
   `patch` on `pods` and `persistentvolumeclaims`. Without it the runner logs a warning naming the
   object and the missing permission, and leaves the object as it was. **Podman:** labels cannot be
   changed, so older home volumes are warned about once and not removed with their agent
   ([§Volumes cleanup no longer sees](#volumes-cleanup-no-longer-sees)).
4. With `AURORA_BOOTSTRAP_RUNNER_TOKEN` set, the API re-applies that value to the runner `default`
   at every start, which undoes a rotation of `default`: change the configured value as well.

### Bootstrap alternative

`AURORA_BOOTSTRAP_RUNNER_TOKEN` makes the API upsert the runner `default` with that
token's hash at startup (`services/aurora-api/src/domains/runners_admin/service.rs`,
`bootstrap_default`). Compose and Helm set it to the same value as `AURORA_RUNNER_TOKEN`
(Helm: `api.bootstrap.runnerToken`, default true). It is a convenience for single-runner
installs. It does not replace the admin route for a second runner.

## Runner configuration

| Key or variable | Default | Notes |
|-----------------|---------|-------|
| `AURORA_RUNNER_TOKEN` | — (required) | `aur_…`, from the admin route. |
| `AURORA_RUNNER_SESSION_KEY` | — (required) | 32 random bytes, base64. Must match the API. |
| `runner.api_url` | — | Where the runner reaches the API, for example `http://aurora-api:4101`. |
| `runner.backend` | — (required) | `podman`, `kubernetes` or `fake`. Set in config, never detected. |
| `runner.ops_bind` | `127.0.0.1` on podman, `server.bind` otherwise | Address of the ops listener (4106, health and metrics). Must not be sandbox-reachable (SEC-09). On podman an address that is, or covers, the sandbox-facing `server.bind` is refused at startup; on Kubernetes the chart sets it and a NetworkPolicy isolates the port. |
| `runner.advertised_host` | — | Host sandboxes use to reach the runner's WebSocket. |
| `runner.image` | `aurora-sandbox:<version>` | Sandbox image. The single source of truth: the runner starts it, advertises it at registration and the API reports it as the sandbox `image`. |
| `runner.max_sandboxes` | `4` | Concurrent sandboxes on this runner. |
| `runner.sandbox_memory_mib` | `2048` | Per-sandbox memory. |
| `runner.sandbox_cpus` | `1` | Per-sandbox CPUs. |
| `runner.sandbox_pids` | `512` | Per-sandbox pid limit. |
| `runner.home_gib` | `10` | Per-agent home size. |
| `runner.reconcile_interval_secs` | `60` | How often the oldest live replica reconciles. |
| `runner.orphan_grace_secs` | `3600` | Age before an orphan object is destroyed. |
| `runner.orphan_reap` | `reap` | `reap` or `log_only`. |
| `runner.capacity_wait_secs` | `300` | How long a start waits for capacity. |
| `server.bind` | `0.0.0.0` | Also the default bind of the sandbox-facing channel listener, port 4105. |

`runner.held_awake_ceiling` overrides the eviction ceiling `max(1, max_sandboxes − 1)`. The runner
reports it at registration and the API's due-work eviction uses that value for the runner; the
key is set only in the runner's config.

Start-up checks: the runner validates the backend and the sandbox network, and warns
when the ops bind overlaps the sandbox-facing bind.

Ports (docs/15 §Helm): the runner's sandbox-facing channel is 4105, and the ops listener
is 4106. The Helm chart exposes 4105 only to the sandboxes namespace.

## Podman backend

For development and single-host installs (docs/11 §Backend podman).

| Key | Default | Notes |
|-----|---------|-------|
| `runner.podman_socket` | unset | Podman API socket. When unset, the runner uses `$XDG_RUNTIME_DIR/podman/podman.sock`, or `/run/podman/podman.sock` when `XDG_RUNTIME_DIR` is not set (`services/aurora-runner/src/backends/podman.rs`). |
| `runner.sandbox_network` | `aurora-sandbox` | Must be created `--internal --disable-dns`. The runner verifies both settings at startup (`internal` from the network inspect, `dns_enabled` from podman's own network JSON) and refuses to run otherwise. |
| `runner.sandbox_hosts` | `{}` | Map of host names to IPs injected into sandboxes as `/etc/hosts` entries, for example `{ "aurora-gateway" = "10.89.250.2", "aurora-runner" = "10.89.250.3" }`. |
| `runner.dev_allow_external_network` | `false` | Escape hatch for development. It logs a warning on every start. Never set it in a deployment. |
| `runner.dev_supervisor_binary` | unset | Development only (OPS-018, `docs/ops/live-reload.md`): absolute path of a host-built `aurora-supervisor`, bind-mounted read-only over the image's copy in new podman sandboxes. Config validation refuses it unless the backend is `podman` and `server.bind`, `server.external_url` and `runner.api_url` are loopback. It logs a warning on every start. Never set it in a deployment. |

What the runner does with them (docs/11): sandboxes get `--read-only` root, a tmpfs `/tmp`
and `/run/aurora`, `--user 1000:1000`, `--cap-drop=ALL`, `no-new-privileges`, the default
seccomp profile (the runtime default without `ptrace` and `process_vm_readv/writev`, see below), pid, memory and CPU limits, and no host mounts except the home volume
`aurora-home-<sandbox_id>` at `/workspace`.

Prerequisites on the host (standard podman, not checked by this repository): a running
podman API socket (rootless: `systemctl --user enable --now podman.socket`) and the
`aurora-sandbox` network (`podman network create --internal --disable-dns --subnet 10.89.250.0/24 --gateway 10.89.250.1 aurora-sandbox`).
The runner pulls the sandbox image when it registers, so a sandbox start does not wait for a pull.
The podman backend is what the host-process e2e suites (`scripts/e2e/hosted.sh`, `llm.sh`) use; the shipped installs use the Kubernetes backend.

Phase 1 (OPS-017): the podman compose stack that ran this backend in a container is gone (its runner could not open the
rootless socket as a non-root user without `keep-id`). Run `aurora-runner serve` on the host with this backend, or use the
Kubernetes backend on kind ([install-kind-dev.md](install-kind-dev.md)).

## Kubernetes backend

For production (docs/11 §Backend kubernetes). The Helm chart sets `runner.backend = "kubernetes"`.

| Key | Default | Notes |
|-----|---------|-------|
| `runner.k8s.namespace` | `aurora-sandboxes` | Namespace where sandbox Pods, PVCs and Secrets go. |
| `runner.k8s.core_namespace` | the runner pod's own namespace, else `default` | Where the gateway and runner Services are looked up. Helm renders this as the release namespace. |
| `runner.k8s.gateway_service` | `aurora-gateway` | Service for the gateway proxy. Helm renders `<fullname>-gateway-proxy`. |
| `runner.k8s.runner_service` | `aurora-runner` | Service for the runner. Helm renders `<fullname>-runner`. |
| `runner.k8s.storage_class` | unset | StorageClass of each home PVC (`ReadWriteOnce`). A cluster may have **no default StorageClass** (e.g. CERN Magnum with the manila CephFS classes — none is marked default there), so the class must be pinned here (Helm `runner.k8s.storageClass`): a claim created while the value is unset stays unprovisionable. A claim that pins an explicit class overrides the hint in `home_volume_unbound` messages (FIX-049). With a `Retain` reclaim policy the volume (and its storage) stays after the runner deletes the PVC; remove it yourself. The same holds for the idle removal of an agent's files (`hosted.home_idle_retention_days`, `15`): it deletes the PVC, so it frees storage only with a `Delete` reclaim policy. Administrators see where that stands in Administration › Health & runners › Computers (saved files per workspace: how many computers have files, how many are in use, the oldest use and the next removal; no agent names), where the setting now lives; organization owners and admins see each of their agents' computers under their organization's Agents › Computers. |
| `runner.k8s.runtime_class` | unset | RuntimeClass of each sandbox Pod. gVisor or Kata recommended. |
| `runner.k8s.node_selector` | `{}` | Labels that sandbox Pods must match. Helm renders `runner.k8s.nodeSelector` here. |
| `runner.k8s.tolerations` | `[]` | Tolerations of each sandbox Pod, as TOML tables. Helm renders `runner.k8s.tolerations` here. |
| `runner.k8s.image_pull_secrets` | `[]` | Names of image-pull Secrets set as `imagePullSecrets` on each sandbox Pod, for a sandbox image in a private registry. Each must be a DNS-1123 subdomain name (startup fails otherwise). Helm renders `runner.sandboxImagePullSecrets` here. |

#### Private sandbox registry

The runner never creates these Secrets and its code does not use their contents; this feature
adds nothing to its RBAC. Its Role does hold `list` on Secrets in the sandbox namespace (cleanup
of boot Secrets), and a list returns each Secret's data, so the runner's service account **can**
read every Secret there, these included. Keep only Secrets the runner may see in that namespace.
Create them in the
**sandbox namespace** (`runner.k8s.namespace`, default `aurora-sandboxes`) before the first
sandbox starts. The chart's own `imagePullSecrets` (for the service images) live in the release
namespace and Secrets are namespaced, so they do not apply to sandbox Pods; the chart does not
copy them. A sandbox whose Secret is missing or wrong fails with `image_unavailable`.

```sh
kubectl -n aurora-sandboxes create secret docker-registry sandbox-registry \
  --docker-server=registry.example.org \
  --docker-username=<user> --docker-password=<token>
```

Then set `runner.k8s.image_pull_secrets = ["sandbox-registry"]` (Helm:
`--set 'runner.sandboxImagePullSecrets={sandbox-registry}'`) and restart the runner.

Per sandbox the runner creates a PVC `home-<sandbox_id>`, a Pod `sbx-<handle>-<boot>` with
`restartPolicy: Never`, and a Secret `boot-<boot_id>`, which is deleted when the boot ends.
Pods run with `automountServiceAccountToken: false`, `dnsPolicy: None` with the nameserver
`127.0.0.1` (no DNS), the restricted security context and read-only root. These follow the
spec in docs/11. The sandbox namespace enforces Pod Security `restricted` (the chart labels it).
Sandbox Pods set `fsGroup: 1000` with `fsGroupChangePolicy: OnRootMismatch`, so a start does not
walk the home volume to re-own every file (slow for a used home, above all on a network
filesystem); the kubelet does that only when the volume's root directory does not have the
expected group and permissions, as on a new volume.

**Troubleshooting: files copied into a home by hand as another user** (a restore or a migration by
an operator) are no longer fixed on mount. Fix them with `chown -R 1000:1000`, from a Pod that
mounts the claim. Such a root Pod is refused in the sandbox namespace by its `restricted` label.
Without extra privileges, mount the claim once, while the agent's computer is stopped, in a Pod
that passes `restricted`, runs as uid 1000 and sets `fsGroup: 1000` and no
`fsGroupChangePolicy`: the kubelet then gives every file group 1000 and group read/write. That
fixes the group and group permissions only, not the owning uid. A
`VolumePermissionChangeInProgress` event on the first start of a large restored volume is
expected.

The runner's RBAC from the chart allows Pods, PVCs and Secrets in the sandbox namespace,
and Services in the core namespace.

### Sandbox image prepull

The sandbox image is large, and without help the first sandbox that lands on a node after an
install, an upgrade or a node replacement waits for it to be pulled inside its start. With
`runner.prepull.enabled` (default) the chart runs a DaemonSet `<release>-sandbox-prepull` in the
sandbox namespace: on every node a sandbox can run on, one Pod runs the sandbox image and only
sleeps. That pulls the image ahead of time and keeps it in use, so the kubelet's image garbage
collection does not remove it. The Pods have the sandbox Pods' node selector, tolerations and pull
secrets, no volumes and no token, pass Pod Security `restricted`, and are not sandboxes: the runner
ignores them. They have no network at all: the sandbox namespace's egress rule leaves them out.

- **Quota.** These Pods count against the sandbox namespace's ResourceQuota. Keep
  `sandboxes.quota.pods` at least `max sandboxes + number of sandbox nodes` (the default is 50),
  and add each node's `runner.prepull.resources` (10m CPU, 16 MiB) to the CPU and memory quota.
  Too small a quota either leaves nodes without a prepull Pod or leaves less room for sandboxes.
- **Upgrades.** A new image tag rolls the DaemonSet node by node (`runner.prepull.maxUnavailable`,
  25%) while running sandboxes keep using the old image. The runner is not made to wait for it: a
  sandbox that starts on a node before that node's new prepull Pod is ready pulls the image itself.
- **Runtime classes.** The Pods never set `runtimeClassName` (with Kata that would be one VM per
  node), because the node's container runtime pulls the image either way. A runtime class that
  pulls images inside the guest (confidential-containers "guest pull") gets no benefit.
- **Turn it off** with `runner.prepull.enabled: false`, for example on clusters with an image cache
  or a pre-baked node image.

If a prepull Pod is not Ready, `kubectl -n <sandboxes ns> describe pod -l app.kubernetes.io/component=sandbox-prepull`
says why: the image cannot be pulled (name or pull secret), the quota is full, or the node does not
accept the Pod.

## Sandbox seccomp profile (FIX-179, D-394, SEC-137)

No process in a sandbox can trace another: the sandbox's seccomp profile is the container runtime's
default with `ptrace`, `process_vm_readv` and `process_vm_writev` answering `EPERM`. That keeps a
same-uid process from attaching to a harness and calling platform tools as it, whatever the host's
`kernel.yama.ptrace_scope` is (a host setting Aurora does not control). The five harnesses, the web
terminal, SSH, `process_start` and the language servers do not use `ptrace`; what stops working is a
debugger (`gdb`, `strace`, `rr`) inside the sandbox. The profile is 64-bit only: a process that uses
32-bit (compat) system calls is killed. The file is `deploy/helm/aurora/files/sandbox-seccomp.json`.

- **Kubernetes.** Sandbox pods use `seccompProfile: {type: Localhost, localhostProfile:
  aurora/sandbox-seccomp.json}`, which the kubelet reads from `<kubelet root-dir>/seccomp/` on the
  node. The chart installs it with a DaemonSet (`sandboxes.seccomp.install`, default on; namespace
  `aurora-seccomp`, which needs Pod Security `privileged` because the DaemonSet writes a hostPath;
  nodes chosen by `runner.k8s.nodeSelector`/`tolerations`, so a sandbox node is a node that runs
  it). The kubelet refuses to start a container whose profile file is missing, so a node without
  it never runs a sandbox: pods stay in `CreateContainerConfigError`, and the fix is to let the
  DaemonSet run there. If your kubelet's root directory is not `/var/lib/kubelet`, set
  `sandboxes.seccomp.hostDir`. To provide the file yourself (for example with the Security Profiles
  Operator) set `install: false` and put the file at `<hostDir>/aurora/sandbox-seccomp.json` on
  every sandbox node.
- **Podman.** The runner writes the profile as `aurora-sandbox-seccomp.json` in the podman socket's
  directory (podman reads a `seccomp=` profile from a file on its own host) and starts containers
  with `--security-opt seccomp=<that file>`. It needs write access to that directory and does not
  start without it. A runner in a container must see the socket's directory at the same path the
  podman service does.

## Fake backend

`runner.backend = "fake"` is in memory. It simulates homes, boots, crashes and capacity
holds. It does not run real sandboxes. Do not use it in production.

## Reconcile and orphans

The oldest live replica reconciles every `reconcile_interval_secs`. It destroys containers and
boot Secrets whose sandbox the API no longer assigns to it or does not know for it, once they are
older than `orphan_grace_secs`. **A home volume is destroyed only once its agent is deleted** (the
API says no sandbox has its id). A runner that was lost for a while keeps the homes of agents that
still exist, and so does a runner talking to an API too old to say which sandboxes exist. An API
error aborts the sweep with no deletions. Set `runner.orphan_reap = "log_only"` to log instead
of deleting (docs/11 §Reconcile and orphan reaping). **Upgrade runners with the API:** a runner
from before this rule can still remove the home of an agent that exists, after the runner was lost
while a start or a turn was pending.

Cleanup touches only objects labelled with this runner's current token hash
(`aurora.installation`). After a token change the runner first relabels its own volumes and Pods:
those whose sandbox the API assigns to it (a volume must also carry the assigned home name, a Pod
this runner's id). Each is logged at `info` ("adopted this runner's object"). `log_only` relabels
too, because that destroys nothing. Secrets are not relabelled; a boot Secret goes with its Pod.
A boot Secret whose Pod had already disappeared before the token change stays until that agent's
next start; if the agent is deleted first, remove the Secret by hand
(`kubectl -n aurora-sandboxes get secrets -l aurora.managed=true -L aurora.installation,aurora.pod`).

**A restored or cloned installation needs its own sandbox namespace** (`runner.k8s.namespace`),
or its own Podman daemon. A copy of a database has the same sandbox ids and home names as the
original: in a shared namespace it mounts the original's home volumes, and deleting an agent in
the copy deletes the original's volume.

### Homes that wait

When a runner is lost, its agents keep their home volumes. On **Kubernetes**, another runner takes
an agent over if it registers the same sandbox namespace of the same cluster (the runner needs `get`
on that Namespace; the chart grants it, and without it a runner logs "cannot read the sandbox
namespace" and keeps only its own agents). It deletes any Pod the old runner left before it starts
its own; a Pod on an unreachable node stays `Terminating` and the start keeps failing until the node
returns or you remove the node or the Pod. A **Podman** volume cannot leave its host. While no
connected runner can reach an agent's home, the dashboard says "Waiting for its computer to come
back" and its messages fail with the same words after the usual deadline.

Bring the runner back where you can. **If it never will**, you can let one agent start on another
computer **with an empty home**. This is a deliberate loss of its files: there is no button for it
yet, and nothing records it for you, so note what you did. The old volume is not deleted.

```sql
-- One agent; only while its computer is down.
UPDATE sandboxes SET home_backend = NULL, home_location = NULL, home_runner_id = NULL,
       runner_id = NULL, owner_replica_id = NULL, lifecycle_lease_until = NULL
 WHERE agent_id = '<agent id>' AND state IN ('stopped', 'failed');
```

To see who waits for which runner:

```sql
SELECT s.agent_id, s.state, s.home_backend, s.home_location, r.name AS holder
  FROM sandboxes s LEFT JOIN runners r ON r.id = s.home_runner_id
 WHERE s.home_backend IS NOT NULL AND s.state IN ('stopped', 'failed');
```

**A new namespace or cluster has a new uid**, also under the old namespace name. After you move the
home volumes there, tell the database where they are now (see
[backups.md §Restore order](backups.md#restore-order)).

### Volumes cleanup no longer sees

A home volume whose agent was deleted **while its label held an old hash** (before this
relabelling existed, or on Podman) stays for good: nothing tells it apart from another
installation's volume. **First make sure no other installation uses the namespace (or Podman
daemon).** Then list the home volumes with their labels (read-only):

```sh
# Kubernetes
kubectl -n aurora-sandboxes get pvc -l aurora.managed=true -L aurora.installation,aurora.sandbox
# Podman
podman volume ls --filter label=aurora.managed=true --format '{{.Name}} {{.Labels}}'
```

and the sandboxes the installation still has:

```sh
psql "$AURORA_DATABASE_URL" -At -c 'SELECT id FROM sandboxes;'
```

A volume whose `aurora.sandbox` id is **not** in that list belongs to no agent of this
installation. Check what you are about to remove (and take a snapshot if in doubt) before
`kubectl -n aurora-sandboxes delete pvc <name>` or `podman volume rm <name>`. A volume whose id
**is** in the list belongs to an agent that still exists: keep it.

## Troubleshooting: a turn is stuck on "Sandbox starting" (FIX-025, D-158)

A turn that needs a sandbox is bounded end to end by `hosted.sandbox_ready_timeout_secs`
(default 300 s): if the sandbox is not ready in time, the turn fails with a code naming
where the start stopped, the agent header pill says **Sandbox failed** with the reason, and
the Computer tab shows **Last start attempt** (phase, detail, elapsed, the pod's Warning
events). Administration › Platform › Runners lists each runner's recent start failures. You should not need
kubectl for the first diagnosis; the commands below are the fallback.

**What the failure codes mean** (the chat error block, the pill tooltip and the admin page
all show the same reason):

| Code | Meaning | First thing to check |
| --- | --- | --- |
| `runner_unavailable` | No runner claimed the start | Administration › Platform › Runners: is any runner live? Is the runner's token valid, can it reach the API? |
| `pod_refused` | The cluster refused pod creation | `kubectl -n <sandboxes ns> describe pod …` / the runner's log: quota, admission, image pull secret? |
| `pod_failed` | The pod ended while it was starting | Pod Warning events (Computer tab / admin page): crash loop, OOM? |
| `home_volume_unbound` | The home PVC never bound | `kubectl get pvc -n <ns>`: storage class, capacity? Run `kubectl describe pvc <claim> -n <ns>` and read the events **bottom-up** before deleting anything. On Magnum + manila CephFS CSI clusters a `ProvisioningFailed` warning from `persistentvolume-controller` ("Error saving claim: … the object has been modified; please apply your changes to the latest version") is a transient annotation race: when it is followed by Normal `Provisioning` / `ProvisioningSucceeded` events from the CSI provisioner, the volume bound anyway and it is not a failure. The runner treats such a warning as slow provisioning, not a verdict: it keeps waiting while a newer provisioning event exists or the warning is younger than `PVC_PROVISION_GRACE` (90 s), bounded by `hosted.sandbox_ready_timeout_secs`; only a `FailedBinding`, or a `ProvisioningFailed` that is the newest event and older than the grace, fails the start (FIX-049, D-164). If a start failed anyway, **Retry now** works from `failed` even during the backoff (it overrides the failure-backoff lease), and **Restart** performs the same recovery: the computer then starts on the now-bound volume. Delete the claim only when it is still `Pending` with no newer provisioning event. |
| `image_unavailable` | The image pull failed | The image exists and the pull secret is attached to the runner? |
| `supervisor_unreachable` | The pod is Running but its supervisor never connected to the runner on :4105 within 60 s (`RUNNER_SUPERVISOR_HELLO`) | Network egress from the sandboxes namespace to the runner (see below) |
| `supervisor_boot_failed` | The supervisor connected but the boot never finished | The runner's log; harness supported by the image (`12 §Harness selection`)? |
| `harness_unsupported` | The supervisor refused the boot document's harness | The sandbox image contains the harness (`15 §Hosted`)? |

**`supervisor_unreachable` is the case that used to hang forever** (the owner's production
incident): the pod looks healthy, but the supervisor inside cannot dial the runner's
sandbox-channel port `4105`. The failure message names the runner endpoint, e.g.
"The agent's computer started, but its supervisor could not reach the runner at
`aurora-runner.aurora` (10.0.0.9):4105 within 60 s."

With Cilium as the CNI, the chart's `networkPolicy.cilium.enabled=true` renders
**CiliumNetworkPolicies**; the sandboxes-namespace rules match by pod identity (namespace
and pod labels), which Cilium handles natively, so the egress path sandbox → runner:4105
needs no extra policy. Prove the path from a pod in the sandboxes namespace:

```sh
kubectl -n <sandboxes ns> exec <sandbox pod> -- sh -c 'nc -zv -w3 aurora-runner.<release-ns> 4105'
# blocked → the turn fails supervisor_unreachable within the deadline (default 300 s)
```

Start attempts are recorded per runner (`sandbox_start_failures`, 30 days) and shown on
Administration › Platform › Runners:

```sh
curl -H "Authorization: Bearer <session>" https://aurora.example.org/v1/admin/runners/<runner-id>/start-failures
```

kubectl fallback (the API already shows these in the Computer tab and the admin page):

```sh
kubectl -n <sandboxes ns> get pods -l org.aurora/sandbox=<agent-id>
kubectl -n <sandboxes ns> describe pod <pod> | sed -n '/Events:/,$p'
kubectl -n <release ns> logs deploy/aurora-runner --tail=200
```

Automatic retries stop after 3 consecutive failures; a new message retries once the
backoff has passed. `hosted.sandbox_ready_timeout_secs` also bounds a slow image pull —
raise it (max 1800) if pulls legitimately take minutes.

## Troubleshooting: chat says `ERR_PROXY_TUNNEL` (the proxy refused the tunnel) (FIX-050, D-165)

The harness error means the gateway answered the sandbox's **CONNECT hop with a
non-2xx**. The gateway's answers at this stage carry an Aurora error body; from
FIX-050 every refusal is also logged (`connect_auth_refused` with a reason
class) and counted (`aurora_gateway_connect_refused_total{reason}`) — check
`kubectl -n <release ns> logs deploy/aurora-gateway --tail=100` first.

| Reason | Meaning | Fix |
| --- | --- | --- |
| `no_active_owner` | The credential's **organization has no active owner** — the credential lookup requires one, so *every* CONNECT of *every* credential of the org is refused 407 while message delivery keeps working (the only symptom is the chat error). | Repair with one UPDATE (below); the durable fix is a `role_mappings` entry granting `owner` (`docs/04 §OIDC role claims`). |
| `unknown` / `revoked` / `expired` | The token did not resolve (stale boot after an upgrade, revoked or expired credential). | Re-send the message (a fresh boot mints fresh credentials); check `gateway_credentials.revoked_at` / `expires_at` if it persists. |
| `frozen` | The agent (or workspace/org) is paused. | Unfreeze in the dashboard. |
| `store_unavailable` | The gateway could not reach its database. | Check the gateway's DB (Postgres) and its logs for `state_change`. |

Find and repair an ownerless org (the 2026-11-12 production incident: an org
claim-created by a member-only IdP mapping — the product floor of FIX-050
prevents new ones):

```sql
SELECT o.slug, count(m.user_id) AS owners, o.created_at
FROM organizations o LEFT JOIN org_members m
  ON m.org_id = o.id AND m.role = 'owner' AND m.status = 'active'
GROUP BY o.id, o.slug, o.created_at HAVING count(m.user_id) = 0;

UPDATE org_members SET role='owner', status='active', updated_at=now()
WHERE org_id = (SELECT id FROM organizations WHERE slug='<slug>')
  AND user_id = (SELECT id FROM users WHERE email='<admin email>');
```

The repair takes effect within seconds (the gateway's credential cache is
positive-60 s / negative-5 s).

Automatic retries stop after 3 consecutive failures; a new message retries once the
backoff has passed. `hosted.sandbox_ready_timeout_secs` also bounds a slow image pull —
raise it (max 1800) if pulls legitimately take minutes.

**Retry without deleting the agent** (FIX-029, D-160, C-610): the dashboard's
**Retry now** (chat error block or Computer tab) calls
`POST /v1/agents/{agent}/sandbox/retry`, which resets the failure bound and
starts through the ordinary start arm — the operator fix (NetworkPolicy patch,
quota raise, image push) followed by one click, no delete-and-recreate. The
Computer tab's **Start log** (C-612) shows the boot's phases, the failure
verdict and any retry note; the agent's start-failure history (C-613, admin:
C-614) lists past failures with the runner named, from the same
`sandbox_start_failures` rows the command below reads.

## Sizing

From docs/15: runner hosts need `max_sandboxes × sandbox memory + 1 GiB`. A held-awake
sandbox occupies a slot permanently, so size for steady state, not peak.

With the defaults (`max_sandboxes = 4`, `sandbox_memory_mib = 2048`), a runner host needs
4 × 2048 MiB + 1 GiB = 9 GiB.

## Sandbox resources

Four keys set what **each** sandbox gets, and the runner reports them to the API at registration:

| Key | Default | Notes |
|-----|---------|-------|
| `runner.sandbox_cpus` | `1` | CPUs (reported as `cpus × 1000` millicores). |
| `runner.sandbox_memory_mib` | `2048` | Memory in MiB. |
| `runner.sandbox_pids` | `512` | Process limit. Enforced by podman only (see [Known limitations](#known-limitations)). |
| `runner.home_gib` | `10` | Size of the agent's home volume in GiB. |

All four must be greater than 0 (startup fails naming the key). The effective profile of a sandbox is the agent's own override if an administrator set one, otherwise the runner default above, clamped to the runner's bounds
([docs/11](../11-runner-sandboxes.md): an organization-level override is specified but not in the code yet). On Kubernetes, requests equal limits, so a sandbox that does not fit its node stays `Unschedulable`, and the
chart's sandbox namespace adds a ResourceQuota and a LimitRange (`sandboxes.quota.*`, `sandboxes.limitRange.*`; the LimitRange maximum is 8 CPUs and 16 GiB by default). Size the quota to `runner.max_sandboxes` times these values.

```toml
[runner]
backend = "kubernetes"
max_sandboxes = 8
sandbox_cpus = 2
sandbox_memory_mib = 4096
home_gib = 20
```

With Helm, put them under `config.runner` and keep `sandboxes.quota` at least `max_sandboxes` times the per-sandbox size, plus one [prepull Pod](#sandbox-image-prepull) per sandbox node.
A sandbox image in a **private registry** is configured with `runner.k8s.image_pull_secrets`
([Private sandbox registry](#private-sandbox-registry), FIX-013); the service images use the chart's `image.pullSecrets` instead.

## Known limitations

Accepted by the owner on 2026-11-08 (FUP-M7, RUN-004). These are limits of Kubernetes itself, not of Aurora:

- **No per-Pod process limit on Kubernetes.** The podman backend sets `--pids-limit` from `runner.sandbox_pids`. Kubernetes has no per-Pod field for it, so the value is only validated there. Kubernetes limits processes per Pod through the kubelet: set `podPidsLimit` in the KubeletConfiguration of the nodes that run sandboxes (for example 1024; kind accepts it through a `kubeadmConfigPatches` KubeletConfiguration patch). Without it, a sandbox can fork until the node's own limit stops it, which affects other Pods on that node. Run sandboxes on dedicated nodes (`runner.k8s.node_selector` / `tolerations`) if that matters to you.
- **`/run/aurora` is not `noexec` on Kubernetes.** It is a small memory-backed `emptyDir` (16 MiB; `/tmp` is 512 MiB), and Kubernetes can't set mount options on an `emptyDir`. The sandbox container still runs as non-root with a read-only root filesystem, all capabilities dropped, no privilege escalation and the sandbox seccomp profile (the runtime default without `ptrace`, above). So a file written there can run as the sandbox user, which can already run code in its own home. `/run/aurora` holds only the public gateway CA (`ca.pem`) and the supervisor's tools socket. Boot material never touches it: it arrives in the supervisor's environment, which the supervisor scrubs, and the supervisor is non-dumpable (SEC-34).

Resolved since the first list: sandbox env and `AURORA_AGENT_HANDLE` reach every backend (FIX-002). Pod names are `sbx-<handle>-<boot>`. Private sandbox image registries use `runner.k8s.image_pull_secrets` (FIX-013; see §Kubernetes backend, Private sandbox registry).
