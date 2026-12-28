#!/usr/bin/env bash
# Builds the Hermes Desktop web bundle that Wings embeds, from one exact commit and, when named,
# patches from tools/webapp-patches on top of it.
#
#   tools/build-webapp.sh --repo <hermes-agent clone> --ref <commit> --out <new dir> [--work <new dir>]
#                         [--patch <file>]...
#
# The clone is only read (`git archive`). Everything is built in --work, which is deleted
# on success unless it was named explicitly. Dependencies come from the commit's own
# pnpm-lock.yaml with install scripts off (build-webapp.mjs sets that itself).
#
# Needs on PATH: node and pnpm at the versions the commit pins in pm/lock.json.
# Set WINGS_WEBAPP_OFFLINE=1 to refuse registry access and use only the local pnpm store.
# Prints: file count, SHA-256 of index.html, and one combined SHA-256 over every file.
set -euo pipefail

usage() { sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'; }
die() { echo "build-webapp: $*" >&2; exit 1; }

REPO="" REF="" OUT="" WORK="" KEEP_WORK=0 PATCHES=()
while [ $# -gt 0 ]; do
  case "$1" in
    --repo|--ref|--out|--work|--patch) [ $# -ge 2 ] || die "missing value for $1" ;;
  esac
  case "$1" in
    --repo) REPO="$2"; shift 2 ;;
    --ref) REF="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --work) WORK="$2"; KEEP_WORK=1; shift 2 ;;
    --patch) [ -f "$2" ] || die "no such patch: $2"; PATCHES+=("$(realpath "$2")"); shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[ -n "$REPO" ] && [ -n "$REF" ] && [ -n "$OUT" ] || { usage >&2; exit 2; }
[ ! -e "$OUT" ] || die "--out already exists: $OUT"

export GIT_NO_LAZY_FETCH=1
COMMIT="$(git -C "$REPO" rev-parse --verify "$REF^{commit}")" || die "unknown commit: $REF"
if [ -z "$WORK" ]; then
  WORK="$(mktemp -d "$(dirname "$OUT")/webapp-build.XXXXXX")"
else
  [ ! -e "$WORK" ] || die "--work already exists: $WORK"
  mkdir -p "$WORK"
fi

# Exactly the inputs that scripts/build/freshness.mjs hashes for the `webapp` product.
git -C "$REPO" archive "$COMMIT" \
  apps/desktop apps/shared package.json pnpm-lock.yaml pnpm-workspace.yaml .npmrc \
  pm/lock.json scripts/build | tar -x -C "$WORK"

# Outside of any repository `git apply` changes plain files, and fails when one hunk does not fit.
for patch in ${PATCHES[@]+"${PATCHES[@]}"}; do
  (cd "$WORK" && GIT_CEILING_DIRECTORIES="$(dirname "$(pwd -P)")" git apply --whitespace=nowarn "$patch")
done

pin() {
  node -e 'const p=JSON.parse(require("fs").readFileSync(process.argv[1])).packages;console.log(p[process.argv[2]].version)' \
    "$WORK/pm/lock.json" "$1"
}
[ "$(node --version)" = "v$(pin node)" ] || die "needs node $(pin node), found $(node --version)"
[ "$(pnpm --version)" = "$(pin pnpm)" ] || die "needs pnpm $(pin pnpm), found $(pnpm --version)"

if [ "${WINGS_WEBAPP_OFFLINE:-0}" = 1 ]; then export pnpm_config_offline=true; fi
(cd "$WORK" && node apps/desktop/scripts/build-webapp.mjs)

mkdir -p "$(dirname "$OUT")"
cp -R "$WORK/apps/desktop/dist-webapp" "$OUT"
if [ "$KEEP_WORK" = 0 ]; then rm -rf "$WORK"; fi

sha() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
cd "$OUT"
echo "commit   $COMMIT"
for patch in ${PATCHES[@]+"${PATCHES[@]}"}; do echo "patch    $(sha "$patch" | cut -d' ' -f1)  $(basename "$patch")"; done
echo "files    $(find . -type f | wc -l | tr -d ' ')"
echo "index    $(sha index.html | cut -d' ' -f1)"
echo "combined $(find . -type f -print0 | LC_ALL=C sort -z | while IFS= read -r -d '' f; do sha "$f"; done | sha | cut -d' ' -f1)"
