#!/usr/bin/env bash
# (FIX-334) A table that tests insert into but no production code or migration ever inserts into
# means a feature whose input only exists in tests: the readers pass on seeded rows and nothing
# in the product creates them. `process_watch` never woke an agent for exactly this reason.
#
# Writes are `INSERT INTO` and `COPY … FROM`.
# Tests: `tests/` of every service, crate and connector; all of crates/aurora-testkit; test and
# fixture files below src (`tests/`, `fixtures/`, `tests.rs`, `*_tests.rs`, `testing.rs`,
# `test_fixtures.rs`, `test_support.rs`, `fixtures.rs`); the root tests/ crates; and the SQL in
# scripts/ (psql in shell and Python), these guards aside.
# Production: every other file below a src/ (without its `#[cfg(test)] mod` blocks) and migrations.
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

# What follows the name tells SQL from prose ("insert into the list", "copy it from there").
TABLE = r'\s+"?(?:public\.)?"?([a-z_][a-z0-9_]*)"?\s*'
WRITES = [
    re.compile(r"\binsert\s+into" + TABLE + r"(?=\(|values\b|select\b|default\b|as\b)", re.IGNORECASE),
    re.compile(
        r"\bcopy" + TABLE + r"(?:\([^)]*\)\s*)?from\s+(?=stdin\b|program\b|\\?['\"]|:)",
        re.IGNORECASE,
    ),
]
TEST_FILE = re.compile(r"^(tests|testing|test_fixtures|test_support|fixtures|\w+_tests)\.rs$")
# A top-level `#[cfg(test)] mod x { … }`: rustfmt closes it with the next `}` in column 0.
CFG_TEST_MOD = re.compile(
    r"^#\[cfg\(test\)\]\n(?:#\[[^\n]*\]\n)*(?:pub(?:\([a-z]+\))?\s+)?mod\s+\w+\s*\{$.*?^\}$",
    re.MULTILINE | re.DOTALL,
)


def sql_of(path):
    text = path.read_text(errors="replace")
    # Comment lines never write; a string continuation is only layout.
    comments = ("//", "--") if path.suffix == ".rs" else ("#", "--")
    text = "\n".join(
        line for line in text.splitlines() if not line.lstrip().startswith(comments)
    )
    return text.replace("\\\n", " ")


def tables_in(text):
    return [t.lower() for write in WRITES for t in write.findall(text)]


def files(top, suffixes):
    for path in sorted(top.rglob("*")):
        parts = path.relative_to(top).parts
        if path.suffix in suffixes and path.is_file() and "target" not in parts:
            if "node_modules" not in parts:
                yield path, parts


tests, production = {}, set()


def written_by_tests(path):
    for table in tables_in(sql_of(path)):
        tests.setdefault(table, str(path.relative_to(root)))


for top in ("services", "crates", "connectors"):
    for crate in sorted((root / top).glob("*")):
        for path, parts in files(crate, (".rs", ".sql")):
            in_src = parts[0] == "src"
            is_test = (
                parts[0] == "tests"
                or crate.name == "aurora-testkit"
                or (in_src and bool({"tests", "fixtures"} & set(parts[1:-1])))
                or (in_src and TEST_FILE.match(parts[-1]) is not None)
            )
            if is_test:
                written_by_tests(path)
            elif parts[0] in ("src", "migrations"):
                production.update(tables_in(CFG_TEST_MOD.sub("", sql_of(path))))

for path, _ in files(root / "tests", (".rs", ".sql", ".sh", ".py")):
    written_by_tests(path)
for path, parts in files(root / "scripts", (".sql", ".sh", ".py")):
    if parts[0] != "guards":
        written_by_tests(path)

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
  # Each place tests write from, and each way of writing, must be seen.
  local at sql
  while IFS='|' read -r at sql; do
    mkdir -p "$dir/$(dirname "$at")"
    printf '%b\n' "$sql" >"$dir/$at"
    if check "$dir" 2>/dev/null; then
      echo "test-only-rows self-test: a test-only table passed from $at" >&2
      rm -rf "$dir"
      return 1
    fi
    rm "$dir/$at"
  done <<'CASES'
services/a/tests/bad.rs|q("INSERT INTO\n    ghost (id) VALUES (1)");
services/a/tests/copy.rs|q("COPY ghost (id) FROM STDIN");
crates/aurora-testkit/src/seed.rs|q("INSERT INTO ghost (id) VALUES (1)");
services/a/src/seed_tests.rs|q("INSERT INTO ghost (id) VALUES (1)");
services/a/src/fixtures/seed.rs|q("INSERT INTO ghost (id) VALUES (1)");
connectors/a/tests/seed.rs|q("INSERT INTO ghost (id) VALUES (1)");
tests/e2e/tests/seed.rs|q("INSERT INTO ghost (id) VALUES (1)");
scripts/e2e/seed.sh|psql -c "INSERT INTO ghost (id) VALUES (1)"
scripts/e2e/copy.py|run("\\copy ghost from 'rows.csv'")
CASES
  check "$dir" || { echo "test-only-rows self-test: the cases were not removed" >&2; rm -rf "$dir"; return 1; }
  rm -rf "$dir"
}

if [ "${1:-}" = "--self-test" ]; then
  self_test
  exit
fi
check "${1:-$ROOT}"
