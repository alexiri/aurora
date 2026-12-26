# 11 — Runner and Sandboxes

Phase: **0**. Binary: `aurora-runner`. Backends: `podman`, `kubernetes`, `fake`.

## Purpose and shape

Each hosted agent gets "a computer": an isolated, resource-limited environment
with a durable home whose **only** route out is the gateway. The runner creates,
parks, wakes and destroys these environments for the control plane. It is
**outbound-only** towards the API and **never touches the database**.

```
API ◄──(HTTPS: register · long-poll work · post reports · tool calls)── runner
                                                                         │ WebSocket server :4105 (sandbox network only)
                                                                         ▼
                                                          sandbox: supervisor ──► harness
                                                                         │ loopback proxies
                                                                         ▼ :4102 (only exit)
                                                                      gateway
```

Runner internals: **backend** (substrate seam), **control-channel server**
(supervisor WebSockets), **API client**, **runner loop** (poll → execute →
report; plus reconcile), **executor** (bounded concurrency per sandbox: one
lifecycle step at a time).

## Registration, replicas, ownership

- An instance admin provisions a runner (`POST /v1/admin/runners`) and gets its
anchor token `aur_…` (once). `installation_fingerprint` =
first 16 hex of `sha256(token)`; it labels every infrastructure object.
- On start the runner calls `register` with the token, declared backend and
**capabilities** (never probed later): backend id, home durability
(`resident` | `snapshot`), supported resource axes and bounds,
`max_sandboxes`, supported harness ids in its image, version. It receives
its replica id and tunables.
- Many replicas may share one runner registration. Every call carries
`X-Aurora-Replica`. A replica is **live** while `last_seen_at` is within
`REPLICA_ONLINE_THRESHOLD`; clean shutdown retires it (`retired_at`), and it
gets no new work. The oldest live replica performs reconciliation.
- **Lifecycle ownership**: every start/stop claim stamps `owner_replica_id`;
while that replica is live only it may claim the sandbox's next lifecycle
step, and lifecycle reports are **fenced** on `(sandbox_id, boot_id, owner_replica_id)`. When the owner dies, any replica takes over.
- **Channel holder**: `channel_replica_id` is the replica holding the
supervisor socket; socket-bound work (deliver, steer, abort, send-now, home
sync) is handed only to it.
- **Placement**: a sandbox is bound to a runner (`sandboxes.runner_id`) at its
first start (the polling runner with free capacity) and keeps it until that
runner is given up as lost (`§Start readiness deadline`). The next start then goes
only to a runner that reaches the agent's home (`§Homes`).

## The control channel (supervisor ↔ runner)

WebSocket at `ws://<runner host>:4105/v1/supervisor`, admitted in one of two ways:

1. **Bootstrap** (first connect of a boot): the `aup_` token from the boot
 document. The runner asks the API to **claim** it (`POST  /v1/runner/channel/claim`); the API compares hashes, marks it used
 (single use across all replicas) and answers `{ sandbox_id, boot_id }`.
2. **Session** (reconnect): `HMAC-SHA256(AURORA_RUNNER_SESSION_KEY,  sandbox_id ‖ boot_id ‖ issued_at)` issued on every successful connect and
 verifiable by any replica; valid while `boot_id` is the sandbox's current
 boot. During an API outage a locally valid session is accepted and the
 channel claim retried, so running sandboxes stay connected.

Frames use a **sequenced envelope** (`16 §W6`): each side numbers frames; the
receiver applies each seq at most once and acks; after a reconnect the sender
replays unacked frames. Frames &gt; `WS_FRAME_MAX` are rejected, so all senders
bound their frames. The runner stamps `sandbox_id`/`boot_id` on everything it
forwards; it never trusts identity claimed by the supervisor.

## The backend seam

```rust
#[async_trait]
pub trait SandboxBackend: Send + Sync {
    fn id(&self) -> &'static str;
    fn capabilities(&self) -> BackendCapabilities;      // home durability, resource axes/bounds, max_sandboxes
    fn home_ref_for(&self, sandbox_id: Uuid) -> HomeRef; // pure, no I/O
    async fn provision_home(&self, home: &HomeRef, size: ByteSize) -> Result<(), BackendError>; // idempotent
    async fn destroy_home(&self, home: &HomeRef) -> Result<(), BackendError>;
    async fn start(&self, spec: &SandboxSpec, hold: &dyn HoldCallback) -> Result<ContainerRef, BackendError>;
    async fn stop(&self, container: &ContainerRef, grace: Duration) -> Result<(), BackendError>; // removes the container, keeps the home
    async fn inspect(&self, sandbox_id: Uuid) -> Result<Option<Observation>, BackendError>;     // running?, boot_id, phase, observed resources
    async fn list_managed(&self) -> Result<Vec<ManagedObject>, BackendError>;                  // every object with aurora labels, any runner
    async fn destroy(&self, obj: &ManagedObject) -> Result<(), BackendError>;
    // sets only `aurora.installation` on a home or container; `false` = nothing changed
    async fn set_installation(&self, obj: &ManagedObject, installation: &str) -> Result<bool, BackendError>;
}
```

- `SandboxSpec`: `sandbox_id`, `boot_id`, `agent_id`, `workspace_id`, image,
env (non-secret), **boot secret** (the boot document, delivered as a secret
env var / Kubernetes Secret), home ref, resource profile, labels.
- `start` is idempotent per `boot_id`: if an object labelled with this boot
exists it is reused; objects of other boots of the same sandbox are removed
first.
- `HoldCallback` lets a backend report a held wake (`waiting_for_capacity`) so
slow capacity is not turned into a failure; after
`runner.capacity_wait_secs` (default 300) it fails with `at_capacity`.
- Errors with meaning: `ImageUnavailable` → `image_unavailable`;
`Capacity`/`WakeCapacityTimeout` → `at_capacity`; anything else →
`agent_start_failed` with a sanitized message.
- Observed resources are read from the substrate, never echoed from the request.
- The runner never names a container runtime outside `backends/<id>/`. A new
substrate is a module + one registry line.

Labels on every managed object: `aurora.managed=true`, `aurora.installation`,
`aurora.runner`, `aurora.sandbox`, `aurora.agent`, `aurora.boot`,
`aurora.created`.

### Backend `podman` (development and single-host)

- Talks to the Podman API socket (Docker-compatible endpoints via `bollard`;
rootless socket `$XDG_RUNTIME_DIR/podman/podman.sock` or rootful
`/run/podman/podman.sock`), configured by `runner.podman_socket`.
- **Sandbox network**: `runner.sandbox_network` (default `aurora-sandbox`) MUST
be created `--internal --disable-dns` (the compose file creates it). The
gateway and runner are attached to it with static addresses
(`runner.sandbox_hosts = { "aurora-gateway" = "10.89.250.2", "aurora-runner" = "10.89.250.3" }`), injected into sandboxes as `/etc/hosts`
entries (`ExtraHosts`). Sandboxes therefore cannot resolve or reach anything
else. The runner verifies the network's `internal` flag at startup and
refuses to run otherwise (escape hatch `runner.dev_allow_external_network`,
logged as a warning on every start; never set in deployments).
- The sandbox image is pulled when the runner registers (it reads the image's capability labels),
so a sandbox start does not wait for a pull.
- Homes: named volumes `aurora-home-<sandbox_id>`; durability `resident`.
Size limits are best-effort on podman (documented).
- Container: `--read-only` root, tmpfs `/tmp` (512 MiB) and `/run/aurora`
(16 MiB), `--user 1000:1000`, `--cap-drop=ALL`,
`--security-opt no-new-privileges`, the sandbox seccomp profile (the
runtime default minus `ptrace` and `process_vm_readv/writev`, D-394/SEC-137; the
runner writes it beside the podman socket and passes `seccomp=<file>`; never
weakened), `--pids-limit`, `--memory`, `--cpus`, no host mounts other than the
home volume at `/workspace`, no device access, `--init` disabled (the
supervisor is PID 1 and reaps).
- Default limits `SANDBOX_DEFAULTS`; `runner.max_sandboxes` (default 4).

### Backend `kubernetes` (production)

- Namespace `runner.k8s.namespace` (default `aurora-sandboxes`), fenced by the
Helm chart: default-deny NetworkPolicy plus an egress allow to gateway pods on
4102 and runner pods on 4105 only (not for the image prepull Pods below, which get
no connection at all); **no DNS egress**; ResourceQuota and
LimitRange; Pod Security Admission `restricted`.
- Per sandbox: **PVC** `home-<sandbox_id>` (storage class `runner.k8s.storage_class`,
`ReadWriteOnce`, size from the profile; durability `resident`) and per boot a
**Pod** `sbx-<handle>-<boot short id>` with `restartPolicy: Never` (the
platform, not the kubelet, decides restarts) and a **Secret**
`boot-<boot_id>` holding the boot document (deleted when the boot ends).
- Pod spec: `automountServiceAccountToken: false`, `enableServiceLinks: false`,
`dnsPolicy: None` with `dnsConfig.nameservers: ["127.0.0.1"]`, `hostAliases`
for the gateway and runner Service ClusterIPs (looked up by the runner at
spawn), securityContext `runAsUser/runAsGroup/fsGroup 1000` with
`fsGroupChangePolicy: OnRootMismatch` (D-567: the kubelet re-owns the home volume only when its
root does not match, in practice its first mount, instead of walking it on every start),
`runAsNonRoot`, `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`,
`seccompProfile: {type: Localhost, localhostProfile: aurora/sandbox-seccomp.json}` (the
runtime default minus `ptrace` and `process_vm_readv/writev`, D-394/SEC-137; the chart's
DaemonSet puts the file in each sandbox node's kubelet seccomp directory, and a node without
it cannot start the pod), `readOnlyRootFilesystem: true` with
`emptyDir` for `/tmp` and `/run/aurora` (memory medium), resource requests =
limits from the profile, optional `runtimeClassName` (`runner.k8s.runtime_class`,
gVisor or Kata recommended), node selector and tolerations from config.
- **Image prepull** (D-378, chart, `runner.prepull.enabled`, default on): DaemonSet
`<release>-sandbox-prepull` in the sandbox namespace, so that no sandbox start waits for the image
pull after an install, an upgrade or a node replacement. It runs one container per eligible node
from the sandbox image itself, which only sleeps: a running container keeps the image in use, so
the kubelet's image garbage collection never removes it (an init container followed by a pause
container would leave it unused). Image, node selector, tolerations and pull secrets are the ones
sandbox Pods get (one chart helper for both); no runtime class, no volumes, no token, a Pod that
passes `restricted`. It needs no network and gets none: the namespace's egress allow and the
gateway's and runner's ingress rules for the namespace select every Pod except
`app.kubernetes.io/component=sandbox-prepull` (a sandbox never carries that label: the runner sets
sandbox Pods' labels), so only the default deny applies to it. It carries **no `aurora.*` label**: it is not a managed object, and neither
reconcile nor the installation sweep (§Reconcile) sees it. The runner neither creates it nor waits
for it: a start on a node whose prepull Pod is not ready yet pulls the image itself.
- Unschedulable Pods (`PodScheduled=False`, reason `Unschedulable`) → hold
`waiting_for_capacity`.
- Runner RBAC (from the chart): create/get/list/watch/patch/delete Pods and
PVCs, create/list/delete Secrets (no `get`, `watch`, `patch` or `update`) and
read Events in the sandbox namespace; `get` that one Namespace (`resourceNames`;
its uid is part of the home location, `§Homes`); get Services in the core
namespace.
`patch` is used only to remove a sandbox Pod's scheduling gate (`§Homes`; without
it no sandbox starts) and to update `aurora.installation` (§Reconcile and orphan
reaping). `list` on Secrets returns each Secret's data, so the runner's service
account **can read every Secret in the sandbox namespace**; the runner's code
uses only their names and labels. It stays because cleanup finds boot Secrets by
label (a `deletecollection` would answer with the objects too).

