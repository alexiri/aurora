#!/usr/bin/env bash
# The sandbox image prepull DaemonSet (FIX-175, D-378; docs/11 §Backend kubernetes):
#   - rendered by default in the sandbox namespace with the image the runner starts sandboxes with, and
#     with the sandbox Pods' node selector, tolerations and pull secrets (the same values the ConfigMap
#     renders into [runner] / [runner.k8s], so the two cannot disagree);
#   - nothing with runner.prepull.enabled=false or runner.enabled=false;
#   - one sleeping container, no runtime class, no volumes, no token, and a Pod that passes Pod Security
#     `restricted`;
#   - never an `aurora.*` label (the runner's reconcile and installation sweep list `aurora.managed=true`).
# The last checks are also run against planted violations (mutation self-test).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

fail() { echo "sandbox-prepull: FAIL: $*" >&2; exit 1; }

# shellcheck source=scripts/guards/lib.sh
source scripts/guards/lib.sh
require_helm sandbox-prepull || exit 0

H=(helm template guard deploy/helm/aurora --set database.allowSharedLogin=true)

# analyse <label> <expect JSON>: the rendered chart on stdin. The expectation is a JSON object of the
# DaemonSet fields a case sets; the ConfigMap agreement and the Pod posture are checked in every case.
analyse() {
  python3 -I -c '
import json, sys, tomllib
import yaml
label, want = sys.argv[1], json.loads(sys.argv[2])
def fail(m): sys.exit("sandbox-prepull: FAIL: %s: %s" % (label, m))
docs = [d for d in yaml.safe_load_all(sys.stdin) if d]
sets = [d for d in docs if d["kind"] == "DaemonSet" and d["metadata"]["name"].endswith("-sandbox-prepull")]
if want.get("none"):
    if sets: fail("a prepull DaemonSet rendered")
    print("sandbox-prepull: %s ok" % label)
    sys.exit(0)
if len(sets) != 1: fail("want exactly one prepull DaemonSet, got %d" % len(sets))
ds = sets[0]
cm = next(d for d in docs if d["kind"] == "ConfigMap" and d["metadata"]["name"].endswith("-aurora-config"))
runner = tomllib.loads(cm["data"]["aurora.toml"])["runner"]
if runner["backend"] != "kubernetes": fail("rendered runner backend %r" % runner["backend"])
k8s = runner["k8s"]
if ds["metadata"]["namespace"] != k8s["namespace"]: fail("namespace %r, sandboxes run in %r" % (ds["metadata"]["namespace"], k8s["namespace"]))
spec = ds["spec"]
pod = spec["template"]["spec"]
if pod.get("initContainers"): fail("no init container")
if len(pod["containers"]) != 1: fail("want one container")
c = pod["containers"][0]
if c["image"] != runner["image"]: fail("image %r, sandboxes use %r" % (c["image"], runner["image"]))
if c.get("command") != ["/bin/sleep", "infinity"] or c.get("args"): fail("command %r" % c.get("command"))
if pod.get("nodeSelector", {}) != k8s.get("node_selector", {}): fail("nodeSelector %r, sandboxes %r" % (pod.get("nodeSelector"), k8s.get("node_selector")))
if pod.get("tolerations", []) != k8s.get("tolerations", []): fail("tolerations %r, sandboxes %r" % (pod.get("tolerations"), k8s.get("tolerations")))
secrets = [s["name"] for s in pod.get("imagePullSecrets", [])]
if secrets != k8s.get("image_pull_secrets", []): fail("imagePullSecrets %r, sandboxes %r" % (secrets, k8s.get("image_pull_secrets")))
if "runtimeClassName" in pod: fail("the prepull Pod must not set a runtime class")
# Pod Security restricted, as strict as a sandbox Pod
if pod.get("automountServiceAccountToken") is not False or pod.get("serviceAccountName"): fail("no service-account token")
if pod.get("enableServiceLinks") is not False: fail("enableServiceLinks must be false")
if pod.get("volumes") or c.get("volumeMounts"): fail("no volumes")
for k in ("hostNetwork", "hostPID", "hostIPC"):
    if pod.get(k): fail(k)
if c.get("ports"): fail("no ports")
psc = pod.get("securityContext", {})
sc = dict(psc); sc.update(c.get("securityContext", {}))
for k, v in (("runAsUser", 1000), ("runAsGroup", 1000), ("runAsNonRoot", True), ("allowPrivilegeEscalation", False),
             ("readOnlyRootFilesystem", True), ("seccompProfile", {"type": "RuntimeDefault"}), ("capabilities", {"drop": ["ALL"]})):
    if sc.get(k) != v: fail("securityContext.%s = %r, want %r" % (k, sc.get(k), v))
if sc.get("privileged"): fail("privileged")
# labels: the chart standard ones plus the component; never a runner label
labels = spec["template"]["metadata"]["labels"]
for meta in (ds["metadata"], spec["template"]["metadata"]):
    for key in list(meta.get("labels", {})) + list(meta.get("annotations", {})):
        if key.startswith("aurora."): fail("runner label %r: the reconcile and sweep would see these Pods" % key)
    for key in ("app.kubernetes.io/name", "app.kubernetes.io/instance", "app.kubernetes.io/managed-by", "helm.sh/chart"):
        if key not in meta.get("labels", {}): fail("standard label %r missing" % key)
    if meta["labels"].get("app.kubernetes.io/component") != "sandbox-prepull": fail("component label")
sel = spec["selector"]["matchLabels"]
if any(labels.get(k) != v for k, v in sel.items()) or sel.get("app.kubernetes.io/component") != "sandbox-prepull": fail("selector %r" % sel)
if "helm.sh/chart" in sel or "app.kubernetes.io/version" in sel: fail("the selector is immutable: no version label in it")
if spec["updateStrategy"]["type"] != "RollingUpdate": fail("updateStrategy")
got = {
    "image": c["image"], "namespace": ds["metadata"]["namespace"], "nodeSelector": pod.get("nodeSelector"),
    "tolerations": pod.get("tolerations"), "imagePullSecrets": secrets or None,
    "resources": c["resources"], "maxUnavailable": spec["updateStrategy"]["rollingUpdate"]["maxUnavailable"],
    "priorityClassName": pod.get("priorityClassName"),
}
for k, v in want.items():
    if got[k] != v: fail("%s = %r, want %r" % (k, got[k], v))
print("sandbox-prepull: %s ok" % label)
' "$@"
}

