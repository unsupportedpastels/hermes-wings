#!/usr/bin/env bash
# The macOS checks, one step per call. The CI workflow and the maintainer's own Mac both run
# this script, so the two cannot differ. It works from the repository root and uses the
# cargo and node it finds on PATH.
set -euo pipefail

# Step, time limit in minutes, name. The caller enforces the limit; steps without one of
# their own have the limit of the whole job.
STEPS="\
fmt|45|Check formatting
clippy|45|Clippy
docs|45|Build workspace docs
lib-tests|20|Test library crates
build|45|Build release binary
smoke|3|Smoke-check startup
app-tests-1|30|Test wings-app, part 1 of 3
app-tests-2|30|Test wings-app, part 2 of 3
app-tests-3|30|Test wings-app, part 3 of 3"

usage() {
  echo "Usage: tools/ci-macos.sh <step>"
  echo "       tools/ci-macos.sh --list    (step|limit in minutes|name)"
  echo "Steps, in order:"
  printf '%s\n' "$STEPS" | awk -F'|' '{ printf "  %-12s %s\n", $1, $3 }'
}

cd "$(dirname "${BASH_SOURCE[0]}")/.."

case "${1:-}" in
  --list)
    printf '%s\n' "$STEPS"
    ;;
  fmt)
    cargo fmt --all -- --check
    ;;
  clippy)
    cargo clippy --workspace --all-targets --no-deps --locked -- -D warnings
    ;;
  docs)
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
    ;;
  lib-tests)
    # Some tests hold many local connections at once; macOS allows 256 open files by default.
    ulimit -Sn 2048
    cargo test --workspace --exclude wings-app --locked --no-fail-fast
    ;;
  build)
    cargo build --release -p wings-app --locked
    ;;
  smoke)
    app="${CARGO_TARGET_DIR:-./target}/release/hermes-wings"
    iso="$(mktemp -d)"
    trap 'rm -rf "$iso"' EXIT
    mkdir -p "$iso/home" "$iso/tmp"
    HOME="$iso/home" TMPDIR="$iso/tmp" "$app" --check-startup
    HOME="$iso/home" TMPDIR="$iso/tmp" "$app" --check-startup \
      --fixture fixtures/golden-state.json --state transcript-rich-dark
    ;;
  app-tests-[123])
    filters="$(bash tools/app-test-part.sh "${1##*-}")"
    # The filters are separate words on purpose.
    # shellcheck disable=SC2086
    cargo test -p wings-app --locked --no-fail-fast -- --test-threads=1 $filters
    ;;
  -h | --help)
    usage
    ;;
  *)
    usage >&2
    exit 2
    ;;
esac
