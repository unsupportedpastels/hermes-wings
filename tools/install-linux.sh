#!/usr/bin/env bash
# Build from this checkout. Only the app, its launcher and the per-user URI
# association are installed. Build tools and their caches stay under target/.
set -euo pipefail
umask 077

usage() {
  cat <<'EOF'
Usage: tools/install-linux.sh [OPTIONS]

Build and install Hermes Wings and its embedded pages for the current user.
Run the same command again to update. The script never runs sudo.

  --dest <folder>  App directory (default: $XDG_DATA_HOME/hermes-wings-app
                   or ~/.local/share/hermes-wings-app)
  --dry-run        Check requirements and show the plan without writing files
  --keep-build     Keep target/install-linux for faster updates
  -h, --help       Print this help

Exit codes: 0 installed or ready, 1 check or installation failed, 2 wrong usage.
EOF
}

say() { printf 'install: %s\n' "$*"; }
die() { printf 'install: ERROR: %s\n' "$*" >&2; exit 1; }
bad_usage() { printf 'install: %s\n' "$*" >&2; exit 2; }
DEST='' DRY=0 KEEP=0 STAGE_ONLY=0
while (($#)); do
  case $1 in
    --dest) [[ -n ${2:-} && $2 != --* ]] || bad_usage '--dest needs a folder'; DEST=$2; shift 2 ;;
    --stage-only) STAGE_ONLY=1; KEEP=1; shift ;;
    --dry-run) DRY=1; shift ;;
    --keep-build) KEEP=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) bad_usage "unknown option: $1" ;;
  esac
