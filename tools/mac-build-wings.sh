#!/usr/bin/env bash
# macOS check, sandboxed test, and .app bundle packaging script for Hermes Wings.
#
# Uses cargo/rustc from PATH and permits online cargo fetch unless --cargo-seed
# or --offline is given. Never modifies template or cargo seed directories.
# When a pre-signed Node helper and device-mac.cjs are provided, copies them
# verbatim without re-signing them (never deep-resign).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEFAULT_SRC_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REAL_HOME="${HOME:-}"

HOST_CACHE_ROOT="${WINGS_HOST_CACHE_ROOT:-}"
CARGO_SEED_DIR="${WINGS_CARGO_SEED_DIR:-}"
TOOLCHAIN_BIN="${WINGS_TOOLCHAIN_BIN:-}"
TEMPLATE_DIR="${WINGS_TEMPLATE_DIR:-}"
TEMPLATE_APP_NAME="${WINGS_TEMPLATE_APP_NAME:-}"
HELPER_BIN="${WINGS_HELPER_BIN:-}"
DEVICE_BRIDGE="${WINGS_DEVICE_BRIDGE:-}"
CLIENT_TOOLS_DIR="${WINGS_CLIENT_TOOLS_DIR:-}"
DENY_CACHE_DIR="${WINGS_DENY_CACHE_DIR:-}"
TARGET_TRIPLE="${WINGS_TARGET_TRIPLE:-}"
JOBS="${WINGS_BUILD_JOBS:-}"
TEST_TIMEOUT="${WINGS_TEST_TIMEOUT:-600}"

BUNDLE_ID="${WINGS_BUNDLE_ID:-ai.nousresearch.hermes.wings}"
EXECUTABLE_NAME="hermes-wings"
DISPLAY_NAME="Hermes Wings"
APP_BUNDLE_NAME="Hermes Wings.app"
MIN_MACOS_VERSION="${WINGS_MIN_MACOS_VERSION:-14.0}"

SRC_DIR="$DEFAULT_SRC_DIR"
WORK_DIR="${WINGS_WORK_DIR:-}"
OUT_DIR=""
WEBAPP_DIR="${WINGS_WEBAPP_DIR:-}"
FONTS_DIR=""
FIXTURE_PATH=""
ICON_PATH=""
SANDBOX_PROFILE=""
SHIM_DIR=""
BUNDLE_VERSION=""
SHORT_VERSION=""
EXTRA_CARGO_SEEDS=()

DO_CHECK=0
DO_TEST=0
DO_RELEASE=0
REFRESH_CARGO_SEED=0
LOCKED_FLAG=0
OFFLINE_FLAG=0

