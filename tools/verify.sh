#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SKIP_CARGO=0
ONLINE=0

usage() {
  cat <<'EOF'
Usage: tools/verify.sh [--skip-cargo] [--online] [--root DIR]

Runs Wings verification gates:
  1. tools/check_gates.py
  2. tools/gen_design.py --check (if present and generated.rs is initialized)
  3. cargo check --workspace [--offline]
  4. cargo test --workspace [--offline] (wings-app with one test at a time)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-cargo)
      SKIP_CARGO=1
      shift
      ;;
    --online)
      ONLINE=1
      shift
      ;;
    --root)
      if [[ $# -lt 2 ]]; then
        echo "verify.sh: --root requires a directory argument" >&2
        exit 2
      fi
      if [[ -z "$2" ]]; then
        echo "verify.sh: --root must not be empty" >&2
        exit 2
      fi
      ROOT_DIR="$(cd -- "$2" && pwd)"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "verify.sh: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

passed=0
failed=0
skipped=0

gates_status="skip"
gate_errors=0
gate_warnings=0
design_status="skip"
cargo_check_status="skip"
cargo_test_status="skip"

run_cargo() {
  local use_systemd=0
  if command -v systemd-run >/dev/null 2>&1; then
    if command -v timeout >/dev/null 2>&1; then
      if timeout 5 systemd-run --user --scope --quiet -p MemoryMax=12G true >/dev/null 2>&1; then
        use_systemd=1
      fi
    elif systemd-run --user --scope --quiet -p MemoryMax=12G true >/dev/null 2>&1; then
      use_systemd=1
    fi
  fi

  if [[ "$use_systemd" -eq 1 ]]; then
    (cd "$ROOT_DIR" && systemd-run --user --scope -p MemoryMax=12G -- cargo "$@")
  else
    (cd "$ROOT_DIR" && CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo "$@")
  fi
}

echo "==> [1/4] check_gates.py"
gates_output=""
gates_rc=0
if gates_output="$(python3 -B "$ROOT_DIR/tools/check_gates.py" --root "$ROOT_DIR" 2>&1)"; then
  gates_rc=0
else
  gates_rc=$?
fi
printf '%s\n' "$gates_output"
if [[ "$gates_output" =~ \(([0-9]+)\ errors,\ ([0-9]+)\ warnings ]]; then
  gate_errors="${BASH_REMATCH[1]}"
  gate_warnings="${BASH_REMATCH[2]}"
fi
if [[ "$gates_rc" -eq 0 ]]; then
  gates_status="pass"
  passed=$((passed + 1))
else
  gates_status="fail"
  failed=$((failed + 1))
fi

echo "==> [2/4] gen_design.py --check"
GEN_FILE="$ROOT_DIR/crates/wings-tokens/src/generated.rs"
gen_initialized=0
if [[ -s "$GEN_FILE" ]] \
  && grep -qE '(pub (const|struct|fn|mod|enum|static)|// @generated)' "$GEN_FILE" \
  && ! grep -qiE 'uninitialized|placeholder stub|TODO: generate' "$GEN_FILE"; then
  gen_initialized=1
fi
if [[ -f "$ROOT_DIR/tools/gen_design.py" && "$gen_initialized" -eq 1 ]]; then
  if (cd "$ROOT_DIR" && python3 -B "$ROOT_DIR/tools/gen_design.py" --check); then
    design_status="pass"
    passed=$((passed + 1))
  else
    design_status="fail"
    failed=$((failed + 1))
  fi
else
  echo "skipped (tools/gen_design.py missing or crates/wings-tokens/src/generated.rs not initialized)"
  skipped=$((skipped + 1))
fi

cargo_flags=(--workspace)
if [[ "$ONLINE" -eq 0 ]]; then
  cargo_flags+=(--offline)
fi

if [[ "$SKIP_CARGO" -eq 1 ]]; then
  echo "==> [3/4] cargo check (skipped via --skip-cargo)"
  echo "==> [4/4] cargo test (skipped via --skip-cargo)"
  skipped=$((skipped + 2))
else
  echo "==> [3/4] cargo check ${cargo_flags[*]}"
  if [[ ! -f "$ROOT_DIR/Cargo.toml" ]]; then
    echo "error: Cargo.toml not found at $ROOT_DIR/Cargo.toml" >&2
    cargo_check_status="fail"
    failed=$((failed + 1))
    echo "==> [4/4] cargo test (skipped because cargo check failed)"
    skipped=$((skipped + 1))
  elif run_cargo check "${cargo_flags[@]}"; then
    cargo_check_status="pass"
    passed=$((passed + 1))
    echo "==> [4/4] cargo test ${cargo_flags[*]}"
    # wings-app tests share process-wide state and cannot run next to each other.
    if run_cargo test "${cargo_flags[@]}" --exclude wings-app \
      && run_cargo test -p wings-app "${cargo_flags[@]:1}" -- --test-threads=1; then
      cargo_test_status="pass"
      passed=$((passed + 1))
    else
      cargo_test_status="fail"
      failed=$((failed + 1))
    fi
  else
    cargo_check_status="fail"
    failed=$((failed + 1))
    echo "==> [4/4] cargo test (skipped because cargo check failed)"
    skipped=$((skipped + 1))
  fi
fi

total=$((passed + failed + skipped))
if [[ "$failed" -eq 0 ]]; then
  overall_status="PASS"
  exit_code=0
else
  overall_status="FAIL"
  exit_code=1
fi

printf 'VERIFY_SUMMARY status=%s exit_code=%d total=%d passed=%d failed=%d skipped=%d gates=%s gate_errors=%d gate_warnings=%d design=%s cargo_check=%s cargo_test=%s\n' \
  "$overall_status" "$exit_code" "$total" "$passed" "$failed" "$skipped" \
  "$gates_status" "$gate_errors" "$gate_warnings" \
  "$design_status" "$cargo_check_status" "$cargo_test_status"

exit "$exit_code"
