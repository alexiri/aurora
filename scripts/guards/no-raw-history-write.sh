#!/usr/bin/env bash
# FIX-301 (D-521): the dashboard writes the address in one place, web/src/lib/url-state.ts `writeUrl`. A direct
# history.pushState / history.replaceState anywhere else in web/src fails: such a write usually passes
# window.history.state, which carries Next's own marker, so the router skips it and useSearchParams goes stale.
# web/tests and web/e2e are not scanned.
#   1. self-test with a planted tree: a file outside the helper fails, the helper itself passes.
#   2. web/src.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

HELPER="web/src/lib/url-state.ts"
REASON="write the address through writeUrl in lib/url-state.ts: Next ignores a write that carries its own history state, so useSearchParams goes stale"

fail() { echo "no-raw-history-write: FAIL: $*" >&2; exit 1; }

# scan <tree>: prints `file:line: reason` for every raw write under <tree>/web/src; non-zero when there is one.
scan() {
  local tree="$1" hits status=0
  [ -d "$tree/web/src" ] || { echo "no-raw-history-write: no web/src under $tree" >&2; return 2; }
  hits="$(cd "$tree" && grep -rnE 'history(\?)?\.(pushState|replaceState)[[:space:]]*\(' web/src)" || status=$?
  [ "$status" -le 1 ] || return "$status"
  hits="$(printf '%s\n' "$hits" | grep -v "^$HELPER:" || true)"
  [ -n "$hits" ] || return 0
  printf '%s\n' "$hits" | while IFS=: read -r file line _; do
    echo "$file:$line: $REASON"
  done
  return 1
}

# 1. behaviour (self-test with a planted tree)
planted="$(mktemp -d)"
trap 'rm -rf "$planted"' EXIT
mkdir -p "$planted/web/src/lib" "$planted/web/tests"
printf 'window.history.pushState(null, "", url);\nwindow.history.replaceState(null, "", url);\n' >"$planted/$HELPER"
printf 'window.history.replaceState(null, "", "/");\n' >"$planted/web/tests/allowed.test.ts"
scan "$planted" >/dev/null || fail "self-test: the helper itself (or a file under web/tests) was reported"
for call in 'window.history.replaceState(window.history.state, "", url);' 'history.pushState(null, "", url);' 'window.history?.replaceState (null, "", url);'; do
  printf '// planted\n%s\n' "$call" >"$planted/web/src/planted.tsx"
  if out="$(scan "$planted")"; then fail "self-test: a planted write outside the helper passed: $call"; fi
  case "$out" in
    "web/src/planted.tsx:2: $REASON") ;;
    *) fail "self-test: the report does not name the file, line and reason: $out" ;;
  esac
done

# 2. the dashboard
scan "$ROOT" >&2 || fail "a raw history write in web/src (see above)"

echo "no-raw-history-write: ok"