usage() {
  cat <<'EOF'
Usage: tools/mac-build-wings.sh [MODE...] [OPTIONS]

Modes (specify at least one):
  --check-only            Run `cargo check --workspace --all-targets`, tests included (no release link/bundle)
  --test                  Run every test program in a sandbox, then list all failures. Uses `cargo test --workspace` with isolated HOME/HERMES_HOME (uses tools/wings-test.sb unless --sandbox-profile is given; pre-fetches deps outside the sandbox when online)
  --release               Build release `hermes-wings` and package `Hermes Wings.app`

Options:
  --src-dir <path>          Wings repository root (default: parent of tools/)
  --work-dir <path>         Build workspace for isolated cargo cache & target (default: <src-dir>/target/mac-build)
  --out-dir <path>          Output directory for Hermes Wings.app (default: <work-dir>/out)
  --cargo-seed <path>       Optional offline cargo cache seed (implies --offline)
  --extra-cargo-seed <dir>  Repeatable extra cargo seed overlaid when seeding/refreshing (read-only)
  --refresh-cargo-seed      Replace <work-dir>/cargo from --cargo-seed (APFS CoW with cp -R fallback)
  --offline                 Pass --offline to cargo (also implied by --cargo-seed or CARGO_NET_OFFLINE=true)
  --toolchain-bin <path>    Optional toolchain bin directory prepended to PATH (default: use cargo/rustc from PATH)
  --template-dir <path>     Optional read-only dir containing a template .app with pre-signed device-bridge helpers
  --template-app <name>     Template .app directory name inside --template-dir (auto-detected if only one *.app exists)
  --helper-bin <path>       Optional pre-signed macOS Node helper binary (staged to Contents/Helpers/phoenix-node; requires --device-bridge)
  --device-bridge <path>    Optional device-mac.cjs script (staged to Contents/Resources/device-mac.cjs; SHA-256 pinned in mac_helper.rs; requires --helper-bin)
  --client-tools-dir <path> Optional client-tools directory (staged to Contents/Resources/client-tools)
  --webapp-dir <path>       Optional Portal dist-webapp directory (build apps/desktop from NousResearch/hermes-agent; enables WKWebView secondary surfaces)
  --fonts-dir <path>        Optional Portal fonts dir copied into Contents/Resources/fonts/ (default: <src-dir>/crates/wings-icons/assets/fonts if present)
  --fixture <path>          Optional golden fixture JSON copied into Contents/Resources/golden-state.json
  --icon <path>             Optional .icns file for Contents/Resources/AppIcon.icns (falls back to template icon or app-icon-dark-png.png via sips/iconutil)
  --bundle-id <id>          CFBundleIdentifier (default: ai.nousresearch.hermes.wings)
  --bundle-version <ver>    CFBundleVersion (default: Cargo.toml workspace version)
  --short-version <ver>     CFBundleShortVersionString (default: Cargo.toml workspace version)
  --target <triple>         Rust target triple (default: this Mac's processor)
  --jobs <n>                Parallel cargo jobs (default: number of processor cores)
  --test-timeout <seconds>  Time limit for each test program (default: 600)
  --locked                  Pass --locked to cargo commands
  --deny-cache-dir <path>   Optional parent cache subtree passed as -D HOST_CACHE to tools/wings-test.sb (defaults to WINGS_HOST_CACHE_ROOT when set)
  --sandbox-profile <sb>    Sandbox-exec profile for --test (default: tools/wings-test.sb; passes -D ROOT, TARGET, SCRATCH, HOME_ISO, CARGO_HOME, REAL_HOME, REAL_HERMES, REAL_KEYCHAIN, plus optional HOST_CACHE, TOOLCHAIN, TOOLCHAIN_BIN, SHIM_DIR, DARWIN_CACHE)
  -h, --help                Show this help message and exit

External inputs not stored in this repository (all optional for a working app):
  - dist-webapp (--webapp-dir): build `apps/desktop` from NousResearch/hermes-agent.
    Without it, native chat works and lazy WKWebView secondary surfaces stay unavailable.
  - Pre-signed Node helper + device-mac.cjs (--helper-bin + --device-bridge, or
    --template-dir): obtained from a signed Mac tools build/template. Without them,
    `mac_helper.rs` reports Mac device tools unavailable while the rest of the app works.

Environment overrides:
  WINGS_HOST_CACHE_ROOT, WINGS_DENY_CACHE_DIR, WINGS_CARGO_SEED_DIR,
  WINGS_TOOLCHAIN_BIN, WINGS_TEMPLATE_DIR, WINGS_TEMPLATE_APP_NAME,
  WINGS_HELPER_BIN, WINGS_DEVICE_BRIDGE, WINGS_CLIENT_TOOLS_DIR,
  WINGS_WEBAPP_DIR, WINGS_WORK_DIR, WINGS_TARGET_TRIPLE, WINGS_BUILD_JOBS, WINGS_TEST_TIMEOUT,
  WINGS_BUNDLE_ID, WINGS_MIN_MACOS_VERSION, WINGS_METAL_BIN
EOF
}

require_arg() {
  local flag="$1"
  local count="$2"
  if [[ "$count" -lt 2 ]]; then
    echo "mac-build-wings: $flag requires an argument" >&2
    exit 2
  fi
}

# shellcheck source=mac-build/common.sh
source "$SCRIPT_DIR/mac-build/common.sh"
# shellcheck source=mac-build/test.sh
source "$SCRIPT_DIR/mac-build/test.sh"
# shellcheck source=mac-build/bundle.sh
source "$SCRIPT_DIR/mac-build/bundle.sh"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --check-only) DO_CHECK=1; shift ;;
    --test) DO_TEST=1; shift ;;
    --release) DO_RELEASE=1; shift ;;
    --refresh-cargo-seed) REFRESH_CARGO_SEED=1; shift ;;
    --test-timeout) require_arg "$1" "$#"; TEST_TIMEOUT="$2"; shift 2 ;;
    --locked) LOCKED_FLAG=1; shift ;;
    --offline) OFFLINE_FLAG=1; shift ;;
    --src-dir) require_arg "$1" "$#"; SRC_DIR="$2"; shift 2 ;;
    --work-dir) require_arg "$1" "$#"; WORK_DIR="$2"; shift 2 ;;
    --out-dir) require_arg "$1" "$#"; OUT_DIR="$2"; shift 2 ;;
    --cargo-seed) require_arg "$1" "$#"; CARGO_SEED_DIR="$2"; shift 2 ;;
    --extra-cargo-seed) require_arg "$1" "$#"; EXTRA_CARGO_SEEDS+=("$2"); shift 2 ;;
    --toolchain-bin) require_arg "$1" "$#"; TOOLCHAIN_BIN="$2"; shift 2 ;;
    --template-dir) require_arg "$1" "$#"; TEMPLATE_DIR="$2"; shift 2 ;;
    --template-app) require_arg "$1" "$#"; TEMPLATE_APP_NAME="$2"; shift 2 ;;
    --helper-bin) require_arg "$1" "$#"; HELPER_BIN="$2"; shift 2 ;;
    --device-bridge) require_arg "$1" "$#"; DEVICE_BRIDGE="$2"; shift 2 ;;
    --client-tools-dir) require_arg "$1" "$#"; CLIENT_TOOLS_DIR="$2"; shift 2 ;;
    --deny-cache-dir) require_arg "$1" "$#"; DENY_CACHE_DIR="$2"; shift 2 ;;
    --webapp-dir) require_arg "$1" "$#"; WEBAPP_DIR="$2"; shift 2 ;;
    --fonts-dir) require_arg "$1" "$#"; FONTS_DIR="$2"; shift 2 ;;
    --fixture) require_arg "$1" "$#"; FIXTURE_PATH="$2"; shift 2 ;;
    --icon) require_arg "$1" "$#"; ICON_PATH="$2"; shift 2 ;;
    --bundle-id) require_arg "$1" "$#"; BUNDLE_ID="$2"; shift 2 ;;
    --bundle-version) require_arg "$1" "$#"; BUNDLE_VERSION="$2"; shift 2 ;;
    --short-version) require_arg "$1" "$#"; SHORT_VERSION="$2"; shift 2 ;;
    --target) require_arg "$1" "$#"; TARGET_TRIPLE="$2"; shift 2 ;;
    --jobs) require_arg "$1" "$#"; JOBS="$2"; shift 2 ;;
    --sandbox-profile) require_arg "$1" "$#"; SANDBOX_PROFILE="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *)
      echo "mac-build-wings: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ "$DO_CHECK" -eq 0 && "$DO_TEST" -eq 0 && "$DO_RELEASE" -eq 0 ]]; then
  echo "mac-build-wings: specify at least one of --check-only, --test, or --release" >&2
  usage >&2
  exit 2
