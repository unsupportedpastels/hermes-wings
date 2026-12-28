# shellcheck shell=bash
# File, path and toolchain helpers.
# Sourced by tools/mac-build-wings.sh, which sets every variable used here.

copy_tree_cow_or_plain() {
  local src="$1"
  local dst="$2"
  if [[ -d "$src" ]]; then
    src="$(cd -- "$src" && pwd -P)"
  fi
  local existed=0
  if [[ -e "$dst" ]]; then
    existed=1
  fi
  if ! cp -cR "$src" "$dst" 2>/dev/null; then
    if [[ "$existed" -eq 0 ]]; then
      find "$dst" -type d ! -perm -u+w -exec chmod u+w {} + 2>/dev/null || true
      rm -rf "$dst"
    fi
    cp -R "$src" "$dst"
  fi
}

overlay_tree_missing() {
  local src="${1%/}"
  local dst="${2%/}"
  if command -v rsync >/dev/null 2>&1; then
    rsync -a --ignore-existing "$src/" "$dst/"
    return 0
  fi
  (
    cd "$src"
    while IFS= read -r -d '' rel; do
      local target="$dst/${rel#./}"
      if [[ -d "$rel" && ! -L "$rel" ]]; then
        mkdir -p "$target"
      elif [[ ! -e "$target" && ! -L "$target" ]]; then
        cp -cpP "$rel" "$target" 2>/dev/null || cp -pP "$rel" "$target"
      fi
    done < <(find . -mindepth 1 \( -type d -o -type f -o -type l \) -print0)
  )
}

hash_tree_sha256() {
  local root="$1"
  (
    cd -P -- "$root"
    local -a reg_files=()
    local rel
    while IFS= read -r -d '' rel; do
      if [[ -L "$rel" ]]; then
        printf 'symlink\t%s\t%s\n' "${rel#./}" "$(readlink "$rel")"
      else
        reg_files+=("$rel")
      fi
    done < <(find . \( -type f -o -type l \) -print0 | LC_ALL=C sort -z)
    if [[ "${#reg_files[@]}" -gt 0 ]]; then
      printf '%s\0' "${reg_files[@]}" | xargs -0 shasum -a 256
    fi
  )
}

xml_escape() {
  printf '%s\n' "$1" | sed \
    -e 's/&/\&amp;/g' \
    -e 's/</\&lt;/g' \
    -e 's/>/\&gt;/g' \
    -e 's/"/\&quot;/g' \
    -e "s/'/\&apos;/g"
}