# case_of <label> <expect JSON> [helm flags...]
case_of() {
  local label="$1" want="$2" out; shift 2
  out="$("${H[@]}" "$@")" || fail "$label: the chart render failed"
  analyse "$label" "$want" <<<"$out" || exit 1
}

R='{"requests": {"cpu": "10m", "memory": "16Mi"}, "limits": {"cpu": "10m", "memory": "16Mi"}}'
case_of "defaults" '{"namespace": "aurora-sandboxes", "nodeSelector": null, "tolerations": null, "imagePullSecrets": null,
  "priorityClassName": null, "maxUnavailable": "25%", "resources": '"$R"'}'
case_of "image.registry + image.tag" '{"image": "reg.invalid/x/aurora-sandbox:9.9.9"}' --set image.registry=reg.invalid/x/ --set image.tag=9.9.9
case_of "runner.sandboxImage" '{"image": "reg.invalid/other:1"}' --set runner.sandboxImage=reg.invalid/other:1
case_of "config.runner.image" '{"image": "reg.invalid/cfg:2"}' --set config.runner.image=reg.invalid/cfg:2 --set runner.sandboxImage=reg.invalid/other:1
case_of "runner.k8s.nodeSelector" '{"nodeSelector": {"pool": "sandboxes"}}' --set runner.k8s.nodeSelector.pool=sandboxes
case_of "runner.k8s.tolerations" '{"tolerations": [{"key": "dedicated", "operator": "Exists", "tolerationSeconds": 30}]}' \
  --set 'runner.k8s.tolerations[0].key=dedicated' --set 'runner.k8s.tolerations[0].operator=Exists' \
  --set 'runner.k8s.tolerations[0].tolerationSeconds=30'
