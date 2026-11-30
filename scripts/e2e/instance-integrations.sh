#!/usr/bin/env bash
# P6-ICH-4: the real-stack journeys of instance integrations (docs/18 §Instance integrations, D-533, SEC-183): a
# THROWAWAY kind cluster with the chart (deploy/dev/kind-dev.sh), a real Mattermost and a real GitLab CE as podman
# containers on the cluster's network, and web/e2e/instance-integrations-{mattermost,gitlab}.spec.ts against them.
# Not a CI job (as the real checks of D-519(i): the platforms are heavy). Run every step through the heavy slot:
#
#   scripts/dev/heavy.sh <lane> scripts/e2e/instance-integrations.sh up           # cluster, images, release
#   scripts/dev/heavy.sh <lane> scripts/e2e/instance-integrations.sh mattermost   # start Mattermost and open it
#   scripts/dev/heavy.sh <lane> scripts/e2e/instance-integrations.sh gitlab       # start GitLab CE and open it
#   scripts/e2e/instance-integrations.sh test <lane> mattermost|gitlab            # takes its own slot (test.sh)
#   scripts/e2e/instance-integrations.sh stop mattermost|gitlab                   # one platform, to free memory
#   scripts/dev/heavy.sh <lane> scripts/e2e/instance-integrations.sh down         # everything this script made
#
# The cluster is named after the worktree (AURORA_DEV_CLUSTER) and its URL is http://localhost:$AURORA_DEV_PORT
# (4640). It refuses the owner's dev cluster and port. No podman volume is created for the platforms: Mattermost's
# declared volumes are tmpfs and GitLab's are directories under target/ich/.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

export KIND_EXPERIMENTAL_PROVIDER=podman
LANE="$(basename "$ROOT")"
export AURORA_DEV_CLUSTER="${AURORA_DEV_CLUSTER:-$LANE}"
export AURORA_DEV_PORT="${AURORA_DEV_PORT:-4640}"
CLUSTER="$AURORA_DEV_CLUSTER"
CTX="kind-$CLUSTER"
URL="http://localhost:$AURORA_DEV_PORT"
NS=aurora
STATE="$ROOT/target/ich"

MM_NAME="$LANE-mattermost"
MM_IP="${AURORA_ICH_MM_IP:-10.89.0.240}"
MM_PORT="${AURORA_ICH_MM_PORT:-4641}"
# As scripts/mattermost/setup.sh pins it (11.7.15).
MM_IMAGE="docker.io/mattermost/mattermost-preview@sha256:6483f05baf4f6234d897dd7e9ca333183002645ea0217bcb202c91bd4c0b64cf"

GL_NAME="$LANE-gitlab"
GL_IP="${AURORA_ICH_GITLAB_IP:-10.89.0.241}"
GL_PORT="${AURORA_ICH_GITLAB_PORT:-4642}"
GL_HOST="gitlab.ich.test"
# As docs/26 pins it (19.5.9 CE).
GL_IMAGE="docker.io/gitlab/gitlab-ce@sha256:401d34250d131ea41a424ea2642ace099936c74c08bfec146debac4b35ec8a6c"

log() { echo "==> $*" >&2; }
die() { echo "instance-integrations: $*" >&2; exit 1; }
k() { kubectl --context "$CTX" "$@"; }

[ "$CLUSTER" != aurora-dev ] && [ "$AURORA_DEV_PORT" != 4000 ] || die "never the owner's dev stack (cluster aurora-dev, port 4000)"

node_ip() { podman inspect -f '{{(index .NetworkSettings.Networks "kind").IPAddress}}' "$CLUSTER-control-plane"; }

wait_for() { # seconds what command...
  local deadline=$((SECONDS + $1)) what="$2"
  shift 2
  until "$@" >/dev/null 2>&1; do
    [ "$SECONDS" -lt "$deadline" ] || die "timed out waiting for $what"
    sleep 5
  done
}

# The CA of the throwaway GitLab, and its certificate. Made once per checkout.
ensure_ca() {
  mkdir -p "$STATE/tls"
  [ -f "$STATE/tls/ca.pem" ] && return 0
  openssl req -x509 -newkey rsa:2048 -nodes -days 7 -subj "/CN=ich throwaway CA" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -keyout "$STATE/tls/ca.key" -out "$STATE/tls/ca.pem" 2>/dev/null
  openssl req -newkey rsa:2048 -nodes -subj "/CN=$GL_HOST" -keyout "$STATE/tls/gitlab.key" -out "$STATE/tls/gitlab.csr" 2>/dev/null
  printf 'subjectAltName=DNS:%s\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n' "$GL_HOST" >"$STATE/tls/ext.cnf"
  openssl x509 -req -in "$STATE/tls/gitlab.csr" -CA "$STATE/tls/ca.pem" -CAkey "$STATE/tls/ca.key" -CAcreateserial \
    -days 7 -extfile "$STATE/tls/ext.cnf" -out "$STATE/tls/gitlab.pem" 2>/dev/null
}