reject_inside_dir() {
  local label="$1"
  local base="$2"
  if [[ -n "$base" && -d "$base" ]]; then
    local resolved work_resolved out_resolved prefix work_prefix out_prefix
    resolved="$(canonicalize_sb_path "$base")"
    work_resolved="$(canonicalize_sb_path "$WORK_DIR")"
    out_resolved="$(canonicalize_sb_path "$OUT_DIR")"
    prefix="${resolved%/}"
    work_prefix="${work_resolved%/}"
    out_prefix="${out_resolved%/}"
    case "$work_resolved/" in
      "$prefix"/*)
        echo "mac-build-wings: refusing to place --work-dir inside $label $resolved" >&2
        exit 1
        ;;
    esac
    case "$out_resolved/" in
      "$prefix"/*)
        echo "mac-build-wings: refusing to place --out-dir inside $label $resolved" >&2
        exit 1
        ;;
    esac
    case "$resolved/" in
      "$work_prefix"/*)
        echo "mac-build-wings: refusing to place $label $resolved inside --work-dir $work_resolved" >&2
        exit 1
        ;;
    esac
    case "$resolved/" in
      "$out_prefix"/*)
        echo "mac-build-wings: refusing to place $label $resolved inside --out-dir $out_resolved" >&2
        exit 1
        ;;
    esac
  fi
}

canonicalize_sb_path() {
  local raw="$1"
  if [[ -z "$raw" ]]; then
    return 0
  fi
  local resolved=""
  if command -v python3 >/dev/null 2>&1; then
    if resolved="$(PYTHONDONTWRITEBYTECODE=1 python3 -c 'import os, sys; sys.stdout.write(os.path.realpath(sys.argv[1]))' "$raw" 2>/dev/null)" && [[ -n "$resolved" ]]; then
      while [[ "$resolved" != "/" && "$resolved" == */ ]]; do
        resolved="${resolved%/}"
      done
      printf '%s' "$resolved"
      return 0
    fi
  fi
  # Fallback when python3 is unavailable: resolve the nearest existing
  # directory, collapse '.', '..', and duplicate '/' lexically, and repeat so
  # a symlink revealed after collapsing '..' (e.g. missing/../link) resolves.
  resolved="$raw"
  local iter=0
  while [[ "$iter" -lt 40 ]]; do
    iter=$((iter + 1))
    local step="$resolved"
    if [[ -d "$step" ]] && step="$(cd -P -- "$step" 2>/dev/null && pwd -P)"; then
      :
    else
      local cur="$step" suffix="" next part
      while [[ ! -d "$cur" ]]; do
        if [[ -L "$cur" ]]; then
          local link_target
          if link_target="$(readlink "$cur" 2>/dev/null)" && [[ -n "$link_target" ]]; then
            if [[ "$link_target" != /* ]]; then
              link_target="$(dirname -- "$cur")/$link_target"
            fi
            step="${link_target%/}$suffix"
            if [[ -z "$step" ]]; then
              step="/"
            fi
            if [[ "$step" == "$resolved" ]]; then
              break 2
            fi
            resolved="$step"
            continue 2
          fi
        fi
        next="$(dirname -- "$cur")"
        if [[ "$next" == "$cur" ]]; then
          break
        fi
        part="$(basename -- "$cur")"
        suffix="/$part$suffix"
        cur="$next"
      done
      if [[ -d "$cur" ]] && cur="$(cd -P -- "$cur" 2>/dev/null && pwd -P)"; then
        step="${cur%/}$suffix"
      fi
    fi
    local is_abs=0
    if [[ "$step" == /* ]]; then
      is_abs=1
    fi
    local -a raw_parts=() parts=()
    IFS='/' read -r -a raw_parts <<< "$step"
    if [[ "${#raw_parts[@]}" -gt 0 ]]; then
      local seg last_idx
      for seg in "${raw_parts[@]}"; do
        if [[ -z "$seg" || "$seg" == "." ]]; then
          continue
        elif [[ "$seg" == ".." ]]; then
          if [[ "${#parts[@]}" -gt 0 ]]; then
            last_idx=$((${#parts[@]} - 1))
            if [[ "${parts[$last_idx]}" != ".." ]]; then
              unset "parts[$last_idx]"
            elif [[ "$is_abs" -eq 0 ]]; then
              parts+=("..")
            fi
          elif [[ "$is_abs" -eq 0 ]]; then
            parts+=("..")
          fi
        else
          parts+=("$seg")
        fi
      done
    fi
    local normalized=""
    if [[ "${#parts[@]}" -eq 0 ]]; then
      if [[ "$is_abs" -eq 1 ]]; then
        normalized="/"
      else
        normalized="."
      fi
    else
      for seg in "${parts[@]}"; do
        if [[ "$is_abs" -eq 1 || -n "$normalized" ]]; then
          normalized="$normalized/$seg"
        else
          normalized="$seg"
        fi
      done
    fi
    if [[ "$normalized" == "$resolved" ]]; then
      break
    fi
    resolved="$normalized"
  done
  while [[ "$resolved" != "/" && "$resolved" == */ ]]; do
    resolved="${resolved%/}"
  done
  printf '%s' "$resolved"
}