### Backend `fake`

In-memory; simulates homes, boots, crashes, capacity holds and image errors; the
runner loop's tests and the API's due-work tests run against it with a scripted
supervisor.

### Homes

An agent keeps its home when it moves to another runner (D-524, SEC-180). A runner
that is given up as lost (`runner_gone`) loses its binding, not the home.

**Where a home is** is recorded when a boot reports `running`: `home_backend` and
`home_runner_id` (the runner of that boot) and, for Kubernetes, `home_location`,
the runner's registered `<sandbox namespace>/<namespace uid>`. A start that never
ran records nothing, and any runner may take the next one. Each boot that runs
**overwrites** the location, with none when its runner registered none (the holder
may have moved, so the old place is not kept). A Kubernetes runner that registers
with a location fills it in for the homes it holds that have none.

**How much a home takes** (FIX-376, D-597, C-1279) is measured by the supervisor, inside the sandbox, the one place that sees a home
the same way on every backend: `statfs` when the home is a whole filesystem of its own (a block volume) or a CephFS share (decided from
`/proc/self/mountinfo`: the mount's root is `/`, or its type is `ceph`), otherwise a bounded walk of the home (blocks, hard links once,
never following a symlink, never crossing a mount, run at low CPU priority, at most 5 minutes and 2 million entries; cut short = `complete:
false`, a lower bound). A Podman volume's bind, a local-path or `hostPath` volume and an NFS subdirectory are walked, because their `statfs`
is the whole disk. When: 2 minutes after the first home sync of a boot, every 30 minutes while it runs, and once after a turn when the last
measurement is older than 15 minutes; never in a turn's first minute; one at a time. It is reported as `home.usage` through the runner,
stored per sandbox for the current boot only (at most one per 5 minutes), and cleared by a removal. **Not for enforcement:** the supervisor
runs as the agent's uid, so the agent can change what it reports; the number is for people to look at, and any later limit must measure from
the runner.

**Who may claim a sandbox with a recorded home** (the start arm, on top of the
`runner_id` binding): a runner of the same backend and

| Home | Runner that may start it |
|---|---|
| `kubernetes`, location recorded, runner reports one | the same location, holder or not |
| `kubernetes`, either side has no location (an older runner, a Role without `get` on the namespace, a home recorded before) | the holder only |
| `podman` and any other backend (a volume stays on its host) | the holder only |

So a holder redeployed into another namespace or cluster is refused too. When no
connected runner that qualifies also runs the agent's harness, the agent **waits**: its turns stay queued up to the
usual deadline and then fail as `runner_unavailable` with "Waiting for its computer
to come back: …", and `computer.waiting_for_runner` (C-1192) makes the dashboard say
so. `home_runner_id` has no foreign key, so removing a runner leaves its Podman
agents waiting. Starting such an agent on another computer **with an empty home** is
an operator step (`operator/runners.md` §Homes that wait); there is no button for
it yet.

**Removing a home** (P6-LIM-8, D-593, D-523, C-1277, SEC-206). A home is removed only on
an **explicit order from the API**, carried out by a runner; reconcile never infers one
(`§Reconcile and orphan reaping` is unchanged: it removes a home only when no sandbox row
has its id). Two things can order it: the **hourly idle sweep** (an `idle` order, only after
the week notice and the day notice are out and the due date has passed, `10`) and an
**administrator's typed confirmation** (a `requested` order, `POST …/sandbox/delete-files`,
never on a frozen agent). The API hands the order as the work item `home.delete { home_ref,
order_id }` (arm 3b), under the lifecycle lease, **only when** the sandbox is `stopped` or
`failed`, no start is waiting (a start wins over an idle order and cancels it; a person's
order goes first and the start then begins with an empty home), and the runner reaches the
home (the table above) **and reports the capability `home_delete`** (an older runner skips
unknown item kinds and would loop). With no such runner the order waits and the Computer
section says so. The runner then, in this order: refuses with `container_present` if any
container or Pod carrying the sandbox's `aurora.sandbox` label exists (any state, any boot,
a gated Pod too); looks the home up **by `home_ref`** and refuses with `label_mismatch`, deleting
nothing, unless its `aurora.sandbox` label is the sandbox's own; deletes it (a Podman volume
without force; a Kubernetes claim, reporting `deleted` only once the claim is gone and
`pending` while it terminates; a home that is already gone is `absent`); and reports
`home.delete_result`. `runner.orphan_reap = log_only` does not apply: this is an order, not
a reap. On `deleted` or `absent` the API, in **one transaction with the critical audit row
`agent.home_deleted`** (it fails closed), clears the order, the due date and the notice
stamps, forgets the home's place (`home_backend`, `home_location`, `home_runner_id`, and the
runner pin, so any runner may start the next boot, which provisions an empty home), gives
every conversation of the agent a new harness session, marks parked processes `lost` and
ends their watches, and marks pending session purges done. A `requested` order does not hold a start while no connected runner that reaches the home reports `home_delete` (the API upgraded before the runners): the agent starts, and the removal happens at its next stop, taking the files made after the order too. A claim that was handed out once (an order id on the row, kept through `pending`) is always finished, whatever changed since (retention turned off, a freeze), because the delete may already have run. `container_present` is retried
after the reconcile interval, at most five times, then recorded as failed.

**Kubernetes: moving and fencing.** The claim `home-<sandbox_id>` in the shared
sandbox namespace is the home, whichever runner made it. `provision_home` looks it
up first and uses an existing one as it is (a full claim quota refuses a create
before the name conflict shows). The name alone proves nothing: a claim whose
`aurora.sandbox` label is missing or names another sandbox is refused (`pod_refused`)
and left as it is. Only the sandbox's own claim that never bound may be replaced
(`runner.k8s.storage_class`). `ReadWriteOnce` is no fence, since a storage class may
be `ReadWriteMany`, so the start enforces it.

**Requirement: a cloned or restored installation must have its own sandbox
namespace.** The fence goes by sandbox label alone. A copy of a database has the same
sandbox ids and runner ids as the original, so in a shared namespace a start in one
installation **deletes the other's running Pod** and takes its home. The runner
cannot tell the two apart and does not try (`§Reconcile and orphan reaping`,
SEC-179, `operator/backups.md`).

- Pods are listed by sandbox label alone, whichever runner or installation made
  them. Every Pod of another boot is deleted and waited for (60 s); if one stays,
  the start fails (`agent_start_failed`, retried with the backoff) and no Pod is
  created. A Pod on an unreachable node stays `Terminating` until the cluster or an
  operator removes it; the runner never force-deletes it. **No Pod delete of the runner
  sends a grace of 0** (a stop with no grace, the cleanup of a failed or timed-out start,
  reconcile): the API would remove the object before the kubelet confirmed that the
  container stopped, and a Pod that still reads `Pending` may be running on a slow or
  cut-off node.
- A start can arrive late, after its runner (or one replica of it) lost the sandbox.
  A Pod or boot Secret with a **newer boot id** (UUIDv7: made later by the control
  plane), **whichever runner or replica made it**, shows that: the start fails and
  deletes nothing of that boot.
- The check also runs immediately before every create attempt (also after a wait
  for capacity), where it removes any older Pod that appeared meanwhile.