fi

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "mac-build-wings: must run on macOS (Darwin); current host is $(uname -s)" >&2
  exit 1
fi

if [[ ! "$TEST_TIMEOUT" =~ ^[1-9][0-9]{0,5}$ ]]; then
  echo "mac-build-wings: --test-timeout must be a whole number of seconds: $TEST_TIMEOUT" >&2
  exit 2
fi
TARGET_TRIPLE="${TARGET_TRIPLE:-$(default_target_triple)}"
JOBS="${JOBS:-$(default_jobs)}"

if [[ ! -f "$SRC_DIR/Cargo.toml" ]]; then
  echo "mac-build-wings: Cargo.toml not found in $SRC_DIR" >&2
  exit 1
fi

SRC_DIR="$(cd "$SRC_DIR" && pwd)"
if [[ -z "$WORK_DIR" ]]; then
  WORK_DIR="$SRC_DIR/target/mac-build"
fi
if [[ -z "$DENY_CACHE_DIR" && -n "$HOST_CACHE_ROOT" ]]; then
  DENY_CACHE_DIR="$HOST_CACHE_ROOT"
fi

USE_OFFLINE=0
if [[ "$OFFLINE_FLAG" -eq 1 || -n "$CARGO_SEED_DIR" || "${CARGO_NET_OFFLINE:-}" == "true" || "${CARGO_NET_OFFLINE:-}" == "1" ]]; then
  USE_OFFLINE=1