# What the release needs beyond the dev profile: the two platforms live on a private range, one of them behind a
# private CA. Only their two addresses are opened.
open_release() {
  ensure_ca
  k -n "$NS" create configmap ich-ca --from-file=ca-bundle.pem="$STATE/tls/ca.pem" --dry-run=client -o yaml | k apply -f - >/dev/null
  cat >"$STATE/values.yaml" <<EOF
extraCaBundle:
  existingConfigMap: ich-ca
connectorHost:
  extraEnv:
    - {name: AURORA_MM_ALLOW_PRIVATE_NETWORKS, value: "true"}
    - {name: AURORA_GITLAB_ALLOW_PRIVATE_NETWORKS, value: "true"}
config:
  # The dev sandbox image holds the fake harness only; by its name the chart would declare the standard image's list.
  runner:
    image_harnesses: ["fake"]
  gateway:
    allowed_private: ["$GL_IP/32"]
networkPolicy:
  connectorHostExtraEgress:
    - to: [{ipBlock: {cidr: $MM_IP/32}}]
      ports: [{protocol: TCP, port: 8065}]
    - to: [{ipBlock: {cidr: $GL_IP/32}}]
      ports: [{protocol: TCP, port: 443}]
  apiExtraEgress:
    - to: [{ipBlock: {cidr: $GL_IP/32}}]
      ports: [{protocol: TCP, port: 443}]
  gatewayExtraEgress:
    - to: [{ipBlock: {cidr: $GL_IP/32}}]
      ports: [{protocol: TCP, port: 443}]
EOF
  log "helm upgrade with $STATE/values.yaml"
  helm --kube-context "$CTX" upgrade aurora deploy/helm/aurora -n "$NS" --reuse-values -f "$STATE/values.yaml" --wait --timeout 8m >&2

  # A platform calls the connector at the node's address, and the chart's Ingress answers only for the dashboard's
  # host name: one more rule, for /connectors alone, without a host.
  k apply -f - >/dev/null <<EOF
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: ich-callbacks, namespace: $NS}
spec:
  ingressClassName: nginx
  rules:
    - http:
        paths:
          - path: /connectors
            pathType: Prefix
            backend: {service: {name: aurora-connector-host, port: {number: 4110}}}
EOF

  # The GitLab server's name, inside the cluster.
  local corefile
  corefile=$(k -n kube-system get configmap coredns -o jsonpath='{.data.Corefile}')
  if ! grep -q "$GL_HOST" <<<"$corefile"; then
    printf '%s\n' "$corefile" | awk -v ip="$GL_IP" -v host="$GL_HOST" \
      '/^[[:space:]]*kubernetes / && !done { printf "    hosts {\n       %s %s\n       fallthrough\n    }\n", ip, host; done = 1 } { print }' \
      >"$STATE/Corefile"
    k -n kube-system create configmap coredns --from-file=Corefile="$STATE/Corefile" --dry-run=client -o yaml | k apply -f - >/dev/null
    k -n kube-system rollout restart deploy/coredns >/dev/null
    k -n kube-system rollout status deploy/coredns --timeout=180s >/dev/null
  fi

  # Ready pods are not yet a serving ingress (it answers 502/503 for a few seconds after a rollout).
  wait_for 120 "$URL to serve the API" curl -fsS -o /dev/null "$URL/v1/instance"
  wait_for 120 "$URL to serve the development IdP" curl -fsS -o /dev/null "$URL/dev-idp/.well-known/openid-configuration"
  wait_for 120 "$URL to serve the dashboard" curl -fsS -o /dev/null "$URL/auth/login"
}

cmd_up() {
  bash deploy/dev/kind-dev.sh up
  mkdir -p "$STATE"
  open_release
  log "ready: $URL, callbacks http://$(node_ip)/connectors"
}

cmd_mattermost() {
  local node
  node="$(node_ip)"
  if ! podman container exists "$MM_NAME"; then
    log "starting $MM_NAME on the kind network ($MM_IP, 127.0.0.1:$MM_PORT)"
    # The settings of scripts/mattermost/setup.sh; the callbacks are on the cluster's node.
    podman run -d --name "$MM_NAME" --label "aurora.lane=$LANE" --network kind --ip "$MM_IP" \
      -p "127.0.0.1:$MM_PORT:8065" \
      --tmpfs /mm/mattermost-data --tmpfs /var/lib/postgresql/data \
      -e MM_SERVICESETTINGS_SITEURL="http://$MM_IP:8065" \
      -e MM_SERVICESETTINGS_ALLOWEDUNTRUSTEDINTERNALCONNECTIONS="$node" \
      -e MM_SERVICESETTINGS_ENABLEBOTACCOUNTCREATION=true \
      -e MM_SERVICESETTINGS_ENABLEUSERACCESSTOKENS=true \
      -e MM_SERVICESETTINGS_ENABLECOMMANDS=true \
      -e MM_SERVICESETTINGS_ENABLEONLYADMININTEGRATIONS=false \
      -e MM_TEAMSETTINGS_ENABLEOPENSERVER=true \
      -e MM_TEAMSETTINGS_ENABLEUSERCREATION=true \
      -e MM_EMAILSETTINGS_REQUIREEMAILVERIFICATION=false \
      -e MM_EMAILSETTINGS_ENABLESIGNUPWITHEMAIL=true \
      -e MM_RATELIMITSETTINGS_ENABLE=false \
      "$MM_IMAGE" >/dev/null
  else
    podman start "$MM_NAME" >/dev/null
  fi
  wait_for 300 "Mattermost" curl -fsS "http://127.0.0.1:$MM_PORT/api/v4/system/ping"
  log "Mattermost is up"
}