- **The fence is a scheduling gate** (`aurora.cern.ch/fence`, `spec.schedulingGates`,
  Kubernetes ≥ 1.30 as the chart requires). Every sandbox Pod is created with it, so
  it is bound to no node and mounts nothing. After the create the runner lists again:
  with a newer boot there it deletes its own Pod and fails; with an older Pod there
  it deletes that one, waits until it is gone and lists again. Only a listing that
  shows no other Pod of the sandbox lets it remove the gate (a merge patch; the
  Role's `patch` on Pods, without which the start fails as `pod_refused`). Of two
  Pods, the one created later has the other in its listing, so two are never
  schedulable at once, whatever a late or cut-off runner does: a start that never
  finishes its check leaves a Pod that never runs. A repeated start of the same boot
  that finds its Pod still gated runs the same check before opening it. Kubernetes
  has no atomic "create if no other Pod", so two Pod *objects* can exist briefly; at
  most one of them is ungated.
- A start the runner gives up at its deadline removes **its own boot's Pod, by name**
  (`sbx-<handle>-<boot short id>`), never whichever Pod of the sandbox looks newest.

## The boot document

Delivered as the secret `AURORA_BOOT` (base64url JSON, ≤ 64 KiB) via the
backend's secret mechanism. The supervisor reads it first thing, marks itself
non-dumpable (`PR_SET_DUMPABLE=0`, so same-uid agent processes cannot read its
environment or memory), removes it from its environment and never passes it on.

```json
{
  "v": 1,
  "sandbox_id": "…", "boot_id": "…", "agent": { "id": "…", "handle": "daneel", "name": "Daneel" },
  "runner_url": "ws://aurora-runner:4105/v1/supervisor",
  "bootstrap_token": "aup_…",
  "gateway": { "proxy": "aurora-gateway:4102", "tls": true, "server_name": "aurora-gateway", "boot_token": "aub_…" },
  "capabilities": [ "browser" ],
  "ca_pem": "-----BEGIN CERTIFICATE-----…",
  "files": [ { "path": "/workspace/.config/…", "mode": "0600", "content_b64": "…", "only_if_absent_or_sentinel": true } ],
  "harness": { "id": "claude-code", "capabilities_expected": [ "resume", "steer" ] },
  "enabled_harnesses": [ "claude-code", "codex" ],  "timezone": "Europe/Zurich"
}
```

(FIX-138 item 1b, C-750) `enabled_harnesses` is `hosted.enabled_harnesses`; the terminal's `claude` and `codex` wrappers refuse a harness not listed (absent: only `harness.id`).

(phase 4, P4-HAR, D-122) `harness.id` is the agent's `agents.harness` (`claude-code`, `codex`, `fake`), chosen by the API only; an unknown id or a runtime missing from the image fails the boot with `reason_code = harness_unsupported` (`12 §Harness selection and adapter contract`). The runner registers `harnesses` from the image label `org.aurora.harnesses` (`16 §W5`); an image without the label is treated as `claude-code,fake`, so images built before phase 4 keep working.

(FIX-010, D-87) `gateway.proxy` and `server_name` come from `gateway.sandbox_proxy_url`, not from the
advertised proxy URL BYO agents get (`06`): on the Kubernetes backend the default is `aurora-gateway:4102`, the
host alias the runner writes into every sandbox Pod (sandboxes have no DNS) and a name on the proxy
certificate; on podman it is the advertised URL. The supervisor still verifies the certificate against
`ca_pem` and `server_name`.

Non-secret environment set on the container by the runner: `TZ`, `HOME=/workspace`,
`LANG=C.UTF-8`, `AURORA_SANDBOX_ID`, `AURORA_AGENT_HANDLE`, `AURORA_GIT_NAME`, `AURORA_GIT_EMAIL`,
`HTTPS_PROXY=HTTP_PROXY=http://127.0.0.1:3128` (+ lowercase),
`NO_PROXY=localhost,127.0.0.1`, CA variables pointing at
`/run/aurora/ca.pem` (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`,
`REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO`), and app `env` entries
from the snapshot. The proxy URL carries **no credentials**: the supervisor's
loopback forwarder adds them (`12 §Loopback proxies`).

(FIX-337, D-559) **Default git identity.** Commits made in a sandbox are authored as the agent unless it
sets another identity. `AURORA_GIT_NAME` is the agent's display name, cleaned for git (control and
invisible formatting characters, `<` and `>` removed, trimmed, at most 100 characters; the handle when
nothing git would accept is left). `AURORA_GIT_EMAIL` is `agent-<agent id>@noreply.<public host>`, the
public host being `ssh.public_host` (default: the host of `server.external_url`), lower-case and without a
port, or `noreply.invalid` as the whole domain when it is empty or an IP address. Both are in the boot
hash, so a rename flags `restart_to_update`. At boot the supervisor writes them to
`/run/aurora/gitconfig` (`[user]` only, mode 0644; no file when either is absent), which the image's
`/etc/gitconfig` includes. As system-level configuration it is the lowest-priority identity: `git config
--global`, a repository's configuration, `git -c` and `GIT_AUTHOR_*` the agent sets all win. No
`GIT_CONFIG_*`, `GIT_AUTHOR_*` or `GIT_COMMITTER_*` variable is set for it. Bring-your-own agents get
nothing.

(FIX-014) An app contributes env and stub files only through an **`active`** connection the agent's
allow rules select: a `disabled` (or `reauth_required`) connection contributes nothing, and disabling or
re-enabling one flags `restart_to_update` like an app becoming unavailable. It stays in
`GET /agents/{agent}/effective` with its `status` and no tool decisions.

(phase 1, RFE-003) **`capabilities`** (array, absent = empty) lists what the
sandbox may do beyond ordinary traffic; phase 1 defines `browser`. Its source:
the **sandbox image declares** the capabilities it supports in the OCI label
`org.aurora.capabilities` (comma list; the default `aurora-sandbox` image
declares `browser` because it ships headless Chromium and its wrapper); the
runner reports them at registration as `RunnerCapabilities.image_capabilities`
(`16 §W5`; absent ⇒ none, fail closed); at `sandbox.start` the API sets
`capabilities = image_capabilities ∩ {browser unless the effective open-lane
posture is disabled for the agent's workspace}` and mints the boot credential
with the same set. The supervisor starts the open proxy `127.0.0.1:3129` **only
if `browser` is present**; the gateway independently refuses the open lane for a
credential without it (`06`). An image without the label never gets a tunnel.

(phase 2, P2-DBL-2, D-89) While the home sync carries database connections the supervisor also
listens on `127.0.0.1:3130`, a PostgreSQL relay that logs in to the gateway's database lane with the
boot credential (or the turn context credential) as the password. The container environment gains
only `PGSERVICEFILE` (set by the supervisor for the processes it starts); the boot credential stays
out of every file and environment the agent can read (`12 §Database relay and files`).

(phase 1, RFE-002) `gateway.proxy` is **always dialled with TLS**: the
forwarder verifies the gateway's proxy certificate against `ca_pem` and the name
`gateway.server_name` (default: the host part of `proxy`, which MUST be in the
certificate's SAN set, `06 §Proxy listener TLS`); `gateway.tls` is `true` and any
other value is refused at start. The only non-TLS proxy hop left is the
**client → loopback forwarder** leg on `127.0.0.1` *inside the sandbox's own
network namespace*, which carries no credentials (the URL has none; the
forwarder adds them) and never leaves the sandbox, so `HTTPS_PROXY` in the
container environment stays `http://127.0.0.1:3128` — that is the documented
exception to "`HTTPS_PROXY=https://…` everywhere", and it is not an
agent-reachable listener on any other interface.

## Lifecycle

Sandbox states: `unprovisioned → starting → running → stopping → stopped`, plus
`failed`. One row per agent, created with the agent (hosted only).

### Start

1. Due-work arm claims the row (`lifecycle_lease_until`, `owner_replica_id`),
 mints `boot_id`, the `aub_` boot token (`gateway_credentials`), the `aup_`
 bootstrap token (hash stored), resets per-boot fields
 (`channel_replica_id`, `listening_ports`, `home_applied_generation = 0`,
 `stop_*`, failure fields), computes the resource profile (agent override &gt;
 org override &gt; runner default, clamped to runner bounds) → `sandbox.start`. The runner
 default is `RunnerCapabilities.defaults` (`runner.sandbox_cpus × 1000`,
 `sandbox_memory_mib`, `sandbox_pids`, `home_gib`, sent at registration); a runner that
 sends none gets the `docs/15` values (1000 m / 2048 MiB / 512 pids / 10 GiB). There is no
 org override in the code yet.
2. Runner: `provision_home` (idempotent) → `start` (with hold callback) → reports
 `sandbox.status running|failed` with `container_ref`.
3. API on `running`: opens a `runtime_intervals` row, stamps `last_active_at`.
4. Supervisor dials, claims bootstrap → `channel_replica_id` set → supervisor
 sends `ready` (harness capabilities) → API emits the full home sync → turns
 dispatch once `home_applied_generation >= desired`.

### Warm on intent (phase 6, P6-WARM-2, D-608, C-1289, SEC-217)

A person typing to an agent starts its computer, so it is ready when the message is sent. The
dashboard calls `POST /v1/agents/{agent}/sandbox/warm` (session only, `can_use`, always 204).
Nothing is done when `hosted.warm_on_intent` is off, the agent is not hosted or is frozen, the
person is over `WARM_CALLS_PER_PERSON_MINUTE`, the computer is `failed` or has a failed start on
record (`start_failures > 0`), or **any** removal order of its files is pending, an idle one
included. A sent message still starts such a computer as before, and cancels an idle order.

Otherwise, under the sandbox row's lock:

- `stopped`, `unprovisioned`, `stopping`: `warm_wake_at = now()`, and the runners are told when
  the last stamp is older than `WARM_WAKE_WINDOW`.
- `starting`, `running`: the stamp is refreshed only when the boot is an unused warm-up, or the
  computer's idle stop is less than `WARM_GRACE` + `WARM_WAKE_WINDOW` away.

A warm-up is no engagement: no turn, no audit row, no message, and no computer for an agent that
has none. The work poll claims warm-ups after every real start, in the same transaction, and only
while the runner keeps one slot free after them; a warm-up never evicts. A warm start is claimed
only while the agent has fewer than `WARM_STARTS_PER_AGENT_HOUR` warm rows in `sandbox_starts`
claimed in the last hour, and not while a start somebody wants is held for room on that runner.
The boot it claims is marked `warm_boot`. Such a boot is **unused** until a turn is dispatched to
it (which clears `warm_boot` for good), while no turn waits, and while no terminal, SSH, Files or
preview session stamped it and no wake demand asked for it since its claim. A *Wake* on a warm-up
makes it an ordinary computer.

**Held for capacity.** A held warm-up stays `starting`; a message or a *Wake* adopts it. When it
ends because there was no room (the runner's `failed` with `at_capacity`, or the start bound reached
while the last phase is `waiting_capacity`, reported by the runner or decided by the readiness
sweep), the computer is `stopped`: no failure is counted or recorded and there is no backoff. A turn
waiting by then stays queued and the next poll makes a real start for it, within the turn's own
deadline. Any other failure of a warm-up is an ordinary failure.

**Giving way.** Each work poll evicts at most one computer, an unused warm-up first: one of the
polling replica's, `starting` ones included, when no computer of the runner is already stopping and
either a real start of the runner (whichever replica may claim it) waits with no free slot or the
held-awake ceiling exceeded, or a real start on the runner is held for room. A runner that gets the
stop of a boot whose start has not ended cancels the start (`§Stop`). An older runner finishes it
first; its late `running` is fenced, and a late `at_capacity` counts nothing. With such a runner a
message to an agent whose `starting` warm-up was evicted can miss its delivery deadline.

An unused warm-up that reaches `running` stamps `last_active_at` and clears the files' removal due
date and notices like any boot, so typing without sending postpones their removal.

### Start readiness deadline (FIX-025, D-158, C-580)

A failed or timed-out Kubernetes API call during a start is retried at the next poll; only the start
deadline or a terminal pod/claim state ends the attempt (FIX-094). A home claim in phase `Lost` is a
terminal claim state and maps to `home_volume_unbound`.

The whole path from step 1 to the `ready` of step 4 is bounded by
`hosted.sandbox_ready_timeout_secs` (60–1800, default 300, `15`): the runner's
capacity wait counts inside it. The API's readiness sweep (10 s interval,
`services/aurora-api/src/domains/hosted/readiness.rs`) fails the attempt at the
deadline with the code that names where it stopped (`10 §Failure semantics`):
`runner_unavailable`, `pod_refused`, `pod_failed`, `home_volume_unbound`,
`image_unavailable`, `supervisor_unreachable`, `supervisor_boot_failed`. Each
failure ends the queued turns with a human, sanitised reason, shows on the
Computer tab (`C-584`) and is recorded for Admin › Runners (C-586). Every
attempt stamps `start_attempt_at` / `start_phase` / `start_detail` /
`start_progress_at` as the runner reports progress; a new boot resets them.
Each attempt also appends to the **start log** (`start_log`, C-612): a bounded
ring of the boot's phase reports, its failure verdict and any retry note —
the live trail of a starting sandbox and the frozen record of a failed one,
rendered on the Computer tab.
Automatic retries stop after 3 failures (`start_failures`); a message sent
after the last failure retries once the backoff has passed.

(FIX-093) Every start attempt is bounded from its claim, whether or not a turn
is waiting (due schedules, preview and terminal demand claim starts too): the
sweep fails a `starting` sandbox whose lease expired with its runner no longer
live (`runner_unavailable`, `runner_id` cleared so another runner can claim the
next start) and one whose attempt is older than the deadline
(`sandbox_start_failed`). The sweep works from a snapshot and re-checks under
the locks: a sandbox that became ready is left alone and a turn is failed only
while still `queued`. A runner's late `failed` report for a boot the API already
gave up lands the sandbox in `failed` without a second count or a new code.
Member-facing failure text never contains an address; the runner endpoint is
shown in the admin start log only. (D-178, Q-R5-5) Members who can use the
agent see a start failure's class and a hint; pod/volume warning events, the
image reference and the start-attempt detail go to instance admins and the
agent's workspace owners.

**Retry after a failure** (FIX-029, D-160, C-610): `POST
/v1/agents/{agent}/sandbox/retry` (same authority as restart, `can_use`), only
from `failed` (409 `sandbox_not_failed` otherwise; 423 `frozen`; (FIX-049, D-164) a
live failure-backoff lease never refuses — an explicit retry overrides the
backoff, which stops only automatic storms). It clears the failure fields, **resets `start_failures`
to 0** — the bound stops failure storms, not recovery after an operator fix —
claims the ordinary lifecycle lease, notes the retry in the start log (audited
`agent.sandbox_retry`) and notifies due work: the next start is the ordinary
due-work start arm with a fresh `boot_id`, bounded by the same readiness
deadline; a failed retry is a start failure like any other (new failure row,
C-587). The dashboard offers **Retry now** in the chat error block and on the
Computer tab (`C-615`); after a retry in chat the failed message's text is
re-posted as a new message. An agent's past start failures are visible to its
users as class and hint (`GET /v1/agents/{agent}/start-failures`, C-613; the runner's wording and pod
events only for instance admins since FIX-196, D-424) and to admins with the
runner named (`GET /v1/admin/agents/{agent}/start-failures`, C-614) — both read
`sandbox_start_failures`, no new table.

**Slow home-volume provisioning** (FIX-049, D-164, C-626): the Kubernetes
runner's `home_volume_unbound` fail-fast treats a `FailedBinding` warning on a
Pending home claim as final, but a `ProvisioningFailed` warning (e.g. the
in-tree controller's "object has been modified" annotation race) only when no
Normal `Provisioning`/`ProvisioningSucceeded` event is as new as it **and** it is
older than `PVC_PROVISION_GRACE` (90 s); otherwise the start keeps waiting
(`provisioning` progress) inside the readiness deadline. **Restart** from `failed`
runs the same recovery as Retry now (audit `via: "restart"`); from `stopped`,
`unprovisioned` or `stopping` it answers 409 `restart_not_applicable`.

### Keep-awake (single definition)

A running sandbox is **kept awake** if any of:

- an active turn or `joining` follow-up exists;
- a **busy** process (recent output or CPU) on the current boot, or an **armed
watch** — both only while `now − last_engaged_at < BACKGROUND_CAP`;
- (phase 5, D-138; P4-SSH-2, D-239(h)) an **SSH session in use**: `ssh_active_until > now()` (stamped
  only while a channel of a lease-current session carries bytes, grace `SSH_AWAKE_GRACE` 120 s) and
  fewer than `SSH_AWAKE_CAP` (4 h) since the first SSH byte of this boot (`§SSH access`);
- (phase 4, P4-PRV-1, D-145) a **preview in use**: `preview_active_until > now()` and fewer than
  `PREVIEW_AWAKE_CAP` (4 h) since the first preview heartbeat of this boot (`§Port previews`);
- (phase 4, P4-TERM, D-161) a **terminal session in use**: `terminal_active_until > now()` and
  fewer than `TERMINAL_AWAKE_CAP` (4 h) since the first session byte of this boot
  (`§Web terminal`);
- (phase 5, P5-FILES-1, D-316) **files in use**: `files_active_until > now()` (stamped by the API at
  each Files request, grace `FILES_AWAKE_GRACE` 120 s) and fewer than `FILES_AWAKE_CAP` (4 h) since
  the first files stamp of this boot (`§Files`);
- (phase 6, P6-WARM-2, C-1289) **someone typing** (`warm`): a keystroke less than `WARM_GRACE` ago.
  An unused warm-up is held until `WARM_GRACE` after the later of that keystroke and its `running`
  report, at most `WARM_AWAKE_CAP` after that report. A computer in use is held no longer than
  `WARM_AWAKE_CAP` past its idle stop (`§Warm on intent`).

(phase 5 (D-138, moved from phase 4), RFE-011b) A **parked approval is not a keep-awake reason** (`07 §Park and resume`):
the agent was refused, its turn ends, and the pending decision lives in Postgres. The
sandbox idles out and parks like any other; the resume follow-up (`10 §Turns`) is ordinary
due work (start arm → new boot, harness session restored from `harness_session_ref`, home volume
intact, processes of the old boot `parked`/`lost`). A *held* approval still keeps the sandbox awake
through its active turn, as before. (P4-011B spec batch, D-264(a)) The resume turn gets no
priority, reservation or extra wake budget: it waits for capacity and fails exactly like any queued
turn (`10 §Failure semantics`). If it fails to start, the grant stays `ready` until its window ends
and a later turn of the conversation can still use it; the window is not extended. A frozen agent
gets no resume turn at all (`07 §Park and resume`).

(D-609) `last_engaged_at` is the engagement clock, distinct from `last_active_at` (stamped also by
every boot, when it reports `running`). A turn stamps it when it is **delivered** and when a delivered
turn **ends**, whatever its outcome, in the same transaction, for the boot the turn ran on only; it
never moves back. Turns of people, schedules, webhooks and delegated tasks stamp. **A turn a watch
started does not**: a watched process could otherwise hold its computer up without end, past
`BACKGROUND_CAP`, by waking its agent (the computer is awake anyway while the turn runs). Sessions
(terminal, SSH, Files, preview) and a warm-up never stamp. The same predicate feeds the stop arm,
eviction and the dashboard's "awake because…" badge.

Lock order: the computer row, then the conversation, then the turn. Whoever ends a delivered turn
takes the computer row first: the `turn.result` and `gate.result` reports, a restart, a freeze and a
deprovisioning wait for it while they hold no conversation; the work poll, which may hold
conversations, never waits and leaves the turn for a later poll when the row is taken.

### Stop (park)

- **Idle**: no keep-awake reason and `now − max(last_engaged_at, last_active_at) ≥ IDLE_STOP` →
`stop_reason = idle`. (D-609) `last_engaged_at` is the last turn's delivery or end (watch turns
excepted, `§Keep-awake`), so a long turn's idle time starts when it ends. (P5-REFINE-20 batch 5, D-416) The idle clock starts again at every boot's
`running`, so a computer woken for a session (a terminal open, an SSH channel or a preview: a wake
demand, never an engagement) has the whole `IDLE_STOP` for the session to connect and stamp its
keep-awake reason; before, an old engagement parked it at the first stop arm after `running`.
Eviction's "longest idle" reads the same clock. `computer.sleeps_in_secs` counts down from it.
(P6-WARM-2) An **unused warm-up** (`§Warm on intent`) gets no idle window: it stops as soon as its
`warm` reason ends, is evicted before any used computer, and `sleeps_in_secs` counts to its own stop.
*Sleep now*, a freeze and a removal of the files are not held back by typing, and a stop forgets
the earlier keystrokes.
- **Frozen** (phase 2, RFE-006): the agent is effectively frozen (`04 §Freeze`) →
`stop_reason = frozen`, regardless of keep-awake reasons; the home volume is kept
and a frozen agent is never started or reconciled away.
- **Cap**: the background cap expired → `cap`.
- **Evict**: a runner over its held-awake ceiling (`max(1, max_sandboxes − 1)`,
override `runner.held_awake_ceiling`) needs a slot for a start; the
longest-idle held sandbox is evicted → `evict`.
- **Restart** (user action): stop immediately, active turns failed
`agent_restarted`, no session refs persisted from the old boot; the next due
work starts a fresh boot.
- **Sleep now** (user action, P5-REFINE-4, C-1060): `POST …/sandbox/sleep` sets
`stop_requested_at` with `stop_reason = idle` when no `turn`, `process` or `watch`
holds the computer (409 `sandbox_busy` otherwise); open terminal, SSH, Files and
preview sessions end. A message that arrives afterwards wakes it through the start arm.
- **Idle removal of the files** (P6-LIM-8, D-593, C-1277, SEC-206): a computer that has
not started for `hosted.home_idle_retention_days` (default 30, `0` = never) has its home
removed and the agent kept (`§Homes`, *Removing a home*). Memories, skills, instructions,
conversations, schedules and accounts are in the database and are untouched; what is lost
is everything on the computer. Nothing exempts an agent from the idle clock (frozen agents
and agents with schedules, webhooks, watches or parked processes included), and the files
are removed only after a 7-day and a 1-day notice, or by an administrator's typed order. When a computer was last used and when its files go (one SQL clock, `repo::home_retention`) are shown on the agent's Computer tab, to organization owners and admins per agent, and to instance administrators as per-workspace totals without agent names (FIX-375, D-596, C-1278, SEC-207).
- **Delete**: agent deleted → reconcile destroys container and home.

Stop: claim → `stopping` → `sandbox.stop` → runner `stop` (supervisor gets
`shutdown` first, up to 10 s to flush) → report `stopped` → API closes the
runtime interval, revokes the boot token, marks processes `parked`, records
`stop_reason`. A parked sandbox is woken by the next due work. (P6-WARM-2) The stop of a boot
whose start has not ended, for whatever reason it was ordered, cancels that start: the runner drops
it, discards the boot's container, reports no `failed`, and the stop reports `stopped`.

### Failure

A container exiting outside a stop → `failed` with the substrate phase as reason
code; active turns are revived once or failed (`10`); processes `lost`. Restart
backoff for repeated start failures: 30 s, 2 min, 10 min (then only on new user
engagement).

## Port previews (phase 4, P4-PRV-1, D-144, D-145, SEC-80)

A **preview share** lets people of the workspace open a web app that the agent runs on a TCP port
inside its sandbox (a dev server, a report, a notebook) from their browser, at a stable
hostname, without any inbound path into the sandbox. This section owns the share model and
its lifecycle; the browser-facing service, authentication and byte streams are P4-PRV-2
(`16 §W17`, `04 §Preview access`, `15 §Port previews`).

**Off unless configured, at three levels.** A share exists and works only when (1) the
instance sets `previews.enabled` **and** a valid `previews.domain` (a wildcard DNS name and
TLS certificate are required, `15 §Port previews`); (2) the organization's owner or admin turned
**Port previews** on for the org (`organizations.settings.previews_enabled`, default `false`,
audited `org.previews.update`, security-critical); (3) a person created the share. With any of
the three missing the product behaves exactly as before: no tab, no routes beyond
`404 previews_disabled`, no allow-list in the sandbox (the supervisor refuses every stream, a
second line of defence), no relay needed. Existing configurations are unchanged.

**Share model** (`03 §Planned changes`, `preview_shares`).

- One share per `(agent, port)`. Only **hosted** agents (a BYO agent has no sandbox: 422
  `preview_not_supported`). Port `1024..65535` and not one of the supervisor's own
  loopback listeners (`3128`, `3129`, `3130`, the per-session proxy ports are ephemeral and refused
  because the supervisor knows them, `12`): 422 `preview_port_forbidden`. The port does not
  need to be listening when the share is created (a start command may bring it up).
- **Hostname**: `<label>.<previews.domain>`, `label = "p" + 24 base32 characters` (lowercase
  `a-z2-7`, 120 random bits from the OS CSPRNG, unique index). The label contains **no**
  agent, org, workspace or port information, is **stable for the life of the share**
  (survives park, wake, restart, pause, freeze) and is **never reused**: deleting a share and
  creating it again for the same port yields a new hostname (a bookmark, a cached redirect
  or a stale grant can never reach a later share). The hostname is an address, not a secret:
  access is always authenticated (below).
- **Visibility**: exactly one value exists in phase 4, **`private`**: a person who has a live
  dashboard session and for whom `can_use(workspace)` holds at the time of the request
  (the access law, `04`: members, org owners and admins). There is **no** `public`,
  `org`, link-with-token or per-person visibility, and no API key access (a preview is a browser
  surface; machine callers use the agent's own tools). The column is `CHECK (visibility IN
  ('private'))`; a later visibility is an additive migration and a new decision.
- **Who may create, change and delete a share**: `can_use` of the agent's workspace
  (`04 §Permission matrix`): it is the same authority as operating the agent (chat, schedules,
  restart) and exposes the app only to people who can already read the agent's transcripts.
  **Agent tools can never create, change or delete a share** (SEC-80): an agent cannot publish
  itself; it can only tell its people the port in chat. Limits: `PREVIEW_SHARES_PER_AGENT` (10),
  `PREVIEW_SHARES_PER_ORG` (200); 409 `preview_limit` beyond them; 409 `preview_exists` for a
  second share on the same port.
- **State**: `active` or `paused` (an owner or operator pauses a share without deleting it: the
  hostname is kept, access is refused with 403 `preview_paused`, no wake, no start command).
  The *displayed* status adds `waking`, `listening`, `not_listening`, `frozen`,
  derived from the sandbox and `ports.state` (not stored).
- **Start command** (optional, ≤ `PREVIEW_START_COMMAND_MAX` 1 024 chars, one line, plus an
  optional `cwd` relative to `/workspace`): the command the supervisor runs **on demand** to bring
  the app up when a preview request finds the port not listening (below). It runs through the
  process manager as the agent user with the container's ordinary environment (machine proxy, no
  platform credential, no `AURORA_*` variable): exactly the privilege the agent already has,
  never more. The command text is stored in the share row, shown to people who can use the
  workspace, **never** written to the audit log (only `start_command_set` and the first 12 hex
  characters of its SHA-256), and never given to the relay.

**Port discovery.** The supervisor reports `ports.state { ports: [int] }` (`16 §W5`) on its
10 s harvest tick (first scan at boot), scanning `/proc/net/tcp{,6}` for TCP LISTEN ports on
loopback-reachable addresses (loopback or wildcard bind), sent only on change, stored as
`sandboxes.listening_ports` (a churn column, reset at
every boot). The dashboard's
"Add share" dialog offers the currently listening ports (from `GET /v1/agents/{a}/sandbox`),
and a share's `listening` status is `port ∈ listening_ports` of the current boot. Discovery is
informational only: it never creates a share and the allow-list never contains a port merely
because it listens.

**Allow-list in the sandbox.** The supervisor learns which ports are shared only from the API,
through a new home-sync part `previews` (`16 §W5`, `12 §Previews`): `{ shares: [{ share_id,
port, start_command?, cwd? }] }`, containing the **active** shares of the agent (none while the
instance, the org or the agent is switched off or the agent is frozen). It is held in the
supervisor's memory (never read back from the home, which the agent can write). A share
change bumps the agent's `home_sync_generation` (like skills) so a running sandbox receives it
at once; a bump never wakes a parked sandbox. The runner independently enforces the same
binding from the API's answer when a stream opens (`16 §W17`): both ends must agree on
the port, so neither a compromised relay nor a compromised agent can reach another port.

**Wake and start on a preview request** (D-145). A request to a share of a **parked** sandbox
is a **wake demand**: the relay's resolve call (`05 §Relay plane`) sets
`sandboxes.preview_wake_at = now()` (rate limit `PREVIEW_WAKES_PER_SHARE_HOUR` 12 per share;
beyond it 429 `preview_wake_limited`, shown by the relay as a "try later" page), and the **start arm**
of the due-work engine (`05`) treats a demand younger than `PREVIEW_WAKE_WINDOW` (60 s) as due work
for a sandbox that is not effectively frozen, subject to the ordinary start backoff
(`§Failure`) and the runner's capacity. The boot is the normal boot (`§Start`); then:

1. when `home_applied_generation >= desired` (the `previews` part is applied) and the share has
   a start command and its port is not in `listening_ports`, the API enqueues the work item
   `preview.start { share_id }` (`16 §W5`), the runner forwards the frame `preview.start { port }`
   and the supervisor starts the share's command as a process named `preview:<port>`
   (kind `preview` in `process.state`, visible in the Computer tab, ends with the boot). It looks
   the command up in its own allow-list by port: the frame carries no command text;
2. the relay keeps the browser's request waiting until the port is listening, at most
   `PREVIEW_WAKE_WAIT` (45 s); otherwise it answers a `503` page that refreshes itself;
3. a start command that exits is relaunched by a later request, at most `PREVIEW_START_ATTEMPTS`
   (3) times per share per `PREVIEW_START_WINDOW` (10 min); the dashboard shows the last exit
   code and the tail of the process output for people who can use the workspace.

A share **without** a start command never starts anything: a request to a running sandbox
whose port is not listening waits up to `PREVIEW_LISTEN_WAIT` (5 s, the API's stream grant,
FIX-089) for the port to appear in the current boot's listening set, then answers 502 "nothing is
listening on this port"; a request to a parked sandbox still wakes it (the agent
may bring the app up by itself, e.g. from its shell history or a schedule) and waits the same
`PREVIEW_WAKE_WAIT`. A preview **never** creates a turn, a conversation event or a
`last_engaged_at` stamp.

**Keep-awake** (`§Keep-awake`). While people are really using a preview the sandbox must not
park under them: the relay's heartbeat (`05 §Relay plane`) refreshes
`sandboxes.preview_active_until = now() + PREVIEW_AWAKE_GRACE` (120 s) whenever at least one
stream is open or one completed in the last grace period, and the keep-awake predicate gains
the reason **`preview`** while `preview_active_until > now()` **and** `now() − preview_awake_since
< PREVIEW_AWAKE_CAP` (4 h; `preview_awake_since` is set when the first heartbeat of a boot
arrives and reset at the next boot), so an open WebSocket cannot hold a sandbox awake forever.
Past the cap the sandbox parks like any idle one (`stop_reason = cap`) and the next request wakes
it again. The dashboard's "awake because…" badge says "Preview in use".

**Lifecycle of a share** (the table is normative; "stays" means the row and hostname are kept):

| Event | Effect on shares | Effect on access and streams |
|-------|------------------|------------------------------|
| Sandbox idle-parks, cap, evict | stay | request wakes the sandbox (above); open streams were closed by the stop (`channel_lost`) |
| Agent restart, runner restart, W6 reconnect that lost state | stay | streams closed; the browser retries |
| Agent **frozen** (agent, workspace or org, RFE-006) | stay, inert | **no wake, no start, no stream**: 423 `frozen` page "paused by an administrator"; open streams closed within `PREVIEW_AUTH_CACHE` (15 s); allow-list emptied; unfreezing restores access, nothing is replayed |
| Share paused | stay | 403 `preview_paused`; streams closed within 15 s; allow-list loses the port |
| Share deleted | row deleted; hostname never reused | sessions of that share deleted; 404; streams closed within 15 s; allow-list loses the port at the next sync |
| Agent deleted (or workspace, org deleted) | cascade-deleted with the agent | as deleted; the sandbox is destroyed by reconcile |
| Org **Port previews** switched off, or `previews.enabled` removed | stay, inert | 404 `previews_disabled`; streams closed; allow-list emptied; switching on restores them |
| Member loses access, is suspended, removed, or signs out | stay | that person's preview sessions end (below, `04 §Preview access`) within 15 s |
| Harness changed, agent moved to another runner | stay | streams closed; the next request resolves the new placement |

**Runner stream listener** (P4-PRV-2, D-147). When `previews.enabled`, each runner replica opens a
third listener, `runner.stream_bind` (default `server.bind`) port **4108**, that serves only
`GET /v1/preview-stream` (`16 §W18`); startup warns when its address overlaps the one
of the sandbox-facing 4105 listener (the same rule as `runner.ops_bind`). It admits a connection only with a valid stream
grant, which the runner redeems at the API; it holds no secret and never accepts a
port or sandbox from the caller. It is reachable from the relay and nothing else: the sandboxes
namespace has no route to it (NetworkPolicy and the `listener_binds`-style guard, SEC-09/SEC-82).
The runner multiplexes the streams of a sandbox over that sandbox's supervisor channel
(`16 §W18`), keeps per-stream buffers of at most `PREVIEW_STREAM_WINDOW`, enforces
`PREVIEW_STREAMS_PER_SANDBOX`, closes every stream of a sandbox when its channel ends, the boot
changes, or the sandbox stops, and tells the API when a stream closes (accounting only). A runner
without `previews` support (older version) does not open the listener and registers without the
capability `previews`; the API places no preview on it (`unavailable`).

**Audit** (`04 §Audit`; security-critical, same transaction): `preview.share.create`,
`preview.share.update` (pause/resume, start command changed), `preview.share.delete`,
`org.previews.update`. Not audited per request (volume): access is visible as metrics and
`preview_shares.last_accessed_at`; a person's first access per preview session writes the
best-effort row `preview.session.create` (`04 §Preview access`).

## Web terminal (phase 4, P4-TERM, D-161, SEC-87)

An interactive shell into the sandbox from the dashboard (**Terminal** tab, `14`), rendered
with wterm and its Ghostty core and transported over the preview-stream machinery with a
**PTY target** instead of a TCP port (`16 §W19` on `16 §W18`'s listener, grant pattern and
credit flow control). Off unless the operator sets `terminal.enabled` (like previews, an
interactive path into sandboxes is a deliberate deployment choice); every surface answers
404 `terminal_disabled` while off. No relay and no previews domain: the browser upgrades a
same-origin WebSocket on the API (`GET /v1/agents/{agent}/terminal`, session cookie only,
`can_use` of the agent's workspace — the same authority as operating the agent; BYO agents
422 `terminal_not_supported`), and the API mints and redeems the single-use `auy_` grant at
the runner's existing :4108 listener (`kind: "terminal"`, C-617); the sandbox itself gains
**no** new network path.

- **Wake and keep-awake.** Opening a terminal on a parked sandbox is a wake demand (the
  preview start-arm path, `TERMINAL_WAKE_WINDOW` 60 s, `TERMINAL_WAKES_PER_AGENT_HOUR` 12,
  never for a frozen agent). While a session carries bytes (grace `TERMINAL_AWAKE_GRACE`
  120 s after the last byte) the sandbox is kept awake with the reason **`terminal`**, capped
  at `TERMINAL_AWAKE_CAP` (4 h per boot, refreshed from the first session byte); past the cap
  it parks like any idle sandbox and the next open wakes it. A terminal is never a turn, a
  conversation event or a `last_engaged_at` stamp. (P5-REFINE-4, C-1058, D-416) **An open
  terminal or SSH session counts, bytes or not:** the runner's stream listener stamps the
  keep-awake every half grace (60 s) for as long as the leg is open (a heartbeat tied to the leg's
  route, ended by every close), sharing one rate budget with the byte-triggered stamp; the cap is
  unchanged. A computer that restarts anyway gets a new `boot_id`, which the dashboard compares to
  print "The computer restarted; your running commands were stopped".
- **Supervisor side** (`12 §Terminal`): the runner's `pty.open` (only for an API-redeemed
  grant of the current boot) makes the supervisor spawn the image shell in a PTY as the agent
  user, cwd `/workspace`, container environment minus every `AURORA_*` variable and the boot
  document — the shell has exactly the privilege a `process_start` command already has, in a
  terminal. `pty.resize` applies `TIOCSWINSZ`; a W6 reconnect or a stop closes every PTY.
- **Lifecycle**: frozen agent → sessions closed within 10 s (the API re-checks access every `ACCESS_RECHECK`; a 15 s draft constant was never read and was removed, FIX-119) and no new
  open (423); restart/park → sessions closed (4503/`channel_lost`), the tab shows "Waking…"
  and reopens on ready; harness change or runner move → sessions closed; agent deleted →
  destroyed with the sandbox. Bytes are never logged, stored or request-log-rowed (byte
  totals in metrics only); the best-effort audit rows `agent.terminal.open` and
  `agent.terminal.close` record the open (agent, workspace) and the end (close code, duration),
  never content (`04 §Audit`).
- **Listener and capabilities**: the runner opens :4108 when previews **or** the terminal is
  enabled and registers the matching capabilities (`previews`, `terminal`, plus `stream_tls`
  when `runner.stream_tls` is on — the API derives the endpoint scheme it hands the relay
  from it, `16 §W18`); the NetworkPolicy
  admits :4108 from the relay pods **and** the api pods (only those), `15 §Port previews`.
  An older runner without the `kind` extension refuses terminal grants (the API answers 4502
  — the tab shows "the runner does not support terminals").

## Files (phase 5, P5-FILES-1, D-316, SEC-125, SEC-126)

People who can use the terminal can also browse, upload, download, rename, delete and edit the files
under the sandbox's `/workspace` from the dashboard (**Files** page of the Computer section, `14`),
without a shell. It is the terminal's privilege with another interface: the same availability
(`terminal.enabled` — the setting in force, defaulting from `terminal.available` and read live, so
switching it off closes Files at once; FIX-168 —, hosted, `can_use`, session only, no access while frozen; D-316(b)(d)) and the
same identity in the sandbox (the agent uid). Routes and errors: API_CONTRACTS C-898..C-903; wire:
`16 §W21`.

- **How.** The API is an SFTP client. For a person's first request it mints a single-use `auf_` grant
  and dials the runner's :4108 listener; the runner opens an `exec` in mode `sftp` on the sandbox's
  channel, and the supervisor starts the image's fixed `sftp-server` as the agent user with the
  terminal's scrubbed environment (`12 §SSH channels`). The API keeps that SFTP session for the
  person's next requests (60 s idle, 1 h lifetime). The sandbox gains no listener and no network path,
  and the platform adds no file-handling code inside it: paths, permissions and renames are OpenSSH's.
- **Scope.** Paths are confined to `/workspace` after symlink resolution, and `/workspace/.aurora`
  (platform-managed) is read-only (C-899). This keeps the page about the agent's work; it is not a
  security boundary, because the agent's own code already has every permission the operations use
  (SEC-125). Files the projection manages read-only (skills, `memory/index.md`, instruction files) stay
  read-only: their owner write bit is clear and the API refuses to replace them. A person who edits
  `memory/*.md` changes the agent's memory exactly as the terminal or the agent itself would; the
  memory harvest picks it up (`12 §Memory harvest`).
- **Wake and keep-awake.** A request on a parked sandbox is a wake demand on the terminal's path
  (`terminal_wake_at`, `TERMINAL_WAKE_WINDOW`, the shared per-agent wake budget) and answers 503
  `sandbox_waking` until it runs; the page retries. While a person uses the page the API stamps
  `files_active_until` (grace `FILES_AWAKE_GRACE` 120 s) and the sandbox is kept awake with the
  reason **`files`** ("awake because…" says "Files in use"), capped at `FILES_AWAKE_CAP` (4 h per
  boot). Files is never a turn, a conversation event or a `last_engaged_at` stamp, and the agent is not
  told about the changes (as with the terminal).
- **Lifecycle.** Freeze → new requests 423 and transfers in flight end within the 10 s re-check;
  park, restart, harness change, runner move → the SFTP session ends (`files_unavailable`) and the next
  request wakes or reopens; agent deleted → nothing remains. Contents are never logged or stored; the
  best-effort audit rows `agent.files.download`, `agent.files.write`, `agent.files.mkdir`,
  `agent.files.rename` and `agent.files.delete` record paths and sizes (`04 §Audit`).
- **Runner side.** The runner accepts `auf_` legs on :4108 where the terminal is enabled (it already
  opens the listener then), opens only an `sftp` exec for them, caps live files legs per sandbox at
  `FILE_SESSIONS_PER_SANDBOX` (4) and registers the `files` capability. An older runner refuses the
  unknown grant kind and the page says "This agent's runner does not support file access yet"; a custom
  image without `/usr/libexec/openssh/sftp-server` gets "This sandbox image has no SFTP server".

## SSH access (phase 5, P4-SSH-1, P4-SSH-2, D-239, SEC-92..SEC-96)

People with access to an agent can `ssh <handle>@<ssh host>` (or `<agent id>@…`; D-445, SEC-147: the
certificate names both, and the session always opens the agent in its key id) into its sandbox with an ordinary
OpenSSH client: an interactive shell, a remote command, `sftp` and `scp`. Off unless the operator
sets `ssh.enabled` (an internet-facing port is a deliberate deployment choice); requires
`terminal.enabled` (D-358: SSH runs on the terminal's exec path). Who may connect is the web terminal's rule (`04 §SSH access`).

**Flow.** (1) The person registers an ed25519 public key once (Account › SSH keys). (2) Before
connecting, `aurora ssh <agent>` (or the dashboard's "Connect with SSH" panel) asks the API for a
short-lived **user certificate** for that key and agent (`POST /v1/agents/{agent}/ssh-certificate`,
default 15 min). (3) The client connects to the terminator with the certificate; the terminator
checks it offline against the CA public keys, the client proves possession of the key, and only then
does the terminator open a **session** with the API (`/v1/terminator/sessions`), which re-verifies
everything and records `ssh_sessions`. (4) For each session channel (shell, exec, sftp) the
terminator asks the API for a single-use **channel grant** (`auz_`), dials the sandbox's runner
on its stream listener :4108 with it, and the runner bridges the bytes to the supervisor
(`16 §W20`, the W18/W19 machinery with an exec target). (5) Every 30 s the terminator heartbeats its
sessions; the API renews the 90 s lease and re-runs the access law; a revoked session is closed.

**Why the runner's :4108 path and not `podman exec`/`kubectl exec`** (D-239(e); the PROGRESS row and
`21` named substrate exec): exec would run in the container with the **container's environment**,
where the supervisor's boot material lives (`AURORA_*`), bypassing the scrub the terminal applies
(SEC-87, SEC-01/SEC-34); it would hand an internet-facing daemon cluster credentials (`pods/exec` on
the sandboxes namespace, or the podman socket) that open **every** sandbox, where a grant opens one
channel of one sandbox for 30 s; it would need a second backend per substrate and a second set of
PTY, limit and keep-awake rules, where :4108 already has them (FIX-059 CLOEXEC, FIX-091 pumps, W18
credits) and works the same for podman, Kubernetes and runners outside the cluster; and it would
make the terminator a peer of the runner on the sandbox side, where :4108 adds only one ingress
peer to the runner's existing listener and nothing to the sandboxes namespace.

- **Wake and keep-awake.** A session open on a parked sandbox is a wake demand (the terminal's path:
  `terminal_wake_at`, `TERMINAL_WAKE_WINDOW`, and the terminal's per-agent wake budget, shared);
  a channel opened while the sandbox wakes waits up to `SSH_WAKE_WAIT` (90 s) — the terminator writes
  one line `Waking the agent's sandbox…` to the channel's stderr — then fails with a notice
  (`wake_timeout`). The woken computer is not parked before the channel arrives: the idle clock
  starts again at its `running` (`§Stop`, P5-REFINE-20 batch 5). While a channel carries bytes the runner stamps `ssh_active_until`
  (`SSH_AWAKE_GRACE` 120 s after the last byte, `POST /v1/runner/terminal/keep-awake` with
  `kind: "ssh"`, at most one stamp per grace per sandbox) and the sandbox is kept awake with the
  reason **`ssh`**, capped at `SSH_AWAKE_CAP` (4 h per boot). An open channel's leg also stamps while it is quiet (the leg heartbeat, C-1058, every half grace), and a connected client's keepalives count as activity (FIX-199, D-434): the API's session heartbeat (every 30 s) stamps `ssh_active_until` whenever the session's last activity is within `SSH_AWAKE_GRACE`, only when the stamp has less than half a grace left, so the computer stays awake for a connected client up to `SSH_AWAKE_CAP`; a keepalive itself costs no API call. A client that disconnects stops the stamps and the computer parks like any idle sandbox: its channels close
  (`4503`, the terminator writes `The agent's sandbox stopped.` to stderr), and the session stays open
  until idle timeout or lifetime, so a new channel wakes it again. An SSH session is never a turn, a
  conversation event or a `last_engaged_at` stamp.
- **Lifecycle.** Frozen agent, lost access, deleted key, `ssh.enabled` off, disconnect by the person or
  an owner → revoked at the next heartbeat (≤ 30 s) and closed; restart/park/harness change/runner move
  → channels closed (4503), session kept; agent deleted → sessions closed (`agent_deleted`) and rows
  cascade. Idle `SSH_IDLE_TIMEOUT` (600 s without any traffic from the client: channel bytes, OpenSSH keepalives and any other client packet all count; D-434) and lifetime
  `SSH_MAX_LIFETIME` (4 h) are enforced by the terminator; the lease (90 s) bounds a crashed terminator:
  the stale-session sweep closes its rows (`lease_expired`). Every session closes **exactly once**
  (`03 §ssh_sessions` `state`) with one `agent.ssh.close` audit row.
- **Runner side.** The runner opens :4108 when previews, the terminal **or SSH** is enabled and registers
  the `ssh` capability when the API reports `ssh.enabled` at registration; it redeems `auz_` grants
  (`kind: "ssh"`), checks it holds the sandbox's channel for that boot, caps live SSH legs per sandbox at
  `SSH_CHANNELS_PER_SANDBOX` (8, beside 64 streams and 2 PTYs), and speaks `exec.*` frames to the
  supervisor (`12 §SSH channels`). An older runner refuses the unknown grant kind: the channel fails
  (`relay_error`) and nothing else is affected. The NetworkPolicy admits :4108 from the terminator pods
  (beside the relay and api pods), `15 §SSH access`.
- **CLI.** `aurora ssh <agent> [-- <ssh args>]` (P4-SSH-1): resolves the agent (id, or handle within the
  CLI's workspace), finds a registered key among `~/.ssh/id_ed25519.pub` or `--key <path>` (the
  private key never leaves the machine and is never read by the CLI), mints a certificate with the
  CLI's API key, writes it to `~/.config/aurora/ssh/<agent id>-cert.pub` (0600) and the
  `known_hosts` lines of `GET /v1/ssh` to `~/.config/aurora/ssh/known_hosts`, then execs
  `ssh -i <key> -o CertificateFile=<cert> -o UserKnownHostsFile=<that file> -o StrictHostKeyChecking=yes
  -o IdentitiesOnly=yes -p <port> <handle>@<host> <ssh args>` (the certificate's user name, C-1121); a certificate
  whose first principal is the agent id and with more than 60 s of validity left is reused. `aurora ssh cert <agent>` only mints and writes the files (for `sftp` and `scp`) and prints the options to use.

## Reconcile and orphan reaping

Every `RECONCILE_INTERVAL`, by the oldest live replica:

1. `GET /v1/runner/sandboxes` — the control plane's expected set for this runner
 (sandbox ids, current boot ids, desired state, `home_ref`).

**Adoption (D-522, SEC-179).** `aurora.installation` is the hash of the runner's
token, so after a token change (a rotation, D-211) the runner's own older homes and
containers would look like another installation's and never be removed. `runner_id`
survives the change. After both lists (the substrate's and step 1) have succeeded,
and before any filter on the installation label, the runner sets that label to the
current hash on an object only if **all** of these hold:

- it is `aurora.managed` and has an `aurora.installation` label that differs from
  the current one;
- its `aurora.sandbox` id is in this runner's expected set;
- for a **home**, its name equals that assignment's `home_ref`;
- for a **container** (Pod), its `aurora.runner` label is this runner's id.

The same pass then treats it as this installation's. Everything else with another
label stays untouched; `sandboxes/check` is not used for adoption. Secrets are
never relabelled (a boot Secret is removed with its Pod, which selects it by the
Pod's name). A failed relabel is logged and leaves that object untouched; the pass
goes on. `log_only` adopts too, because relabelling destroys nothing. An adopted
running container is counted as running from then on. While a replica still on the
old token is the reconciler it may set a label back; the next pass of a new-token
reconciler corrects it. **Podman** (and Docker) fix labels at creation, so nothing
is relabelled there: the runner warns once per process about each such home volume,
and the operator removes it by hand.

2. Destroy managed containers and Secrets of **this runner** whose sandbox the
 control plane no longer assigns to it, containers of stale boots, and Pods of
 this runner that are **still behind their scheduling gate** (`§Homes`) after the
 runner's start timeout, counted from the API server's creation time: a runner that
 stopped before opening the gate left them. They never run but take a
 `max_sandboxes` slot and a namespace quota Pod. A sandbox the executor is working
 on is skipped, and `ORPHAN_GRACE` and `log_only` apply as to every removal here.
3. **Installation sweep**: containers and Secrets bearing this installation's
 fingerprint but another (or no) runner label, whose sandbox id the control plane
 does not know for this runner (`known` of `POST /v1/runner/sandboxes/check`) and
 older than `ORPHAN_GRACE`, are destroyed. Any API error aborts the sweep with
 **zero destruction**. `runner.orphan_reap = log_only` logs instead.

**Homes** have their own rule, because a home holds the agent's files and a
sandbox can be assigned to no runner while its agent still exists (a lost runner
clears the assignment, `§Start readiness deadline`). A home is destroyed **only
when no sandbox row has its id anywhere**: its id is missing from `existing` of
`sandboxes/check` (rows go only with their agent). Neither the assignment, `known`
nor the runner label decides it. When the answer has **no `existing`** (an older
API), **no home is destroyed**. A home without a sandbox id label is never
destroyed. `ORPHAN_GRACE` and `log_only` apply as above. Reconcile **still never infers
a removal of a home whose agent exists**: idle retention and a person's deletion reach a
home only through the API's `home.delete` order (`§Homes`, *Removing a home*, SEC-206).
4. Report containers running without an expected boot (`stray`) so the API can
 fail/record them.

**A returning runner** whose sandbox moved to another runner meanwhile (`§Homes`)
finds it missing from its expected set (step 1, the API's answer that the sandbox is
no longer its own). Step 2 removes its own stale Pod and boot Secret. It never
restarts the sandbox, and it never adopts, changes or removes the home: homes go
only with their agent, and adoption needs the sandbox in the expected set. The new
holder adopts the claim's installation label as above.

Two installations sharing a daemon or cluster never touch each other's objects
(different fingerprints), **provided their databases are not copies of each other**.
Copies share sandbox ids, so also home names: a restored or cloned installation
(for example production restored into a staging install) needs **its own sandbox
namespace** (or daemon). Sharing one was already unsafe (the copy mounts the
original's home), and adoption would also let the copy delete it.

## Sandbox image

Built from `images/sandbox/Containerfile`, published as
`aurora-sandbox:<version>`:

- **Base layer** (rebuilt rarely, tagged by content hash): AlmaLinux 10 (phase 0–2 named the CERN registry image `gitlab-registry.cern.ch/linuxsupport/alma10-base`; **from phase 3 (RFE-019, D-63)** the specified base is the **public official AlmaLinux image**, `docker.io/library/almalinux:10`, pinned by digest in `images/sandbox/Containerfile` as `ARG SANDBOX_BASE_IMAGE=docker.io/library/almalinux:10@sha256:<digest recorded at release>`; a deployment that must use a private or mirrored base overrides the build argument `SANDBOX_BASE_IMAGE` — the package set and the image labels do not depend on which base is used; this deployment's override is the CERN `alma10-base` image, `15 §Deployment-specific settings example`), `git`, `git-lfs` (FIX-347: the distribution's package; its filters are on in the system git configuration, `/etc/gitconfig`, as `git lfs install --system` writes them, so a clone gets real files; they are `required`: with them on, a clone of an LFS repository whose LFS requests the gateway refuses fails at checkout instead of leaving pointer files, as does one whose download fails for another reason. Today that is every GitHub LFS repository under a read-only or custom grant, since the GitHub app has no LFS tools. `GIT_LFS_SKIP_SMUDGE=1 git clone …` restores the old result, a clone with pointer files; the build checks that the filter has exactly one value; anything set with `git config --global` or in a repository wins; it takes the sandbox's proxy and gateway CA from the same container variables as `git`, with no credential helper, stored token or setting of its own; the build checks `git lfs version` and the filter), `curl`, `jq`, `ripgrep`, `fd-find`, `less`,`openssh-client`, (phase 5, P4-SSH-2) `openssh-server` **for its `sftp-server` binary only** (`/usr/libexec/openssh/sftp-server`; `sshd` is never started: the supervisor is PID 1 and no unit runs, and no host key is generated), `python3` + `pip` + `venv` + `uv`, Ruby (FIX-298, D-516: `ruby`, `rubygems`, `rubygem-bundler`, and the `rubygem-bigdecimal`, `rubygem-json` and `rubygem-psych` that AlmaLinux packages apart; `ruby-devel` and `redhat-rpm-config`, whose compiler spec files Ruby's `rbconfig` names, so gems with C extensions build; the build checks that `ruby`, `gem` and `bundle` run), Node.js LTS + npm (**FIX-190:** with `nodejs-full-i18n`, the full ICU data; AlmaLinux's `nodejs` alone is a small-ICU build whose `Intl.Segmenter` segfaults on any input, which crashed the web terminal's `pi` at start; the build checks that segmenting works), `build-essential`, `chromium` (headless), `unzip`, `zip`, `procps`, `tini`-free. (phase 1, RFE-003) The image carries the label `org.aurora.capabilities=browser` (it ships the Chromium wrapper); a custom image without Chromium omits it and its sandboxes get no open-lane listener.

- **App layer**: `aurora-supervisor` binary, pinned harness runtimes (Claude Code
CLI at a pinned version installed under `/opt/aurora/harness/claude-code`;
(phase 4, P4-HAR, D-122) the pinned Codex CLI under `/opt/aurora/harness/codex`, installed
by default and omitted with the build argument `SANDBOX_HARNESSES="claude-code"`, which
shrinks the image by the size of the Codex binary; each runtime comes from a pinned,
checksum-verified release artifact, and the image label `org.aurora.harnesses` lists the
runtimes present, e.g. `claude-code,codex,fake`),
entrypoint `/usr/local/bin/aurora-supervisor run`, user `agent` (uid 1000),
`WORKDIR /workspace`.
- (FIX-138, D-246) **Terminal shells and defaults**: `bash` + `bash-completion` and `zsh` are in
  the OS layer (so every target, `sandbox-min` included, has both); `ripgrep`, `less`, `jq`,
  `fd-find` are in the base layer. `/etc/profile.d/aurora.sh` (bash login shells) and
  `/etc/zshenv` set the one `PATH` — `/workspace/.local/bin:/workspace/.local/share/gem/bin:/workspace/.pixi/bin:/opt/aurora/bin:/usr/local/bin:/usr/bin:/bin`,
  also the image's `ENV PATH`; `/etc/profile.d/aurora.sh` (login bash) and `/etc/zshrc` (zsh) carry
  the interactive defaults (aliases, `LS_COLORS`, prompt, history, zsh `compinit`) — system files,
  never the agent's home (`12 §Terminal`). (FIX-218, D-459) Both the web terminal and SSH `shell`
  start a login shell, so both get them; `aurora.sh` also reads a person's `~/.bashrc` when the
  home has no `~/.bash_profile`, `~/.bash_login` or `~/.profile`. (phase 5, P5-GUIDE-6/7, D-296, D-297, C-653) `/opt/aurora/bin` also holds
  `aurora-agent`, a two-line wrapper that does `exec /usr/local/bin/aurora-supervisor agent "$@"`
  (`24 §10a`); the supervisor treats its presence as the sandbox having the command
  (`agent_cli`). `/opt/aurora/bin` holds the `claude` and `codex` wrappers (FIX-138 item 1b,
  D-247; `images/sandbox/bin`, in the OS layer so every image has them): they refuse when the
  pinned binary is missing or the harness is not in the boot document's `enabled_harnesses`, source
  `/run/aurora/harness.env` (written by the supervisor, no secret) and keep their own state under
  `/workspace/.aurora/terminal/` (`12 §Terminal`, C-750).
- Durable user-space installs live in the home: `npm config prefix ~/.local`, `pip --user`, `uv tool`; `~/.local/bin` is on `PATH`. (FIX-298, D-516) `gem install` and `bundle install` (no configured path) write to the image's `GEM_HOME=/workspace/.local/share/gem`, and its `bin`, where the gems' executables go, is on `PATH` too. `GEM_PATH` is unset, so RubyGems still finds the system's default gems. (D-517) `pixi global install` puts a command-line tool from conda-forge into `PIXI_HOME`, whose `bin` is on `PATH` (below); a one-off `pixi exec` is cached and the cache is pruned at boot.
- (D-517, SEC-174) **pixi.** The base layer installs `pixi` at `/usr/local/bin/pixi`: the static musl build for `x86_64` or `aarch64`, picked by `uname -m`, with a SHA-256 per architecture (build arguments `PIXI_VERSION`, `PIXI_SHA256_X86_64`, `PIXI_SHA256_AARCH64`); the build checks the digest and `pixi --version`. conda-forge packages install into any folder, so an agent adds command-line tools as itself: `pixi exec --spec <package> -- <command>` runs one once, `pixi global install <package>` keeps it.
  - The image's system configuration `/etc/pixi/config.toml` (the agent cannot write it): `default-channels = ["conda-forge"]` (never Anaconda's `defaults`), `exclude-newer = "7d"`, `run-post-link-scripts = "false"` and `[cache] netfs-redirect = "never"` (a home on a network filesystem would otherwise move the caches to `/tmp`, which is small and in memory). `tls-root-certs` stays at its default; the sandbox's `SSL_CERT_FILE` (the gateway CA) takes precedence. **These are defaults, not controls:** the agent can override them with its own configuration or flags, and the gateway's egress policy is the control. What enforces conda-forge only is the **gateway path**: an allow-list entry `{ host = "conda.anaconda.org", path = "/conda-forge/**" }` (`15 §Governance example`) refuses the host's other channels under `credentialed_only`, while the image's channel list is only the default. The build reads the file back with `pixi config list` and fails when a line is missing or ignored (pixi exits 0 on a file it cannot parse).
  - **Mirror.** The optional build argument `SANDBOX_CONDA_MIRROR` (empty by default), a plain `https` URL without credentials (anything else, `http` included, fails the build), renders `[mirrors] "https://conda.anaconda.org/conda-forge" = ["<url>"]` (`15 §Deployment-specific settings example`).
  - **Index downloads.** pixi fetches the sharded index (`repodata_shards.msgpack.zst` and only the shards of the packages it solves) from `conda.anaconda.org` and from a mirror by default, and falls back to the full `repodata.json` where a mirror has no shards, so no sharding setting is configured. `conda.anaconda.org` is the only host a `pixi exec`, a `pixi global install` and a `pixi search` contact.
  - **Environment** (image `ENV`, the PTY and supervisor spawn defaults): `PIXI_HOME=/workspace/.pixi` (installed tools and the global manifest `manifests/pixi-global.toml`) and `PIXI_CACHE_DIR=/workspace/.cache/pixi` (package cache, index data and `pixi exec` environments); `/workspace/.pixi/bin` is on the one `PATH` after the gem `bin`. The cache is bounded at boot (`12 §Process model and startup`); installed tools are never pruned (their files are hard links into the cache, so deleting the cache leaves them working). Homes are resident volumes: nothing of pixi's reaches the database or the blob store.
- No root, no sudo, no package manager of the system usable by the agent.

Upgrades: running sandboxes keep their image until their next boot; the runner
config `runner.image` pins the version (follows the Aurora version by default).