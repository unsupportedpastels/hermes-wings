#!/usr/bin/env bash
# Non-disruptive macOS window capture harness for Hermes Wings.
#
# Launches only the specified Hermes Wings.app binary directly (never via `open`
# or AppleScript activation) inside an isolated temporary HOME and HERMES_HOME,
# discovers the child PID's own normal-layer window via Quartz CoreGraphics
# (with a `swift -e` fallback when PyObjC is absent), captures only that window
# ID with `screencapture -x -o -l`, verifies the PNG is valid and non-blank via
# Python stdlib zlib/struct decoding, and terminates only that child PID.
set -euo pipefail

APP_PATH=""
OUT_DIR=""
FIXTURE_JSON=""
STATES_CSV=""
SKIN_NAME=""
GATEWAY_URL=""
TOKEN_ENV=""
WAIT_S="2.5"

CHILD_PID=""
CURRENT_TMP_DIR=""
MANIFEST_JSONL=""
FINDER_MODE=""
CLEANED_ALL=0

usage() {
  cat <<'EOF'
Usage: tools/mac-capture-wings.sh --app APP_PATH --out OUT_DIR --fixture FIXTURE_JSON --states STATES_CSV [OPTIONS]

Required options:
  --app <path>            Path to `Hermes Wings.app` bundle
  --out <dir>             Output directory for `<state>.png` and `capture-manifest.json`
  --states <csv>          Comma-separated list of state preset IDs to capture
  --fixture <path>        Path to golden fixture JSON (required unless --gateway is set)

Optional options:
  --skin <name>           Optional skin name forwarded as `--skin <name>`
  --gateway <url>         Optional gateway URL forwarded as `--gateway <url>`
  --token-env <var>       Optional env var name forwarded as `--token-env <var>` (value never printed)
  --wait-s <seconds>      Settle wait after window appears before capture (default: 2.5)
  -h, --help              Show this help message and exit

Exit codes:
  0  All requested states captured and verified non-blank
  1  Runtime, launch, window-discovery, or PNG-validation error
  2  Invalid CLI arguments
  3  Blank/solid-color capture detected (e.g. display locked or asleep)
EOF
}

require_arg() {
  local flag="$1"
  local count="$2"
  if [[ "$count" -lt 2 ]]; then
    echo "mac-capture-wings: $flag requires an argument" >&2
    exit 2
  fi
}

pid_is_alive() {
  local pid="$1"
  kill -0 "$pid" 2>/dev/null || return 1
  local stat
  stat="$(ps -o stat= -p "$pid" 2>/dev/null)" || return 1
  stat="${stat#"${stat%%[![:space:]]*}"}"
  [[ -n "$stat" && "${stat:0:1}" != "Z" ]]
}

cleanup_child() {
  if [[ -n "${CHILD_PID:-}" ]]; then
    local pid="$CHILD_PID"
    CHILD_PID=""
    if pid_is_alive "$pid"; then
      kill -TERM "$pid" 2>/dev/null || true
      local i=0
      while [[ "$i" -lt 20 ]] && pid_is_alive "$pid"; do
        sleep 0.1
        i=$((i + 1))
      done
      if pid_is_alive "$pid"; then
        kill -KILL "$pid" 2>/dev/null || true
      fi
    fi
    wait "$pid" 2>/dev/null || true
  fi
}

cleanup_state_tmp() {
  if [[ -n "${CURRENT_TMP_DIR:-}" ]]; then
    local dir="$CURRENT_TMP_DIR"
    CURRENT_TMP_DIR=""
    if [[ -e "$dir" ]]; then
      chmod -R u+w "$dir" 2>/dev/null || true
      rm -rf "$dir"
    fi
  fi
}

cleanup_all() {
  if [[ "$CLEANED_ALL" -eq 1 ]]; then
    return
  fi
  CLEANED_ALL=1
  cleanup_child
  cleanup_state_tmp
  if [[ -n "${MANIFEST_JSONL:-}" && -f "$MANIFEST_JSONL" ]]; then
    rm -f "$MANIFEST_JSONL"
    MANIFEST_JSONL=""
  fi
}

