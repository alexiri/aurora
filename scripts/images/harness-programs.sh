#!/usr/bin/env bash
# Copies the pinned harness programs (Claude Code, Codex, Pi, goose, OpenCode) out of a FULL sandbox image, so
# the tests that run them (`aurora-supervisor`: the `conformance` tests and `router_turns`; docs/18 §Skip policy)
# get exactly what the image ships. Prints one `AURORA_<HARNESS>_BIN=<path>` line per program: append them to
# $GITHUB_ENV, or on a developer's machine:
#   scripts/images/harness-programs.sh <image> <new directory> >programs.env
#   set -a; . ./programs.env; set +a
#   scripts/dev/test.sh <lane> rust -p aurora-supervisor --test conformance
# Pi and the tests' MCP server need Node.js 22.19 or newer on PATH. Runs nothing from the image but `--version`.
set -euo pipefail
image="${1:?usage: harness-programs.sh <image> <new directory>}"
dir="${2:?usage: harness-programs.sh <image> <new directory>}"
[ ! -e "$dir" ] || { echo "FAIL: $dir exists already" >&2; exit 1; }
mkdir -p "$dir"
dir="$(cd "$dir" && pwd)"
container="$(podman create "$image")"
trap 'podman rm "$container" >/dev/null' EXIT
podman cp "$container:/opt/aurora/harness/." "$dir"

program() { # <variable> <path under the harness directory>
  local version
  version="$("$dir/$2" --version)" || { echo "FAIL: $2 of $image does not start here" >&2; exit 1; }
  echo "$2: $version" >&2
  echo "$1=$dir/$2"
}
program AURORA_CLAUDE_BIN claude-code/node_modules/.bin/claude
program AURORA_CODEX_BIN codex/codex
program AURORA_PI_BIN pi/node_modules/.bin/pi
program AURORA_GOOSE_BIN goose/goose
program AURORA_OPENCODE_BIN opencode/opencode
