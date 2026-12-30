#!/usr/bin/env bash
# Builds Hermes Wings with all its pages on this Mac and installs the app.
# Run it from a clone of this repository; it asks no questions. See --help.
#
# Everything is downloaded and built in <clone>/target/install. Outside it only the
# destination folder changes (the app build also uses a folder in /tmp and removes it).
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: tools/install.sh [OPTIONS]

Builds Hermes Wings and its page bundle, then installs "Hermes Wings.app".
Checks everything it needs first and changes nothing if something is missing.
Run it again to update, or to continue after an interruption.

Options:
  --dest <folder>  Install here (default: /Applications, or ~/Applications if
                   /Applications is not writable)
  --dry-run        Check this Mac and print the plan; change nothing
  --keep-build     Keep target/install, so that the next update is faster
  --open           Open the app at the end
  --no-open        Do not open the app (default)
  -h, --help       Show this help

Exit codes: 0 installed (or --dry-run found nothing missing), 1 failed, 2 wrong usage.
EOF
}

say() { echo "install: $*"; }
die() { echo "install: ERROR: $*" >&2; exit 1; }

DEST="" DRY_RUN=0 KEEP_BUILD=0 OPEN=0 STAGE_ONLY=0
while [ $# -gt 0 ]; do
  case "$1" in
    --dest)
      if [ $# -lt 2 ] || [ -z "$2" ]; then echo "install: --dest needs a folder" >&2; exit 2; fi
      DEST="$2"; shift 2 ;;
    --stage-only) STAGE_ONLY=1; KEEP_BUILD=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --keep-build) KEEP_BUILD=1; shift ;;
    --open) OPEN=1; shift ;;
    --no-open) OPEN=0; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "install: unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

export PATH="$PATH:/usr/bin:/bin:/usr/sbin:/sbin"
[ "$(uname -s)" = Darwin ] || die "this installer is for macOS. For Windows and Linux see \"Install\" in README.md."
[ "$(id -u)" != 0 ] || die "do not run this with sudo or as root."
[ -n "${HOME:-}" ] || die "HOME is not set."

TOOLS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(dirname "$TOOLS")"
BUILD="$ROOT/target/install"
APP_NAME="Hermes Wings.app"
EXE="Contents/MacOS/hermes-wings"
HERMES_REPO="${WINGS_HERMES_REPO:-https://github.com/NousResearch/hermes-agent.git}"
NEEDED_GB=8  # an install used 5.5 GB at its peak
# shellcheck source=mac-build/common.sh
. "$TOOLS/mac-build/common.sh"

# Every version comes from the file that already owns it.
json() { plutil -extract "$2" raw -o - "$1"; }
PIN="$(json "$ROOT/crates/wings-tokens/design-manifest.json" source.commit_full)" || die "cannot read the pinned hermes-agent commit."
[[ "$PIN" =~ ^[0-9a-f]{40}$ ]] || die "the pinned hermes-agent commit is not a full commit id: $PIN"
RUST="$(sed -n 's/^ *RUST_TOOLCHAIN: *"\{0,1\}\([0-9.]*\)"\{0,1\} *$/\1/p' "$ROOT/.github/workflows/ci.yml")"
[ -n "$RUST" ] || die "cannot read the Rust version from .github/workflows/ci.yml."
MIN_MACOS="$(sed -n 's/^MIN_MACOS_VERSION=.*:-\([0-9.]*\)}"$/\1/p' "$TOOLS/mac-build-wings.sh")"
[ -n "$MIN_MACOS" ] || die "cannot read the oldest supported macOS from tools/mac-build-wings.sh."
TRIPLE="$(default_target_triple)"
case "$TRIPLE" in
  aarch64-*) PLATFORM=darwin-arm64 ;;
  *) PLATFORM=darwin-x64 ;;
esac

# --- Checks: collect everything that is missing, then stop once ---------------------------