fi

if [[ "$REFRESH_CARGO_SEED" -eq 1 && -z "$CARGO_SEED_DIR" ]]; then
  echo "mac-build-wings: --refresh-cargo-seed requires --cargo-seed <path> (or WINGS_CARGO_SEED_DIR)" >&2
  exit 1
fi

if [[ "$DO_TEST" -eq 1 ]]; then
  if [[ -z "$SANDBOX_PROFILE" ]]; then
    SANDBOX_PROFILE="$SCRIPT_DIR/wings-test.sb"
  fi
  if [[ ! -f "$SANDBOX_PROFILE" ]]; then
    echo "mac-build-wings: sandbox profile not found: $SANDBOX_PROFILE" >&2
    exit 1
  fi
  if [[ -z "$REAL_HOME" ]]; then
    echo "mac-build-wings: HOME must be set when using --sandbox-profile" >&2
    exit 1
  fi
  SANDBOX_PROFILE="$(canonicalize_sb_path "$SANDBOX_PROFILE")"
fi

if [[ -n "$TOOLCHAIN_BIN" && ! -d "$TOOLCHAIN_BIN" ]]; then
  echo "mac-build-wings: --toolchain-bin directory not found: $TOOLCHAIN_BIN" >&2
  exit 1
fi
if [[ -n "$WEBAPP_DIR" ]]; then
  if [[ ! -d "$WEBAPP_DIR" ]]; then
    echo "mac-build-wings: --webapp-dir not found: $WEBAPP_DIR (build apps/desktop from NousResearch/hermes-agent, or omit --webapp-dir to build without secondary WKWebView surfaces)" >&2
    exit 1
  fi
  if [[ ! -f "$WEBAPP_DIR/index.html" ]]; then
    echo "mac-build-wings: --webapp-dir is missing index.html: $WEBAPP_DIR (pass the built dist-webapp output from apps/desktop in NousResearch/hermes-agent)" >&2
    exit 1
  fi
fi
if [[ -n "$HELPER_BIN" && ! -f "$HELPER_BIN" ]]; then
  echo "mac-build-wings: --helper-bin not found: $HELPER_BIN (supply a pre-signed macOS Node Mach-O binary, or omit it to build without optional Mac device tools)" >&2
  exit 1
fi
if [[ -n "$DEVICE_BRIDGE" && ! -f "$DEVICE_BRIDGE" ]]; then
  echo "mac-build-wings: --device-bridge not found: $DEVICE_BRIDGE (supply device-mac.cjs matching the SHA-256 pinned in crates/wings-platform/src/services/mac_helper.rs, or omit it to build without optional Mac device tools)" >&2
  exit 1
fi
if [[ -n "$CLIENT_TOOLS_DIR" && ! -d "$CLIENT_TOOLS_DIR" ]]; then
  echo "mac-build-wings: --client-tools-dir not found: $CLIENT_TOOLS_DIR" >&2
  exit 1
fi
if [[ -n "$TEMPLATE_DIR" && ! -d "$TEMPLATE_DIR" ]]; then
  echo "mac-build-wings: --template-dir not found: $TEMPLATE_DIR (omit --template-dir to build Hermes Wings.app without optional pre-signed Mac device tools)" >&2
  exit 1
fi
if [[ -n "$FONTS_DIR" && ! -d "$FONTS_DIR" ]]; then
  echo "mac-build-wings: --fonts-dir not found: $FONTS_DIR" >&2
  exit 1
fi
if [[ -n "$FIXTURE_PATH" && ! -f "$FIXTURE_PATH" ]]; then
  echo "mac-build-wings: --fixture not found: $FIXTURE_PATH" >&2
  exit 1