on_signal() {
  local code="$1"
  trap - HUP INT TERM EXIT
  cleanup_all
  exit "$code"
}

trap cleanup_all EXIT
trap 'on_signal 129' HUP
trap 'on_signal 130' INT
trap 'on_signal 143' TERM

while [[ $# -gt 0 ]]; do
  case "$1" in
    --app) require_arg "$1" "$#"; APP_PATH="$2"; shift 2 ;;
    --out) require_arg "$1" "$#"; OUT_DIR="$2"; shift 2 ;;
    --fixture) require_arg "$1" "$#"; FIXTURE_JSON="$2"; shift 2 ;;
    --states) require_arg "$1" "$#"; STATES_CSV="$2"; shift 2 ;;
    --skin) require_arg "$1" "$#"; SKIN_NAME="$2"; shift 2 ;;
    --gateway) require_arg "$1" "$#"; GATEWAY_URL="$2"; shift 2 ;;
    --token-env) require_arg "$1" "$#"; TOKEN_ENV="$2"; shift 2 ;;
    --wait-s) require_arg "$1" "$#"; WAIT_S="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *)
      echo "mac-capture-wings: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "$APP_PATH" || -z "$OUT_DIR" || -z "$STATES_CSV" ]]; then
  echo "mac-capture-wings: --app, --out, and --states are required" >&2
  usage >&2
  exit 2
fi

if [[ -z "$FIXTURE_JSON" && -z "$GATEWAY_URL" ]]; then
  echo "mac-capture-wings: --fixture is required unless --gateway is provided" >&2
  usage >&2
  exit 2
fi

if ! [[ "$WAIT_S" =~ ^[0-9]+([.][0-9]+)?$ ]]; then
  echo "mac-capture-wings: invalid --wait-s value '$WAIT_S' (expected non-negative number)" >&2
  exit 2
fi

