#!/usr/bin/env bash
# Tests the scripts that the built-in gitlab package ships in its skills
# (plugins/builtin/gitlab/skills/gitlab/*/scripts), with no network: a stub `aurora-agent` first on
# PATH answers from the fixtures in scripts/plugins/fixtures/gitlab/ (every value is made up, the
# fields are the ones GitLab's merge request, discussion, pipeline and search answers carry) and logs
# its arguments. Needs bash and jq.
#
#   bash scripts/plugins/gitlab_skills_test.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SK="$ROOT/plugins/builtin/gitlab/skills/gitlab"
FIX="$ROOT/scripts/plugins/fixtures/gitlab"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/bin"
export STUB_FIX="$FIX" STUB_LOG="$WORK/calls.log"
: > "$STUB_LOG"

# The stub: `aurora-agent call gitlab <operation> [name=value ...] [--all] [--raw]`.
cat > "$WORK/bin/aurora-agent" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$STUB_LOG"
[ "${1:-}" = call ] && [ "${2:-}" = gitlab ] || { echo "stub: not a gitlab call: $*" >&2; exit 2; }
op=$3
case " $* " in *" --raw "*) ;; *) echo "stub: --raw missing: $*" >&2; exit 2 ;; esac
if [ -n "${STUB_FAIL:-}" ]; then echo "stub: forced failure" >&2; exit 1; fi
if [ "$op" = list_pipelines ] && [ -n "${STUB_NO_PIPELINE:-}" ]; then echo '[]'; exit 0; fi
[ -f "$STUB_FIX/$op.json" ] || { echo "stub: no fixture for $op" >&2; exit 1; }
cat "$STUB_FIX/$op.json"
STUB
chmod +x "$WORK/bin/aurora-agent"
export PATH="$WORK/bin:$PATH"

fails=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1" >&2; fails=$((fails + 1)); }
expect_has() { # name, needle, text
  if grep -qF -- "$2" <<<"$3"; then ok "$1"; else bad "$1: missing '$2' in:"; echo "$3" >&2; fi
}
expect_lacks() { # name, needle, text
  if grep -qF -- "$2" <<<"$3"; then bad "$1: '$2' should not be in:"; echo "$3" >&2; else ok "$1"; fi
}

REVIEW="$SK/gitlab-review-merge-request/scripts/mr-review-pack"
TICKET="$SK/gitlab-ticket-merge-requests/scripts/ticket-mrs"

# --- the scripts are executable and clean ---------------------------------------------------------
for f in "$REVIEW" "$TICKET"; do
  [ -x "$f" ] || bad "not executable: $f"
done
if command -v shellcheck >/dev/null 2>&1; then
  if shellcheck "$REVIEW" "$TICKET"; then ok "shellcheck"; else bad "shellcheck"; fi
else
  echo "skip shellcheck (not installed)"
fi
if grep -nE '\bcurl\b|wget' "$REVIEW" "$TICKET" | grep -vE '^[^:]*:[0-9]+:#' >/dev/null; then
  bad "a script calls the network itself (only aurora-agent may)"
else
  ok "no script calls curl"
fi

