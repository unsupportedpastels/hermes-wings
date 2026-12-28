# shellcheck shell=bash
# Sandboxed test run.
# Sourced by tools/mac-build-wings.sh, which sets every variable used here.

# Tests that start a mock gateway with `node` and cannot run without it. Every
# other test that uses Node checks for it and passes over those steps itself.
NODE_ONLY_TESTS=(
  live_client::refetch_tests::repair_tests::
  live_client::refetch_tests::refetch_rules_and_1760_chat_metrics
)

node_runs_in_sandbox() {
  sandbox-exec "${SB_ARGS[@]}" env HOME="$ISO_HOME" TMPDIR="$SHORT_TMP" "$1" --version >/dev/null 2>&1
}

# Puts a working `node` on TEST_PATH: an installed one, else a copy of the
# bundled helper. Without either, fills TEST_SKIPS and says what is left out.
select_test_node() {
  local cand name
  for cand in "$(command -v node 2>/dev/null || true)" /opt/homebrew/bin/node /usr/local/bin/node; do
    if [[ -n "$cand" && -x "$cand" ]] && node_runs_in_sandbox "$cand"; then
      echo "==> tests use node: $cand"
      TEST_PATH="$TEST_PATH:$(dirname -- "$cand")"
      return 0
    fi
  done
  for cand in "$HELPER_BIN" "$TEMPLATE_DIR/$TEMPLATE_APP_NAME/Contents/Helpers/phoenix-node" "$TEMPLATE_DIR"/*.app/Contents/Helpers/phoenix-node; do
    if [[ -f "$cand" ]]; then
      mkdir -p "$SHORT_TMP/node-bin"
      cp "$cand" "$SHORT_TMP/node-bin/node"
      if node_runs_in_sandbox "$SHORT_TMP/node-bin/node"; then
        echo "==> tests use a temporary copy of the bundled node: $cand"
        TEST_PATH="$SHORT_TMP/node-bin:$TEST_PATH"
        return 0
      fi
      rm -f "$SHORT_TMP/node-bin/node"
    fi
  done
  NODE_MISSING=1
  for name in "${NODE_ONLY_TESTS[@]}"; do
    TEST_SKIPS+=(--skip "$name")
  done
  print_node_skip_note
}

print_node_skip_note() {
  echo "SKIPPED: node was not found, so these tests are left out: ${NODE_ONLY_TESTS[*]}"
  echo "         Other tests leave out their Node steps. Install Node.js 22 or newer, or pass --helper-bin or --template-dir, to run them."
}

run_tests() {
  local status=0 runner_var summary
  NODE_MISSING=0
  TEST_SKIPS=()
  TEST_PATH="$PATH"
  echo "==> cargo test --workspace ($TARGET_TRIPLE, isolated HOME/HERMES_HOME)"
  if [[ "$USE_OFFLINE" -eq 0 ]]; then
    echo "==> pre-fetching Cargo dependencies before entering sandbox ($TARGET_TRIPLE)"
    CARGO_FETCH_ARGS=(--target "$TARGET_TRIPLE")
    if [[ "$LOCKED_FLAG" -eq 1 ]]; then
      CARGO_FETCH_ARGS+=(--locked)
    fi
    (cd "$SRC_DIR" && env -u CARGO_NET_OFFLINE \
      HOME="$ISO_HOME" \
      CFFIXED_USER_HOME="$ISO_HOME" \
      HERMES_HOME="$ISO_HERMES_HOME" \
      XDG_CONFIG_HOME="$ISO_XDG_CONFIG" \
      XDG_DATA_HOME="$ISO_XDG_DATA" \
      XDG_CACHE_HOME="$ISO_XDG_CACHE" \
      TMPDIR="$SHORT_TMP" \
      CARGO_HOME="$CARGO_DIR" \
      CARGO_TARGET_DIR="$TARGET_DIR" \
      PATH="$PATH" \
      cargo fetch "${CARGO_FETCH_ARGS[@]}")
  fi
  SB_ROOT="$(canonicalize_sb_path "$SRC_DIR")"
  SB_TARGET="$(canonicalize_sb_path "$TARGET_DIR")"
  SB_SCRATCH="$(canonicalize_sb_path "$SHORT_TMP")"
  SB_HOME_ISO="$(canonicalize_sb_path "$ISO_HOME")"
  SB_HERMES_ISO="$(canonicalize_sb_path "$ISO_HERMES_HOME")"
  SB_XDG_CONFIG="$(canonicalize_sb_path "$ISO_XDG_CONFIG")"
  SB_XDG_DATA="$(canonicalize_sb_path "$ISO_XDG_DATA")"
  SB_XDG_CACHE="$(canonicalize_sb_path "$ISO_XDG_CACHE")"
  SB_CARGO_HOME="$(canonicalize_sb_path "$CARGO_DIR")"
  SB_REAL_HOME="$(canonicalize_sb_path "$REAL_HOME")"
  SB_REAL_HERMES="$(canonicalize_sb_path "$REAL_HOME/.hermes")"
  SB_REAL_KEYCHAIN="$(canonicalize_sb_path "$REAL_HOME/Library/Keychains")"
  for sb_var in SB_ROOT SB_TARGET SB_SCRATCH SB_HOME_ISO SB_HERMES_ISO SB_XDG_CONFIG SB_XDG_DATA SB_XDG_CACHE SB_CARGO_HOME SB_REAL_HOME SB_REAL_HERMES SB_REAL_KEYCHAIN; do
    if [[ -z "${!sb_var}" || "${!sb_var}" == "/" ]]; then
      echo "mac-build-wings: refusing invalid sandbox parameter $sb_var='${!sb_var}'" >&2
      exit 1
    fi
  done
  for sb_cand in \
    "ROOT:$SB_ROOT" \
    "TARGET:$SB_TARGET" \
    "SCRATCH:$SB_SCRATCH" \
    "HOME_ISO:$SB_HOME_ISO" \
    "HERMES_ISO:$SB_HERMES_ISO" \
    "XDG_CONFIG:$SB_XDG_CONFIG" \
    "XDG_DATA:$SB_XDG_DATA" \
    "XDG_CACHE:$SB_XDG_CACHE" \
    "CARGO_HOME:$SB_CARGO_HOME"; do
    sb_cand_label="${sb_cand%%:*}"
    sb_cand_path="${sb_cand#*:}"
    assert_disjoint_path "$sb_cand_label" "$sb_cand_path" "REAL_HERMES" "$SB_REAL_HERMES"
    assert_disjoint_path "$sb_cand_label" "$sb_cand_path" "REAL_KEYCHAIN" "$SB_REAL_KEYCHAIN"
  done
  for sb_sub in "HERMES_ISO:$SB_HERMES_ISO" "XDG_CONFIG:$SB_XDG_CONFIG" "XDG_DATA:$SB_XDG_DATA" "XDG_CACHE:$SB_XDG_CACHE"; do
    sb_sub_label="${sb_sub%%:*}"
    sb_sub_path="${sb_sub#*:}"
    if [[ "$sb_sub_path" != "$SB_HOME_ISO"/* ]]; then
      echo "mac-build-wings: refusing isolated dir outside HOME_ISO: $sb_sub_label ($sb_sub_path) not under $SB_HOME_ISO" >&2
      exit 1
    fi
  done
  SB_ARGS=(
    -f "$SANDBOX_PROFILE"
    -D "ROOT=$SB_ROOT"
    -D "TARGET=$SB_TARGET"
    -D "SCRATCH=$SB_SCRATCH"
    -D "HOME_ISO=$SB_HOME_ISO"
    -D "CARGO_HOME=$SB_CARGO_HOME"
    -D "REAL_HOME=$SB_REAL_HOME"
    -D "REAL_HERMES=$SB_REAL_HERMES"
    -D "REAL_KEYCHAIN=$SB_REAL_KEYCHAIN"
  )
  if [[ -n "$DENY_CACHE_DIR" ]]; then
    SB_HOST_CACHE="$(canonicalize_sb_path "$DENY_CACHE_DIR")"
    if [[ -z "$SB_HOST_CACHE" || "$SB_HOST_CACHE" == "/" ]]; then
      echo "mac-build-wings: refusing invalid --deny-cache-dir '$DENY_CACHE_DIR'" >&2
      exit 1
    fi
    assert_disjoint_path "HOST_CACHE" "$SB_HOST_CACHE" "REAL_HERMES" "$SB_REAL_HERMES"
    assert_disjoint_path "HOST_CACHE" "$SB_HOST_CACHE" "REAL_KEYCHAIN" "$SB_REAL_KEYCHAIN"
    SB_ARGS+=(-D "HOST_CACHE=$SB_HOST_CACHE")
  fi
  # Pass the Rust toolchain sysroot/bin (and optional xcrun Metal shim) as
  # read-only allow paths so defaults hosted under a denied cache prefix
  # remain readable while the rest of that cache stays blocked.
  RUSTC_SYSROOT=""
  if command -v rustc >/dev/null 2>&1; then
    RUSTC_SYSROOT="$(rustc --print sysroot 2>/dev/null || true)"
  fi
  if [[ -n "$RUSTC_SYSROOT" ]]; then
    SB_TOOLCHAIN="$(canonicalize_sb_path "$RUSTC_SYSROOT")"
    if [[ -n "$SB_TOOLCHAIN" && "$SB_TOOLCHAIN" != "/" ]]; then
      assert_disjoint_path "TOOLCHAIN" "$SB_TOOLCHAIN" "REAL_HERMES" "$SB_REAL_HERMES"
      assert_disjoint_path "TOOLCHAIN" "$SB_TOOLCHAIN" "REAL_KEYCHAIN" "$SB_REAL_KEYCHAIN"
      SB_ARGS+=(-D "TOOLCHAIN=$SB_TOOLCHAIN")
      # Call the toolchain directly: rustup's proxies would try to write to ~/.rustup.
      if [[ -x "$SB_TOOLCHAIN/bin/cargo" && -x "$SB_TOOLCHAIN/bin/rustc" ]]; then
        TEST_PATH="$SB_TOOLCHAIN/bin:$TEST_PATH"
      fi
    fi
  fi
  EFFECTIVE_TOOLCHAIN_BIN="$TOOLCHAIN_BIN"
  if [[ -z "$EFFECTIVE_TOOLCHAIN_BIN" ]]; then
    CARGO_PATH="$(command -v cargo 2>/dev/null || true)"
    if [[ -n "$CARGO_PATH" ]]; then
      EFFECTIVE_TOOLCHAIN_BIN="$(dirname -- "$CARGO_PATH")"
    fi
  fi
  if [[ -n "$EFFECTIVE_TOOLCHAIN_BIN" && -d "$EFFECTIVE_TOOLCHAIN_BIN" ]]; then
    SB_TOOLCHAIN_BIN="$(canonicalize_sb_path "$EFFECTIVE_TOOLCHAIN_BIN")"
    if [[ -n "$SB_TOOLCHAIN_BIN" && "$SB_TOOLCHAIN_BIN" != "/" ]]; then
      assert_disjoint_path "TOOLCHAIN_BIN" "$SB_TOOLCHAIN_BIN" "REAL_HERMES" "$SB_REAL_HERMES"
      assert_disjoint_path "TOOLCHAIN_BIN" "$SB_TOOLCHAIN_BIN" "REAL_KEYCHAIN" "$SB_REAL_KEYCHAIN"
      SB_ARGS+=(-D "TOOLCHAIN_BIN=$SB_TOOLCHAIN_BIN")
    fi
  fi
  if [[ -n "$SHIM_DIR" && -d "$SHIM_DIR" ]]; then
    SB_SHIM_DIR="$(canonicalize_sb_path "$SHIM_DIR")"
    if [[ -n "$SB_SHIM_DIR" && "$SB_SHIM_DIR" != "/" ]]; then
      assert_disjoint_path "SHIM_DIR" "$SB_SHIM_DIR" "REAL_HERMES" "$SB_REAL_HERMES"
      assert_disjoint_path "SHIM_DIR" "$SB_SHIM_DIR" "REAL_KEYCHAIN" "$SB_REAL_KEYCHAIN"
      SB_ARGS+=(-D "SHIM_DIR=$SB_SHIM_DIR")
    fi
  fi
  DARWIN_USER_CACHE="$(getconf DARWIN_USER_CACHE_DIR 2>/dev/null || true)"
  if [[ -n "$DARWIN_USER_CACHE" && -d "$DARWIN_USER_CACHE" ]]; then
    SB_DARWIN_CACHE="$(canonicalize_sb_path "$DARWIN_USER_CACHE")"
    if [[ "$SB_DARWIN_CACHE" == /private/var/folders/*/*/* ]]; then
      assert_disjoint_path "DARWIN_CACHE" "$SB_DARWIN_CACHE" "REAL_HOME" "$SB_REAL_HOME"
      assert_disjoint_path "DARWIN_CACHE" "$SB_DARWIN_CACHE" "ROOT" "$SB_ROOT"
      SB_ARGS+=(-D "DARWIN_CACHE=$SB_DARWIN_CACHE")
    fi
  fi
  SB_CARGO_ARGS=("${CARGO_COMMON[@]}")
  if [[ "$USE_OFFLINE" -eq 0 ]]; then
    SB_CARGO_ARGS=(--offline "${SB_CARGO_ARGS[@]}")
  fi
  select_test_node

  # Cargo starts each test program through a wrapper that enforces the time
  # limit. It splits this setting on spaces, so use a copy at a plain path.
  summary="$SHORT_TMP/test-failures.txt"
  : > "$summary"
  cp "$SCRIPT_DIR/mac-build/run_test_program.py" "$SHORT_TMP/run-test"
  chmod 0755 "$SHORT_TMP/run-test"
  runner_var="CARGO_TARGET_$(printf '%s' "$TARGET_TRIPLE" | tr 'a-z-' 'A-Z_')_RUNNER"

  (cd "$SRC_DIR" && sandbox-exec "${SB_ARGS[@]}" \
    env \
      HOME="$ISO_HOME" \
      CFFIXED_USER_HOME="$ISO_HOME" \
      HERMES_HOME="$ISO_HERMES_HOME" \
      XDG_CONFIG_HOME="$ISO_XDG_CONFIG" \
      XDG_DATA_HOME="$ISO_XDG_DATA" \
      XDG_CACHE_HOME="$ISO_XDG_CACHE" \
      TMPDIR="$SHORT_TMP" \
      CLANG_MODULE_CACHE_PATH="$SHORT_TMP/modules" \
      CARGO_HOME="$CARGO_DIR" \
      CARGO_TARGET_DIR="$TARGET_DIR" \
      CARGO_NET_OFFLINE="true" \
      PATH="$TEST_PATH" \
      WINGS_TEST_TIMEOUT="$TEST_TIMEOUT" \
      WINGS_TEST_SUMMARY="$summary" \
      "$runner_var=$SHORT_TMP/run-test" \
      cargo test "${SB_CARGO_ARGS[@]}" --workspace --no-fail-fast -- \
      --test-threads=1 ${TEST_SKIPS[@]+"${TEST_SKIPS[@]}"}) || status=$?

  echo "==> test summary"
  if [[ "$NODE_MISSING" -eq 1 ]]; then
    print_node_skip_note
  fi
  if [[ "$status" -ne 0 ]]; then
    if [[ -s "$summary" ]]; then
      cat "$summary" >&2
    fi
    echo "mac-build-wings: tests failed (cargo exit code $status)" >&2
    exit "$status"
  fi
  echo "all test programs passed"
}