if [[ -n "$TOKEN_ENV" ]] && ! [[ "$TOKEN_ENV" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
  echo "mac-capture-wings: invalid --token-env variable name (expected [A-Za-z_][A-Za-z0-9_]*)" >&2
  exit 2
fi

# Parse and validate states before touching the filesystem.
if [[ "$STATES_CSV" == *$'\n'* || "$STATES_CSV" == *$'\r'* ]]; then
  echo "mac-capture-wings: --states must not contain newlines or carriage returns" >&2
  exit 2
fi
STATES=()
IFS=',' read -r -a RAW_STATES <<< "$STATES_CSV"
for raw_state in "${RAW_STATES[@]}"; do
  # Trim leading and trailing ASCII whitespace.
  state="${raw_state#"${raw_state%%[![:space:]]*}"}"
  state="${state%"${state##*[![:space:]]}"}"
  if [[ -z "$state" ]]; then
    echo "mac-capture-wings: --states contains an empty entry" >&2
    exit 2
  fi
  if [[ "$state" == *"/"* || "$state" == *".."* || "$state" =~ [[:space:]] ]]; then
    echo "mac-capture-wings: invalid state identifier '$state'" >&2
    exit 2
  fi
  STATES+=("$state")
done

if [[ "${#STATES[@]}" -eq 0 ]]; then
  echo "mac-capture-wings: --states must list at least one state" >&2
  exit 2
fi

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "mac-capture-wings: must run on macOS (Darwin); current host is $(uname -s)" >&2
  exit 1
fi

APP_PATH="${APP_PATH%/}"
APP_BIN="$APP_PATH/Contents/MacOS/hermes-wings"
if [[ ! -x "$APP_BIN" ]]; then
  echo "mac-capture-wings: executable not found or not executable: $APP_BIN" >&2
  exit 1
fi

if [[ -n "$FIXTURE_JSON" ]]; then
  if [[ ! -f "$FIXTURE_JSON" ]]; then
    echo "mac-capture-wings: fixture file not found: $FIXTURE_JSON" >&2
    exit 1
  fi
  FIXTURE_JSON="$(cd -- "$(dirname -- "$FIXTURE_JSON")" && pwd -P)/$(basename -- "$FIXTURE_JSON")"
fi

if ! command -v screencapture >/dev/null 2>&1; then
  echo "mac-capture-wings: screencapture command not found" >&2
  exit 1
fi

if [[ ! -x /usr/bin/python3 ]]; then
  echo "mac-capture-wings: /usr/bin/python3 is required for PNG verification" >&2
  exit 1
fi

if PYTHONDONTWRITEBYTECODE=1 /usr/bin/python3 -c 'import Quartz' >/dev/null 2>&1; then
  FINDER_MODE="quartz"
elif command -v swift >/dev/null 2>&1; then
  FINDER_MODE="swift"
else
  echo "mac-capture-wings: neither /usr/bin/python3 Quartz (PyObjC) nor swift is available" >&2
  exit 1
fi

OUT_DIR_NORM="$OUT_DIR"
while [[ "$OUT_DIR_NORM" != "/" ]]; do
  if [[ "$OUT_DIR_NORM" == */ ]]; then
    OUT_DIR_NORM="${OUT_DIR_NORM%/}"
  elif [[ "$OUT_DIR_NORM" == */. ]]; then
    OUT_DIR_NORM="${OUT_DIR_NORM%/.}"
  else
    break
  fi
done
[[ -n "$OUT_DIR_NORM" ]] || OUT_DIR_NORM="/"
out_probe="$OUT_DIR_NORM"
while [[ -n "$out_probe" && "$out_probe" != "/" && "$out_probe" != "." ]]; do
  if [[ -L "$out_probe" ]]; then
    echo "mac-capture-wings: refusing symlink output directory: $OUT_DIR" >&2
    exit 1
  fi
  if [[ -e "$out_probe" ]]; then
    if [[ ! -d "$out_probe" ]]; then
      echo "mac-capture-wings: output path ancestor is not a directory: $out_probe" >&2
      exit 1
    fi
    break
  fi
  out_parent="${out_probe%/*}"
  if [[ "$out_parent" == "$out_probe" ]]; then
    break
  fi
  out_probe="${out_parent:-/}"
done
mkdir -p -- "$OUT_DIR"
if [[ -L "$OUT_DIR_NORM" || ! -d "$OUT_DIR_NORM" ]]; then
  echo "mac-capture-wings: output path is not a regular directory: $OUT_DIR" >&2
  exit 1
fi
OUT_DIR="$(cd -- "$OUT_DIR_NORM" && pwd -P)"
MANIFEST_PATH="$OUT_DIR/capture-manifest.json"
MANIFEST_JSONL="$(mktemp /tmp/wings-cap-manifest.XXXXXX)"

# Polls up to 8.0s for a normal-layer (layer 0) window owned strictly by pid
# with width >= 400 and height >= 300. Returns 0 with window ID on stdout,
# 4 if the target PID exits early, or 1 on timeout. Never reads or emits
# attributes belonging to any other PID.
find_window_id() {
  local target_pid="$1"
  if [[ "$FINDER_MODE" == "quartz" ]]; then
    PYTHONDONTWRITEBYTECODE=1 /usr/bin/python3 - "$target_pid" <<'PY'
import os
import subprocess
import sys
import time
from Quartz import (
    CGWindowListCopyWindowInfo,
    kCGNullWindowID,
    kCGWindowListExcludeDesktopElements,
    kCGWindowListOptionOnScreenOnly,
)

target_pid = int(sys.argv[1])
deadline = time.monotonic() + 8.0
opts = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements


def pid_alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass
    proc = subprocess.run(
        ["/bin/ps", "-o", "stat=", "-p", str(pid)],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        check=False,
    )
    stat = proc.stdout.strip()
    return bool(stat) and stat[0] != "Z"


while True:
    if not pid_alive(target_pid):
        sys.exit(4)

    windows = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) or ()
    best_wid = None
    best_area = 0.0
    for win in windows:
        owner_pid = win.get("kCGWindowOwnerPID")
        if owner_pid is None or int(owner_pid) != target_pid:
            continue
        layer = win.get("kCGWindowLayer")
        if layer is None or int(layer) != 0:
            continue
        bounds = win.get("kCGWindowBounds") or {}
        width = float(bounds.get("Width", 0.0))
        height = float(bounds.get("Height", 0.0))
        if width < 400.0 or height < 300.0:
            continue
        wid = win.get("kCGWindowNumber")
        if wid is None:
            continue
        area = width * height
        if area > best_area:
            best_area = area
            best_wid = int(wid)

    if best_wid is not None:
        print(best_wid)
        sys.exit(0)

    if time.monotonic() >= deadline:
        sys.exit(1)
    time.sleep(0.2)
PY
  else
    local SWIFT_SRC
    SWIFT_SRC="$(cat <<'SWIFT'
import CoreGraphics
import Darwin
import Foundation

guard let pidStr = ProcessInfo.processInfo.environment["WINGS_TARGET_PID"],
      let targetPid = Int32(pidStr) else {
    exit(2)
}

let deadline = Date().addingTimeInterval(8.0)
let opts: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]

func isPidAlive(_ pid: Int32) -> Bool {
    if kill(pid, 0) != 0 && errno == ESRCH {
        return false
    }
    let task = Process()
    task.executableURL = URL(fileURLWithPath: "/bin/ps")
    task.arguments = ["-o", "stat=", "-p", String(pid)]
    let pipe = Pipe()
    task.standardOutput = pipe
    task.standardError = FileHandle.nullDevice
    do {
        try task.run()
    } catch {
        return true
    }
    let data = pipe.fileHandleForReading.readDataToEndOfFile()
    task.waitUntilExit()
    if task.terminationStatus != 0 {
        return false
    }
    let stat = String(data: data, encoding: .utf8)?
        .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    return !stat.isEmpty && !stat.hasPrefix("Z")
}

while true {
    if !isPidAlive(targetPid) {
        exit(4)
    }

    if let windows = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] {
        var bestWid: Int? = nil
        var bestArea: Double = 0.0
        for win in windows {
            guard let ownerNum = win[kCGWindowOwnerPID as String] as? NSNumber,
                  ownerNum.int32Value == targetPid else {
                continue
            }
            guard let layerNum = win[kCGWindowLayer as String] as? NSNumber,
                  layerNum.intValue == 0 else {
                continue
            }
            guard let bounds = win[kCGWindowBounds as String] as? [String: Any],
                  let widthNum = bounds["Width"] as? NSNumber,
                  let heightNum = bounds["Height"] as? NSNumber else {
                continue
            }
            let width = widthNum.doubleValue
            let height = heightNum.doubleValue
            if width < 400.0 || height < 300.0 {
                continue
            }
            guard let widNum = win[kCGWindowNumber as String] as? NSNumber else {
                continue
            }
            let area = width * height
            if area > bestArea {
                bestArea = area
                bestWid = widNum.intValue
            }
        }
        if let wid = bestWid {
            print(wid)
            exit(0)
        }
    }

    if Date() >= deadline {
        exit(1)
    }
    Thread.sleep(forTimeInterval: 0.2)
}
SWIFT
)"
    WINGS_TARGET_PID="$target_pid" swift -e "$SWIFT_SRC"
  fi
}