# --- mr-review-pack -------------------------------------------------------------------------------
out=$("$REVIEW" 7 12)
expect_has "review: title" "# !12 ABC-123: speed up the loader" "$out"
expect_has "review: head commit" "head commit: 0123456789abcdef0123456789abcdef01234567" "$out"
expect_has "review: description" "Refs ABC-123" "$out"
expect_has "review: changed file" $'changed\tsrc/loader.rs' "$out"
expect_has "review: added file" $'added\tdocs/new.md' "$out"
expect_has "review: renamed file" $'renamed\tnew/a.txt (was old/a.txt)' "$out"
expect_has "review: diff body" "+    fast();" "$out"
expect_has "review: open thread on its line" "- OPEN src/loader.rs:2 (discussion d1)" "$out"
expect_has "review: a comment, one line" "bob: Why not cache this? The loader runs often." "$out"
expect_has "review: resolved thread" "- resolved (discussion d2)" "$out"
expect_lacks "review: system notes left out" "added 1 commit" "$out"
expect_lacks "review: a plain comment is not a thread" "a plain comment" "$out"
expect_has "review: pipeline" "pipeline 555: failed" "$out"
expect_has "review: failed job" "failed: unit (stage test) job 802" "$out"
expect_has "review: allowed to fail" "failed: lint (stage test) job 803 [allowed to fail]" "$out"
expect_lacks "review: a passed job is not listed" "build (stage" "$out"
calls=$(cat "$STUB_LOG")
expect_has "review: paged diffs" "call gitlab get_merge_request_diffs project=7 iid=12 per_page=100 --all --raw" "$calls"
expect_has "review: pipeline of the head commit" "call gitlab list_pipelines project=7 sha=0123456789abcdef0123456789abcdef01234567 per_page=1 --raw" "$calls"
cut=$("$REVIEW" 7 12 2 | sed -n '/^## Diffs/,/^## Discussions/p')
expect_has "review: a long diff is cut and says so" "[cut here: more than 2 lines" "$cut"
nopipe=$(STUB_NO_PIPELINE=1 "$REVIEW" 7 12)
expect_has "review: no pipeline" "(no pipeline ran for 0123456789abcdef0123456789abcdef01234567)" "$nopipe"
if "$REVIEW" 7 >/dev/null 2>&1; then bad "review: missing iid is an error"; else ok "review: missing iid is an error"; fi
if "$REVIEW" seven 12 >/dev/null 2>&1; then bad "review: a non-number is refused"; else ok "review: a non-number is refused"; fi
if STUB_FAIL=1 "$REVIEW" 7 12 >/dev/null 2>&1; then bad "review: a failed call fails the script"; else ok "review: a failed call fails the script"; fi

# --- ticket-mrs -----------------------------------------------------------------------------------
: > "$STUB_LOG"
out=$("$TICKET" 42 ABC-123)
expect_has "ticket: the listed merge request" $'opened\t7\t!12\tABC-123: speed up the loader\thttps://gitlab.example/g/p/-/merge_requests/12' "$out"
expect_has "ticket: found by the search only (branch name)" $'closed\t11\t!8\tRename' "$out"
expect_has "ticket: a lower-case key in a description" $'merged\t9\t!5\tFix tests' "$out"
expect_lacks "ticket: a longer key is not this one" "ABC-1234" "$out"
n=$(grep -c $'^opened\t7\t!12' <<<"$out")
if [ "$n" = 1 ]; then ok "ticket: a merge request in both answers is printed once"; else bad "ticket: printed $n times"; fi
calls=$(cat "$STUB_LOG")
expect_has "ticket: list call" "call gitlab list_group_merge_requests group=42 search=ABC-123 state=all per_page=100 --all --raw" "$calls"
expect_has "ticket: search call" "call gitlab search_group group=42 scope=merge_requests search=ABC-123 per_page=100 --all --raw" "$calls"
expect_has "ticket: a state is passed on" "state=opened" "$("$TICKET" 42 ABC-123 opened >/dev/null; cat "$STUB_LOG")"
# The state filters the group search's answer too (it takes no state of its own).
merged=$("$TICKET" 42 ABC-123 merged)
expect_has "ticket: merged keeps a merged merge request found by the search" $'merged\t9\t!5\tFix tests' "$merged"
expect_lacks "ticket: merged leaves out an opened one" $'opened\t' "$merged"
expect_lacks "ticket: merged leaves out a closed one" $'closed\t' "$merged"
opened=$("$TICKET" 42 ABC-123 opened)
expect_has "ticket: opened keeps the opened one" $'opened\t7\t!12' "$opened"
expect_lacks "ticket: opened leaves out a merged one" $'merged\t' "$opened"
for bad_args in "x ABC-123" "42 abc" "42 ABC-123 maybe" "42"; do
  # shellcheck disable=SC2086
  if "$TICKET" $bad_args >/dev/null 2>&1; then bad "ticket: refused '$bad_args'"; else ok "ticket: refused '$bad_args'"; fi
done

if [ "$fails" -ne 0 ]; then
  echo "$fails failed" >&2
  exit 1
fi
echo "all passed"
