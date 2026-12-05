# Install with Helm (Kubernetes)

This is the production install described in
[docs/15 §Production](../15-deployment-operations.md#production-helm-deployhelmaurora).
The chart is `deploy/helm/aurora/` (Chart `aurora` 0.1.0, appVersion 0.1.0, `kubeVersion >=1.30.0-0`).
It renders the `aurora.toml` structure into the ConfigMap `<fullname>-config`.

Names below use the release name `aurora`. The fullname is the release name when it
contains `aurora`, otherwise `<release>-aurora`
(`templates/_helpers.tpl`, `aurora.fullname`).

## Prerequisites

- Kubernetes 1.30 or later.
- A CNI that enforces NetworkPolicy. The chart renders default-deny policies in both
  namespaces, and they do nothing without an enforcing CNI.
- A default StorageClass that supports `ReadWriteOnce`. `allowVolumeExpansion` is recommended.
- An external PostgreSQL 16 database reachable from the cluster. The bundled
  `postgres.enabled` is for evaluation only (see [Database](#database)).
- An Ingress controller (values default to ingress-nginx) or a Gateway API implementation.
- A runtime class for sandboxes, such as gVisor or Kata (recommended by docs/15).
- Images: pullable by the nodes under the names the chart uses, `<image.registry>/aurora-<name>:<image.tag>`
  (tag defaults to the chart's appVersion). **The default registry `ghcr.io/alexiri` works only if the project's CI has published
  that tag and the packages were made public**; otherwise pulls fail with `unauthorized`. Read
  [Images: publish, pull, or build and load](#images-publish-pull-or-build-and-load) before your first install.
- The sandbox image must be pullable by the nodes under the name in `config.runner.image`.
  The chart derives it from `image.registry`/`image.tag` as `<registry>/aurora-sandbox:<tag>`
  (D-159) — the same tags the CI publishes for the services — and the runner applies that
  setting to every sandbox Pod and the API reports it as the sandbox's `image`; set it to
  your mirrored name (or `runner.sandboxImage` / `config.runner.image` for a different image).

The chart is checked with `helm lint`, `helm template` and an install on a local kind
cluster (see [Test on a local kind cluster](#test-on-a-local-kind-cluster)), which runs the
hosted scenarios and the sandbox isolation probes against the `kubernetes` runner backend.

## Images: publish, pull, or build and load

The chart needs seven images: `aurora-api`, `aurora-gateway`, `aurora-hookhost`, `aurora-runner`, `aurora-connector-host` (unless `connectorHost.enabled: false`) and `aurora-web`, plus `aurora-relay` only when `relay.enabled` (port previews, [previews.md](previews.md)), plus the sandbox image (named by `config.runner.image`, not by `image.registry`),
and `aurora-dev-idp` or `aurora-connector-*` only if you enable those. Pick **one** of three ways to get them.

**1. Pull the project's published images (the chart default).** The default is `image.registry: ghcr.io/alexiri` with the chart's appVersion as the tag. Those images exist **only after a CI publish** (CI publishes `master`, `sha-<short>`
and version tags once its lint, test and e2e jobs pass; see [docs/15 §Images](../15-deployment-operations.md#images)), and a package on `ghcr.io` is **private until its owner makes it public** in the package settings.
Check before you rely on it, from a machine that is not logged in to ghcr:

```bash
podman manifest inspect ghcr.io/alexiri/aurora-api:0.1.0   # an `unauthorized` error: not published, or still private
```

If the packages are private, either make them public or create a pull secret and set `image.pullSecrets` (`kubectl -n aurora create secret docker-registry regcred --docker-server=ghcr.io --docker-username=<user> --docker-password=<token with read:packages>`, then
`image: {pullSecrets: [{name: regcred}]}`). The sandbox image is pulled separately, by each sandbox Pod, with `runner.sandboxImagePullSecrets` (see [Configuration](#configuration)).

**2. Mirror to your own registry.** Copy the published images (`skopeo copy --all`) to a registry the cluster can reach and set `image.registry` and `image.tag`.

**3. Build and load them yourself.** Use this when nothing is published, or for a local cluster. The images come from the repository's Containerfiles (the commands use podman, as the project's scripts do):

```bash
REG=registry.example.org/aurora   # or localhost/aurora for kind; TAG=0.1.0
for t in api gateway hookhost runner connector-host relay; do   # drop relay unless relay.enabled
  podman build -f images/services/Containerfile --target "$t" -t "$REG/aurora-$t:$TAG" .
done
podman build -f images/services/web.Containerfile -t "$REG/aurora-web:$TAG" .
# the sandbox image: target `sandbox` (Claude Code harness), or `sandbox-min` (fake harness, for tests only)
podman build -f images/sandbox/Containerfile --target sandbox -t "$REG/aurora-sandbox:$TAG" .
```

**The development IdP image.** `devIdp.enabled: true` (an evaluation or kind install, the only OIDC provider those have) runs the `aurora-dev-idp` image, which the loop above does **not** build. Build it as `scripts/e2e/kind.sh` does, **before** `helm install`; without it the pod stays in `ErrImageNeverPull` (or `ImagePullBackOff`) and `helm install --wait` fails after its full timeout:

```bash
podman build -f deploy/dev/dev-idp.Containerfile -t "$REG/aurora-dev-idp:$TAG" .
```

**Connector images, only if you enable them.** `connector-host` is in the loop above (the managed connector host, `connectorHost.enabled`). A self-hosted Mattermost connector uses the `connector-mattermost` target, and the test double used by the e2e suites uses `connector-fake`:

```bash
for t in connector-mattermost connector-fake; do
  podman build -f images/services/Containerfile --target "$t" -t "$REG/aurora-$t:$TAG" .
done
```

The sandbox base defaults to the public official AlmaLinux 10 image pinned by digest. A private or mirrored base is a build-time override: add `--build-arg SANDBOX_BASE_IMAGE=<registry>/<image>:<tag>` (or set `SANDBOX_BASE_IMAGE` for `scripts/images/build-sandbox-min.sh`; `images/sandbox/Containerfile`).
The builds need several GB of free disk and a long first compile. An API image built this way carries **no signed built-in packages**: without the project signing key the API refuses them
([apps-and-catalogue.md](apps-and-catalogue.md#the-built-in-catalogue)); upload the packages you need as ordinary plugins.

*Real cluster with a private registry.* Push the images and point the chart at them:

```bash
for i in api gateway hookhost runner web sandbox; do podman push "$REG/aurora-$i:$TAG"; done
```

```yaml
image:
  registry: registry.example.org/aurora
  tag: "0.1.0"
  pullSecrets: [{name: regcred}]           # a docker-registry Secret in the release namespace
# config.runner.image is derived: registry.example.org/aurora/aurora-sandbox:0.1.0 (D-159).
# Set config.runner.image (or runner.sandboxImage) only for a different sandbox image.
runner:
  sandboxImagePullSecrets: [sandbox-registry]   # a docker-registry Secret in the sandboxes namespace
```

*kind (no registry).* Load the images into the cluster's nodes and tell the chart not to pull. `scripts/e2e/kind.sh` and `deploy/dev/kind-dev.sh` do exactly this; their load step is:

```bash
export KIND_EXPERIMENTAL_PROVIDER=podman        # kind with the rootless podman provider
for i in aurora-api aurora-gateway aurora-hookhost aurora-runner aurora-connector-host aurora-web aurora-sandbox aurora-relay aurora-dev-idp; do   # drop aurora-relay unless relay.enabled; drop aurora-dev-idp if devIdp.enabled is false; add aurora-connector-mattermost / aurora-connector-fake if you built them
  podman save -o "/tmp/$i.tar" "$REG/$i:$TAG" && kind load image-archive "/tmp/$i.tar" --name <cluster> && rm -f "/tmp/$i.tar"
done
```

```yaml
image: {registry: localhost/aurora, tag: local, pullPolicy: Never}
# with an empty registry the derived sandbox image keeps the bare name: aurora-sandbox:local
```

`image.registry: ""` means bare image names (`aurora-api:<tag>`), which is only right when the nodes already hold images under exactly those names.
For a ready-made path use the scripts instead of typing this: `bash scripts/e2e/kind.sh --release-images` builds the release images, loads them and runs the tests ([below](#test-on-a-local-kind-cluster)),
and [install-kind-dev.md](install-kind-dev.md) keeps a persistent cluster with fast rebuilds. The commands above are modelled on those scripts. AUDIT-003 ran the builds of `api`, `gateway`, `hookhost`, `runner`, `web`, the sandbox and the development IdP exactly as written here on a kind cluster (every build exit 0, then `helm install --wait`, upgrade and uninstall; `docs/audit/phase3-exit.md` Step 10). The `connector-*` targets and the `podman push` loop were not run from this page.

## Namespaces

- **Release namespace** (for example `aurora`): core services, hooks, ConfigMap, Secrets, NetworkPolicies.
- **Sandboxes namespace**: `sandboxes.namespace`, default `aurora-sandboxes`. Created when
  `sandboxes.create: true`. It has a ResourceQuota `sandboxes`, a LimitRange `sandboxes`,
  Pod Security Admission labels `restricted` (enforce and audit), and a runner Role
  and RoleBinding.
- **Sandbox seccomp profile** (D-394, SEC-137): sandbox pods use the `Localhost` profile
  `aurora/sandbox-seccomp.json`. With `sandboxes.seccomp.install: true` (default) the chart creates the
  namespace `sandboxes.seccomp.namespace` (Pod Security `privileged`, because the DaemonSet writes a
  hostPath) and a DaemonSet that copies the profile into `sandboxes.seccomp.hostDir` (default
  `/var/lib/kubelet/seccomp`, the kubelet's `--root-dir` plus `/seccomp`) on the nodes that
  `runner.k8s.nodeSelector` selects. A node without the file cannot start a sandbox pod (pods stay in
  `CreateContainerConfigError`). Set `install: false` to provide the file yourself (for example with the
  Security Profiles Operator): it must exist at `<hostDir>/aurora/sandbox-seccomp.json` on every sandbox node.

## Secrets

The chart uses one Secret for all generated keys. Choose one of two options.

**Option A: let the chart generate them.** Leave `secrets.existingSecret` empty.
The `<fullname>-secrets` pre-install job (`secrets`, weight -10; it needs `sh`, `kubectl`,
`base64`, `head`, `od` and `tr` in the hook image, not `openssl`) creates
`secrets.generatedName` (default `<fullname>-secrets`) and writes only the missing keys.
It never overwrites a value. The generated keys are:
`AURORA_ENCRYPTION_KEYS`, `AURORA_ENCRYPTION_ACTIVE_KEY`, `AURORA_SIGNING_KEY`,
`AURORA_INTERNAL_SECRET`, `AURORA_RUNNER_SESSION_KEY`, `AURORA_RUNNER_TOKEN`,
`AURORA_CONNECTOR_TOKEN`, `AURORA_CONNECTOR_HOST_TOKEN`. With `postgres.enabled: true` it also writes
`POSTGRES_PASSWORD` and `AURORA_DATABASE_URL`. The job runs on `helm install` and on every
`helm upgrade` (it only adds keys that are missing, so an upgrade from a release without a
connector host creates `AURORA_CONNECTOR_HOST_TOKEN`).

**Option B: bring your own.** Set `secrets.existingSecret` to a Secret you created.
The generator hook is then not rendered. The Secret must contain every key the
workloads read:

| Key | Read by |
|-----|---------|
| `AURORA_ENCRYPTION_KEYS`, `AURORA_ENCRYPTION_ACTIVE_KEY` | api, gateway, migrate |
| `AURORA_SIGNING_KEY` | api, migrate |
| `AURORA_INTERNAL_SECRET` | api, gateway, hookhost, migrate |
| `AURORA_RUNNER_SESSION_KEY` | api, runner, migrate |
| `AURORA_RUNNER_TOKEN` | runner, and the API bootstrap (`api.bootstrap.runnerToken`, default true) |
| `AURORA_CONNECTOR_HOST_TOKEN` (`auh_…`) | connector host, and the API bootstrap (`api.bootstrap.connectorHostToken`, default true); only with `connectorHost.enabled` |

`AURORA_CONNECTOR_TOKEN` is generated into the shared Secret, but no chart workload reads it.
Each self-hosted connector takes its token from its own `tokenSecret` (see [Connectors](#connectors-optional)).
The managed connectors run by the connector host have no token of their own: the host's single
`auh_` token covers them (see [Connector host](#connector-host)).

Generate values by the same rules `setup.sh` uses (`docs/15 §Configuration`): keys are
`k1:<base64 32 bytes>`, the signing and internal secrets are base64, and the runner
token is `aur_…`. Generated secrets are unrecoverable without the keyring. See [backups.md](backups.md).

## Database

External PostgreSQL is expected in production.

- Create the Secret named `database.existingSecret`, or `<fullname>-database` when empty,
  with key `AURORA_DATABASE_URL` (`postgres://user:pass@host:5432/aurora`). The chart does
  not create it when `postgres.enabled` is false.
- `database.maxConnections.api` (default 20) and `database.maxConnections.gateway` (default 10)
  become `database.max_connections` for each service.
- `database.cidrs` and `database.port` (default 5432) set the egress rule to the database in the NetworkPolicies.
- No code reads `AURORA_GATEWAY_DATABASE_URL`. The gateway reads `AURORA_DATABASE_URL`: from
  `database.gatewayExistingSecret` (the least-privilege pair below, **required with an external
  database**), or, with the bundled evaluation Postgres, from the chart-generated Secret's
  `AURORA_GATEWAY_DATABASE_URL` key, which the chart maps into the pod's `AURORA_DATABASE_URL`.

### Least-privilege gateway role (required with an external database)

The gateway is the most exposed service, so it must not log in as the API's full-privilege user.
`database.gatewayRole` and `database.gatewayExistingSecret` go together: set both or neither
(`helm install` fails with a message if only one is set). **With an external database `helm` refuses to
render without the pair**, naming the two ways out: the pair, or `database.allowSharedLogin: true`, the
explicit and not recommended choice that the gateway shares the main database login. The two are mutually
exclusive. `aurora-api migrate` only *grants* the role; it never
creates it (creating a login role needs `CREATEROLE` and a password, which the API user should not
hold). The DBA does this, in order, before `helm install`:

1. Create the role with a password (as a Postgres superuser or a `CREATEROLE` user), in the same cluster
   as the Aurora database:

   ```sql
   CREATE ROLE aurora_gateway LOGIN PASSWORD '<strong password>';
   ```

   Give it no other attributes. Do not grant it superuser, `CREATEROLE`, `CREATEDB` or any privilege on
   the Aurora tables: `migrate` grants exactly the privileges in `docs/03 §Gateway database role grants`.
2. Create the gateway Secret (same namespace as the release), with the same host and database as the
   main URL but the gateway role's login:

   ```bash
   kubectl -n aurora create secret generic aurora-gateway-database \
     --from-literal=AURORA_DATABASE_URL='postgres://aurora_gateway:<password>@db.example.org:5432/aurora'
   ```
3. Set both values (see the example values below): `database.gatewayRole: aurora_gateway` and
   `database.gatewayExistingSecret: aurora-gateway-database`.
4. `helm install`. The `migrate` hook runs `aurora-api migrate`, which applies the grants. If the role
   is missing it stops with `gateway role "aurora_gateway" does not exist: create it (CREATE ROLE
   aurora_gateway LOGIN PASSWORD '…') or unset database.gateway_role`.

The bundled evaluation Postgres (`postgres.enabled`) and the dev profile create the role **for you**: with
neither the pair nor `allowSharedLogin` set, a `<release>-gateway-role` hook Job (before `migrate`, on
install and on every upgrade) creates the login role `aurora_gateway` (no other attributes) with a
password the chart generates into its own Secret (`POSTGRES_GATEWAY_PASSWORD`; the gateway's URL is
`AURORA_GATEWAY_DATABASE_URL`), `migrate` grants it, and the gateway connects as it. If you supply your own
`secrets.existingSecret`, add those two keys to it. To use your own role on the evaluation database instead,
set the pair (an init script via `postgres.initScriptsConfigMap` can create the role on an empty data
directory; `scripts/e2e/kind.sh` does this); to opt out of the least-privilege login there, set
`database.allowSharedLogin: true`.

`postgres.enabled: true` renders a single-instance Postgres for evaluation. Its StatefulSet,
Service and PVC are pre-install hook resources, so `helm uninstall` leaves them and the data
stays on the PVC (FUP-M7). This is deliberate (D-100): the database must exist before the `migrate`
pre-install hook runs, which only a hook can guarantee, and Helm does not manage or delete hook
resources. Rendering them as normal chart resources would not be safe for upgrades: a release that
already has them as hooks would fail `helm upgrade` with "exists and cannot be imported into the current
release", and the chart cannot adopt them. Evaluation installs therefore keep the hook form, and the
chart documents the leftovers (`NOTES.txt` prints the cleanup commands).

What stays behind after `helm uninstall`: the StatefulSet `<fullname>-postgres`, the Service
`<fullname>-postgres` and the PVC `data-<fullname>-postgres-0` (all your evaluation data). `helm upgrade`
never touches them (they exist only at install time), so changing `postgres.image` or `postgres.storage`
on an existing release has no effect. Delete and reinstall, or edit the StatefulSet yourself. Remove
everything by hand:

```bash
# Release "aurora" (fullname "aurora"); otherwise the names start with <fullname>-postgres
kubectl -n aurora delete statefulset,service aurora-postgres
kubectl -n aurora delete pvc data-aurora-postgres-0
```

The namespace also keeps three more objects, because the chart creates them in hooks (or, for the
CA, once and never overwrites it) and Helm does not delete hook resources
(FIX-148, AUDIT-004 F-5). With `postgres.enabled` the first two include the evaluation database's
login, so they matter as much as the PVC:

| Object | What it holds | Keep for a reinstall in the same namespace | Delete for a clean removal |
| --- | --- | --- | --- |
| Secret `<fullname>-secrets` | The generated database passwords (`AURORA_DATABASE_URL`, the gateway's least-privilege URL), the relay token and the other generated secrets | **Keep it with the old PVC**: the database still has those passwords, so a fresh set would not match the data | Delete it together with the PVC |
| Secret `<fullname>-gateway-ca` | The gateway CA certificate **and its private key** (the key signs the certificates the sandboxes trust) | Keep it so existing sandboxes keep trusting the gateway | **Delete it** when you are done: whoever reads it can impersonate the gateway to a sandbox |
| ConfigMap `<fullname>-config` | The configuration rendered for the hooks (hook resources; it holds no secret) | Not needed, a reinstall recreates it | Delete it |

```bash
# Clean removal (this is irreversible: the database passwords and the CA key are gone)
kubectl -n aurora delete secret aurora-secrets aurora-gateway-ca
kubectl -n aurora delete configmap aurora-config
```

A Secret you supplied (`secrets.existingSecret`, `gateway.ca.existingSecret`) is yours and is
never touched by the chart.

Use an external PostgreSQL for anything that keeps its data.

## Gateway CA

The `<fullname>-gateway-ca` pre-install job (`gateway-ca`, weight -9) runs
`aurora-gateway generate-ca --out /ca` and stores `ca.pem` and `ca.key` as the Secret
`<fullname>-gateway-ca`. If the Secret exists, it does nothing ("CA secret exists; not
overwriting"). To use your own CA, create a Secret with keys `ca.pem` and `ca.key` and
set `gateway.ca.existingSecret`. The gateway mounts the whole Secret at `gateway.ca_dir`.
The API mounts only `ca.pem` there, because it embeds the certificate in the boot documents
it hands to sandboxes. It never receives `ca.key`.

## Configuration

`config.*` in `values.yaml` is rendered into `aurora.toml`. A reference of
**every** chart value — including this block, the per-service keys and the
feature flags — lives in [`docs/23-helm-values.md`](../23-helm-values.md); the
keys of `aurora.toml` itself are in
[docs/15 §Configuration reference](../15-deployment-operations.md#configuration-reference-keys-and-defaults).
The chart sets these keys
itself, so do not override them:

- `server.external_url` from `externalUrl`;
- `runner.backend = "kubernetes"`, `runner.api_url`, and `runner.k8s.namespace`,
  `core_namespace`, `gateway_service`, `runner_service`, plus `storage_class` and
  `runtime_class` when `runner.k8s.storageClass` and `runner.k8s.runtimeClass` are set;
- `database.max_connections`, `database.gateway_role`;
- `gateway.ca_dir = "/var/lib/aurora/ca"`.

Chart defaults that you may set in `config`: `server.bind`, `server.trusted_proxies`
(default private ranges, the edge or ingress pod CIDRs), `gateway.internal_bind` and
`runner.ops_bind` (both `0.0.0.0`, acceptable only because the NetworkPolicies block
sandbox ingress to 4103 and 4106), `hosted.enabled`, `telemetry.log_level`.

### Diagnosing a request the upstream rejects: the gateway wire log

When an upstream answers an Aurora-proxied request differently from the same request sent directly,
turn on the gateway's wire log: set `config.telemetry.log_level` to `"info,aurora_gateway::wire=debug"`
and roll the gateway pods (or set `RUST_LOG` on them, which overrides). Each forwarded request then
logs three lines (`received`, `forwarded`, `response`, with the request's `request_id`) showing the HTTP
version, authority, path, query parameter names with value lengths, header names, how the body is framed
(`is_end_stream`, `size_hint`, `Content-Length`, `Transfer-Encoding`), what Aurora injected (marked
`<injected>`), the status, the protocol negotiated with the upstream and whether Aurora replaced the
answer. It never logs a credential or any value (only a fixed list of framing headers such as
`content-length` and `user-agent` carries its value), so it is safe to leave on while you look; turn it
off again afterwards, as it adds three lines per request. Compare the `forwarded` line with a plain
`curl -v` of the same request.

### Sandbox size

Each hosted sandbox gets `config.runner.sandbox_cpus` (default 1) CPUs, `sandbox_memory_mib` (2048), `sandbox_pids` (512) and `home_gib` (10) unless an agent overrides them; requests equal limits, and the sandbox namespace quota still applies. Size them to your nodes: a sandbox that does not fit stays `Unschedulable`, and the runner logs the scheduler's reason when its capacity wait expires.

### Gateway proxy addresses

Two addresses reach the gateway proxy listener (port 4102), for two audiences:

| Key | Audience | Default | Set it when |
| --- | --- | --- | --- |
| `gateway.advertised_proxy_url` | BYO agents, outside the cluster (`container_config.proxy_url`) | `https://<host of externalUrl>:4102` | the proxy is published under another name than the web host (a layer-4 load balancer or NodePort hostname). Add that name to `gateway.proxy.tls.externalHost` or `names` |
| `gateway.sandbox_proxy_url` | hosted sandboxes, inside the cluster (the boot document) | `https://aurora-gateway:4102` (the chart runs the Kubernetes backend) | almost never: sandboxes have no DNS, the runner aliases `aurora-gateway` to the proxy Service, and the chart puts that name in the proxy certificate. Override only for a different in-cluster name, and make sure the name is on the certificate (`gateway.proxy.tls.names`; the gateway also adds its host itself) |

Do not point `advertised_proxy_url` at an in-cluster name to make sandboxes work: BYO agents could not
resolve it. Sandboxes always verify the proxy certificate against the host of the sandbox address.

Add `auth`, `llm`, `governance`, `secrets`, `email` and the other sections the same way.
The values file says so, and [llm-endpoints.md](llm-endpoints.md) shows an example.
`plugins.dir` is set from the top-level `plugins.dir` value (default `/var/lib/aurora/plugins`),
so do not set it in `config`. `runner.k8s.nodeSelector` and `runner.k8s.tolerations` are
rendered into `[runner.k8s]` as `node_selector` and `tolerations`.

For a sandbox image in a private registry, set `runner.sandboxImagePullSecrets` (a list of
Secret names), rendered as `[runner.k8s] image_pull_secrets`. The chart does not create the
Secrets and does not reuse the service `imagePullSecrets`: create them in the sandboxes
namespace (`sandboxes.namespace`), for example
`kubectl -n aurora-sandboxes create secret docker-registry sandbox-registry --docker-server=registry.example.org --docker-username=<user> --docker-password=<token>`
(see [runners.md](runners.md#kubernetes-backend)).

The sandbox image name itself comes from `config.runner.image`, which the chart derives from
`image.registry`/`image.tag` (`<registry>/aurora-sandbox:<tag>`, D-159); override with
`runner.sandboxImage` (or the legacy `config.runner.image`) only when your sandbox image is
not the one published under the service tags.

### Sandbox image prepull

By default (`runner.prepull.enabled`) the chart keeps the sandbox image on every node a sandbox can
run on, with a DaemonSet `<release>-sandbox-prepull` in the sandboxes namespace whose Pods only
sleep, so no sandbox start waits for the image pull. Size `sandboxes.quota` for it: at least
`max sandboxes + number of sandbox nodes` pods, plus 10m CPU and 16 MiB per node. `helm install
--wait` and `helm upgrade --wait` also wait for these Pods, that is for the image to be pulled on
the nodes (all but `runner.prepull.maxUnavailable` of them on an upgrade): raise `--timeout` if a
pull takes minutes. Turn it off with `runner.prepull.enabled: false`, for example on clusters with
an image cache or a pre-baked node image. Details:
[runners.md](runners.md#sandbox-image-prepull).

### Plugin packages

The API scans `plugins.dir` at startup and every 60 s (see [plugins-and-connectors.md](plugins-and-connectors.md#plugins)).
`plugins.source` chooses where the packages come from, for the API pods only:

| `plugins.source` | Set | What the chart does |
|------------------|-----|---------------------|
| `none` (default) | nothing | No package volume. Upload packages with the admin API instead. |
| `configMap` | `plugins.configMapName` | Mounts the ConfigMap in an init container (`seed-plugins`), which copies each `*.aurora-plugin` key into an emptyDir at `plugins.dir`. The copy is needed because the scan skips symlinks, and ConfigMap files are symlinks. Packages must fit the 1 MiB ConfigMap limit (use `binaryData`). Restart the api pods after you change the ConfigMap. |
| `pvc` | `plugins.pvcName` | Mounts an existing PersistentVolumeClaim read-only at `plugins.dir`. Each api replica scans it, so use a ReadWriteMany claim when `api.replicas` is greater than 1. |

```yaml
plugins:
  source: configMap
  configMapName: aurora-plugins   # kubectl -n aurora create configmap aurora-plugins --from-file=my-app-1.0.0.aurora-plugin
```

Packages still need approval in the admin API before they take effect.

### Web Push (optional)

Approval notifications on a person's phone or laptop while Aurora is closed are off by default. Set `push.enabled: true` and `push.networkPolicy.egressTo` (required while on) to let the API reach the browser vendors' push services; the VAPID key is generated and sealed by the instance unless you supply one with `push.vapid.existingSecret`. Requirements, keys, rotation, troubleshooting and the **manual release check** (Chrome, Firefox, Android Chrome, iOS Home Screen app) are in [web-push.md](web-push.md); the values are in `docs/23` (*Web Push*).

## Workloads

| Component | Values | Default | Notes |
|-----------|--------|---------|-------|
| api | `api.replicas`, `api.resources`, `api.nodeSelector`, `api.tolerations`, `api.extraEnv` | 2 | Ports 4101 (public) and 4111 (internal). `extraEnv` supports `valueFrom` (for example OIDC client secrets). The pre-install/pre-upgrade migrate Job gets the same `api.extraEnv`, because `aurora-api migrate` runs the same configuration check (a missing `*_env` secret would fail it). The referenced Secrets must exist before `helm install`. |
| gateway | `gateway.replicas`, `gateway.ca.existingSecret`, `gateway.proxy.service.type`, `gateway.proxy.service.loadBalancerSourceRanges`, `gateway.proxy.service.annotations`, `gateway.proxy.tls.externalHost`, `gateway.proxy.tls.names`, `gateway.proxy.tls.existingSecret` | 2 | Ports 4103 (internal) and 4102 (proxy, Service `<fullname>-gateway-proxy`). `ClusterIP` by default. `LoadBalancer` exposes 4102 to external BYO agents and bypasses the edge; it must be layer 4 (the proxy listener is TLS-only, never terminate TLS in front of it). The proxy certificate is issued by the gateway CA for the Service names plus `tls.externalHost` and `tls.names`; `tls.existingSecret` (a `kubernetes.io/tls` Secret) replaces it with an operator certificate that must cover every name clients use. |
| hookhost | `hookhost.replicas` | 2 | Port 4104. |
| web | `web.replicas` | 2 | Port 4100. |
| runner | `runner.enabled`, `runner.replicas` (default 1), `runner.k8s.*` | enabled | Port 4105 is reachable only from the sandboxes namespace. See [runners.md](runners.md#kubernetes-backend). |
| connector host | `connectorHost.enabled`, `connectorHost.replicas`, `connectorHost.resources`, `connectorHost.testTypes`, `connectorHost.nodeSelector`, `connectorHost.tolerations`, `connectorHost.extraEnv` | enabled, 1 | Ports 4110 (platform callbacks, Service `<fullname>-connector-host`, routed by the edge) and 4192 (health and metrics, no Service). See [Connector host](#connector-host). |
| relay | `relay.enabled`, `relay.domain`, `relay.replicas`, `relay.resources`, `relay.request_body_max_bytes`, `relay.max_streams`, `relay.max_streams_per_user` | disabled | Rendered only with `relay.enabled` (port previews). Ports 4112 (edge-routed wildcard host `*.<relay.domain>`) and 4193 (health and metrics, headless Service). Needs wildcard DNS and TLS and the `aurora-relay` image: [previews.md](previews.md). |
| web terminal | `terminal.enabled` | disabled | No workload: the API proxies to the runner's stream listener **:4108**, which `terminal.enabled` (or `relay.enabled`) opens. [terminal.md](terminal.md). |
| SCIM | `scim.enabled`, `scim.ratePerMinute` | disabled | No workload: serves `/scim/v2` on the API and routes it at the edge. [scim-provisioning.md](scim-provisioning.md). |

### Connector host

`aurora-connector-host` runs the connector types built into Aurora (phase 4: Mattermost) for the
managed connectors an instance administrator adds in the dashboard
([plugins-and-connectors.md](plugins-and-connectors.md#add-a-managed-connector-dashboard)). It
is on by default; set `connectorHost.enabled: false` to run no managed connectors (self-hosted
connectors, [below](#connectors-optional), do not need it).

- **Token.** The secrets hook generates `AURORA_CONNECTOR_HOST_TOKEN` (`auh_…`) into the instance
  Secret, once (existing values are never overwritten), and the API receives it as
  `AURORA_BOOTSTRAP_CONNECTOR_HOST_TOKEN` (`api.bootstrap.connectorHostToken`, default `true`).
  The hook now also runs on `helm upgrade`, so a release installed before the connector host gets
  the new key. With `secrets.existingSecret` you add `AURORA_CONNECTOR_HOST_TOKEN` yourself before
  enabling the host: `auh_` followed by random characters (the chart generates `auh_` plus 48 hex digits).
- **Config.** The chart renders `[connector_host]` into `aurora.toml`: `api_url` is the in-cluster
  API Service, `test_types` comes from `connectorHost.testTypes`. `connector_host.listen`
  (`0.0.0.0:4110`) and `connector_host.ops_port` (`4192`) keep their defaults.
  Every replica runs every enabled managed connector.
- **Private CA.** A chat server behind a certificate from a private CA needs no value of its own:
  set `extraCaBundle` (a ConfigMap or Secret holding a PEM bundle, mounted in every workload) and the
  chart also sets `AURORA_TLS_EXTRA_CA_BUNDLE` to that file on the connector host and on every
  `connectors[]` workload, so the Mattermost REST client and WebSocket trust it besides the system
  roots. Without `extraCaBundle` the variable is not set.
- **`connectorHost.testTypes`** (default `false`) also announces the `fake` test type and mounts a
  test control API on the ops port. The host warns at start. Development and end-to-end tests only;
  `deploy/kind/values-e2e.yaml` sets it.
- **Edge.** `/connectors` goes to the host on 4110 (Ingress and HTTPRoute), next to `/v1` and
  `/`. The URL a platform such as Mattermost calls back is
  `<externalUrl>/connectors/<id>/…`; see [Routing](#routing).
- **NetworkPolicy** `<fullname>-connector-host`: ingress on 4110 from the edge namespace (and, with
  `networkPolicy.cilium.enabled`, from `networkPolicy.cilium.edgeEntities`); egress to the API on
  4101, DNS, and external addresses (the chat platform). A platform on a private address range needs
  `networkPolicy.connectorHostExtraEgress`, a list of raw NetworkPolicy `egress` entries, for example:

  ```yaml
  networkPolicy:
    connectorHostExtraEgress:
      - to: [{ipBlock: {cidr: 10.20.0.0/24}}]
        ports: [{protocol: TCP, port: 443}]
  ```

  Every outbound connection of the host goes through this policy, so a platform you do not open
  here stays unreachable.
- **Image.** `aurora-connector-host` is a separate image like the others
  ([Images](#images-publish-pull-or-build-and-load)). The release build embeds the manifest
  signatures made with the project key; a build without the key announces unsigned manifests,
  which the API refuses, so the dashboard lists no types.

Every workload runs as non-root (UID/GID 65532), with a read-only root filesystem and all
capabilities dropped (`aurora.podSecurity`, `aurora.containerSecurity`). A
PodDisruptionBudget is rendered for each workload **with two or more replicas** (`podDisruptionBudget.enabled`,
`minAvailable: 1`; a budget on a single replica would block every node drain, FIX-102). Readiness is `httpGet /readyz`
and liveness `httpGet /healthz` on each workload's ops port (docs/15 §Observability).

The hook image (`hookImage`, used by the secrets and gateway-ca hook Jobs and the API `seed-plugins`
init container) is `docker.io/alpine/k8s:1.31.2` **pinned by the multi-arch index digest**
(`…:1.31.2@sha256:d489e3c7…`, amd64 and arm64), so a retagged or compromised upstream tag cannot
change what runs in your cluster. It is still a third-party image: air-gapped or policy-restricted
clusters should mirror it to their own registry by digest (`skopeo copy --all`) and set `hookImage` to the
mirror, keeping the `@sha256:` suffix. It must provide `sh`, `cp`, `kubectl`, `base64`, `head`, `od` and `tr`.
To bump it, resolve the new tag's index digest with
`skopeo inspect --raw docker://docker.io/alpine/k8s:<tag> | sha256sum` (or `podman manifest inspect`) and
update `values.yaml`. D-100 records why a pin was chosen over an Aurora-built tools image.

## Routing

Set exactly one of these:

- **Ingress** (`ingress.enabled: true`, the default). `ingress.className`, `ingress.host`
  (default: host of `externalUrl`), `ingress.tls.secretName`, and `ingress.annotations`.
  The defaults target ingress-nginx: 64 MB body limit, buffering off for SSE and long-polls,
  600 s timeouts, and `use-forwarded-headers: "false"` so the controller overwrites
  `X-Forwarded-For`/`X-Forwarded-Proto`.
- **Gateway API** (`gatewayApi.enabled: true`, with `ingress.enabled: false`).
  `gatewayApi.parentRefs`, `gatewayApi.hostnames` and `gatewayApi.requestTimeout` (600 s).
  The Gateway implementation must enforce the body size and the header overwrite.

Routing rules are the same for both: `/v1` goes to the API (4101), `/connectors` goes to the
connector host (4110, the platform callbacks of managed connectors; only when
`connectorHost.enabled`), `/` goes to the web app (4100). `/internal` and `/metrics` are never
routed. These are the rules
`scripts/guards/edge-routes.sh` checks.

### Behind an external reverse proxy

When users reach Aurora through a reverse proxy outside the cluster (for example nginx on its own
VM), the proxy needs one in-cluster entry point that it can reach. The api and web Services are
`ClusterIP` only, so expose them through a Gateway (or an ingress controller) and point the proxy at
that address, not at the pods:

1. **Gateway** (owned by the cluster, not by this chart). With Cilium, use the `cilium`
   GatewayClass. On an OpenStack cloud each Gateway gets a load balancer (it needs load-balancer
   quota); without quota, Cilium can run the Gateway on the node host network instead. Give it an
   HTTPS listener with a certificate for the public name, so that session cookies never cross the
   network between the proxy and the cluster in clear text:

   ```yaml
   apiVersion: gateway.networking.k8s.io/v1
   kind: Gateway
   metadata: {name: aurora, namespace: aurora}
   spec:
     gatewayClassName: cilium
     listeners:
       - name: https
         protocol: HTTPS
         port: 443
         hostname: aurora.example.org          # the public name users type
         tls: {mode: Terminate, certificateRefs: [{name: aurora-edge-tls}]}
         allowedRoutes: {namespaces: {from: Same}}
   ```

   `kubectl -n aurora get gateway aurora` shows the address once it is programmed.
2. **Chart values**: `ingress.enabled: false`, `gatewayApi.enabled: true`,
   `gatewayApi.parentRefs: [{name: aurora}]`, `externalUrl: https://aurora.example.org`. On Cilium
   also set `networkPolicy.cilium.enabled: true`. Cilium's Gateway Envoy connects to the backends
   as the `ingress` entity, which the `edgeNamespaceSelector` rule never matches. The option adds
   one `CiliumNetworkPolicy` per edge port that allows `networkPolicy.cilium.edgeEntities`
   (default `[ingress]`; use `[host, remote-node]` for a host-network ingress controller such as
   ingress-nginx run as a `hostNetwork` DaemonSet).
3. **Proxy**: forward everything to the Gateway address over HTTPS, keep the `Host` header, and do
   not buffer (SSE and long-polls):

   ```nginx
   upstream aurora_edge { server <gateway address>:443; keepalive 16; }
   server {
     listen 443 ssl http2;
     server_name aurora.example.org;
     # ssl_certificate / ssl_certificate_key for aurora.example.org
     client_max_body_size 64m;
     location / {
       proxy_pass https://aurora_edge;
       proxy_ssl_server_name on;
       proxy_ssl_name aurora.example.org;
       proxy_ssl_verify on;                       # trust the Gateway certificate's CA
       proxy_ssl_trusted_certificate /etc/nginx/aurora-edge-ca.pem;
       proxy_http_version 1.1;
       proxy_set_header Connection "";
       proxy_set_header Host $host;
       proxy_set_header X-Forwarded-Proto https;
       proxy_set_header X-Forwarded-For $remote_addr;   # overwrite, never append the client's
       proxy_buffering off;
       proxy_request_buffering off;
       proxy_read_timeout 600s;
       proxy_send_timeout 600s;
     }
   }
   ```
4. **Client addresses** (`config.server.trusted_proxies`). The API takes the rightmost
   `X-Forwarded-For` hop that is not in this list. Each hop that the Envoy sees as its peer is
   appended, so list the proxy's address, plus the Gateway data path (the private pod ranges are
   already in the default). A layer-4 load balancer that rewrites the source address (an OpenStack
   load balancer without the PROXY protocol does) puts its own address in the chain. Either enable
   the PROXY protocol between the load balancer and the Gateway, so the Envoy sees the proxy's
   address, or list the load balancer's address and allow only the proxy to reach the load
   balancer. Otherwise anyone who can reach it directly can choose their own client address.
   Check the result with `GET /v1/me`: `client_address` must be your own address, not the
   proxy's or the load balancer's.

   The `location /` above already forwards `/connectors/` with everything else. A proxy that
   forwards only selected paths must forward **`/connectors/`** as well (next to `/v1/` and `/`),
   with the same settings: the platforms of managed connectors, such as Mattermost, call back at
   `https://aurora.example.org/connectors/<id>/…`, and the Gateway routes that prefix to the
   connector host. Without it, buttons, menus and slash commands of managed connectors do not work.

BYO agents connect to the gateway proxy on 4102, which is TLS end to end and never goes through
the edge. Publish it with `gateway.proxy.service.type: LoadBalancer`, or pass it through the
external proxy at layer 4 (an nginx `stream` block with no TLS termination). See
[Gateway proxy addresses](#gateway-proxy-addresses).

## NetworkPolicies

With `networkPolicy.enabled: true` (default) the chart renders:

- release namespace: `<fullname>-default-deny`, `-allow-dns`, and per-component policies
  `-api`, `-web`, `-gateway`, `-hookhost`, `-runner`, `-connector-host`, `-relay` (only with
  `relay.enabled`: edge → relay:4112, relay → api:4101 and runner:4108), `-postgres` (when the
  bundled database is on), `-connector-<id>` (self-hosted connectors);
- the runner's stream listener **:4108** (only with `relay.enabled` or `terminal.enabled`): ingress from the relay pods
  and the api pods only, never from the sandboxes namespace;
- the `migrate` hook pod (`-migrate`, and `-postgres-migrate` admitting it to the bundled Postgres): egress to
  the database only, so `helm upgrade` can run migrations while the other policies are in place. Both are
  **hook resources** (FIX-102): an upgrade from a chart that predates them runs its hooks before any regular
  resource, under default-deny;
- the `secrets` hook pod (`-hooks`): egress to the Kubernetes API on `kubeApiPorts` only
  (it is rendered as a hook too, at weight −15, before the job: on `helm upgrade` the
  release's default-deny policy already exists — a regular chart resource would be applied
  only after the hooks — and without an allow policy the job's `kubectl` calls hang and the
  upgrade times out);
- sandboxes namespace: `default-deny` and `allow-gateway-runner`. The latter, and the gateway's and
  runner's ingress rules for that namespace, leave out the
  [image prepull Pods](runners.md#sandbox-image-prepull), which need no network.

Set the selectors for your cluster:

- `networkPolicy.edgeNamespaceSelector` (default `kubernetes.io/metadata.name: ingress-nginx`),
  the namespace allowed to reach the API, web and connector callbacks;
- `networkPolicy.dnsNamespaceSelector` (default `kube-system`);
- `networkPolicy.kubeApiCidrs`, for runner and `secrets` hook egress to the Kubernetes API. Empty: the chart reads
  the addresses of the `kubernetes` EndpointSlice in `default` (`discovery.k8s.io/v1`) at `helm install/upgrade`
  time, so **the installing identity needs `get` on `endpointslices.discovery.k8s.io` in `default`**; when that
  is not readable (and under `helm template`) no API rule is rendered, the runner cannot start sandboxes and
  NOTES.txt warns: set `kubeApiCidrs`, or `networkPolicy.kubeApiOpen: true` to allow any:443/6443 on purpose
  (FIX-102; the chart no longer opens `0.0.0.0/0` silently). `networkPolicy.monitoringFrom` admits your
  Prometheus to the ops ports. The hooks use one ServiceAccount per Job; their Roles name the Secrets they read and patch.
  An **upgrade** whose generated Secret has vanished (a restore without it) is refused rather than minting new
  encryption keys: restore the Secret ([backups](backups.md)), or `secrets.allowRegenerate=true` to start over;
  `networkPolicy.kubeApiPorts` (default `[443, 6443]`), the API server's endpoint port. Check it with
  `kubectl get endpointslice -n default -l kubernetes.io/service-name=kubernetes`;
- `networkPolicy.externalEgress` (`cidr` and `except`), for OIDC, SMTP, LLM endpoints and secret stores.

**Cilium:** set `networkPolicy.cilium.enabled: true`. Cilium never matches the API server or
cluster nodes with a NetworkPolicy `ipBlock` (they are the `kube-apiserver` / `remote-node`
entities), so without it the runner times out reaching the Kubernetes API at start:
`kubernetes API: cannot list pods in namespace … ServiceError: client error (Connect)`. The option
adds one `CiliumNetworkPolicy` that allows only runner → `toEntities: [kube-apiserver]` on
`kubeApiPorts`. Cilium unions it with the NetworkPolicies, so nothing else opens. It needs the
`cilium.io/v2` CRDs. Anything else that must reach a node address (a database on a node IP, a
NodePort) has the same Cilium behaviour. With the option on, the edge ports also accept
`networkPolicy.cilium.edgeEntities` (default `[ingress]`, Cilium's own Gateway API / Ingress Envoy),
one `CiliumNetworkPolicy` per edge-facing component (api 4101, web 4100, connector host 4110,
dev-idp 4107, self-hosted connector callbacks); see [Behind an external reverse proxy](#behind-an-external-reverse-proxy).
The `secrets` hook gets the same treatment (`-hooks-kube-api`): on a Cilium cluster without it,
every `helm upgrade` times out in the hook job even though the NetworkPolicy above allows the
port — a symptom is a DNS lookup that succeeds while `kubectl` inside the hook pod hangs.

Sandboxes can reach only gateway 4102 and runner 4105 (`docs/11 §kubernetes`). The kind test
checks this from inside a sandbox Pod: no DNS, no route to the API, Postgres, hookhost, gateway
4103, runner 4106 or the Kubernetes API, no service account token, a non-root user and a
read-only root filesystem.

## Connectors (optional)

This section is for **self-hosted** connectors: services you deploy yourself, with their own
token. For the connectors Aurora ships (Mattermost), do not list anything here: add them in the
dashboard and the [connector host](#connector-host) runs them.

`connectors` is a list. Each entry becomes a Deployment `<fullname>-connector-<id>`,
plus an Ingress if `callbackIngress.enabled`.

```yaml
connectors:
  - id: example-chat                # provisioned in the admin API first (see plugins-and-connectors.md)
    image: registry.example.org/aurora-connector-example-chat:1.0.0   # placeholder image
    callbackPort: 4190              # default 4190 (the template ignores `port`)
    tokenSecret: {name: aurora-connector-example-chat, key: AURORA_CONNECTOR_TOKEN}
    callbackIngress: {enabled: true, host: connectors.example.org, path: /example-chat}
    replicas: 1
    env: []
```

The image and the callback host above are placeholders. Use the connector image you build or
receive from its publisher.

The token Secret must exist before the install. Provisioning and approval are in
[plugins-and-connectors.md](plugins-and-connectors.md#connectors).

## Install

```bash
helm lint deploy/helm/aurora
helm template aurora deploy/helm/aurora -n aurora -f my-values.yaml > rendered.yaml   # review before applying
helm install aurora deploy/helm/aurora -n aurora --create-namespace -f my-values.yaml --wait --timeout 8m
```

`helm lint` and `helm template` are the checks to run before any values change.

Hooks run in this order: `secrets` (-10), `gateway-ca` (-9), `gateway-role` (-1, only with the bundled
evaluation Postgres and the automatic role), then `migrate` (0),
which runs `aurora-api migrate` before any new API replica serves.

Minimal `my-values.yaml`:

```yaml
externalUrl: https://aurora.example.org
image:
  registry: registry.example.org/aurora   # the default ghcr.io/alexiri works only after a CI publish and public packages
  tag: "0.1.0"
ingress:
  className: nginx
  tls: {secretName: aurora-tls}
database:
  existingSecret: aurora-database       # must contain AURORA_DATABASE_URL
  # The least-privilege gateway login: both, required with an external database (see Database). The DBA creates the role and
  # the Secret (key AURORA_DATABASE_URL, logging in as that role) first.
  gatewayRole: aurora_gateway
  gatewayExistingSecret: aurora-gateway-database
runner:
  k8s:
    storageClass: fast-rwo
    runtimeClass: gvisor
```

## Test on a local kind cluster

`scripts/e2e/kind.sh` follows the steps above on a throwaway cluster. It needs `kind`, `kubectl`,
`helm`, `podman` and about 20 GB of free disk. The cluster is named `aurora-e2e`, and the kind
provider is rootless podman (`KIND_EXPERIMENTAL_PROVIDER=podman`).

```bash
bash scripts/e2e/kind.sh              # create, build, load, install, test, delete the cluster
bash scripts/e2e/kind.sh --keep       # leave the cluster for inspection
bash scripts/e2e/kind.sh --fresh      # delete an existing aurora-e2e cluster first
bash scripts/e2e/kind.sh --skip-build # reuse the localhost/aurora-e2e/* images
```

What it does:

1. Creates the cluster from `deploy/kind/kind-config.yaml` (one node, the default kindnet CNI).
2. Proves NetworkPolicy enforcement before anything else: a probe pod reaches a server pod,
   then a default-deny policy is applied and the same request must fail. The script stops if it does not.
   kindnet (`kindest/kindnetd` v20260820 in kind v0.33) enforces ingress and egress policies, including
   port-specific allows, so no extra CNI is needed. If you use an older kind node image whose
   CNI does not enforce, create the cluster with `disableDefaultCNI: true` and install a
   pinned Calico manifest before the chart (not exercised by this script).
3. Builds the service images, the web image and the sandbox image (`sandbox-min`, with the fake
   harness), and loads them with `kind load image-archive`. The sandbox image is loaded under the
   `config.runner.image` name set in the test values (see [Prerequisites](#prerequisites)).
4. Installs the chart with `deploy/kind/values-e2e.yaml`: the bundled evaluation Postgres, no
   Ingress (kind has no ingress controller), one replica per component, open sign-up, the fake
   harness allowed and a 30 s idle timeout.
5. Reaches the API with `kubectl port-forward` and runs `tests/e2e-hosted/tests/k8s.rs`:
   a chat turn answered inside a sandbox Pod, park and wake (the home PVC and a marker file
   survive), restart, and the SEC-02 and SEC-09 probes from inside a sandbox Pod, each blocked
   connection next to a positive control on the two allowed ports.

Logs of all pods, events and `describe` output are written to `target/kind-logs/` when a run fails.
Re-running is safe: an existing release and both namespaces are removed first (the evaluation
database lives on a PVC in the release namespace, so it is reset too).

A persistent dev cluster with the single URL, a mock model and fast image iteration is
[install-kind-dev.md](install-kind-dev.md) (phase 1, OPS-017).

## Real-cluster install checklist (AUDIT-002 / owner)

Everything above is exercised on a local kind cluster only. P2-OPS-1 could not run it on a real cluster:
nobody has provided one, and credentials were not available. This is the checklist to run on a real
cluster, with a real ingress controller, a CNI that enforces NetworkPolicy, a default StorageClass and an
external PostgreSQL 16. Record the date, the Kubernetes version, the CNI and the result of each line.

1. **Preconditions.** `kubectl version`, `helm version` (3.x), `kubectl auth can-i create clusterrole`
   (the chart needs namespace admin; see [Namespaces](#namespaces)). CNI enforces NetworkPolicy
   (run steps 1 to 2 of the [kind script](#test-on-a-local-kind-cluster) logic by hand: a probe pod
   reaches a server pod, a default-deny policy then blocks it). Images are pushed to a registry the nodes
   can pull from, by digest or an immutable tag, and `image.registry`/`image.tag` point at them
   (see [Images](#images-publish-pull-or-build-and-load): the `ghcr.io/alexiri` default needs a CI publish and public packages).
   The hook image resolves from the nodes (or is mirrored, see [Workloads](#workloads)).
2. **Inputs.** Create the namespaces, the Secrets ([Secrets](#secrets)), the database Secret, and a
   `values.yaml` with `externalUrl`, `ingress.host`/`ingress.tls.secretName`, an OIDC provider under
   `config.auth.oidc_providers`, `postgres.enabled: false`, `devIdp.enabled: false`.
3. **Static checks.** `helm lint deploy/helm/aurora -f values.yaml` and
   `helm template aurora deploy/helm/aurora -f values.yaml | kubeconform -strict -ignore-missing-schemas`.
4. **Install.** `helm install aurora deploy/helm/aurora -n aurora -f values.yaml --wait --timeout 10m`.
   Expect the hook Jobs (`secrets`, `gateway-ca`, `migrate`) to complete and every Deployment to be Ready
   (`kubectl -n aurora get pods,jobs`). The hook image pulls by digest.
5. **Edge.** `curl -fsS https://<host>/v1/instance` returns 200 (the instance info with the sign-in providers) over a valid certificate. `/healthz` is served by each service but isn't routed through the edge. The web UI loads
   `/` and the OIDC sign-in redirects to the provider and back. The gateway proxy Service type matches
   what you set (`ClusterIP`, or `LoadBalancer` with `loadBalancerSourceRanges`).
6. **Bootstrap and first use.** `kubectl -n aurora exec deploy/aurora-api -- /usr/local/bin/aurora-api bootstrap-admin --email <you>`
   (see [Post-install checks](#post-install-checks)), sign in, register a runner ([runners.md](runners.md)),
   start a sandbox, send one chat turn, park it and wake it. A new instance's first administrator is sent
   to **Administration › Overview** (`/admin`, the setup wizard, `docs/14 §Onboarding`, C-533..C-536) until the placement is
   saved. The page is read-only: it lists what is configured and what is still to do in five steps (roles, placement,
   LLM, runners, optional), each check with one plain sentence and, where one exists, the Helm value that changes it.
   Nothing on it shows a secret. People who join later see their own Welcome page and tour instead (per-user,
   `/o/{org}/w/{ws}/welcome`); the account menu replays them.
7. **Isolation.** From inside a sandbox Pod, confirm the SEC-02 and SEC-09 probes from the kind e2e
   (`tests/e2e-hosted/tests/k8s.rs`): no DNS, no route to the API, the database, hookhost or the cloud
   metadata address; only the two allowed ports answer. If `runtimeClass` is set (gVisor, Kata),
   run the same probes with it.
8. **Upgrade.** Change one value (for example `web.replicas`) and `helm upgrade aurora deploy/helm/aurora -n aurora -f values.yaml --wait`.
   Before the first upgrade from a release that predates the `-migrate` NetworkPolicy, apply the new policies first
   (see [Known limits](#known-limits-in-the-chart)). Verify the pods roll and the chat from step 6 still works.
9. **Uninstall.** `helm uninstall aurora -n aurora`; check what remains (the namespaces, the Secrets you
   created, the PVCs, and with `postgres.enabled` the evaluation database, see [Database](#database)).
   The chart's own Secrets `aurora-secrets` (generated passwords) and `aurora-gateway-ca` (the gateway CA
   **private key**) and the ConfigMap `aurora-config` also stay: keep them to reinstall into the same
   namespace with the old PVC, delete them for a clean removal (commands in [Database](#database)).
10. **Backup and restore.** One restore drill from [backups.md](backups.md).

Open limitation (P2-OPS-1): none of the lines above has been run on a real cluster yet.

## Post-install checks

```bash
kubectl -n aurora get pods
kubectl -n aurora exec deploy/aurora-api -- /usr/local/bin/aurora-api bootstrap-admin --email you@example.org
```

**Becoming an instance admin** (needed for Administration: Chat platforms, Apps & accounts, People, …): either list your address
in `config.auth.instance_admins` (applied at every sign-in: sign out and in again after `helm upgrade`), or run
`bootstrap-admin` below, or map an IdP role to `instance_admin: true` (`sign-in.md`). Instance admins open
Administration from the **Administration** link at the foot of the sidebar (or the account menu).

All sign-in is OIDC (phase 1, RFE-004): configure at least one provider under `config.auth.oidc_providers`
(`docs/04 §OIDC`), or the API refuses to start (`no_oidc_provider`). `bootstrap-admin` **pre-provisions** an
instance administrator with a verified e-mail and no credential, and prints the sign-in URL
(`<externalUrl>/auth/login`); the person's first OIDC sign-in with that e-mail binds their identity. It refuses to
run when no provider is configured. The `kubectl exec` line is not run here, and the image has no shell. The binary
path is the image's `ENTRYPOINT`. In the **dev** images of `deploy/dev/kind-dev.sh` the binary is
`/usr/local/bin/aurora-service` instead (`deploy/dev/thin.Containerfile`; `kind-dev.sh bootstrap-admin <email>` wraps it).

Then register a runner ([runners.md](runners.md#add-a-runner)).

## Known limits in the chart

- Changing a `plugins.configMapName` ConfigMap does not restart the API. Run
  `kubectl -n aurora rollout restart deploy/aurora-api`.
- The bundled `postgres.enabled` database is evaluation-only and leaves its resources behind
  on uninstall (see [Database](#database)), as do the generated Secret, the gateway CA Secret
  (with its private key) and the hook ConfigMap.
- `helm upgrade` from the previous chart to this one was run on a kind cluster (P2-OPS-1): it completes,
  the pods and the evaluation database stay up. The first upgrade from a release that predates the
  `-migrate` NetworkPolicy runs its migrate hook before that policy exists, so it can hang
  (seen on kind). Apply the new NetworkPolicies first (`helm template ... -s templates/networkpolicy.yaml | kubectl apply -f -`), then upgrade.
- The kind test runs a single node with `runtimeClass` unset, so gVisor and Kata are not covered.
- The `helm upgrade` path (hooks included) is exercised on kind by the e2e's two value-only
  upgrade legs (`scripts/e2e/kind.sh`, OPS-024: `web.replicas` 1 → 2 → 1 with the hooks running
  under the previous release's policies), and the render is checked by
  `scripts/guards/hook-policies.sh` (every API-using pre-upgrade hook job must be admitted by a
  hook-rendered NetworkPolicy, plus the CiliumNetworkPolicy with `networkPolicy.cilium.enabled`).
  The paragraph above is about releases predating the `-migrate` policy; it still applies to them.