done
[[ $(uname -s) == Linux ]] || die 'This installer is for Linux.'
[[ $(id -u) != 0 ]] || die 'Run as your normal user, not as root or with sudo.'
[[ ${HOME:-} == /* ]] || die 'HOME must be an absolute path.'
case $(uname -m) in
  x86_64) PLATFORM=linux-x64 ;;
  aarch64) PLATFORM=linux-arm64 ;;
  *) die 'This build needs x86-64 or ARM64 Linux.' ;;
esac
TOOLS=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
ROOT=$(dirname "$TOOLS")
BUILD=$ROOT/target/install-linux
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
[[ $DATA == /* && ${XDG_CONFIG_HOME:-$HOME/.config} == /* ]] || die 'XDG directories must be absolute paths.'
DESKTOP_ID=ai.nousresearch.hermes.wings.desktop
DESKTOP=$DATA/applications/$DESKTOP_ID
if ((STAGE_ONLY)); then
  [[ -n $DEST && ! -e $DEST && ! -e $DEST.previous && ! -L $DEST.previous ]] || die '--stage-only needs a fresh --dest.'
fi
DEST=${DEST:-$DATA/hermes-wings-app}
[[ ! -L $DEST ]] || die 'Choose an app directory that is not a symbolic link.'
DEST=$(realpath -m -- "$DEST")
PARENT=$(dirname -- "$DEST")
BACKUP=$DEST.previous
REPO_URL=${WINGS_HERMES_REPO:-https://github.com/NousResearch/hermes-agent.git}
RUST=$(sed -n 's/^ *RUST_TOOLCHAIN: *"\{0,1\}\([0-9.]*\)"\{0,1\} *$/\1/p' "$ROOT/.github/workflows/ci.yml")
[[ $RUST =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die 'Cannot read the Rust version from ci.yml.'

# Collect all distribution packages first, including the tools used later to
# read the lock file and register hermes:// links. No package manager writes.
packages=(git curl ca-certificates tar util-linux bubblewrap xdg-dbus-proxy xdg-utils desktop-file-utils)
if command -v dpkg-query >/dev/null; then
  install_cmd='sudo apt install'
  packages+=(python3 xz-utils build-essential pkg-config libfontconfig-dev libfreetype-dev
    libxcb1-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libvulkan1 libwebkit2gtk-4.1-0 xwayland)
  installed() { [[ $(dpkg-query -W -f='${Status}' "$1" 2>/dev/null) == 'install ok installed' ]]; }
elif command -v pacman >/dev/null; then
  install_cmd='sudo pacman -S --needed'
  packages+=(python xz base-devel fontconfig freetype2 libxcb wayland libxkbcommon
    libxkbcommon-x11 vulkan-icd-loader webkit2gtk-4.1 xorg-xwayland)
  installed() { pacman -Q "$1" >/dev/null 2>&1; }
elif command -v rpm >/dev/null; then
  install_cmd='sudo dnf install'
  packages+=(python3 xz gcc gcc-c++ make pkgconf-pkg-config fontconfig-devel freetype-devel
    libxcb-devel wayland-devel libxkbcommon-devel libxkbcommon-x11-devel vulkan-loader webkit2gtk4.1 xorg-x11-server-Xwayland)
  installed() { rpm -q --whatprovides "$1" >/dev/null 2>&1; }
else
  die 'To check packages, this installer needs dpkg-query, pacman or rpm.'
fi
missing=()
for pkg in "${packages[@]}"; do installed "$pkg" || missing+=("$pkg"); done
errors=0
need() { say "$*" >&2; errors=1; }
if ((${#missing[@]})); then need "Install the missing packages: $install_cmd ${missing[*]}"; fi

# Use the exact CI compiler, not the user's default toolchain if it differs.
RUST_BIN=${RUSTUP_HOME:-$HOME/.rustup}/toolchains/$RUST-$(uname -m)-unknown-linux-gnu/bin
if [[ ! -x $RUST_BIN/cargo || ! -x $RUST_BIN/rustc ]]; then
  RUST_BIN=$(dirname -- "$(command -v rustc || true)")
fi
if [[ ! -x $RUST_BIN/cargo || $(RUSTUP_AUTO_INSTALL=0 "$RUST_BIN/rustc" --version 2>/dev/null || :) != "rustc $RUST "* ]]; then
  need "Install Rust $RUST with rustup: rustup toolchain install $RUST --profile minimal (see https://rustup.rs)."
elif [[ -x $RUST_BIN/rustup ]]; then
  # rustup proxies cannot find their toolchain after HOME changes.
  actual=$(RUSTUP_AUTO_INSTALL=0 "$RUST_BIN/rustup" which rustc 2>/dev/null || :)
  if [[ -x $actual ]]; then RUST_BIN=$(dirname -- "$actual"); else need "Cannot locate Rust $RUST."; fi
fi
fmt_gib() {
  awk -v kb="$1" 'BEGIN { t = int((kb * 10) / 1048576); if (t % 10 == 0) printf "%d", t / 10; else printf "%.1f", t / 10 }'
}
need_kb=$((8 * 1048576))
root_df=$(df -Pk "$ROOT" | awk 'NR==2 { print $1 "\t" $4 }')
root_dev=${root_df%%$'\t'*}
free=${root_df#*$'\t'}
used=0
if [[ -d $BUILD && ! -L $ROOT/target && ! -L $BUILD ]] \
  && [[ -f $BUILD/.wings-build || -z $(ls -A "$BUILD" 2>/dev/null) ]]; then
  build_dev=$(df -Pk "$BUILD" 2>/dev/null | awk 'NR==2 { print $1 }' || true)
  if [[ -n $build_dev && $build_dev == "$root_dev" ]]; then
    used=$(du -sk "$BUILD" 2>/dev/null | awk 'NR==1 { print $1 }' || true)
  fi
fi
used=${used:-0}
free=${free:-0}
if ((free + used < need_kb)); then
  free_disp=$(fmt_gib "$free")
  printf 'install: DISK_SPACE free_kb=%s reusable_kb=%s needed_kb=%s path=%s\n' "$free" "$used" "$need_kb" "$ROOT" >&2
  if ((used > 0)); then
    reuse_disp=$(fmt_gib "$used")
    need "8 GiB of free disk space for the build ($free_disp GiB free, $reuse_disp GiB reusable at $ROOT)."
  else
    need "8 GiB of free disk space for the build ($free_disp GiB free at $ROOT)."
  fi
elif ((STAGE_ONLY && used > 0 && free < 1048576)); then
  printf 'install: DISK_SPACE_CLEAR\n' >&2
fi

writable() {
  local path=$1
  while [[ ! -e $path ]]; do path=$(dirname -- "$path"); done
  [[ -d $path && -w $path && -x $path ]]
}
for path in "$BUILD" "$PARENT" "$DATA/applications" "${XDG_CONFIG_HOME:-$HOME/.config}"; do
  writable "$path" || need "Write access needed: $path"
done
[[ ! -L $ROOT/target && ! -L $BUILD ]] || need 'The build directory must not be a symbolic link.'
[[ $DEST != / && $DEST != *[[:cntrl:]]* ]] || need 'Choose a different app directory.'
for path in "$HOME/.hermes" "${HERMES_HOME:-$HOME/.hermes}" "$DATA/hermes-wings"; do
  path=$(realpath -m -- "$path")
  if [[ $DEST/ == "$path/"* || $BUILD/ == "$path/"* || $path/ == "$DEST/"* || $path/ == "$BUILD/"* ]]; then
    need "Keep the app and build separate from $path."
  fi
done
if [[ $DEST/ == "$BUILD/"* || $BUILD/ == "$DEST/"* || $DESKTOP/ == "$DEST/"* ]]; then
  need 'The app, launcher and build directories must be separate.'
fi
owned() { [[ -d $1 && ! -L $1 && -f $1/.wings-install && -f $1/hermes-wings ]]; }
if [[ -e $DEST ]] && ! owned "$DEST"; then
  [[ -d $DEST && -z $(ls -A "$DEST") ]] || need "Not a Wings installation: $DEST. Choose an empty folder."
fi
if [[ -e $BACKUP || -L $BACKUP ]]; then owned "$BACKUP" || need "Not a Wings backup: $BACKUP"; fi
if [[ -d $BUILD && ! -f $BUILD/.wings-build && -n $(ls -A "$BUILD") ]]; then need "Not a Wings build folder: $BUILD"; fi
((errors == 0)) || die 'Nothing changed. Fix the checks above and run again.'

json() {
  python3 -I -c 'import json, sys
with open(sys.argv[1]) as f: item = json.load(f)
for k in sys.argv[2].split("."): item = item[int(k)] if isinstance(item, list) else item[k]
print(item)' "$1" "$2"
}
PIN=$(json "$ROOT/crates/wings-tokens/design-manifest.json" source.commit_full) || die 'Cannot read the page source commit.'
[[ $PIN =~ ^[0-9a-f]{40}$ ]] || die 'Expected a full page source commit.'
refuse_running() {
  local process
  [[ -e $DEST/hermes-wings ]] || return 0
  for process in /proc/[0-9]*/exe; do
    if [[ $process -ef $DEST/hermes-wings ]]; then die 'Hermes Wings is running. Quit it and try again.'; fi
  done
}
refuse_running
say "Build folder: $BUILD"
say "Build Hermes Agent pages at $PIN with the pinned Node.js and pnpm; build Wings with Rust $RUST."
say "Install to $DEST and keep any installed handler for hermes:// links."
if ((DRY)); then say 'Dry run: nothing changed.'; exit 0; fi

mkdir -p "$ROOT/target" "$PARENT" "$DATA/applications" "${XDG_CONFIG_HOME:-$HOME/.config}"
exec 9<"$ROOT/target"
flock -n 9 || die 'Another install is running in this checkout.'
exec 8<"$DATA/applications"
flock -n 8 || die 'Another install is updating the launcher.'
mkdir -p "$BUILD"
chmod 700 "$BUILD"
touch "$BUILD/.wings-build"
PRIVATE=$BUILD/home
mkdir -p "$PRIVATE" "$BUILD/tmp"
export TMPDIR=$BUILD/tmp
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_NO_LAZY_FETCH NODE_OPTIONS NODE_PATH NODE_ENV
logged() {
  local log=$BUILD/$1.log
  shift
  say "Output: $log"
  "$@" >"$log" 2>&1 || { tail -n 35 "$log" >&2; die "Build failed. See $log"; }
}
private_env() {
  export HOME=$PRIVATE HERMES_HOME=$PRIVATE/hermes XDG_CONFIG_HOME=$PRIVATE/config XDG_CACHE_HOME=$PRIVATE/cache
  export XDG_DATA_HOME=$PRIVATE/data XDG_STATE_HOME=$PRIVATE/state CARGO_HOME=$BUILD/cargo CARGO_TARGET_DIR=$BUILD/rust
  export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_TERMINAL_PROMPT=0
  unset SSH_AUTH_SOCK GIT_ASKPASS GIT_SSH_COMMAND NPM_CONFIG_USERCONFIG
}
check() (
  private_env
  [[ -s $1/dist-webapp/index.html && -x $1/hermes-wings ]] || exit 1
  timeout 120 "$1/hermes-wings" --check-startup
)

# Continue an interrupted swap before starting another build.
if [[ -d $BACKUP ]]; then
  if owned "$DEST" && check "$DEST"; then rm -rf -- "$BACKUP"; else
    if owned "$DEST"; then rm -rf -- "$DEST"; fi
    mv -T -- "$BACKUP" "$DEST"
  fi
fi

patches=()
export LC_ALL=C
for file in "$TOOLS"/webapp-patches/*.patch; do
  if [[ -f $file ]]; then patches+=(--patch "$file"); fi
done
key=$(sha256sum "$TOOLS/build-webapp.sh" | cut -d' ' -f1)
if ((${#patches[@]})); then
  key=$(printf '%s\n' "$key" "$(sha256sum "$TOOLS"/webapp-patches/*.patch)" | sha256sum | cut -d' ' -f1)
fi
PAGES=$BUILD/pages-$PIN-${key:0:16}
repo_git() { git -c credential.helper= -c core.hooksPath=/dev/null -C "$REPO" "$@"; }
download() {
  local url sum
  url=$(json "$BUILD/lock.json" "$1.url")
  sum=$(json "$BUILD/lock.json" "$1.sha256")
  [[ $url == https://* && $sum =~ ^[0-9a-f]{64}$ ]] || die "Bad download pin for $1."
  if [[ ! -f $2 ]]; then
    curl -q --fail --silent --show-error --location --proto '=https' --retry 3 --connect-timeout 30 --output "$2.part" "$url" || die "Cannot download $url."
    mv "$2.part" "$2"
  fi
  if [[ $(sha256sum "$2" | cut -d' ' -f1) != "$sum" ]]; then
    rm -f "$2"
    die "Wrong checksum for $url. Removed the file without using it."
  fi
}
if [[ ! -s $PAGES/index.html ]]; then
  (
    private_env
    REPO=$BUILD/hermes-agent.git
    if ! repo_git cat-file -e "$PIN^{commit}" 2>/dev/null; then
      rm -rf "$REPO"
      git init --quiet --bare --template= "$REPO"
      logged download repo_git fetch --depth 1 --no-tags -- "$REPO_URL" "$PIN"
    fi
    repo_git show "$PIN:pm/lock.json" >"$BUILD/lock.json"
    NODE=$BUILD/tools/node PNPM=$BUILD/tools/pnpm
    rm -rf "$BUILD/tools" "$BUILD/web"
    mkdir -p "$NODE" "$PNPM"
    download "packages.node.artifacts.$PLATFORM" "$BUILD/node.tar.xz"
    download "packages.pnpm.artifacts.$PLATFORM.0" "$BUILD/pnpm-exe.tgz"
    download "packages.pnpm.artifacts.$PLATFORM.1" "$BUILD/pnpm.tgz"
    tar -xf "$BUILD/node.tar.xz" -C "$NODE" --strip-components 1
    tar -xf "$BUILD/pnpm-exe.tgz" -C "$PNPM" --strip-components 1
    tar -xf "$BUILD/pnpm.tgz" -C "$PNPM" --strip-components 1 package/dist
    chmod +x "$PNPM/pnpm"
    git init --quiet --template= "$BUILD/web"
    logged pages env CI=true PATH="$NODE/bin:$PNPM:$PATH" pnpm_config_store_dir="$BUILD/pnpm-store" \
      "$TOOLS/build-webapp.sh" --repo "$REPO" --ref "$PIN" --out "$BUILD/web/pages" "${patches[@]}"
    [[ -s $BUILD/web/pages/index.html ]] || die 'The page build made no index.html.'
    mv -T "$BUILD/web/pages" "$PAGES"
  )
fi
(
  private_env
  cd "$ROOT"
  logged app env PATH="$RUST_BIN:$PATH" cargo build -p wings-app --bin hermes-wings --release --locked
)

STAGE=$(mktemp -d "$DEST.new.XXXXXXXX")
ENTRY='' SWAPPING=0 HAD_APP=0 HAD_ENTRY=0
# xdg-mime can report an error after updating a user association. Keep
# both the current and legacy locations until registration succeeds.
MIME_FILES=("${XDG_CONFIG_HOME:-$HOME/.config}/mimeapps.list" "$DATA/applications/mimeapps.list")
MIME_BACKUP='' REGISTERING=0
save_associations() {
  local i
  MIME_BACKUP=$(mktemp -d "$BUILD/tmp/associations.XXXXXXXX")
  for i in "${!MIME_FILES[@]}"; do
    if [[ -f ${MIME_FILES[i]} ]]; then cp -p -- "${MIME_FILES[i]}" "$MIME_BACKUP/$i"; fi
  done
  REGISTERING=1
}
restore_associations() {
  local i
  for i in "${!MIME_FILES[@]}"; do
    if [[ -f $MIME_BACKUP/$i ]]; then
      cp -p -- "$MIME_BACKUP/$i" "${MIME_FILES[i]}"
    else
      rm -f -- "${MIME_FILES[i]}"
    fi
  done
}

# A desktop ID can also name an entry in an applications subdirectory.
handler_installed() {
  python3 -I - "$1" "$DATA" "${XDG_DATA_DIRS:-/usr/local/share:/usr/share}" <<'PY'
import sys
from pathlib import Path
handler, user, system = sys.argv[1:]
for directory in [user, *system.split(":")]:
    if not Path(directory).is_absolute():
        continue
    root = Path(directory) / "applications"
    if (root / handler).is_file():
        sys.exit(0)
    if "-" in handler:
        for path in root.rglob("*.desktop"):
            if "-".join(path.relative_to(root).parts) == handler and path.is_file():
                sys.exit(0)
sys.exit(1)
PY
}

finish() {
  local status=$?
  trap - EXIT
  if ((SWAPPING)); then
    if [[ ! -d $STAGE ]] && owned "$DEST"; then rm -rf -- "$DEST"; fi
    if [[ -d $BACKUP ]]; then mv -T -- "$BACKUP" "$DEST"; fi
    if ((HAD_ENTRY)); then cp -p "$BUILD/launcher.previous" "$DESKTOP"; else rm -f "$DESKTOP"; fi
    update-desktop-database "$DATA/applications" >/dev/null 2>&1 || :
    if ((REGISTERING)); then restore_associations; fi
  fi
  if [[ -n $MIME_BACKUP ]]; then rm -rf -- "$MIME_BACKUP"; fi
  rm -rf -- "$STAGE"
  if [[ -n $ENTRY ]]; then rm -f -- "$ENTRY"; fi
  exit "$status"
}
trap finish EXIT
trap 'exit 1' HUP INT TERM
cp "$BUILD/rust/release/hermes-wings" "$STAGE/"
cp -R "$PAGES" "$STAGE/dist-webapp"
cp -R "$ROOT/crates/wings-icons/assets/fonts" "$STAGE/fonts"
cp "$ROOT/crates/wings-icons/assets/brand/app-icon-light-png.png" "$STAGE/icon.png"
cp "$ROOT/LICENSE" "$ROOT/THIRD-PARTY-NOTICES.txt" "$STAGE/"
touch "$STAGE/.wings-install"
check "$STAGE" || die 'The new app did not pass its startup check. Nothing was replaced.'
if ((STAGE_ONLY)); then
  mv -T -- "$STAGE" "$DEST"
  say "Staged: $DEST"
  exit 0
fi
ENTRY=$(mktemp --suffix=.desktop "$DATA/applications/.wings.XXXXXXXX")
python3 -I - "$DEST" >"$ENTRY" <<'PY'
import sys
path = sys.argv[1]
# Desktop entries unescape strings before parsing the quoted Exec command.
def text(s):
    return s.replace('\\', '\\\\')
exe = ''.join(('\\' if c in '\\"`$' else '') + c for c in path).replace('%', '%%')
print(f"""[Desktop Entry]
Type=Application
Name=Hermes Wings
Exec="{text(exe)}/hermes-wings" %u
Icon={text(path)}/icon.png
Terminal=false
Categories=Network;Chat;
MimeType=x-scheme-handler/hermes;""")
PY
desktop-file-validate "$ENTRY" || die 'The desktop launcher did not pass validation.'
refuse_running
if [[ -e $DESKTOP ]]; then cp -p "$DESKTOP" "$BUILD/launcher.previous"; HAD_ENTRY=1; fi
if owned "$DEST"; then HAD_APP=1; fi
if [[ -e $DEST && $HAD_APP == 0 && -n $(ls -A "$DEST") ]]; then die 'The app directory changed during the build.'; fi
# Query before publishing the new desktop file: it might otherwise become
# the fallback simply because it appeared in the desktop database.
SCHEME=x-scheme-handler/hermes
handler=$(xdg-mime query default "$SCHEME") || die 'Could not check the default for hermes:// links.'
SWAPPING=1
if ((HAD_APP)); then mv -T -- "$DEST" "$BACKUP"; fi
mv -T -- "$STAGE" "$DEST"
check "$DEST" || die 'The installed app did not pass its startup check.'
mv -T -- "$ENTRY" "$DESKTOP"
update-desktop-database "$DATA/applications"
if [[ -n $handler && $handler != "$DESKTOP_ID" ]] && handler_installed "$handler"; then
  say "Kept $handler for hermes:// links. To switch, run: xdg-mime default $DESKTOP_ID $SCHEME"
else
  save_associations
  xdg-mime default "$DESKTOP_ID" "$SCHEME" || die 'Could not register hermes:// links.'
fi
SWAPPING=0
rm -rf -- "$BACKUP"
if ((!KEEP)); then rm -rf -- "$BUILD"; fi
say "DONE: $DEST/hermes-wings"