fi
if [[ -n "$ICON_PATH" && ! -f "$ICON_PATH" ]]; then
  echo "mac-build-wings: --icon not found: $ICON_PATH" >&2
  exit 1
fi

OUT_DIR="${OUT_DIR:-$WORK_DIR/out}"

# Guard against ever writing into the read-only template, webapp, or seed directories.
reject_inside_dir "template" "$TEMPLATE_DIR"
reject_inside_dir "client-tools" "$CLIENT_TOOLS_DIR"
reject_inside_dir "webapp" "$WEBAPP_DIR"
reject_inside_dir "cargo seed" "$CARGO_SEED_DIR"
if [[ "${#EXTRA_CARGO_SEEDS[@]}" -gt 0 ]]; then
  for extra_seed in "${EXTRA_CARGO_SEEDS[@]}"; do
    reject_inside_dir "extra cargo seed" "$extra_seed"
  done
fi

# Guard against overlapping the user's real Hermes state or keychains before
# creating or removing any directories (applies to all modes).
CARGO_DIR="$WORK_DIR/cargo"
TARGET_DIR="$WORK_DIR/target"
ISO_ROOT="$WORK_DIR/iso"
ISO_HOME="$ISO_ROOT/home"
ISO_HERMES_HOME="$ISO_HOME/hermes-home"
ISO_XDG_CONFIG="$ISO_HOME/xdg-config"
ISO_XDG_DATA="$ISO_HOME/xdg-data"
ISO_XDG_CACHE="$ISO_HOME/xdg-cache"
APP_DIR="$OUT_DIR/$APP_BUNDLE_NAME"
assert_disjoint_from_real_home \
  "WORK_DIR:$WORK_DIR" \
  "OUT_DIR:$OUT_DIR" \
  "SRC_DIR:$SRC_DIR" \
  "TARGET_DIR:$TARGET_DIR" \
  "ISO_HOME:$ISO_HOME" \
  "ISO_HERMES_HOME:$ISO_HERMES_HOME" \
  "ISO_XDG_CONFIG:$ISO_XDG_CONFIG" \
  "ISO_XDG_DATA:$ISO_XDG_DATA" \
  "ISO_XDG_CACHE:$ISO_XDG_CACHE" \
  "CARGO_DIR:$CARGO_DIR" \
  "APP_DIR:$APP_DIR"

mkdir -p "$WORK_DIR"
WORK_DIR="$(cd "$WORK_DIR" && pwd)"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

if [[ -n "$TOOLCHAIN_BIN" && -d "$TOOLCHAIN_BIN" ]]; then
  export PATH="$TOOLCHAIN_BIN:$PATH"
fi

# Cargo runs with an isolated HOME, so rustup's cargo/rustc proxies need the real
# toolchain directory spelled out (they otherwise look in $HOME/.rustup).
if [[ -z "${RUSTUP_HOME:-}" && -n "$REAL_HOME" && -d "$REAL_HOME/.rustup" ]]; then
  export RUSTUP_HOME="$REAL_HOME/.rustup"
fi

if ! command -v cargo >/dev/null 2>&1; then
  if [[ -n "$TOOLCHAIN_BIN" ]]; then
    echo "mac-build-wings: cargo not found (checked $TOOLCHAIN_BIN and PATH)" >&2
  else
    echo "mac-build-wings: cargo not found on PATH (install Rust via rustup or pass --toolchain-bin <dir>)" >&2
  fi
  exit 1
fi

if [[ -z "${DEVELOPER_DIR:-}" && -d "/Applications/Xcode.app/Contents/Developer" ]]; then
  export DEVELOPER_DIR="/Applications/Xcode.app/Contents/Developer"
fi
if [[ -z "${SDKROOT:-}" && -n "${DEVELOPER_DIR:-}" && -d "$DEVELOPER_DIR/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk" ]]; then
  export SDKROOT="$DEVELOPER_DIR/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"
fi
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-$MIN_MACOS_VERSION}"

setup_metal_shim

