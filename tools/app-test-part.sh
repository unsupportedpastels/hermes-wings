#!/usr/bin/env bash
# Prints the `cargo test` filters for one of the three parts of the wings-app tests.
# This is the only place that says which test is in which part. Part 2 skips what part 1
# selects, and part 3 runs all the rest, so every test runs exactly once and a new test
# needs no change here.
set -euo pipefail

first="menu_gate:: approval_glue:: right_panel::"
second="workspace:: live_client:: live_project::"

skip() {
  local filter
  for filter in "$@"; do printf ' --skip %s' "$filter"; done
}

# The lists are split into words on purpose.
# shellcheck disable=SC2086
case "${1:-}" in
  1) printf '%s\n' "$first" ;;
  2) printf '%s%s\n' "$second" "$(skip $first)" ;;
  3) all="$(skip $first $second)"; printf '%s\n' "${all# }" ;;
  *) echo "Usage: tools/app-test-part.sh <1|2|3>" >&2; exit 2 ;;
esac
