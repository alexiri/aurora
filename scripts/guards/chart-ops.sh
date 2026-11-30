#!/usr/bin/env bash
# Operational posture of the Helm chart (FIX-102, docs/15 §Networking, §Observability, §Upgrades):
#   - no template reads the deprecated core v1 Endpoints (the API server addresses come from the
#     discovery.k8s.io/v1 EndpointSlice; `helm upgrade` on Kubernetes >= 1.33 warns about v1 Endpoints);
#   - readiness is `httpGet /readyz` and liveness `httpGet /healthz` wherever the workload has an ops router;
#   - every ops port (4101 api, 4103 gateway, 4104 hookhost, 4106 runner, 4192 connector host, 4193 relay)
#     has an allowed peer when networkPolicy.monitoringFrom is set, and none without it;
#   - the runner declares its ops port, and its Kubernetes API egress never silently opens 0.0.0.0/0;
#   - half-enabled switches (scim, terminal/previews without a runner) refuse to render;
#   - hook Roles name the Secrets they get/patch (resourceNames), one ServiceAccount per Job;
#   - a PodDisruptionBudget only from two replicas.
# Each check is also run against a planted violation (mutation self-test).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

fail() { echo "chart-ops: FAIL: $*" >&2; exit 1; }

# shellcheck source=scripts/guards/lib.sh
source scripts/guards/lib.sh
require_helm chart-ops || exit 0

# --- no v1 Endpoints (grep guard, with a planted-pattern self-test) ---
endpoints_scan() { grep -rnE 'lookup +"v1" +"Endpoints"|"v1" "Endpoints"|kind: Endpoints$' "$@" 2>/dev/null || true; }
found="$(endpoints_scan deploy/helm)"
[ -z "$found" ] || fail "a template reads the deprecated v1 Endpoints (use discovery.k8s.io/v1 EndpointSlice): $found"
planted="$(mktemp)"
trap 'rm -f "$planted"' EXIT
# shellcheck disable=SC2016  # a literal Helm template line
echo '{{- $eps := lookup "v1" "Endpoints" "default" "kubernetes" }}' >"$planted"
[ -n "$(endpoints_scan "$planted")" ] || fail "self-test: the v1 Endpoints scan missed a planted lookup"

H=(helm template guard deploy/helm/aurora --set database.allowSharedLogin=true)

# --- render checks on one rendered chart (stdin) ---
analyse() {
  # shellcheck disable=SC2016  # a literal Python program
  python3 -I -c '
import sys, yaml
label = sys.argv[1]
docs = [d for d in yaml.safe_load_all(sys.stdin) if d]
def fail(msg):
    sys.exit("chart-ops: FAIL: %s: %s" % (label, msg))
deps = {d["metadata"]["name"]: d for d in docs if d["kind"] == "Deployment"}
# probes
for suffix, port in (("-api", 4101), ("-hookhost", 4104), ("-gateway", 4103), ("-runner", 4106),
                     ("-relay", 4193), ("-terminator", 4194), ("-connector-host", 4192)):
    for name, d in deps.items():
        if not name.endswith(suffix) or "connector-host" in name and suffix != "-connector-host":
            continue
        c = d["spec"]["template"]["spec"]["containers"][0]
        r, l = c.get("readinessProbe", {}), c.get("livenessProbe", {})
        if r.get("httpGet", {}).get("path") != "/readyz" or r["httpGet"].get("port") != port:
            fail("%s readiness must be httpGet /readyz on %d, got %s" % (name, port, r))
        if l.get("httpGet", {}).get("path") != "/healthz" or l["httpGet"].get("port") != port:
            fail("%s liveness must be httpGet /healthz on %d, got %s" % (name, port, l))
runner = [d for n, d in deps.items() if n.endswith("-runner")]
if runner:
    ports = [p["containerPort"] for p in runner[0]["spec"]["template"]["spec"]["containers"][0]["ports"]]
    if 4106 not in ports:
        fail("the runner must declare its ops port 4106, got %s" % ports)
# runner egress to the Kubernetes API is never 0.0.0.0/0 unless kubeApiOpen (the caller passes expect_open)
expect_open = len(sys.argv) > 2 and sys.argv[2] == "open"
for d in docs:
    if d["kind"] == "NetworkPolicy" and d["metadata"]["name"].endswith("aurora-runner"):
        cidrs = [t["ipBlock"]["cidr"] for r in d["spec"].get("egress") or [] for t in r.get("to") or [] if "ipBlock" in t]
        if ("0.0.0.0/0" in cidrs) != expect_open:
            fail("runner egress opens 0.0.0.0/0 = %s, expected %s" % ("0.0.0.0/0" in cidrs, expect_open))
        for r in d["spec"].get("egress") or []:
            if "to" in r and not r["to"]:
                fail("an egress rule with an empty `to` allows every destination")
# the runner relabels its own Pods and home claims after a token change (patch). On Secrets it gets no
# get, watch, patch or update. (`list`, which cleanup needs, still returns their data.)
for d in docs:
    if d["kind"] == "Role" and d["metadata"]["name"].endswith("-runner"):
        verbs = {}
        for rule in d["rules"]:
            for res in rule["resources"]:
                verbs.setdefault(res, set()).update(rule["verbs"])
        for res in ("pods", "persistentvolumeclaims"):
            if "patch" not in verbs.get(res, set()):
                fail("runner Role %s needs `patch` on %s, got %s" % (d["metadata"]["name"], res, sorted(verbs.get(res, []))))
        bad = verbs.get("secrets", set()) & {"get", "watch", "patch", "update", "*"}
        if bad or "*" in verbs:
            fail("runner Role %s must not hold %s on secrets" % (d["metadata"]["name"], sorted(bad) or "wildcard resources"))
# the runner rolls without a surge: an older replica, with older fencing, is told to stop before its
# replacement is created, so it takes no new work beside it (it may still be finishing). It stays
# RollingUpdate: a server-side apply cannot turn a live Deployment into Recreate.
for d in docs:
    if d["kind"] == "Deployment" and d["metadata"]["name"].endswith("-runner"):
        got = d["spec"].get("strategy")
        if got != {"type": "RollingUpdate", "rollingUpdate": {"maxSurge": 0, "maxUnavailable": 1}}:
            fail("the runner Deployment needs RollingUpdate with maxSurge 0 and maxUnavailable 1, got %s" % got)
# the runner reads the uid of its sandbox namespace (where its homes are): `get` on that one namespace only.
# (The `-runner` Role in the sandbox namespace; `-runner-services` is another.)
for d in docs:
    if d["kind"] == "Role" and d["metadata"]["name"].endswith("-runner"):
        ns = d["metadata"]["namespace"]
        got = [(sorted(r["verbs"]), r.get("resourceNames")) for r in d["rules"] if "namespaces" in r["resources"]]
        if got != [(["get"], [ns])]:
            fail("runner Role %s needs exactly `get` on the namespace %s, got %s" % (d["metadata"]["name"], ns, got))
# hook Roles name their Secrets
for d in docs:
    if d["kind"] == "Role" and d["metadata"]["name"].endswith(("-hooks", "-hooks-ca")):
        for rule in d["rules"]:
            if set(rule["verbs"]) & {"get", "patch"} and not rule.get("resourceNames"):
                fail("hook Role %s: %s without resourceNames" % (d["metadata"]["name"], rule["verbs"]))
# The migrate hook policy admits DNS itself: on a first install no regular allow-dns policy exists yet, so a
# hook policy that selects the pod without a DNS rule leaves the Job unable to resolve the database host.
for d in docs:
    if d["kind"] == "NetworkPolicy" and d["metadata"]["name"].endswith("-migrate") \
            and "helm.sh/hook" in (d["metadata"].get("annotations") or {}):
        ports = {p["port"] for r in d["spec"].get("egress") or [] for p in r.get("ports") or []}
        if 53 not in ports:
            fail("hook policy %s has no DNS (53) egress: the migrate Job cannot resolve the database on a first install" % d["metadata"]["name"])
# one ServiceAccount per hook Job
sas = {}
for d in docs:
    if d["kind"] == "Job" and "helm.sh/hook" in (d["metadata"].get("annotations") or {}):
        sa = d["spec"]["template"]["spec"].get("serviceAccountName")
        if sa:
            sas.setdefault(sa, []).append(d["metadata"]["name"])
for sa, jobs in sas.items():
    if len(jobs) > 1:
        fail("ServiceAccount %s is shared by hook Jobs %s" % (sa, jobs))
# PDB only from two replicas
for d in docs:
    if d["kind"] == "PodDisruptionBudget":
        dep = deps.get(d["metadata"]["name"])
        if dep is None or dep["spec"]["replicas"] < 2:
            fail("PodDisruptionBudget %s at fewer than two replicas" % d["metadata"]["name"])
print("chart-ops: %s ok" % label)
' "$@"
}