SHORT_TMP=""
CARGO_STAGE_ROOT=""
cleanup() {
  if [[ -n "${CARGO_STAGE_ROOT:-}" && ( -e "$CARGO_STAGE_ROOT" || -L "$CARGO_STAGE_ROOT" ) ]]; then
    if [[ -n "${CARGO_DIR:-}" && ! -e "$CARGO_DIR" && ! -L "$CARGO_DIR" && ( -e "$CARGO_STAGE_ROOT/cargo.prev" || -L "$CARGO_STAGE_ROOT/cargo.prev" ) ]]; then
      mv "$CARGO_STAGE_ROOT/cargo.prev" "$CARGO_DIR" || true
    fi
    if [[ -d "$CARGO_STAGE_ROOT" && ! -L "$CARGO_STAGE_ROOT" ]]; then
      find "$CARGO_STAGE_ROOT" -type d ! -perm -u+w -exec chmod u+w {} + 2>/dev/null || true
    fi
    rm -rf "$CARGO_STAGE_ROOT"
  fi
  if [[ -n "${SHORT_TMP:-}" ]]; then
    rm -rf "$SHORT_TMP"
  fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Seed an isolated cargo home via copy-on-write (falling back to plain cp -R)
# when --cargo-seed is given, without modifying the seed directories. Without a
# seed, create/reuse an empty isolated cargo home and allow online cargo fetch.
CARGO_DIR="$WORK_DIR/cargo"
if [[ "$REFRESH_CARGO_SEED" -eq 1 || ( -n "$CARGO_SEED_DIR" && ! -d "$CARGO_DIR" ) ]]; then
  if [[ -z "$CARGO_SEED_DIR" ]]; then
    echo "mac-build-wings: --cargo-seed (or WINGS_CARGO_SEED_DIR) must be set when refreshing cargo cache" >&2
    exit 1
  fi
  if [[ ! -d "$CARGO_SEED_DIR" ]]; then
    echo "mac-build-wings: cargo cache seed not found: $CARGO_SEED_DIR" >&2
    exit 1
  fi
  if [[ "${#EXTRA_CARGO_SEEDS[@]}" -gt 0 ]]; then
    for extra_seed in "${EXTRA_CARGO_SEEDS[@]}"; do
      if [[ ! -d "$extra_seed" ]]; then
        echo "mac-build-wings: --extra-cargo-seed not found: $extra_seed" >&2
        exit 1
      fi
    done
  fi
  CARGO_STAGE_ROOT="$(mktemp -d "$WORK_DIR/.cargo-stage.XXXXXX")"
  CARGO_STAGE_DIR="$CARGO_STAGE_ROOT/cargo"
  echo "==> seeding cargo cache: $CARGO_SEED_DIR -> $CARGO_DIR"
  copy_tree_cow_or_plain "$CARGO_SEED_DIR" "$CARGO_STAGE_DIR"
  find "$CARGO_STAGE_DIR" -type d ! -perm -u+w -exec chmod u+w {} + 2>/dev/null || true
  if [[ "${#EXTRA_CARGO_SEEDS[@]}" -gt 0 ]]; then
    for extra_seed in "${EXTRA_CARGO_SEEDS[@]}"; do
      echo "==> overlaying extra cargo cache seed: $extra_seed -> $CARGO_DIR"
      overlay_tree_missing "$extra_seed" "$CARGO_STAGE_DIR"
      find "$CARGO_STAGE_DIR" -type d ! -perm -u+w -exec chmod u+w {} + 2>/dev/null || true
    done
  fi
  CARGO_PREV_DIR=""
  if [[ -e "$CARGO_DIR" || -L "$CARGO_DIR" ]]; then
    CARGO_PREV_DIR="$CARGO_STAGE_ROOT/cargo.prev"
    mv "$CARGO_DIR" "$CARGO_PREV_DIR"
  fi
  if ! mv "$CARGO_STAGE_DIR" "$CARGO_DIR"; then
    if [[ -n "$CARGO_PREV_DIR" && ( -e "$CARGO_PREV_DIR" || -L "$CARGO_PREV_DIR" ) ]]; then
      mv "$CARGO_PREV_DIR" "$CARGO_DIR" || true
    fi
    exit 1
  fi
  if [[ -d "$CARGO_STAGE_ROOT" && ! -L "$CARGO_STAGE_ROOT" ]]; then
    find "$CARGO_STAGE_ROOT" -type d ! -perm -u+w -exec chmod u+w {} + 2>/dev/null || true
  fi
  rm -rf "$CARGO_STAGE_ROOT"
  CARGO_STAGE_ROOT=""
elif [[ -z "$CARGO_SEED_DIR" && ! -d "$CARGO_DIR" ]]; then
  if [[ "${#EXTRA_CARGO_SEEDS[@]}" -gt 0 ]]; then
    echo "mac-build-wings: --extra-cargo-seed requires --cargo-seed (or an existing $CARGO_DIR)" >&2
    exit 1
  fi
  if [[ -e "$CARGO_DIR" || -L "$CARGO_DIR" ]]; then
    rm -f "$CARGO_DIR"
  fi
  mkdir -p "$CARGO_DIR"
elif [[ "${#EXTRA_CARGO_SEEDS[@]}" -gt 0 ]]; then
  echo "==> reusing existing cargo cache: $CARGO_DIR (pass --refresh-cargo-seed to re-apply --extra-cargo-seed)"
fi

TARGET_DIR="$WORK_DIR/target"
mkdir -p "$TARGET_DIR"

export CARGO_HOME="$CARGO_DIR"
export CARGO_TARGET_DIR="$TARGET_DIR"
if [[ "$USE_OFFLINE" -eq 1 ]]; then
  export CARGO_NET_OFFLINE="true"
else
  unset CARGO_NET_OFFLINE
fi
export CARGO_BUILD_JOBS="$JOBS"

# Keep isolated runtime/test directories under ISO_HOME and off the user's real home config.
ISO_ROOT="$WORK_DIR/iso"
ISO_HOME="$ISO_ROOT/home"
ISO_HERMES_HOME="$ISO_HOME/hermes-home"
ISO_XDG_CONFIG="$ISO_HOME/xdg-config"
ISO_XDG_DATA="$ISO_HOME/xdg-data"
ISO_XDG_CACHE="$ISO_HOME/xdg-cache"
# Keep TMPDIR short so macOS Unix domain socket sun_path (104 bytes) stays within bounds.
SHORT_TMP="$(mktemp -d /tmp/wings-bld.XXXXXX)"

mkdir -p "$ISO_HOME" "$ISO_HERMES_HOME" "$ISO_XDG_CONFIG" "$ISO_XDG_DATA" "$ISO_XDG_CACHE" "$SHORT_TMP/modules"

read_workspace_version() {
  awk -F'"' '
    /^\[workspace\.package\]/ { in_ws = 1; next }
    /^\[/ { in_ws = 0 }
    in_ws && /^version[[:space:]]*=/ { print $2; exit }
  ' "$SRC_DIR/Cargo.toml"
}

if [[ -z "$SHORT_VERSION" ]]; then
  SHORT_VERSION="$(read_workspace_version)"
  SHORT_VERSION="${SHORT_VERSION:-0.1.0}"
fi
if [[ -z "$BUNDLE_VERSION" ]]; then
  BUNDLE_VERSION="$SHORT_VERSION"
fi

CARGO_COMMON=(--target "$TARGET_TRIPLE" -j "$JOBS")
if [[ "$USE_OFFLINE" -eq 1 ]]; then
  CARGO_COMMON+=(--offline)
fi
if [[ "$LOCKED_FLAG" -eq 1 ]]; then
  CARGO_COMMON+=(--locked)
fi

run_isolated_cargo() {
  local subcmd="$1"
  shift
  local -a net_env=(-u CARGO_NET_OFFLINE)
  if [[ "$USE_OFFLINE" -eq 1 ]]; then
    net_env=(CARGO_NET_OFFLINE="true")
  fi
  env \
    "${net_env[@]}" \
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
    PATH="$PATH" \
    cargo "$subcmd" "${CARGO_COMMON[@]}" "$@"
}

if [[ "$DO_CHECK" -eq 1 ]]; then
  echo "==> cargo check --workspace --all-targets ($TARGET_TRIPLE)"
  (cd "$SRC_DIR" && run_isolated_cargo check --workspace --all-targets)
fi

if [[ "$DO_TEST" -eq 1 ]]; then
  run_tests
fi

if [[ "$DO_RELEASE" -eq 1 ]]; then
  build_release_bundle
fi