# Decodes a PNG using Python stdlib (zlib/struct/hashlib) only and prints a
# single JSON object containing width, height, sha256, mean_luma, and
# has_variance. Exits 0 on valid decode, 1 on corrupt/empty/unsupported PNG.
verify_png() {
  local png_path="$1"
  PYTHONDONTWRITEBYTECODE=1 /usr/bin/python3 - "$png_path" <<'PY'
import hashlib
import json
import os
import struct
import sys
import zlib

PNG_SIG = b"\x89PNG\r\n\x1a\n"
CHANNELS = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}


def fail(msg):
    sys.stderr.write("mac-capture-wings: PNG verification failed: %s\n" % msg)
    sys.exit(1)


path = sys.argv[1]
if not os.path.isfile(path):
    fail("file does not exist: %s" % path)

try:
    with open(path, "rb") as fh:
        data = fh.read()
except OSError as exc:
    fail("read error: %s" % exc)

if not data:
    fail("empty file")
if len(data) < 33 or data[:8] != PNG_SIG:
    fail("invalid PNG signature")

sha256 = hashlib.sha256(data).hexdigest()

pos = 8
width = 0
height = 0
bit_depth = 0
color_type = -1
interlace = 0
saw_ihdr = False
saw_iend = False
palette = None
idat = bytearray()