"${H[@]}" | analyse "defaults"
"${H[@]}" --set relay.enabled=true --set relay.domain=previews.guard.invalid --set terminal.enabled=true \
  --set api.replicas=2 | analyse "previews+terminal, 2 api replicas"
"${H[@]}" --set networkPolicy.kubeApiOpen=true | analyse "kubeApiOpen" open
"${H[@]}" --set 'networkPolicy.kubeApiCidrs={10.1.2.3/32}' | analyse "kubeApiCidrs"
# PDB check actually bites: a planted PDB for a one-replica workload must fail.
if "${H[@]}" | python3 -I -c '
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin) if d]
one = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"].endswith("-runner"))
docs.append({"apiVersion": "policy/v1", "kind": "PodDisruptionBudget", "metadata": {"name": one["metadata"]["name"]}, "spec": {"minAvailable": 1}})
yaml.safe_dump_all(docs, sys.stdout)
' | analyse "self-test: planted PDB" >/dev/null 2>&1; then
  fail "self-test: a PodDisruptionBudget on a single replica passed"
fi
# readiness check bites: a TCP probe on the api must fail.
if "${H[@]}" | python3 -I -c '
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin) if d]
api = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"].endswith("-api"))
api["spec"]["template"]["spec"]["containers"][0]["readinessProbe"] = {"tcpSocket": {"port": 4101}}
yaml.safe_dump_all(docs, sys.stdout)
' | analyse "self-test: planted tcp probe" >/dev/null 2>&1; then
  fail "self-test: a TCP readiness probe on the api passed"
fi

# --- monitoring peers: nothing by default, every ops port with monitoringFrom ---
if "${H[@]}" | grep -q -- '-monitoring$'; then fail "a monitoring policy rendered without networkPolicy.monitoringFrom"; fi
"${H[@]}" --set 'networkPolicy.monitoringFrom[0].namespaceSelector.matchLabels.kubernetes\.io/metadata\.name=monitoring' \
  --set relay.enabled=true --set relay.domain=previews.guard.invalid \
  | python3 -I -c '
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin) if d]
pol = [d for d in docs if d["kind"] == "NetworkPolicy" and d["metadata"]["name"].endswith("-monitoring")]
if len(pol) != 1:
    sys.exit("chart-ops: FAIL: expected one -monitoring NetworkPolicy, got %d" % len(pol))
ports = {p["port"] for r in pol[0]["spec"]["ingress"] for p in r["ports"]}
want = {4101, 4103, 4104, 4106, 4192, 4193, 4194}
if ports != want:
    sys.exit("chart-ops: FAIL: monitoring ports %s, want %s" % (sorted(ports), sorted(want)))