MISSING=0
missing() {
  if [ "$MISSING" = 0 ]; then echo "install: this Mac is not ready yet. Missing:" >&2; fi
  MISSING=$((MISSING + 1))
  printf '\n%s. %s\n' "$MISSING" "$1" >&2
  shift
  while [ $# -gt 0 ]; do printf '     %s\n' "$1" >&2; shift; done
}

check_macos() {
  local version
  version="$(sw_vers -productVersion)"
  if [ "${version%%.*}" -lt "${MIN_MACOS%%.*}" ]; then
    missing "macOS $MIN_MACOS or newer (this Mac has $version). Update it in System Settings > General > Software Update."
  fi
}

# Asks xcode-select first: without developer tools, git and xcrun open a dialog instead.
check_xcode() {
  local out
  if [ -z "${DEVELOPER_DIR:-}" ] && [ -d /Applications/Xcode.app/Contents/Developer ]; then
    export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
  fi
  if [ -z "${DEVELOPER_DIR:-}" ] && ! xcode-select -p >/dev/null 2>&1; then
    missing "Xcode (the Command Line Tools alone have no Metal compiler). Install it from the App Store, then:" \
      "sudo xcode-select -s /Applications/Xcode.app/Contents/Developer" "sudo xcodebuild -license accept"
    return 0
  fi
  if ! out="$(xcodebuild -version 2>&1)"; then
    case "$out" in
      *[Ll]icense*) missing "Your agreement to the Xcode license:" "sudo xcodebuild -license accept" ;;
      *) missing "Xcode (the Command Line Tools alone have no Metal compiler). Install it from the App Store, then:" \
           "sudo xcode-select -s /Applications/Xcode.app/Contents/Developer" "sudo xcodebuild -license accept" ;;
    esac
    return 0
  fi
  if ! xcrun -sdk macosx metal --version >/dev/null 2>&1 && [ -z "${WINGS_METAL_BIN:-$(mounted_metal_bin)}" ]; then
    missing "Apple's Metal compiler:" "xcodebuild -downloadComponent MetalToolchain"
  fi
}

RUST_BIN=""
check_rust() {
  local dir rustup
  dir="${RUSTUP_HOME:-$HOME/.rustup}/toolchains/$RUST-$TRIPLE/bin"
  if [ -x "$dir/cargo" ] && [ -x "$dir/rustc" ]; then
    RUST_BIN="$dir"
    return 0
  fi
  if dir="$(command -v rustc)"; then
    dir="$(dirname "$dir")"
    case "$(RUSTUP_AUTO_INSTALL=0 "$dir/rustc" --version 2>/dev/null || true)" in
      "rustc $RUST "*) if [ -x "$dir/cargo" ]; then RUST_BIN="$dir"; return 0; fi ;;
    esac
  fi
  rustup="$(command -v rustup || true)"
  if [ -z "$rustup" ] && [ -x "${CARGO_HOME:-$HOME/.cargo}/bin/rustup" ]; then
    rustup="${CARGO_HOME:-$HOME/.cargo}/bin/rustup"
  fi
  if [ -n "$rustup" ]; then
    missing "Rust $RUST (exactly this version; your default Rust stays as it is):" \
      "\"$rustup\" toolchain install $RUST --profile minimal"
  else
    missing "Rust $RUST (installs into your home folder, no password needed):" \
      "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain $RUST"
  fi
}

fmt_gb() {
  awk -v kb="$1" 'BEGIN { t = int((kb * 10) / 1048576); if (t % 10 == 0) printf "%d", t / 10; else printf "%.1f", t / 10 }'
}

check_disk() {
  local need_kb root_dev build_dev free used=0 free_disp reuse_disp
  need_kb=$((NEEDED_GB * 1048576))
  root_dev="$(df -Pk "$ROOT" | awk 'NR == 2 { print $1 }')"
  free="$(df -Pk "$ROOT" | awk 'NR == 2 { print $4 }')"
  # What an earlier run already built on the same volume does not have to fit again.
  if [ -d "$BUILD" ] && [ ! -L "$ROOT/target" ] && [ ! -L "$BUILD" ]; then
    build_dev="$(df -Pk "$BUILD" 2>/dev/null | awk 'NR == 2 { print $1 }' || true)"
    if [ -n "$build_dev" ] && [ "$build_dev" = "$root_dev" ]; then
      used="$(du -sk "$BUILD" 2>/dev/null | awk 'NR == 1 { print $1 }' || true)"
    fi
  fi
  free="${free:-0}"
  used="${used:-0}"
  if [ $((free + used)) -lt "$need_kb" ]; then
    free_disp="$(fmt_gb "$free")"
    printf 'install: DISK_SPACE free_kb=%s reusable_kb=%s needed_kb=%s path=%s\n' "$free" "$used" "$need_kb" "$ROOT" >&2
    if [ "$used" -gt 0 ]; then
      reuse_disp="$(fmt_gb "$used")"
      missing "$NEEDED_GB GB of free disk space for the build ($free_disp GB free, $reuse_disp GB reusable at $ROOT)."
    else
      missing "$NEEDED_GB GB of free disk space for the build ($free_disp GB free at $ROOT)."
    fi
  elif [ "$STAGE_ONLY" = 1 ] && [ "$used" -gt 0 ] && [ "$free" -lt 1048576 ]; then
    printf 'install: DISK_SPACE_CLEAR\n' >&2
  fi
}