while pos + 12 <= len(data):
    length = struct.unpack(">I", data[pos : pos + 4])[0]
    ctype = data[pos + 4 : pos + 8]
    chunk_start = pos + 8
    chunk_end = chunk_start + length
    if chunk_end + 4 > len(data):
        fail("truncated PNG chunk %r" % ctype)
    if ctype == b"IHDR":
        if length != 13:
            fail("invalid IHDR length %d" % length)
        width, height, bit_depth, color_type, comp, filt, interlace = struct.unpack(
            ">IIBBBBB", data[chunk_start:chunk_end]
        )
        if width <= 0 or height <= 0:
            fail("non-positive dimensions %dx%d" % (width, height))
        if comp != 0 or filt != 0:
            fail("unsupported compression/filter method (%d, %d)" % (comp, filt))
        if color_type not in CHANNELS:
            fail("unsupported color type %d" % color_type)
        if bit_depth not in (8, 16) or (color_type == 3 and bit_depth != 8):
            fail("unsupported bit depth %d for color type %d" % (bit_depth, color_type))
        if interlace != 0:
            fail("interlaced PNG is not supported")
        saw_ihdr = True
    elif ctype == b"PLTE":
        if length % 3 != 0:
            fail("invalid PLTE length %d" % length)
        palette = data[chunk_start:chunk_end]
    elif ctype == b"IDAT":
        idat.extend(data[chunk_start:chunk_end])
    elif ctype == b"IEND":
        saw_iend = True
        break
    pos = chunk_end + 4

if not saw_ihdr:
    fail("missing IHDR chunk")
if not saw_iend:
    fail("missing IEND chunk")
if color_type == 3 and not palette:
    fail("missing PLTE chunk for indexed PNG")

try:
    raw = zlib.decompress(bytes(idat))
except zlib.error as exc:
    fail("zlib decompress error: %s" % exc)

sample_bytes = bit_depth // 8
channels = CHANNELS[color_type]
bpp = channels * sample_bytes
stride = width * bpp
expected = height * (stride + 1)
if len(raw) != expected:
    fail("unexpected raw byte count %d (expected %d)" % (len(raw), expected))

mv = memoryview(raw)
prev = bytearray(stride)
idx = 0

has_variance = False
first_rgb = None
ref_r_row = None
ref_g_row = None
ref_b_row = None
r_sum = 0
g_sum = 0
b_sum = 0
gray_sum = 0
step_r = bpp
off_g = sample_bytes
off_b = sample_bytes * 2

