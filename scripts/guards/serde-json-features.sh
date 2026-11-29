#!/usr/bin/env bash
# Architecture guard: the two serde_json features that change what JSON means to this workspace.
#
# `arbitrary_precision` stays off in everything the workspace builds. With it on, serde_json hands
# every number to a visitor as an object with one private member, so the strict reader
# (aurora_policy::json) would read numbers as objects: no condition on a number in a request body
# would mean what it says. The gateway uses it, and so does the API through the registry's checks.
#
# `preserve_order` is on in every production binary (D-530): a `Map` keeps the order it was written
# in, and the tests must build what production builds. Cargo unifies features per build, so each
# binary's own tree is looked at, without dev dependencies: otherwise one image could fall back to
# sorted maps while the tests, which build more together, never would. (Code that hashes, signs or
# compares JSON as text sorts it itself: aurora_core::canonical_json.)
#
# Any crate in a tree can switch a feature on for all of them: features are unified.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

fail() {
    echo "serde-json-features: FAIL — $*" >&2
    exit 1
}

# features <cargo tree arguments>: the tree of serde_json's features. It lists the enabled ones one
# by one; `std` is always there. Without it the output is not what this guard reads, and a silent
# pass would be worth nothing.
features() {
    local tree
    tree=$(cargo tree --locked "$@" -i serde_json)
    grep -q 'serde_json feature "std"' <<<"$tree" ||
        fail "cargo tree $* lists no serde_json features (update the guard)"
    printf '%s\n' "$tree"
}

has() { grep -q "serde_json feature \"$2\"" <<<"$1"; }

# arbitrary_precision: nowhere in what the workspace builds.
tree=$(features --workspace -e features,no-dev)
if has "$tree" arbitrary_precision; then
    echo "serde-json-features: FAIL — serde_json/arbitrary_precision is enabled in the workspace's dependency tree:" >&2
    grep -A6 'serde_json feature "arbitrary_precision"' <<<"$tree" >&2
    exit 1
fi
# And not through a dev dependency either, now that the tests are held to production's features.
tree=$(features --workspace -e features)
has "$tree" arbitrary_precision && fail "serde_json/arbitrary_precision is enabled in the tests' dependency tree"
has "$tree" preserve_order || fail "serde_json/preserve_order is off in the tests' dependency tree"

# preserve_order: in the own tree of every package with a binary (the test helpers aside), which is
# what its image builds. A new binary is picked up by itself.
binaries=$(cargo metadata --locked --no-deps --format-version 1 | python3 -I -c '
import json, sys
for p in json.load(sys.stdin)["packages"]:
    if p["name"] != "aurora-testkit" and any("bin" in t["kind"] for t in p["targets"]):
        print(p["name"])
')
checked=0
for package in $binaries; do
    tree=$(features -p "$package" -e features,no-dev)
    has "$tree" preserve_order ||
        fail "serde_json/preserve_order is off in the production build of $package (declare serde_json as { workspace = true })"
    checked=$((checked + 1))
done
# Fewer means the list is not what this guard reads.
[ "$checked" -ge 10 ] || fail "only $checked binaries found (update the guard)"

echo "serde-json-features: ok (preserve_order in $checked production binaries, arbitrary_precision off)"