print("chart-ops: monitoring peers ok")
'
"${H[@]}" --set monitoring.podMonitor.enabled=true --set relay.enabled=true --set relay.domain=previews.guard.invalid \
  | grep -c 'kind: PodMonitor' | grep -qx 6 || fail "the PodMonitor flag must render six monitors (api, gateway, hookhost, runner, relay, connector host)"

# --- (P4-SSH-2, docs/15 §SSH access) the terminator: nothing without ssh.enabled; with it the workload has no
#     service-account token, database URL or Vault, its policy admits only networkPolicy.sshFrom on 2222 and
#     reaches only the api (4101), the runner (4108) and DNS; the CA key reaches the api pods only, the host key
#     the terminator pods only; a PodMonitor and the ops port 4194 follow monitoringFrom ---
SSH_ON=(--set ssh.enabled=true --set terminal.enabled=true --set 'networkPolicy.sshFrom[0].ipBlock.cidr=203.0.113.0/24')
if "${H[@]}" | grep -qE 'component: terminator|aurora-terminator|AURORA_SSH_|AURORA_TERMINATOR|AURORA_BOOTSTRAP_TERMINATOR'; then
  fail "SSH resources rendered while ssh.enabled is false (SSH off must change nothing)"
fi
"${H[@]}" "${SSH_ON[@]}" --set monitoring.podMonitor.enabled=true \
  --set 'networkPolicy.monitoringFrom[0].namespaceSelector.matchLabels.kubernetes\.io/metadata\.name=monitoring' \
  | python3 -I -c '
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin) if d]
def fail(m): sys.exit("chart-ops: FAIL: ssh: " + m)
def env(d): return d["spec"]["template"]["spec"]["containers"][0].get("env") or []
dep = {d["metadata"]["name"]: d for d in docs if d["kind"] == "Deployment"}
term = next((d for n, d in dep.items() if n.endswith("-terminator")), None)
if term is None: fail("no terminator Deployment")
if term["spec"]["replicas"] != 2: fail("terminator replicas default must be 2")
pod = term["spec"]["template"]["spec"]
if pod.get("automountServiceAccountToken") is not False or pod.get("serviceAccountName"):
    fail("the terminator pod must have no service-account token")
names = {e["name"] for e in env(term)}
if names != {"AURORA_CONFIG", "AURORA_TERMINATOR_TOKEN", "AURORA_SSH_HOST_KEY"}:
    fail("terminator env must be the config path, its token and the host key, got %s" % sorted(names))
for n, d in dep.items():
    en = {e["name"] for e in env(d)}
    if n.endswith("-api") and not {"AURORA_SSH_CA_KEY", "AURORA_BOOTSTRAP_TERMINATOR_TOKEN"} <= en:
        fail("the api must get the CA key and the terminator anchor")
    if not n.endswith("-api") and "AURORA_SSH_CA_KEY" in en: fail("the CA key reached %s" % n)
    if not n.endswith("-terminator") and "AURORA_SSH_HOST_KEY" in en: fail("the host key reached %s" % n)
svc = {d["metadata"]["name"]: d for d in docs if d["kind"] == "Service"}
pub = next((s for n, s in svc.items() if n.endswith("-terminator-ssh")), None)
if pub is None or pub["spec"]["type"] != "LoadBalancer" or pub["spec"]["externalTrafficPolicy"] != "Local":
    fail("the published SSH Service must be a LoadBalancer with externalTrafficPolicy Local")
if [(p["port"], p["targetPort"]) for p in pub["spec"]["ports"]] != [(22, 2222)]:
    fail("the SSH Service must publish 22 -> 2222")
ops = next((s for n, s in svc.items() if n.endswith("-terminator")), None)
if ops is None or ops["spec"].get("clusterIP") != "None" or [p["port"] for p in ops["spec"]["ports"]] != [4194]:
    fail("the ops Service must be headless on 4194 only")
pol = {d["metadata"]["name"]: d for d in docs if d["kind"] == "NetworkPolicy"}
tp = next((p for n, p in pol.items() if n.endswith("-terminator")), None)
if tp is None: fail("no terminator NetworkPolicy")
ing = tp["spec"]["ingress"]
if len(ing) != 1 or ing[0]["from"] != [{"ipBlock": {"cidr": "203.0.113.0/24"}}] or [p["port"] for p in ing[0]["ports"]] != [2222]:
    fail("terminator ingress must be sshFrom on 2222 only, got %s" % ing)
eg = {(r["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/component"], r["ports"][0]["port"]) for r in tp["spec"]["egress"]}
if eg != {("api", 4101), ("runner", 4108)}: fail("terminator egress must be api:4101 + runner:4108, got %s" % sorted(eg))
def ports_from(p, comp):
    return {q["port"] for r in p["spec"].get("ingress") or [] for f in r.get("from") or []
            if f.get("podSelector", {}).get("matchLabels", {}).get("app.kubernetes.io/component") == comp for q in r["ports"]}
if ports_from(next(p for n, p in pol.items() if n.endswith("-api")), "terminator") != {4101}: fail("api must admit the terminator on 4101")
if ports_from(next(p for n, p in pol.items() if n.endswith("-runner")), "terminator") != {4108}: fail("runner must admit the terminator on 4108")
if sum(1 for d in docs if d["kind"] == "PodMonitor" and d["metadata"]["name"].endswith("-terminator")) != 1: fail("no terminator PodMonitor")
if not any(d["kind"] == "PodDisruptionBudget" and d["metadata"]["name"].endswith("-terminator") for d in docs): fail("no terminator PDB at two replicas")
# The migrate hook Job validates the API configuration, so it needs the CA key too (and no other Job does).
for d in docs:
    if d["kind"] == "Job":
        names = {e["name"] for c in d["spec"]["template"]["spec"]["containers"] for e in (c.get("env") or [])}
        want = d["metadata"]["name"].endswith("-migrate")
        if ("AURORA_SSH_CA_KEY" in names) != want:
            fail("the CA key must reach the migrate Job and no other Job (%s)" % d["metadata"]["name"])