for _ in range(height):
    ftype = raw[idx]
    idx += 1
    row = bytearray(mv[idx : idx + stride])
    idx += stride

    if ftype == 0:
        pass
    elif ftype == 1:
        for i in range(bpp, stride):
            row[i] = (row[i] + row[i - bpp]) & 0xFF
    elif ftype == 2:
        for i in range(stride):
            row[i] = (row[i] + prev[i]) & 0xFF
    elif ftype == 3:
        for i in range(bpp):
            row[i] = (row[i] + (prev[i] >> 1)) & 0xFF
        for i in range(bpp, stride):
            row[i] = (row[i] + ((row[i - bpp] + prev[i]) >> 1)) & 0xFF
    elif ftype == 4:
        for i in range(bpp):
            row[i] = (row[i] + prev[i]) & 0xFF
        for i in range(bpp, stride):
            a = row[i - bpp]
            b = prev[i]
            c = prev[i - bpp]
            p = a + b - c
            pa = p - a if p >= a else a - p
            pb = p - b if p >= b else b - p
            pc = p - c if p >= c else c - p
            if pa <= pb and pa <= pc:
                pr = a
            elif pb <= pc:
                pr = b
            else:
                pr = c
            row[i] = (row[i] + pr) & 0xFF
    else:
        fail("unknown PNG filter type %d" % ftype)

    if color_type in (2, 6):
        # For 16-bit PNGs (big-endian), the MSB sits at channel offset 0.
        rs = row[0::step_r]
        gs = row[off_g::step_r]
        bs = row[off_b::step_r]
        if first_rgb is None:
            first_rgb = (rs[0], gs[0], bs[0])
            ref_r_row = bytes([first_rgb[0]]) * width
            ref_g_row = bytes([first_rgb[1]]) * width
            ref_b_row = bytes([first_rgb[2]]) * width
        if not has_variance:
            if rs != ref_r_row or gs != ref_g_row or bs != ref_b_row:
                has_variance = True
        r_sum += sum(rs)
        g_sum += sum(gs)
        b_sum += sum(bs)
    elif color_type in (0, 4):
        ys = row[0::step_r]
        if first_rgb is None:
            first_rgb = (ys[0], ys[0], ys[0])
            ref_r_row = bytes([ys[0]]) * width
        if not has_variance and ys != ref_r_row:
            has_variance = True
        gray_sum += sum(ys)
    else:
        plen = len(palette)
        for px_idx in row:
            poff = px_idx * 3
            if poff + 3 > plen:
                fail("palette index out of range")
            pr, pg, pb = palette[poff], palette[poff + 1], palette[poff + 2]
            if first_rgb is None:
                first_rgb = (pr, pg, pb)
            elif not has_variance and (pr, pg, pb) != first_rgb:
                has_variance = True
            r_sum += pr
            g_sum += pg
            b_sum += pb

    prev = row

total_px = float(width * height)
if color_type in (0, 4):
    mean_luma = gray_sum / total_px
else:
    mean_luma = (0.2126 * r_sum + 0.7152 * g_sum + 0.0722 * b_sum) / total_px

print(
    json.dumps(
        {
            "width": width,
            "height": height,
            "sha256": sha256,
            "mean_luma": round(mean_luma, 4),
            "has_variance": has_variance,
        }
    )
)
PY
}

append_manifest_entry() {
  local state="$1"
  local png_path="$2"
  local width="$3"
  local height="$4"
  local sha256="$5"
  local mean_luma="$6"
  local status="$7"
  PYTHONDONTWRITEBYTECODE=1 /usr/bin/python3 - \
    "$MANIFEST_JSONL" "$state" "$png_path" "$width" "$height" "$sha256" "$mean_luma" "$status" <<'PY'
import json
import sys

jsonl_path, state, png_path, width, height, sha256, mean_luma, status = sys.argv[1:9]
entry = {
    "state": state,
    "path": png_path,
    "width": int(width) if width != "null" else None,
    "height": int(height) if height != "null" else None,
    "sha256": sha256 if sha256 != "null" else None,
    "mean_luma": float(mean_luma) if mean_luma != "null" else None,
    "status": status,
}
with open(jsonl_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(entry) + "\n")
PY
}