assert_disjoint_path() {
  local cand_label="$1"
  local cand_raw="$2"
  local deny_label="$3"
  local deny_raw="$4"
  if [[ -z "$cand_raw" || -z "$deny_raw" ]]; then
    echo "mac-build-wings: refusing empty sandbox path ($cand_label='$cand_raw', $deny_label='$deny_raw')" >&2
    exit 2
  fi
  local cand deny
  cand="$(canonicalize_sb_path "$cand_raw")"
  deny="$(canonicalize_sb_path "$deny_raw")"
  if [[ -z "$cand" || -z "$deny" ]]; then
    echo "mac-build-wings: refusing empty sandbox path ($cand_label='$cand_raw', $deny_label='$deny_raw')" >&2
    exit 2
  fi
  if [[ "$cand" == "$deny" || "$cand" == "$deny"/* || "$deny" == "$cand"/* || "$cand" == "/" || "$deny" == "/" ]]; then
    echo "mac-build-wings: refusing overlapping sandbox path: $cand_label ($cand) overlaps $deny_label ($deny)" >&2
    exit 2
  fi
}

assert_disjoint_from_real_home() {
  if [[ -z "$REAL_HOME" ]]; then
    return 0
  fi
  local real_hermes real_keychain entry label path
  real_hermes="$(canonicalize_sb_path "$REAL_HOME/.hermes")"
  real_keychain="$(canonicalize_sb_path "$REAL_HOME/Library/Keychains")"
  for entry in "$@"; do
    label="${entry%%:*}"
    path="${entry#*:}"
    assert_disjoint_path "$label" "$path" "REAL_HERMES" "$real_hermes"
    assert_disjoint_path "$label" "$path" "REAL_KEYCHAIN" "$real_keychain"
  done
}

# Prints the folder of an already mounted Apple Metal toolchain, or nothing.
mounted_metal_bin() {
  local cand found=""
  for cand in /var/run/com.apple.security.cryptexd/mnt/com.apple.MobileAsset.MetalToolchain*/Metal.xctoolchain/usr/bin; do
    if [[ -x "$cand/metal" && -x "$cand/metallib" ]]; then
      found="$cand"
    fi
  done
  printf '%s' "$found"
}

# When Xcode's default xcrun cannot execute `metal` (missing MetalToolchain stub),
# create a work-dir-local xcrun shim routing only metal/metallib to WINGS_METAL_BIN
# or an already-mounted Apple MetalToolchain cryptex.
setup_metal_shim() {
  METAL_BIN="${WINGS_METAL_BIN:-}"
  if ! xcrun -sdk macosx metal --version >/dev/null 2>&1; then
    if [[ -z "$METAL_BIN" ]]; then
      METAL_BIN="$(mounted_metal_bin)"
    fi
    if [[ -n "$METAL_BIN" && -x "$METAL_BIN/metal" && -x "$METAL_BIN/metallib" ]]; then
      SHIM_DIR="$WORK_DIR/shim"
      mkdir -p "$SHIM_DIR"
      cat > "$SHIM_DIR/xcrun" <<'SHIM'
#!/bin/sh
set -eu
if [ "${1:-}" = -sdk ] || [ "${1:-}" = --sdk ]; then
  case "${3:-}" in
    metal|metallib)
      if [ -d "${2:-}" ]; then
        export SDKROOT="$2"
      fi
      shift 2
      ;;
    *)
      exec /usr/bin/xcrun "$@"
      ;;
  esac
fi
case "${1:-}" in
  metal|metallib)
    tool="$1"
    shift
    exec "${WINGS_METAL_BIN:?}/$tool" "$@"
    ;;
  *)
    exec /usr/bin/xcrun "$@"
    ;;
esac
SHIM
      chmod 0700 "$SHIM_DIR/xcrun"
      export WINGS_METAL_BIN="$METAL_BIN"
      export PATH="$SHIM_DIR:$PATH"
      echo "==> using Metal toolchain shim: $METAL_BIN"
    elif [[ -n "${WINGS_METAL_BIN:-}" ]]; then
      echo "mac-build-wings: WINGS_METAL_BIN is set but lacks executable metal/metallib: $WINGS_METAL_BIN" >&2
      exit 1
    else
      echo "mac-build-wings: Apple's Metal compiler is missing, and the app's shaders need it. Install Xcode, then run: xcodebuild -downloadComponent MetalToolchain" >&2
      exit 1
    fi
  fi
}

default_target_triple() {
  if [[ "$(uname -m)" == "x86_64" && "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" != "1" ]]; then
    echo "x86_64-apple-darwin"
  else
    echo "aarch64-apple-darwin"
  fi
}

default_jobs() {
  local cores
  cores="$(sysctl -n hw.ncpu 2>/dev/null || true)"
  if [[ "$cores" =~ ^[1-9][0-9]*$ ]]; then
    echo "$cores"
  else
    echo 4
  fi
}