print("chart-ops: ssh terminator posture ok")
'
"${H[@]}" "${SSH_ON[@]}" | analyse "ssh on"
echo "chart-ops: ssh render checks ok"

# --- tracing (FIX-146 Part C, D-232): telemetryTo egress, the web env only with an endpoint, the NOTES warning ---
telemetry_check() { # expect: none | policy, args after: helm --set flags
  local expect="$1" ratio="$2"; shift 2
  "${H[@]}" --set 'connectors[0].id=trace' --set 'connectors[0].image=guard.invalid/c:1' \
    --set 'connectors[0].tokenSecret.name=s' --set 'connectors[0].tokenSecret.key=k' "$@" \
    | python3 -I -c '
import sys, yaml
expect, ratio = sys.argv[1], sys.argv[2]
docs = [d for d in yaml.safe_load_all(sys.stdin) if d]
def fail(m): sys.exit("chart-ops: FAIL: tracing: " + m)
pol = [d for d in docs if d["kind"] == "NetworkPolicy" and d["metadata"]["name"].endswith("-telemetry")]
web = [d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"].endswith("-web")][0]
env = {e["name"]: e.get("value") for c in web["spec"]["template"]["spec"]["containers"] for e in c["env"]}
if expect == "none":
    if pol: fail("a telemetry policy rendered without telemetryTo")
else:
    if len(pol) != 1: fail("want one -telemetry NetworkPolicy, got %d" % len(pol))
    comps = [e for e in pol[0]["spec"]["podSelector"]["matchExpressions"] if e["key"].endswith("/component")][0]["values"]
    want = {"api", "gateway", "hookhost", "runner", "relay", "terminator", "connector-host", "connector-trace"}
    if set(comps) != want: fail("telemetry policy components %s, want %s" % (sorted(comps), sorted(want)))
    if "web" in comps: fail("the web workload must not get collector egress")
    if pol[0]["spec"]["policyTypes"] != ["Egress"] or not pol[0]["spec"]["egress"][0]["to"]:
        fail("the telemetry policy must be egress-only with the operator peers")
    if not any(p["metadata"]["name"].endswith("-default-deny") for p in docs if p["kind"] == "NetworkPolicy"): fail("no default-deny")
got = env.get("AURORA_TRACING_SAMPLE_RATIO")
if got != (ratio if ratio != "-" else None): fail("web AURORA_TRACING_SAMPLE_RATIO=%r, want %r" % (got, ratio))
' "$expect" "$ratio"
}
telemetry_check none - || exit 1
if telemetry_check none - --set 'networkPolicy.telemetryTo[0].ipBlock.cidr=10.0.0.9/32' >/dev/null 2>&1; then
  fail "self-test: the 'no telemetry policy' check passed although telemetryTo rendered one"
fi
telemetry_check policy 1 --set config.telemetry.otlp_endpoint=http://c:4318 --set 'networkPolicy.telemetryTo[0].ipBlock.cidr=10.0.0.9/32' || exit 1
telemetry_check policy 0.0 --set config.telemetry.otlp_endpoint=http://c:4318 --set config.telemetry.sample_ratio=0.0 --set 'networkPolicy.telemetryTo[0].ipBlock.cidr=10.0.0.9/32' || exit 1
telemetry_check policy 0.25 --set config.telemetry.otlp_endpoint=http://c:4318 --set config.telemetry.sample_ratio=0.25 --set 'networkPolicy.telemetryTo[0].ipBlock.cidr=10.0.0.9/32' || exit 1
# an endpoint with no telemetryTo: no policy, the env still rendered, and NOTES.txt warns
telemetry_check none 1 --set config.telemetry.otlp_endpoint=http://c:4318 || exit 1
# NOTES.txt is not part of `helm template` output, and `helm install --dry-run=client` is no help:
# helm v3 still contacts the cluster ("Kubernetes cluster unreachable" on a runner, "exists and cannot
# be imported" against a developer's cluster); only helm v4 is truly client-side. So render the same
# template through `helm template` from a scratch copy of the chart in which NOTES.txt is wrapped as a
# YAML block scalar. Works unchanged on helm v3 and v4, with or without a cluster.
notes_chart="$(mktemp -d)"
trap 'rm -f "$planted"; rm -rf "$notes_chart"' EXIT
cp -r deploy/helm/aurora "$notes_chart/aurora"
rm "$notes_chart/aurora/templates/NOTES.txt"
{
  echo '{{- define "guard.notes" -}}'
  cat deploy/helm/aurora/templates/NOTES.txt
  printf '\n{{- end }}\nnotes: |\n{{ include "guard.notes" . | indent 2 }}\n'
} >"$notes_chart/aurora/templates/zz-guard-notes.yaml"
# Capture the exit status explicitly: under `set -e` a failing `notes="$(...)"` would end the guard silently.
notes_of() {
  local out
  if ! out="$(helm template guard "$notes_chart/aurora" -n aurora --set database.allowSharedLogin=true --show-only templates/zz-guard-notes.yaml "$@" 2>&1)"; then
    printf '%s\n' "$out" >&2
    fail "rendering NOTES.txt failed (helm $(helm version --short 2>/dev/null)); output above"
  fi
  printf '%s' "$out"
}
notes="$(notes_of --set config.telemetry.otlp_endpoint=http://c:4318)" || exit 1
grep -q 'networkPolicy.telemetryTo is empty' <<<"$notes" || fail "NOTES.txt must warn when an endpoint is set and telemetryTo is empty"
notes="$(notes_of --set config.telemetry.otlp_endpoint=http://c:4318 --set 'networkPolicy.telemetryTo[0].ipBlock.cidr=10.0.0.9/32')" || exit 1
! grep -q 'networkPolicy.telemetryTo is empty' <<<"$notes" || fail "NOTES.txt warns although telemetryTo is set"
echo "chart-ops: tracing egress, web env and NOTES ok"

# (FIX-295) On upgrade the notes say that token refreshes no longer follow proxy environment variables.
notes="$(notes_of --is-upgrade)" || exit 1
grep -q 'HTTPS_PROXY' <<<"$notes" || fail "NOTES.txt must tell an upgrade that token refreshes ignore HTTPS_PROXY"
grep -q 'config.gateway.egress_proxy' <<<"$notes" || fail "NOTES.txt must point an upgrade at config.gateway.egress_proxy"
notes="$(notes_of)" || exit 1
! grep -q 'HTTPS_PROXY' <<<"$notes" || fail "NOTES.txt shows the proxy upgrade note on a fresh install"
echo "chart-ops: upgrade notes ok"

# --- (FIX-296, D-515) selfHostedPrivateEgress: off, nothing; on, exactly one more egress rule on the gateway's
#     and the API's policies and no change to any other policy; the operator's refused ranges and the metadata
#     addresses inside private space are carved out; only private space can be listed ---
SH_ON=(--set networkPolicy.selfHostedPrivateEgress.enabled=true)
# Every other optional policy is on too, so "no other policy changes" covers all of them.
SH_ALL=(--set relay.enabled=true --set relay.domain=previews.guard.invalid "${SSH_ON[@]}"
  --set networkPolicy.cilium.enabled=true --set 'privateHosts.names={asm.example.org}'
  --set 'connectors[0].id=sh' --set 'connectors[0].image=guard.invalid/c:1'
  --set 'connectors[0].tokenSecret.name=s' --set 'connectors[0].tokenSecret.key=k')
# self_hosted_rule <want JSON of the added rule> <extra flags for both renders...> -- <flags of the "on" render...>
self_hosted_rule() {
  local want="$1" base=() with=(); shift
  while [ "$1" != "--" ]; do base+=("$1"); shift; done
  shift; with=("$@")
  python3 -I -c '
import json, subprocess, sys
import yaml
def fail(m): sys.exit("chart-ops: FAIL: selfHostedPrivateEgress: " + m)
want = json.loads(sys.argv[1])
cmd = sys.argv[2:]
sep = cmd.index("--")
def policies(c):
    r = subprocess.run(c, capture_output=True, text=True)
    if r.returncode != 0: fail("render failed: " + r.stderr)
    return {(d["kind"], d["metadata"].get("namespace", ""), d["metadata"]["name"]): d
            for d in yaml.safe_load_all(r.stdout) if d and d["kind"].endswith("NetworkPolicy")}
off, on = policies(cmd[:sep]), policies(cmd[sep + 1:])
if off.keys() != on.keys(): fail("the set of policies changed: %s" % sorted(off.keys() ^ on.keys()))
changed = sorted(k[2] for k in off if off[k] != on[k])
if [n.rsplit("-aurora-", 1)[-1] for n in changed] != ["api", "gateway"]:
    fail("only the api and gateway policies may change, changed: %s" % changed)
for k in off:
    if k[2] not in changed: continue
    a, b = off[k]["spec"], on[k]["spec"]
    added = [r for r in b["egress"] if r not in a["egress"]]
    if [r for r in b["egress"] if r not in added] != a["egress"]: fail("%s: an existing egress rule changed" % k[2])
    if added != [want]: fail("%s: added egress %s, want %s" % (k[2], json.dumps(added), json.dumps([want])))
    if {x: y for x, y in a.items() if x != "egress"} != {x: y for x, y in b.items() if x != "egress"}:
        fail("%s: something else than egress changed" % k[2])
' "$want" "${H[@]}" "${base[@]}" -- "${H[@]}" "${base[@]}" "${with[@]}"
}
META6='"except":["fd00:ec2::/32","fd20:ce::254/128"]'
SH_DEFAULT='{"to":[{"ipBlock":{"cidr":"10.0.0.0/8"}},{"ipBlock":{"cidr":"172.16.0.0/12"}},{"ipBlock":{"cidr":"192.168.0.0/16"}},{"ipBlock":{"cidr":"fc00::/7",'"$META6"'}}],"ports":[{"protocol":"TCP","port":443}]}'
# the default render carries no such rule (the values key defaults to off, and off equals absent)
if "${H[@]}" | python3 -I -c '
import sys, yaml
for d in yaml.safe_load_all(sys.stdin):
    if d and d["kind"] == "NetworkPolicy":
        for r in d["spec"].get("egress") or []:
            for t in r.get("to") or []:
                if t.get("ipBlock", {}).get("cidr") in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7"):
                    sys.exit(1)
'; then :; else fail "selfHostedPrivateEgress: the default render opens a private range"; fi
[ "$("${H[@]}" "${SH_ALL[@]}")" = "$("${H[@]}" "${SH_ALL[@]}" --set networkPolicy.selfHostedPrivateEgress.enabled=false)" ] \
  || fail "selfHostedPrivateEgress: enabled=false must equal the default render"
self_hosted_rule "$SH_DEFAULT" -- "${SH_ON[@]}" || exit 1
self_hosted_rule "$SH_DEFAULT" "${SH_ALL[@]}" -- "${SH_ON[@]}" || exit 1
# the check bites: a wrong expectation must fail
if self_hosted_rule "${SH_DEFAULT/443/8443}" -- "${SH_ON[@]}" >/dev/null 2>&1; then
  fail "self-test: self_hosted_rule passed a wrong port"
fi
# ports and cidrs are the operator's; CGNAT is private space too and loses the metadata address inside it
self_hosted_rule '{"to":[{"ipBlock":{"cidr":"10.20.0.0/16"}},{"ipBlock":{"cidr":"100.64.0.0/10","except":["100.100.100.200/32"]}},{"ipBlock":{"cidr":"fd12:3456::/32"}}],"ports":[{"protocol":"TCP","port":443},{"protocol":"TCP","port":8443}]}' \
  -- "${SH_ON[@]}" --set 'networkPolicy.selfHostedPrivateEgress.ports={443,8443}' \
  --set 'networkPolicy.selfHostedPrivateEgress.cidrs={10.20.0.0/16,100.64.0.0/10,fd12:3456::/32}' || exit 1
# `except` and gateway.self_hosted_refused_ranges: each goes only to the ipBlock of its own family that strictly
# contains it; a block that a range covers entirely (equal or wider) is not opened at all; a range outside every
# block changes nothing; one listed twice appears once
self_hosted_rule '{"to":[{"ipBlock":{"cidr":"10.0.0.0/8","except":["10.9.0.0/24","10.244.0.0/16","10.96.0.0/12"]}},{"ipBlock":{"cidr":"fc00::/7","except":["FD00:0010:0:0:0:0:0:0/64","fd00:ec2::/32","fd20:ce::254/128"]}}],"ports":[{"protocol":"TCP","port":443}]}' \
  -- "${SH_ON[@]}" --set 'networkPolicy.selfHostedPrivateEgress.except={10.9.0.0/24,10.244.0.0/16}' \
  --set 'config.gateway.self_hosted_refused_ranges={10.244.0.0/16,10.96.0.0/12,FD00:0010:0:0:0:0:0:0/64,192.168.0.0/16,172.0.0.0/8,203.0.113.0/24}' || exit 1
# with the value off, the refused ranges and a listed link-local range render nothing and refuse nothing
"${H[@]}" --set 'networkPolicy.selfHostedPrivateEgress.cidrs={169.254.0.0/16}' >/dev/null \
  || fail "selfHostedPrivateEgress: off must not validate the unused cidrs"
sh_must_fail() { # <what> <words the plain message must hold> <helm flags...>
  local what="$1" words="$2" out; shift 2
  if out="$("${H[@]}" "${SH_ON[@]}" "$@" 2>&1)"; then fail "selfHostedPrivateEgress: $what rendered but must refuse"; fi
  grep -qF -- "$words" <<<"$out" || fail "selfHostedPrivateEgress: $what failed without the plain message '$words': $out"
}
# link-local, loopback, metadata and anything that reaches outside private space (so contains them) can't be listed
for bad in 169.254.0.0/16 169.254.169.254/32 fe80::/10 fe80::1/128 127.0.0.0/8 127.0.0.1/32 ::1/128 \
  0.0.0.0/0 ::/0 128.0.0.0/1 10.0.0.0/7 fc00::/6 8.8.8.0/24 2001:db8::/32 \
  fd00:ec2::/32 fd00:ec2::254/128 fd20:ce::254/128 100.100.100.200/32; do
  sh_must_fail "cidrs=$bad" "networkPolicy.selfHostedPrivateEgress.cidrs" \
    --set "networkPolicy.selfHostedPrivateEgress.cidrs={10.0.0.0/8,$bad}"
done
for bad in 10.0.0.1 10.0.0.0/33 fc00::/129 10.0.0/8 010.0.0.0/8 10.0.0.256/32 fc00:::/7 fc00::1::/64 \
  fc00:0:0:0:0:0:0:0:0/64 ::ffff:127.0.0.1/128 intranet.example.org/24; do
  sh_must_fail "cidrs=$bad" "is not a CIDR" --set "networkPolicy.selfHostedPrivateEgress.cidrs={$bad}"
done
sh_must_fail "a malformed except" "is not a CIDR" --set 'networkPolicy.selfHostedPrivateEgress.except={10.9.0.0}'
sh_must_fail "a malformed refused range" "is not a CIDR" --set 'config.gateway.self_hosted_refused_ranges={pods}'
# an empty `to` means every destination, and empty `ports` every port: neither can render
sh_must_fail "no cidrs" "cidrs is empty" --set-json 'networkPolicy.selfHostedPrivateEgress.cidrs=[]'
sh_must_fail "no ports" "ports is empty" --set-json 'networkPolicy.selfHostedPrivateEgress.ports=[]'
for bad in 0 65536 https; do
  sh_must_fail "port $bad" "is not a port number" --set "networkPolicy.selfHostedPrivateEgress.ports={$bad}"
done
sh_must_fail "every cidr excluded" "nothing is left to open" \
  --set 'networkPolicy.selfHostedPrivateEgress.cidrs={10.1.0.0/16}' \
  --set 'config.gateway.self_hosted_refused_ranges={10.0.0.0/8}'
# NOTES.txt says what is open while it is on, and nothing while it is off or there are no policies
notes="$(notes_of "${SH_ON[@]}")" || exit 1
for words in 'networkPolicy.selfHostedPrivateEgress is on' 'TCP 443' \
  '10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, fc00::/7' 'main control' 'self_hosted_refused_ranges'; do
  grep -qF -- "$words" <<<"$notes" || fail "selfHostedPrivateEgress: NOTES.txt must say '$words'"
done
for flags in "" "networkPolicy.enabled=false,networkPolicy.selfHostedPrivateEgress.enabled=true"; do
  notes="$(notes_of ${flags:+--set "$flags"})" || exit 1
  ! grep -qF 'selfHostedPrivateEgress' <<<"$notes" || fail "selfHostedPrivateEgress: NOTES.txt mentions it while it opens nothing"
done
echo "chart-ops: selfHostedPrivateEgress ok"

# --- half-enabled switches fail the render ---
must_fail() {
  local what="$1"; shift
  if "${H[@]}" "$@" >/dev/null 2>&1; then fail "$what rendered but must refuse"; fi
}
must_fail "config.scim.enabled=true without scim.enabled" --set config.scim.enabled=true
must_fail "config.terminal.enabled=true without terminal.enabled" --set config.terminal.enabled=true
must_fail "terminal without a runner" --set terminal.enabled=true --set runner.enabled=false
must_fail "previews without a runner" --set relay.enabled=true --set relay.domain=previews.guard.invalid --set runner.enabled=false
must_fail "ssh without networkPolicy.sshFrom" --set ssh.enabled=true --set terminal.enabled=true
must_fail "config.ssh.enabled=true without ssh.enabled" --set config.ssh.enabled=true
must_fail "ssh.enabled with config.ssh.enabled=false" "${SSH_ON[@]}" --set config.ssh.enabled=false
must_fail "ssh without a runner" "${SSH_ON[@]}" --set runner.enabled=false
must_fail "ssh without the terminal's wiring" --set ssh.enabled=true --set 'networkPolicy.sshFrom[0].ipBlock.cidr=203.0.113.0/24'
PUSH_ON=(--set push.enabled=true --set 'push.networkPolicy.egressTo[0].ipBlock.cidr=0.0.0.0/0')
must_fail "push.enabled without push.networkPolicy.egressTo" --set push.enabled=true
must_fail "config.push.enabled=true without push.enabled" --set config.push.enabled=true
must_fail "push.enabled with config.push.enabled=false" "${PUSH_ON[@]}" --set config.push.enabled=false
must_fail "config.push.dev_endpoint_overrides" --set config.push.dev_endpoint_overrides.x=y
"${H[@]}" "${PUSH_ON[@]}" >/dev/null || fail "push.enabled with egressTo must render"
"${H[@]}" "${PUSH_ON[@]}" --set push.vapid.existingSecret=vk >/dev/null || fail "push.enabled with an operator key must render"
"${H[@]}" --set runner.enabled=false >/dev/null || fail "runner.enabled=false alone must render"
echo "chart-ops: half-enabled switches refuse to render"

# --- (SET-5, D-237(d)) the terminal and SCIM chart values render `available`, never the movable switch ---
toml_of() { "${H[@]}" "$@" | python3 -I -c '
import sys, tomllib, yaml
out = {}
for d in yaml.safe_load_all(sys.stdin):
    if d and d.get("kind") == "ConfigMap":
        for n, t in (d.get("data") or {}).items():
            if n.endswith(".toml"):
                out.update(tomllib.loads(t))
print(repr({k: out.get(k) for k in ("terminal", "scim")}))
'; }
dflt="$(toml_of)" || fail "default render failed"
[ "$dflt" = "{'terminal': None, 'scim': None}" ] || fail "default render must set neither [terminal] nor [scim]: $dflt"
on="$(toml_of --set terminal.enabled=true --set scim.enabled=true)" || fail "terminal+scim render failed"
[ "$on" = "{'terminal': {'available': True}, 'scim': {'available': True}}" ] || fail "terminal.enabled / scim.enabled must render available only: $on"
rate="$(toml_of --set scim.ratePerMinute=900)" || fail "scim.ratePerMinute render failed"
[ "$rate" = "{'terminal': None, 'scim': {'rate_per_minute': 900}}" ] || fail "scim.ratePerMinute must render rate_per_minute only when set: $rate"
locked="$(toml_of --set terminal.enabled=true --set config.terminal.enabled=false)" || fail "terminal on with config.terminal.enabled=false must render (kept off, locked)"
[ "$locked" = "{'terminal': {'available': True, 'enabled': False}, 'scim': None}" ] || fail "an operator-set config.terminal.enabled must be kept next to available: $locked"
echo "chart-ops: terminal and SCIM render availability"

# --- (FIX-188, C-1012) the chart reports the standard sandbox image's harnesses on Kubernetes, which cannot read
#     the image label: the chart's list equals the Containerfile's SANDBOX_HARNESSES default; a default render and
#     runner.sandboxImage=<...>/aurora-sandbox:<tag> carry the five; another image carries none; an explicit list wins ---
containerfile_harnesses() { sed -n 's/^ARG SANDBOX_HARNESSES="\(.*\)"$/\1/p' "$1"; }
chart_harnesses() { sed -n '/define "aurora.standardSandboxHarnesses"/{n;p;}' "$1"; }
harness_lists_equal() { # <Containerfile> <helpers.tpl>
  local a b
  a="$(containerfile_harnesses "$1")"; b="$(chart_harnesses "$2")"
  [ -n "$a" ] && [ "$a" = "$b" ]
}
harness_lists_equal images/sandbox/Containerfile deploy/helm/aurora/templates/_helpers.tpl \
  || fail "aurora.standardSandboxHarnesses ($(chart_harnesses deploy/helm/aurora/templates/_helpers.tpl)) differs from SANDBOX_HARNESSES in images/sandbox/Containerfile ($(containerfile_harnesses images/sandbox/Containerfile))"
planted_cf="$(mktemp)"
trap 'rm -f "$planted" "$planted_cf"; rm -rf "$notes_chart"' EXIT
sed 's/^\(ARG SANDBOX_HARNESSES=".*\)"$/\1,planted"/' images/sandbox/Containerfile >"$planted_cf"
if harness_lists_equal "$planted_cf" deploy/helm/aurora/templates/_helpers.tpl; then
  fail "self-test: a planted SANDBOX_HARNESSES mismatch passed the chart/Containerfile comparison"
fi
runner_harnesses() { # prints the [runner] image_harnesses of a render, or "unset"
  "${H[@]}" "$@" | python3 -I -c '
import sys, tomllib, yaml
out = {}
for d in yaml.safe_load_all(sys.stdin):
    if d and d.get("kind") == "ConfigMap":
        for n, t in (d.get("data") or {}).items():
            if n.endswith(".toml") and "runner" in tomllib.loads(t):
                out = tomllib.loads(t)["runner"]
print(",".join(out["image_harnesses"]) if "image_harnesses" in out else "unset")
'
}
five="$(containerfile_harnesses images/sandbox/Containerfile)"
check_harnesses() { # <want> <label> <helm flags...>
  local want="$1" label="$2" got; shift 2
  got="$(runner_harnesses "$@")" || fail "$label: render failed"
  [ "$got" = "$want" ] || fail "$label: [runner] image_harnesses = $got, want $want"
}
check_harnesses "$five" "default render"
check_harnesses "$five" "runner.sandboxImage=aurora-sandbox:1.2.3" --set runner.sandboxImage=reg.example/aurora-sandbox:1.2.3
check_harnesses "$five" "a digest-pinned aurora-sandbox" --set config.runner.image=reg.example:5000/x/aurora-sandbox@sha256:0123
check_harnesses unset "aurora-sandbox-min" --set config.runner.image=reg.example/aurora-sandbox-min:1.2.3
check_harnesses unset "a custom image" --set runner.sandboxImage=reg.example/custom:1
check_harnesses "claude-code" "an explicit list" --set 'config.runner.image_harnesses={claude-code}'
# (FIX-315) the kind profiles name the slim sandbox-min build aurora-sandbox, so they must list its harnesses
# themselves, or the chart reports the standard five and every fake-harness turn fails harness_unavailable
check_harnesses "claude-code,fake" "the kind dev profile (sandbox-min)" -f deploy/kind/values-dev.yaml
check_harnesses "claude-code,fake" "the kind e2e profile (sandbox-min)" -f deploy/kind/values-e2e.yaml \
  --set database.allowSharedLogin=false   # the profile sets the least-privilege gateway pair instead
# the check bites: a wrong expectation must fail
if (check_harnesses "claude-code" "self-test" ) >/dev/null 2>&1; then
  fail "self-test: check_harnesses passed a default render against a wrong expectation"
fi
# runner.image_harnesses is runner configuration, not a movable instance setting
! grep -qx 'runner.image_harnesses' deploy/helm/aurora/movable-keys.txt || fail "runner.image_harnesses must not be a movable key"
echo "chart-ops: sandbox image harnesses ok"

# --- (FIX-200, D-437) privateHosts: names join gateway.allowed_private (operator entries kept) and a
# Cilium FQDN policy selects exactly gateway, api and hookhost; never without Cilium, never an address.
private_hosts() { # <helm flags...> -> "<allowed_private>|<fqdn names>|<components>|<ports>" or "none"
  "${H[@]}" "$@" | python3 -I -c '
import sys, tomllib, yaml
ap, names, comps, ports = None, None, None, None
for d in yaml.safe_load_all(sys.stdin):
    if not d:
        continue
    if d.get("kind") == "ConfigMap":
        for n, t in (d.get("data") or {}).items():
            if n == "aurora.toml":
                ap = tomllib.loads(t).get("gateway", {}).get("allowed_private")
    if d.get("kind") == "CiliumNetworkPolicy" and d["metadata"]["name"].endswith("-private-hosts"):
        sel = d["spec"]["endpointSelector"]
        comps = ",".join(sorted([e["values"] for e in sel["matchExpressions"] if e["key"] == "app.kubernetes.io/component"][0]))
        fq = [r for r in d["spec"]["egress"] if "toFQDNs" in r][0]
        names = ",".join(x.get("matchName") or x.get("matchPattern") for x in fq["toFQDNs"])
        ports = ",".join(p["port"] for p in fq["toPorts"][0]["ports"])
print("none" if ap is None and names is None else f"{",".join(ap or [])}|{names}|{comps}|{ports}")
'
}
got="$(private_hosts)" || fail "privateHosts: default render failed"
[ "$got" = "none" ] || fail "privateHosts: the default render must have no allowed_private and no private-hosts policy, got $got"
got="$(private_hosts --set networkPolicy.cilium.enabled=true --set 'privateHosts.names={asm.example.org,*.intra.example.org}' --set 'config.gateway.allowed_private={10.9.9.9}')" || fail "privateHosts: render failed"
want="10.9.9.9,asm.example.org,*.intra.example.org|asm.example.org,*.intra.example.org|api,gateway,hookhost|443"
[ "$got" = "$want" ] || fail "privateHosts: got $got, want $want"
got="$(private_hosts --set networkPolicy.enabled=false --set 'privateHosts.names={asm.example.org}')" || fail "privateHosts: render without NetworkPolicies failed"
[ "$got" = "asm.example.org|None|None|None" ] || fail "privateHosts: without NetworkPolicies only allowed_private, got $got"
if "${H[@]}" --set 'privateHosts.names={asm.example.org}' >/dev/null 2>&1; then
  fail "privateHosts without networkPolicy.cilium.enabled must refuse to render"
fi
for bad in 10.0.0.1 10.0.0.0/8 '*.org' ASM.example.org asm.example.org:443; do
  if "${H[@]}" --set networkPolicy.cilium.enabled=true --set "privateHosts.names={$bad}" >/dev/null 2>&1; then
    fail "privateHosts.names accepted $bad"
  fi
done
# the check bites: a wrong expectation must fail
[ "$(private_hosts --set networkPolicy.cilium.enabled=true --set 'privateHosts.names={asm.example.org}')" != "none" ] \
  || fail "self-test: private_hosts reported none for a render with a name"
echo "chart-ops: privateHosts ok"