write_manifest() {
  PYTHONDONTWRITEBYTECODE=1 /usr/bin/python3 - \
    "$MANIFEST_JSONL" "$MANIFEST_PATH" "$APP_PATH" "$OUT_DIR" <<'PY'
import json
import os
import sys
import tempfile

jsonl_path, manifest_path, app_path, out_dir = sys.argv[1:5]
target_dir = os.path.dirname(manifest_path) or "."
target_dir_norm = os.path.normpath(target_dir)
if os.path.islink(target_dir_norm) or not os.path.isdir(target_dir_norm):
    sys.stderr.write(
        "mac-capture-wings: refusing to write manifest into non-directory or symlink: %s\n"
        % target_dir
    )
    sys.exit(1)
if os.path.islink(manifest_path):
    sys.stderr.write("mac-capture-wings: refusing to overwrite symlink manifest: %s\n" % manifest_path)
    sys.exit(1)

entries = []
if os.path.isfile(jsonl_path):
    with open(jsonl_path, "r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line:
                entries.append(json.loads(line))

payload = {
    "schema_version": 1,
    "app": app_path,
    "out": out_dir,
    "states": entries,
}
fd, tmp_path = tempfile.mkstemp(prefix=".capture-manifest.", suffix=".tmp", dir=target_dir_norm)
try:
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        json.dump(payload, fh, indent=2)
        fh.write("\n")
        fh.flush()
        os.fsync(fh.fileno())
    if os.path.islink(manifest_path):
        raise OSError("refusing to overwrite symlink manifest: %s" % manifest_path)
    os.replace(tmp_path, manifest_path)
except BaseException:
    try:
        os.unlink(tmp_path)
    except OSError:
        pass
    raise
PY
}

echo "==> mac-capture-wings: app=$APP_PATH out=$OUT_DIR states=${#STATES[@]} finder=$FINDER_MODE wait_s=$WAIT_S"

for state in "${STATES[@]}"; do
  OUT_PNG="$OUT_DIR/$state.png"
  rm -f "$OUT_PNG"

  # Keep the temp root short so macOS Unix domain socket paths stay under 104 bytes.
  CURRENT_TMP_DIR="$(mktemp -d /tmp/wings-cap.XXXXXX)"
  STATE_HOME="$CURRENT_TMP_DIR/h"
  STATE_HERMES="$CURRENT_TMP_DIR/he"
  STATE_XDG_CFG="$CURRENT_TMP_DIR/xc"
  STATE_XDG_DATA="$CURRENT_TMP_DIR/xd"
  STATE_TMP="$CURRENT_TMP_DIR/t"
  mkdir -p "$STATE_HOME" "$STATE_HERMES" "$STATE_XDG_CFG" "$STATE_XDG_DATA" "$STATE_TMP"

  LAUNCH_ARGS=(--no-single-instance --state "$state")
  if [[ -n "$FIXTURE_JSON" ]]; then
    LAUNCH_ARGS+=(--fixture "$FIXTURE_JSON")
  fi
  if [[ -n "$SKIN_NAME" ]]; then
    LAUNCH_ARGS+=(--skin "$SKIN_NAME")
  fi
  if [[ -n "$GATEWAY_URL" ]]; then
    LAUNCH_ARGS+=(--gateway "$GATEWAY_URL")
  fi
  if [[ -n "$TOKEN_ENV" ]]; then
    LAUNCH_ARGS+=(--token-env "$TOKEN_ENV")
  fi

  echo "==> capturing state=$state"
  env \
    HOME="$STATE_HOME" \
    CFFIXED_USER_HOME="$STATE_HOME" \
    HERMES_HOME="$STATE_HERMES" \
    XDG_CONFIG_HOME="$STATE_XDG_CFG" \
    XDG_DATA_HOME="$STATE_XDG_DATA" \
    TMPDIR="$STATE_TMP" \
    PYTHONDONTWRITEBYTECODE=1 \
    "$APP_BIN" "${LAUNCH_ARGS[@]}" </dev/null >"$STATE_TMP/app.log" 2>&1 &
  CHILD_PID=$!

  WID=""
  FIND_RC=0
  if WID="$(find_window_id "$CHILD_PID")"; then
    FIND_RC=0
  else
    FIND_RC=$?
  fi

  if [[ "$FIND_RC" -ne 0 ]] || ! [[ "$WID" =~ ^[0-9]+$ ]]; then
    if [[ "$FIND_RC" -eq 4 ]]; then
      echo "mac-capture-wings: child pid=$CHILD_PID exited before opening a window for state=$state" >&2
      append_manifest_entry "$state" "$OUT_PNG" "null" "null" "null" "null" "child_exited_early"
    else
      echo "mac-capture-wings: timed out waiting 8s for window (pid=$CHILD_PID state=$state)" >&2
      append_manifest_entry "$state" "$OUT_PNG" "null" "null" "null" "null" "window_timeout"
    fi
    if [[ -s "$STATE_TMP/app.log" ]]; then
      echo "--- app stderr/stdout (tail) ---" >&2
      tail -n 20 "$STATE_TMP/app.log" >&2 || true
    fi
    write_manifest
    cleanup_child
    cleanup_state_tmp
    exit 1
  fi

  if [[ "$WAIT_S" != "0" && "$WAIT_S" != "0.0" ]]; then
    sleep "$WAIT_S"
  fi

  if ! pid_is_alive "$CHILD_PID"; then
    dead_pid="$CHILD_PID"
    CHILD_PID=""
    wait "$dead_pid" 2>/dev/null || true
    echo "mac-capture-wings: child pid=$dead_pid exited during settle wait for state=$state" >&2
    append_manifest_entry "$state" "$OUT_PNG" "null" "null" "null" "null" "child_exited_during_wait"
    if [[ -s "$STATE_TMP/app.log" ]]; then
      tail -n 20 "$STATE_TMP/app.log" >&2 || true
    fi
    write_manifest
    cleanup_child
    cleanup_state_tmp
    exit 1
  fi

  if ! screencapture -x -o -l "$WID" "$OUT_PNG"; then
    echo "mac-capture-wings: screencapture failed for wid=$WID state=$state" >&2
    append_manifest_entry "$state" "$OUT_PNG" "null" "null" "null" "null" "capture_failed"
    write_manifest
    cleanup_child
    cleanup_state_tmp
    exit 1
  fi

  # Terminate the app and remove its isolated HOME immediately after capture.
  cleanup_child
  cleanup_state_tmp

  META_JSON=""
  if ! META_JSON="$(verify_png "$OUT_PNG")"; then
    append_manifest_entry "$state" "$OUT_PNG" "null" "null" "null" "null" "invalid_png"
    write_manifest
    exit 1
  fi

  read -r IMG_W IMG_H IMG_SHA IMG_LUMA IMG_VAR < <(
    PYTHONDONTWRITEBYTECODE=1 /usr/bin/python3 -c '
import json, sys
d = json.loads(sys.argv[1])
print(d["width"], d["height"], d["sha256"], d["mean_luma"], "1" if d["has_variance"] else "0")
' "$META_JSON"
  )

  if [[ "$IMG_VAR" != "1" ]]; then
    echo "BLANK_CAPTURE_DISPLAY_LOCKED state=$state path=$OUT_PNG size=${IMG_W}x${IMG_H} mean_luma=$IMG_LUMA" >&2
    append_manifest_entry "$state" "$OUT_PNG" "$IMG_W" "$IMG_H" "$IMG_SHA" "$IMG_LUMA" "blank_capture_display_locked"
    write_manifest
    exit 3
  fi

  append_manifest_entry "$state" "$OUT_PNG" "$IMG_W" "$IMG_H" "$IMG_SHA" "$IMG_LUMA" "ok"
  write_manifest
  echo "  ok state=$state wid=$WID size=${IMG_W}x${IMG_H} mean_luma=$IMG_LUMA sha256=${IMG_SHA:0:12}"
done

write_manifest
echo "READY $MANIFEST_PATH"
