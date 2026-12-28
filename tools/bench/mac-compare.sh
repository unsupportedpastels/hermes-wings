#!/bin/bash
# Compares Hermes Wings and Hermes Desktop on a Mac while both are in use.
# Read-only: it lists processes and reads their counters. It starts, stops and
# changes nothing, sends nothing, and needs no password.
#
#   mac-compare.sh <label> [seconds]        for example: mac-compare.sh idle 300
#
# Open the app or apps first, start this, then do the thing you want to measure
# in one app at a time. One line per app: processes, processor seconds used in
# that time, memory now, bytes received and sent.
# Programs an app started itself, such as a local gateway, are not counted.
# macOS lists the web view helpers of every app without saying whose they are, so
# close Safari and other apps with web views for an exact Wings number.
set -u
label="${1:-run}"
seconds="${2:-60}"
case "$seconds" in *[!0-9]* | '') echo "seconds must be a number" >&2; exit 2 ;; esac
[ "$(uname)" = Darwin ] || { echo "this script is for macOS" >&2; exit 2; }

to_seconds() { awk -F'[-:]' '{ s = $NF; if (NF > 1) s += $(NF-1) * 60; if (NF > 2) s += $(NF-2) * 3600; if (NF > 3) s += $(NF-3) * 86400; print s + 0 }'; }

wings_pids() {
  main=$(ps -axo pid=,comm= | awk '/\/hermes-wings$/ { print $1; exit }')
  [ -n "$main" ] || return 0
  echo "$main"
  age=$(ps -o etime= -p "$main" | tr -d ' ' | to_seconds)
  ps -axo pid=,etime=,comm= | grep -E 'com\.apple\.WebKit\.(WebContent|GPU|Networking)$' | while read -r pid up _; do
    [ "$(echo "$up" | to_seconds)" -le "$((${age%.*} + 2))" ] && echo "$pid"
  done
}

desktop_pids() { ps -axo pid=,comm= | awk '/\/Hermes\.app\/Contents\// && !/hermes-wings/ { print $1 }'; }

cpu() { for pid in "$@"; do ps -o time= -p "$pid" | tr -d ' ' | to_seconds; done | awk '{ s += $1 } END { printf "%.2f", s }'; }

memory() {
  for pid in "$@"; do footprint -p "$pid" 2>/dev/null; done | awk '
    /Footprint:/ { for (i = 1; i < NF; i++) if ($i == "Footprint:") { v = $(i+1); u = $(i+2); s += u == "KB" ? v / 1024 : u == "GB" ? v * 1024 : v } }
    END { printf "%.0f", s }'
}

work=$(mktemp -d) || exit 1
trap 'rm -f "$work/wings" "$work/desktop"; rmdir "$work"' EXIT

wings=$(wings_pids)
desktop=$(desktop_pids)
[ -n "$wings$desktop" ] || { echo "neither Hermes Wings nor Hermes Desktop is running"; exit 1; }

# The second sample of nettop's difference mode holds only what moved in between.
traffic() { args=(); for pid in $2; do args+=(-p "$pid"); done; nettop -P -x -d -L 2 -s "$seconds" -J bytes_in,bytes_out "${args[@]}" >"$work/$1" 2>/dev/null; }
[ -n "$wings" ] && { traffic wings "$wings" & }
[ -n "$desktop" ] && { traffic desktop "$desktop" & }
wings_before=$(cpu $wings)
desktop_before=$(cpu $desktop)
echo "measuring for $seconds s ..." >&2
sleep "$seconds"
wings_after=$(cpu $wings)
desktop_after=$(cpu $desktop)
wait

line() { # name, pids, processor before, processor after, traffic file
  [ -n "$2" ] || return 0
  moved=$(awk -F, '/bytes_in/ { n++; next } n == 2 { i += $2; o += $3 } END { printf "%.1f\t%.1f", i / 1000, o / 1000 }' "$5")
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$label" "$1" "$(echo "$2" | wc -w | tr -d ' ')" \
    "$(awk -v a="$3" -v b="$4" 'BEGIN { printf "%.2f", b - a }')" "$(memory $2)" "$moved"
}
printf 'label\tapp\tprocesses\tprocessor_s\tmemory_MB\treceived_KB\tsent_KB\n'
line wings "$wings" "$wings_before" "$wings_after" "$work/wings"
line desktop "$desktop" "$desktop_before" "$desktop_after" "$work/desktop"