cmd_gitlab() {
  ensure_ca
  local dir="$STATE/gitlab"
  if ! podman container exists "$GL_NAME"; then
    mkdir -p "$dir/config/ssl" "$dir/logs" "$dir/data"
    cp "$STATE/tls/gitlab.pem" "$dir/config/ssl/$GL_HOST.crt"
    cp "$STATE/tls/gitlab.key" "$dir/config/ssl/$GL_HOST.key"
    umask 077
    openssl rand -hex 24 >"$STATE/gitlab-root-password"
    log "starting $GL_NAME on the kind network ($GL_IP, 127.0.0.1:$GL_PORT); the first boot takes minutes"
    podman run -d --name "$GL_NAME" --label "aurora.lane=$LANE" --network kind --ip "$GL_IP" --hostname "$GL_HOST" \
      -p "127.0.0.1:$GL_PORT:443" --shm-size 256m --memory 7g \
      -v "$dir/config:/etc/gitlab" -v "$dir/logs:/var/log/gitlab" -v "$dir/data:/var/opt/gitlab" \
      -e GITLAB_OMNIBUS_CONFIG="external_url 'https://$GL_HOST'; letsencrypt['enable'] = false; puma['worker_processes'] = 2; sidekiq['concurrency'] = 5; prometheus_monitoring['enable'] = false; registry['enable'] = false; gitlab_kas['enable'] = false; gitlab_rails['initial_root_password'] = '$(cat "$STATE/gitlab-root-password")'" \
      "$GL_IMAGE" >/dev/null
  else
    podman start "$GL_NAME" >/dev/null
  fi
  wait_for 900 "GitLab" curl -fsSk -o /dev/null "https://127.0.0.1:$GL_PORT/users/sign_in"
  if [ ! -f "$STATE/gitlab-admin-token" ]; then
    log "making root's API token"
    local token
    token="glpat-$(openssl rand -hex 10)"
    podman exec "$GL_NAME" gitlab-rails runner \
      "t = User.find_by_username('root').personal_access_tokens.build(scopes: ['api', 'admin_mode'], name: 'ich', expires_at: 7.days.from_now); t.set_token('$token'); t.save!" >&2
    (umask 077; printf '%s' "$token" >"$STATE/gitlab-admin-token")
  fi
  log "GitLab is up"
}

cmd_test() {
  local lane="${1:?usage: test <lane> mattermost|gitlab [playwright args]}" which="${2:?mattermost|gitlab}"
  shift 2
  local env=(AURORA_E2E_BASE_URL="$URL" AURORA_ICH_CALLBACKS="http://$(node_ip)/connectors")
  case "$which" in
    mattermost) env+=(AURORA_ICH_MM_SERVER="http://$MM_IP:8065" AURORA_ICH_MM_LOCAL="http://127.0.0.1:$MM_PORT") ;;
    gitlab)
      env+=(AURORA_ICH_GITLAB_HOST="$GL_HOST" AURORA_ICH_GITLAB_LOCAL="https://127.0.0.1:$GL_PORT"
        AURORA_ICH_GITLAB_ADMIN_TOKEN="$(cat "$STATE/gitlab-admin-token")") ;;
    *) die "unknown platform: $which" ;;
  esac
  env "${env[@]}" scripts/dev/test.sh "$lane" web playwright "e2e/instance-integrations-$which.spec.ts" --project=real-stack "$@"
}

cmd_stop() {
  case "${1:-}" in
    mattermost) podman rm -f -t 5 "$MM_NAME" >/dev/null 2>&1 || true ;;
    gitlab)
      podman rm -f -t 20 "$GL_NAME" >/dev/null 2>&1 || true
      # Its files belong to the container's users: delete them inside the user namespace.
      [ ! -d "$STATE/gitlab" ] || podman unshare rm -rf "$STATE/gitlab"
      rm -f "$STATE/gitlab-admin-token" "$STATE/gitlab-root-password"
      ;;
    *) die "usage: stop mattermost|gitlab" ;;
  esac
}

cmd_down() {
  cmd_stop mattermost
  cmd_stop gitlab
  bash deploy/dev/kind-dev.sh down
  rm -rf "$STATE"
}

case "${1:-}" in
  up) cmd_up ;;
  open) open_release ;;
  mattermost) cmd_mattermost ;;
  gitlab) cmd_gitlab ;;
  test) shift; cmd_test "$@" ;;
  stop) shift; cmd_stop "$@" ;;
  down) cmd_down ;;
  *) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
