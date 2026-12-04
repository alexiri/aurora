#!/usr/bin/env bash
# (FIX-334) A table that tests insert into but no production code or migration ever inserts into
# means a feature whose input only exists in tests: the readers pass on seeded rows and nothing
# in the product creates them. `process_watch` never woke an agent for exactly this reason.
#
# Tests: services/*/tests, crates/*/tests (and `tests.rs` / `tests/` below src).
# Production: services/*/src, crates/*/src (without their `#[cfg(test)] mod` blocks) and migrations.
# Tables that exist only as test fixtures are listed in test-only-rows.allow.
#
# usage: test-only-rows.sh [--self-test] [root]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ALLOW="$ROOT/scripts/guards/test-only-rows.allow"

check() {
  python3 -I - "$1" "$ALLOW" <<'PY'
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
allowed = {
    line.split("#", 1)[0].strip()
    for line in Path(sys.argv[2]).read_text().splitlines()
} - {""}

# What follows the name tells SQL from prose ("insert into the list").
INSERT = re.compile(
    r'\binsert\s+into\s+"?(?:public\.)?"?([a-z_][a-z0-9_]*)"?\s*(?=\(|values\b|select\b|default\b|as\b)',
    re.IGNORECASE,
)
# A top-level `#[cfg(test)] mod x { … }`: rustfmt closes it with the next `}` in column 0.
CFG_TEST_MOD = re.compile(
    r"^#\[cfg\(test\)\]\n(?:#\[[^\n]*\]\n)*(?:pub(?:\([a-z]+\))?\s+)?mod\s+\w+\s*\{$.*?^\}$",
    re.MULTILINE | re.DOTALL,
)


def sql_of(path):
    text = path.read_text(errors="replace")
    # Comment lines never insert; a Rust string continuation is only layout.
    text = "\n".join(
        line for line in text.splitlines() if not line.lstrip().startswith(("//", "--"))
    )
    return text.replace("\\\n", " ")


tests, production = {}, set()
for top in ("services", "crates"):
    for crate in sorted((root / top).glob("*")):
        for path in sorted(crate.rglob("*")):
            if path.suffix not in (".rs", ".sql") or not path.is_file():
                continue
            parts = path.relative_to(crate).parts
            if parts[0] == "target":
                continue
            is_test = parts[0] == "tests" or (
                parts[0] == "src" and ("tests" in parts[1:-1] or parts[-1] == "tests.rs")
            )
            is_production = not is_test and parts[0] in ("src", "migrations")
            if is_test:
                for table in INSERT.findall(sql_of(path)):
                    tests.setdefault(table.lower(), str(path.relative_to(root)))
            elif is_production:
                text = CFG_TEST_MOD.sub("", sql_of(path))
                production.update(t.lower() for t in INSERT.findall(text))

bad = sorted(set(tests) - production - allowed)
for table in bad:
    print(
        f"test-only-rows: tests insert into `{table}` (e.g. {tests[table]}) but no production "
        "code or migration does: create the row through the real path, or build what should create it",
        file=sys.stderr,
    )
sys.exit(1 if bad else 0)
PY
}

self_test() {
  local dir
  dir="$(mktemp -d)"
  mkdir -p "$dir/services/a/src" "$dir/services/a/tests"
  # Production inserts after an inline test module count; those inside it do not.
  printf '#[cfg(test)]\nmod tests {\n    fn g() { q("INSERT INTO ghost (id) VALUES (1)"); }\n}\nfn f() { q("INSERT INTO made (id) VALUES (1)"); }\n' >"$dir/services/a/src/lib.rs"
  printf 'fn t() { q("INSERT INTO made (id) VALUES (1)"); }\n' >"$dir/services/a/tests/ok.rs"
  check "$dir" || { echo "test-only-rows self-test: a table production inserts into was flagged" >&2; rm -rf "$dir"; return 1; }
  printf 'fn t() { q("INSERT INTO\n    ghost (id) VALUES (1)"); }\n' >"$dir/services/a/tests/bad.rs"
  if check "$dir" 2>/dev/null; then
    echo "test-only-rows self-test: a test-only table passed" >&2
    rm -rf "$dir"
    return 1
  fi
  rm -rf "$dir"
}

if [ "${1:-}" = "--self-test" ]; then
  self_test
  exit
fi
check "${1:-$ROOT}"