# The full path with symlinks resolved; the last parts need not exist yet.
absolute() {
  local dir="$1" rest=""
  case "$dir" in /*) ;; *) dir="$PWD/$dir" ;; esac
  while [ ! -d "$dir" ]; do
    rest="/$(basename "$dir")$rest"
    dir="$(dirname "$dir")"
  done
  dir="$(cd -P "$dir" && pwd)"
  printf '%s%s' "${dir%/}" "$rest"
}

writable() {
  local dir="$1"
  while [ ! -e "$dir" ]; do dir="$(dirname "$dir")"; done
  [ -d "$dir" ] && [ -w "$dir" ]
}

# WINGS_APPLICATIONS_DIR exists for the tests of this script.
choose_dest() {
  local system="${WINGS_APPLICATIONS_DIR:-/Applications}"
  if [ -z "$DEST" ]; then
    DEST="$HOME/Applications"
    if [ -d "$system" ] && [ -w "$system" ]; then DEST="$system"; fi
  fi
  DEST="$(absolute "$DEST")"
  case "$DEST/" in
    "$BUILD"/*) die "--dest must not be inside the build folder $BUILD." ;;
  esac
  writable "$DEST" || missing "Write access to $DEST. Choose another folder with --dest."
}

check_place() {
  case "$ROOT/" in
    "$(absolute "$HOME/.hermes")"/*)
      missing "A clone outside ~/.hermes: the build keeps away from your Hermes data. Clone this repository into another folder." ;;
  esac
}

if [ "$STAGE_ONLY" = 1 ]; then
  [ -n "$DEST" ] && [ ! -e "$DEST" ] && [ ! -L "$DEST" ] || die "--stage-only needs a fresh --dest."
fi
check_macos
check_xcode
check_rust
check_disk
check_place
choose_dest
[ "$MISSING" = 0 ] || { echo >&2; die "nothing was changed. Get what is listed above, then run this again."; }

APP="$DEST/$APP_NAME"
BACKUP="$DEST/.Hermes Wings.previous"
STAGED="$DEST/.Hermes Wings.new"

running_pids() {
  local exe="$APP/$EXE"
  [ -e "$exe" ] || return 0
  {
    lsof -a -d txt -t -- "$exe" 2>/dev/null || true
    ps -axww -o pid= -o comm= | EXE_PATH="$exe" awk '{ pid = $1; sub(/^ *[0-9]+ +/, ""); if ($0 == ENVIRON["EXE_PATH"]) print pid }'
  } | sort -un | tr '\n' ' '
}
refuse_if_running() {
  local pids
  pids="$(running_pids)"
  [ -z "$pids" ] || die "Hermes Wings is running (process ${pids% }). Quit it with Command-Q, then run this again. $1"
}

say "macOS $(sw_vers -productVersion), $PLATFORM, Rust $RUST: everything needed is there."
if [ "$PLATFORM" = darwin-x64 ]; then say "note: this has not been tried on a Mac with an Intel processor."; fi
say "build folder: $BUILD"
say "installs to:  $APP"
refuse_if_running "Nothing was changed."
if [ "$DRY_RUN" = 1 ]; then
  say "plan: download hermes-agent $PIN and the Node.js and pnpm it pins, build the pages, build the app, install it."
  say "dry run: nothing was changed."
  exit 0
fi

# --- From here on files are written -------------------------------------------------------

LOCKED=0 INSTALLING=0 HAD_APP=1 LOG=""
present() { [ -e "$1" ] || [ -L "$1" ]; }
# Puts the old app back, or removes a new one that had no predecessor.
restore() {
  if present "$BACKUP"; then
    rm -rf "$APP"
    mv "$BACKUP" "$APP"
    say "the previous app is back at $APP." >&2
  elif [ "$HAD_APP" = 0 ]; then
    rm -rf "$APP"
  fi
}
finish() {
  local code=$?
  trap - EXIT
  if [ "$INSTALLING" = 1 ]; then restore; fi
  if [ "$LOCKED" = 1 ]; then rm -rf "$STAGED" "$BUILD/lock"; fi
  if [ "$code" != 0 ]; then echo "install: FAILED (exit code $code). Run the same command again to continue." >&2; fi
  exit "$code"
}
trap finish EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir -p "$BUILD"
if ! mkdir "$BUILD/lock" 2>/dev/null; then
  owner="$(cat "$BUILD/lock/pid" 2>/dev/null || true)"
  if [ -n "$owner" ] && kill -0 "$owner" 2>/dev/null; then
    die "another install is already running in this folder (process $owner). Wait for it."
  fi
  rm -rf "$BUILD/lock"
  mkdir "$BUILD/lock"
fi
echo $$ > "$BUILD/lock/pid"
LOCKED=1

# Programs started here get a private home, so nothing lands in the user's folders.
PRIVATE_HOME="$BUILD/home"
mkdir -p "$PRIVATE_HOME" "$BUILD/tmp"
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_NO_LAZY_FETCH NODE_OPTIONS NODE_PATH NODE_ENV

step() { echo; say "[$1/5] $2"; }
# Runs a command with its output in a log; shows the end of the log if it fails.
logged() {
  LOG="$BUILD/$1.log"
  shift
  say "output: $LOG"
  "$@" > "$LOG" 2>&1 || {
    local code=$?
    tail -n 40 "$LOG" >&2
    die "this step failed with exit code $code. Full output: $LOG"
  }
}

passes_check() {
  [ -f "$1/Contents/Resources/dist-webapp/index.html" ] || { say "the page bundle is missing in $1" >&2; return 1; }
  codesign --verify --strict "$1" || return 1
  HOME="$PRIVATE_HOME" CFFIXED_USER_HOME="$PRIVATE_HOME" HERMES_HOME="$PRIVATE_HOME/hermes" TMPDIR="$BUILD/tmp" \
    perl -e 'alarm 120; exec @ARGV or die "cannot start $ARGV[0]: $!\n"' "$1/$EXE" --check-startup
}

# A run that was killed during the swap left the old app aside.
if present "$BACKUP"; then
  say "finishing an interrupted install in $DEST"
  if [ -e "$APP" ] && passes_check "$APP"; then rm -rf "$BACKUP"; else restore; fi
fi

# Changes to the pages that this version of Wings needs on top of the pinned commit, if any.
PATCH_ARGS=() PAGES="$BUILD/pages-$PIN"
while IFS= read -r patch; do
  if [ -f "$patch" ]; then PATCH_ARGS+=(--patch "$patch"); fi
done < <(LC_ALL=C; printf '%s\n' "$TOOLS"/webapp-patches/*.patch)
if [ "${#PATCH_ARGS[@]}" -gt 0 ]; then
  PAGES="$PAGES-$(cat "$TOOLS"/webapp-patches/*.patch | shasum -a 256 | cut -c1-16)"
fi
if [ -f "$PAGES/index.html" ]; then
  step 1 "pages: already built for hermes-agent ${PIN:0:10}"
else
  step 1 "downloading hermes-agent at ${PIN:0:10} (one commit, no sign-in)"
  REPO="$BUILD/hermes-agent.git"
  # No sign-in, no question, and none of the user's hooks.
  repo_git() { GIT_TERMINAL_PROMPT=0 git -c credential.helper= -c core.hooksPath=/dev/null -C "$REPO" "$@"; }
  if ! repo_git cat-file -e "$PIN^{commit}" 2>/dev/null; then
    rm -rf "$REPO"
    git init --quiet --bare --template= "$REPO"
    logged download repo_git fetch --depth 1 --no-tags "$HERMES_REPO" "$PIN"
  fi
  repo_git show "$PIN:pm/lock.json" > "$BUILD/lock.json"

  # download <key in the lock file> <file>: fetches the pinned address and checks its SHA-256.
  download() {
    local url sum have
    url="$(json "$BUILD/lock.json" "$1.url")"
    sum="$(json "$BUILD/lock.json" "$1.sha256")"
    [[ "$url" == https://* && "$sum" =~ ^[0-9a-f]{64}$ ]] || die "the lock file of hermes-agent has no usable entry for $1."
    if [ ! -f "$2" ]; then
      curl --fail --silent --show-error --location --proto '=https' --retry 3 --connect-timeout 30 \
        --output "$2.part" "$url" || die "cannot download $url"
      mv "$2.part" "$2"
    fi
    have="$(shasum -a 256 "$2" | awk '{ print $1 }')"
    if [ "$have" != "$sum" ]; then
      rm -f "$2"
      die "wrong checksum for $url: expected $sum, got $have. The file was deleted and not used."
    fi
  }
  step 2 "downloading Node.js $(json "$BUILD/lock.json" packages.node.version) and pnpm $(json "$BUILD/lock.json" packages.pnpm.version) into the build folder"
  NODE="$BUILD/tools/node" PNPM="$BUILD/tools/pnpm"
  rm -rf "$NODE" "$PNPM"
  mkdir -p "$NODE" "$PNPM"
  download "packages.node.artifacts.$PLATFORM" "$BUILD/node.tar.xz"
  download "packages.pnpm.artifacts.$PLATFORM.0" "$BUILD/pnpm-exe.tgz"
  download "packages.pnpm.artifacts.$PLATFORM.1" "$BUILD/pnpm.tgz"
  tar -xf "$BUILD/node.tar.xz" -C "$NODE" --strip-components 1
  tar -xf "$BUILD/pnpm-exe.tgz" -C "$PNPM" --strip-components 1
  tar -xf "$BUILD/pnpm.tgz" -C "$PNPM" --strip-components 1 package/dist
  chmod +x "$PNPM/pnpm"

  step 3 "building the pages (several minutes)"
  # A repository of its own: Tailwind reads the ignore rules of the repository around the pages,
  # and with those of this clone it picks up hundreds of stray class names from the dependencies.
  rm -rf "$BUILD/web"
  git init --quiet --template= "$BUILD/web"
  logged pages env HOME="$PRIVATE_HOME" TMPDIR="$BUILD/tmp" CI=true PATH="$NODE/bin:$PNPM:$PATH" \
    XDG_CONFIG_HOME="$PRIVATE_HOME/config" XDG_CACHE_HOME="$PRIVATE_HOME/cache" \
    XDG_DATA_HOME="$PRIVATE_HOME/data" XDG_STATE_HOME="$PRIVATE_HOME/state" \
    pnpm_config_store_dir="$BUILD/pnpm-store" pnpm_config_cache_dir="$PRIVATE_HOME/cache/pnpm" \
    pnpm_config_state_dir="$PRIVATE_HOME/state/pnpm" \
    "$TOOLS/build-webapp.sh" --repo "$REPO" --ref "$PIN" --out "$BUILD/web/pages" \
    ${PATCH_ARGS[@]+"${PATCH_ARGS[@]}"}
  [ -f "$BUILD/web/pages/index.html" ] || die "the page build made no index.html."
  rm -rf "$BUILD"/pages-*
  mv "$BUILD/web/pages" "$PAGES"
  # Only the finished pages are needed from here on.
  rm -rf "$REPO" "$BUILD/web" "$BUILD/tools" "$BUILD/pnpm-store" "$BUILD"/*.tgz "$BUILD/node.tar.xz"
fi

step 4 "building the app (several minutes)"
logged app "$TOOLS/mac-build-wings.sh" --release --locked --work-dir "$BUILD/app" --out-dir "$BUILD/app-out" \
  --webapp-dir "$PAGES" --toolchain-bin "$RUST_BIN"

step 5 "installing to $APP"
mkdir -p "$DEST"
rm -rf "$STAGED"
copy_tree_cow_or_plain "$BUILD/app-out/$APP_NAME" "$STAGED"
passes_check "$STAGED" || die "the new app did not pass its startup check. Nothing was replaced."
if [ "$STAGE_ONLY" = 1 ]; then
  mv "$STAGED" "$APP"
  say "Staged: $APP"
  exit 0
fi
refuse_if_running "The finished build is kept, so that will be quick."
present "$APP" || HAD_APP=0
INSTALLING=1
if [ "$HAD_APP" = 1 ]; then mv "$APP" "$BACKUP" || die "cannot move the old app aside. It is unchanged."; fi
mv "$STAGED" "$APP"
passes_check "$APP" || die "the installed app did not pass its startup check."
INSTALLING=0
rm -rf "$BACKUP"

if [ "$KEEP_BUILD" = 0 ]; then
  LOCKED=0
  rm -rf "$BUILD" || say "note: could not delete $BUILD; you can delete it yourself."
  rmdir "$ROOT/target" 2>/dev/null || true
fi
echo
say "DONE: $APP"
if [ "$OPEN" = 1 ]; then open "$APP"; else say "open it from Finder or with: open \"$APP\""; fi