case_of "runner.sandboxImagePullSecrets" '{"imagePullSecrets": ["reg-a", "reg-b"]}' --set 'runner.sandboxImagePullSecrets={reg-a,reg-b}'
# placement written in the config block instead of the chart keys reaches the sandbox Pods, so it reaches these too
case_of "config.runner.k8s placement" '{"nodeSelector": {"zone": "a"}, "tolerations": [{"key": "k"}], "imagePullSecrets": ["cfg-secret"]}' \
  --set config.runner.k8s.node_selector.zone=a --set 'config.runner.k8s.tolerations[0].key=k' \
  --set 'config.runner.k8s.image_pull_secrets={cfg-secret}'
case_of "both placement forms" '{"nodeSelector": {"pool": "sandboxes", "zone": "a"}, "imagePullSecrets": ["chart-secret"]}' \
  --set runner.k8s.nodeSelector.pool=sandboxes --set config.runner.k8s.node_selector.zone=a \
  --set 'runner.sandboxImagePullSecrets={chart-secret}' --set 'config.runner.k8s.image_pull_secrets={cfg-secret}'
# the chart always renders the kubernetes backend, whatever the config block says: the DaemonSet follows the render
case_of "config.runner.backend is overridden by the chart" '{}' --set config.runner.backend=podman
case_of "a runtime class stays on sandbox Pods only" '{}' --set runner.k8s.runtimeClass=kata
case_of "sandboxes.namespace" '{"namespace": "other-sandboxes"}' --set sandboxes.namespace=other-sandboxes
case_of "prepull settings" '{"maxUnavailable": 2, "priorityClassName": "low", "resources": {"requests": {"cpu": "20m", "memory": "16Mi"}, "limits": {"cpu": "10m", "memory": "16Mi"}}}' \
  --set runner.prepull.maxUnavailable=2 --set runner.prepull.priorityClassName=low --set runner.prepull.resources.requests.cpu=20m
case_of "runner.prepull.enabled=false" '{"none": true}' --set runner.prepull.enabled=false
case_of "runner.enabled=false" '{"none": true}' --set runner.enabled=false

# --- mutation self-test: each planted violation must fail ---
default_render="$("${H[@]}")" || fail "the default chart render failed"
planted() { # <what> <python statement on the DaemonSet `ds`, its Pod spec `pod` and container `c`>
  local what="$1" change="$2" out
  out="$(python3 -I -c '
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin) if d]
ds = next(d for d in docs if d["kind"] == "DaemonSet" and d["metadata"]["name"].endswith("-sandbox-prepull"))
pod = ds["spec"]["template"]["spec"]
c = pod["containers"][0]
exec(sys.argv[1])
yaml.safe_dump_all(docs, sys.stdout)
' "$change" <<<"$default_render")" || fail "self-test: could not plant $what"
  if analyse "self-test: $what" '{}' <<<"$out" >/dev/null 2>&1; then fail "self-test: $what passed"; fi
}
planted "an aurora.managed label" 'ds["spec"]["template"]["metadata"]["labels"]["aurora.managed"] = "true"'
planted "another image" 'c["image"] = "guard.invalid/other:1"'
planted "privilege escalation" 'c["securityContext"]["allowPrivilegeEscalation"] = True'
planted "a runtime class" 'pod["runtimeClassName"] = "kata"'
planted "a volume" 'pod["volumes"] = [{"name": "t", "emptyDir": {}}]'
echo "sandbox-prepull: self-test ok"
