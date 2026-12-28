#!/usr/bin/env bash
set -euo pipefail

# Build and run the standalone offline GPUI WgpuHeadlessRenderer capture crate
# (tools/render-states) without touching root Cargo.toml / Cargo.lock or
# requiring a display server.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd -P)"
CRATE_DIR="$REPO_ROOT/tools/render-states"
MANIFEST_PATH="$CRATE_DIR/Cargo.toml"
ROOT_LOCK="$REPO_ROOT/Cargo.lock"
CRATE_LOCK="$CRATE_DIR/Cargo.lock"

PROFILE="${WINGS_RENDER_PROFILE:-release}"
MEMORY_MAX="${WINGS_RENDER_MEMORY_MAX:-12G}"
SKIP_BUILD=0
BUILD_ONLY=0
VK_ICD="${VK_ICD_FILENAMES:-/usr/share/vulkan/icd.d/lvp_icd.json}"
VK_ICD_EXPLICIT=0
PASS_ARGS=()

print_wrapper_help() {
  cat <<'EOF'
Usage: tools/run-render-states.sh [WRAPPER_OPTIONS] -- [RENDER_ARGS]
       tools/run-render-states.sh [WRAPPER_OPTIONS] [RENDER_ARGS]

Wrapper options:
  --vk-icd lvp|nvidia|PATH  Vulkan ICD JSON (default: $VK_ICD_FILENAMES or lvp_icd.json)
  --release                 Build with --release (default; or WINGS_RENDER_PROFILE=release)
  --debug                   Build dev profile (faster compile, slower render)
  --no-build                Reuse an already-built binary in CARGO_TARGET_DIR
  --build-only              Build the binary and exit without running it
  --wrapper-help            Show this wrapper help and exit

Environment overrides:
  CARGO_TARGET_DIR          Cargo target directory (default: ${TMPDIR:-/tmp}/wings-render-states-target)
  VK_ICD_FILENAMES          Vulkan ICD JSON path
  VK_DRIVER_FILES           Vulkan driver JSON path (defaults to VK_ICD_FILENAMES)
  WGPU_BACKEND              wgpu backend (default: vulkan)
  WINGS_RENDER_MEMORY_MAX   systemd-run scope MemoryMax (default: 12G)
  RUST_LOG                  Rust log filter for capture run (default: error)

All other arguments are forwarded directly to wings-render-states.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --wrapper-help)
      print_wrapper_help
      exit 0
      ;;
    --vk-icd)
      [[ $# -ge 2 ]] || { echo "run-render-states: --vk-icd requires a value" >&2; exit 2; }
      case "$2" in
        lvp) VK_ICD="/usr/share/vulkan/icd.d/lvp_icd.json" ;;
        nvidia) VK_ICD="/usr/share/vulkan/icd.d/nvidia_icd.json" ;;
        *) VK_ICD="$2" ;;
      esac
      VK_ICD_EXPLICIT=1
      shift 2
      ;;
    --vk-icd=*)
      val="${1#*=}"
      [[ -n "$val" ]] || { echo "run-render-states: --vk-icd requires a value" >&2; exit 2; }
      case "$val" in
        lvp) VK_ICD="/usr/share/vulkan/icd.d/lvp_icd.json" ;;
        nvidia) VK_ICD="/usr/share/vulkan/icd.d/nvidia_icd.json" ;;
        *) VK_ICD="$val" ;;
      esac
      VK_ICD_EXPLICIT=1
      shift
      ;;
    --release)
      PROFILE="release"
      shift
      ;;
    --debug)
      PROFILE="dev"
      shift
      ;;
    --no-build|--skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --build-only)
      BUILD_ONLY=1
      shift
      ;;
    --)
      shift
      PASS_ARGS+=("$@")
      break
      ;;
    *)
      PASS_ARGS+=("$1")
      shift
      ;;
  esac
done

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${TMPDIR:-/tmp}/wings-render-states-target}"
export WGPU_BACKEND="${WGPU_BACKEND:-vulkan}"
export VK_ICD_FILENAMES="$VK_ICD"
if [[ "$VK_ICD_EXPLICIT" -eq 1 ]]; then
  export VK_DRIVER_FILES="$VK_ICD"
else
  export VK_DRIVER_FILES="${VK_DRIVER_FILES:-$VK_ICD}"
fi

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  if ! command -v python3 >/dev/null 2>&1; then
    echo "run-render-states: python3 is required to manage Cargo.lock" >&2
    exit 1
  fi

  CARGO_CMD=(cargo build --manifest-path "$MANIFEST_PATH" --offline)
  if [[ "$PROFILE" == "release" ]]; then
    CARGO_CMD+=(--release)
  fi

  if command -v systemd-run >/dev/null 2>&1; then
    BUILD_CMD=(systemd-run --user --scope --quiet -p "MemoryMax=$MEMORY_MAX" -- "${CARGO_CMD[@]}")
  else
    BUILD_CMD=("${CARGO_CMD[@]}")
  fi

  IFS= read -r -d '' LOCK_HELPER <<'PY' || true
from __future__ import annotations

import errno
import fcntl
import os
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time


class _RunnerError(Exception):
    pass


class _Interrupted(Exception):
    def __init__(self, signum: int) -> None:
        super().__init__(signum)
        self.signum = signum


def _fail_msg(msg: str) -> None:
    print(f"run-render-states: {msg}", file=sys.stderr, flush=True)


def _close_quiet(fd: int) -> None:
    try:
        os.close(fd)
    except OSError:
        pass


def _check_not_symlink_or_nonreg(path: str, label: str) -> os.stat_result | None:
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(st.st_mode):
        raise _RunnerError(f"refusing symlink {label} at {path}")
    if not stat.S_ISREG(st.st_mode):
        raise _RunnerError(f"{label} path is not a regular file: {path}")
    return st


def _open_regular_nofollow(path: str, flags: int, mode: int = 0o600) -> int:
    try:
        fd = os.open(path, flags | os.O_NOFOLLOW | os.O_NONBLOCK, mode)
    except OSError as exc:
        if exc.errno == errno.ELOOP or os.path.islink(path):
            raise _RunnerError(f"refusing symlink lockfile at {path}") from exc
        if exc.errno == errno.EISDIR:
            raise _RunnerError(f"lockfile path is not a regular file: {path}") from exc
        raise
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise _RunnerError(f"lockfile path is not a regular file: {path}")
        return fd
    except BaseException:
        _close_quiet(fd)
        raise


def _unlink_if_same(path: str, expected_id: tuple[int, int]) -> bool:
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return True
    if stat.S_ISLNK(st.st_mode) or (st.st_dev, st.st_ino) != expected_id:
        return False
    try:
        os.unlink(path)
    except FileNotFoundError:
        return True
    return True


def _unlink_if_regular(path: str) -> bool:
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return True
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        return False
    try:
        os.unlink(path)
    except FileNotFoundError:
        return True
    return True


def _acquire_flock(path: str, lock_op: int, timeout_s: float) -> tuple[int, tuple[int, int]]:
    deadline = time.monotonic() + timeout_s
    while True:
        try:
            fd = _open_regular_nofollow(path, os.O_CREAT | os.O_RDWR)
        except OSError as exc:
            raise _RunnerError(
                f"failed to open lockfile at {path}: {exc.strerror or exc}"
            ) from exc
        keep = False
        try:
            st = os.fstat(fd)
            file_id = (st.st_dev, st.st_ino)
            delay = 0.002
            locked = False
            while True:
                try:
                    fcntl.flock(fd, lock_op | fcntl.LOCK_NB)
                    locked = True
                    break
                except BlockingIOError:
                    try:
                        cur = os.lstat(path)
                    except FileNotFoundError:
                        cur = None
                    if cur is None or stat.S_ISLNK(cur.st_mode) or (cur.st_dev, cur.st_ino) != file_id:
                        break
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        raise _RunnerError(f"timed out waiting for lock at {path}") from None
                    time.sleep(min(delay, remaining))
                    delay = min(delay * 1.5, 0.025)
                except OSError as exc:
                    raise _RunnerError(f"failed to lock {path}: {exc.strerror or exc}") from exc
            if locked:
                try:
                    cur = os.lstat(path)
                except FileNotFoundError:
                    cur = None
                if cur is not None:
                    if stat.S_ISLNK(cur.st_mode):
                        raise _RunnerError(f"refusing symlink lockfile at {path}")
                    if (cur.st_dev, cur.st_ino) == file_id:
                        keep = True
                        return fd, file_id
            if time.monotonic() >= deadline:
                raise _RunnerError(f"timed out waiting for lock at {path}")
            time.sleep(0.001)
        finally:
            if not keep:
                _close_quiet(fd)


def _stage_and_link_lock(
    crate_dir: str, root_lock: str, crate_lock: str, owned_path: str
) -> None:
    try:
        rst = os.lstat(root_lock)
    except FileNotFoundError:
        return
    if stat.S_ISLNK(rst.st_mode) or not stat.S_ISREG(rst.st_mode):
        return
    try:
        rfd = os.open(root_lock, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return
    except OSError as exc:
        if exc.errno == errno.ELOOP:
            return
        raise _RunnerError(
            f"failed to open root lockfile at {root_lock}: {exc.strerror or exc}"
        ) from exc
    tmp_path: str | None = None
    try:
        if not stat.S_ISREG(os.fstat(rfd).st_mode):
            return
        tmp_fd, tmp_path = tempfile.mkstemp(prefix=".Cargo.lock.", dir=crate_dir)
        try:
            src = os.fdopen(rfd, "rb")
            rfd = -1
            try:
                dst = os.fdopen(tmp_fd, "wb")
                tmp_fd = -1
                with dst:
                    shutil.copyfileobj(src, dst)
                    dst.flush()
                    os.fsync(dst.fileno())
            finally:
                src.close()
        finally:
            if tmp_fd >= 0:
                _close_quiet(tmp_fd)
        tst = os.lstat(tmp_path)
        tmp_id = (tst.st_dev, tst.st_ino)
        try:
            os.link(tmp_path, crate_lock)
        except OSError as exc:
            if exc.errno == errno.EEXIST:
                try:
                    cst = os.lstat(crate_lock)
                except FileNotFoundError:
                    raise _RunnerError(
                        f"failed to link lockfile ({crate_lock}): {exc.strerror or exc}"
                    ) from exc
                if stat.S_ISLNK(cst.st_mode):
                    raise _RunnerError(f"refusing symlink lockfile at {crate_lock}") from exc
                if not stat.S_ISREG(cst.st_mode):
                    raise _RunnerError(
                        f"failed to link lockfile ({crate_lock}): target is not a regular file"
                    ) from exc
                return
            raise _RunnerError(
                f"failed to link lockfile ({crate_lock}): {exc.strerror or exc}"
            ) from exc
        try:
            ofd = _open_regular_nofollow(owned_path, os.O_CREAT | os.O_WRONLY)
            os.close(ofd)
        except BaseException as exc:
            try:
                _unlink_if_same(crate_lock, tmp_id)
            except OSError:
                pass
            if isinstance(exc, _RunnerError):
                raise
            if isinstance(exc, OSError):
                raise _RunnerError(
                    f"failed to create lock marker at {owned_path}: {exc.strerror or exc}"
                ) from exc
            raise
    except OSError as exc:
        raise _RunnerError(
            f"failed to stage lockfile in {crate_dir}: {exc.strerror or exc}"
        ) from exc
    finally:
        if rfd >= 0:
            _close_quiet(rfd)
        if tmp_path is not None:
            try:
                os.unlink(tmp_path)
            except FileNotFoundError:
                pass


def _try_teardown_if_last(
    crate_lock: str,
    owned_path: str,
    hold_path: str,
    hold_id: tuple[int, int],
    ctl_path: str,
    ctl_id: tuple[int, int],
) -> None:
    try:
        probe_fd = _open_regular_nofollow(hold_path, os.O_RDWR)
    except FileNotFoundError:
        return
    try:
        pst = os.fstat(probe_fd)
        if (pst.st_dev, pst.st_ino) != hold_id:
            return
        try:
            fcntl.flock(probe_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return
        try:
            lst = os.lstat(hold_path)
        except FileNotFoundError:
            return
        if stat.S_ISLNK(lst.st_mode) or (lst.st_dev, lst.st_ino) != hold_id:
            return
        try:
            ost = os.lstat(owned_path)
        except FileNotFoundError:
            ost = None
        if ost is not None and not stat.S_ISLNK(ost.st_mode) and stat.S_ISREG(ost.st_mode):
            if _unlink_if_regular(crate_lock):
                _unlink_if_regular(owned_path)
        _unlink_if_same(hold_path, hold_id)
    finally:
        _close_quiet(probe_fd)
    # Unlink ctl_path last while still holding LOCK_EX on ctl_fd; waiters re-check st_ino.
    _unlink_if_same(ctl_path, ctl_id)


def _signal_child_group(proc: subprocess.Popen[bytes], signum: int) -> None:
    if proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signum)
    except ProcessLookupError:
        pass
    except PermissionError:
        try:
            proc.send_signal(signum)
        except ProcessLookupError:
            pass


def _wait_after_signal(proc: subprocess.Popen[bytes]) -> None:
    pgid = proc.pid
    deadline = time.monotonic() + 10.0
    try:
        while proc.poll() is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            try:
                proc.wait(timeout=remaining)
                return
            except subprocess.TimeoutExpired:
                break
        for sig, wait_s in ((signal.SIGTERM, 5.0), (signal.SIGKILL, 5.0)):
            if proc.poll() is not None:
                return
            _signal_child_group(proc, sig)
            try:
                proc.wait(timeout=wait_s)
            except subprocess.TimeoutExpired:
                pass
    finally:
        if pgid > 0 and pgid != os.getpgrp():
            try:
                os.killpg(pgid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass


def lock_and_run_cargo(
    crate_dir: str,
    root_lock: str,
    crate_lock: str,
    cmd: list[str],
    timeout_s: float = 60.0,
) -> int:
    ctl_path = os.path.join(crate_dir, ".cargo-lock.ctl")
    hold_path = os.path.join(crate_dir, ".cargo-lock.hold")
    owned_path = os.path.join(crate_dir, ".cargo-lock.owned")

    ctl_fd: int | None = None
    ctl_id = (0, 0)
    hold_fd: int | None = None
    hold_id = (0, 0)
    child: subprocess.Popen[bytes] | None = None
    interrupted_sig = 0
    defer_raise = False
    rc = 1

    def _on_signal(signum: int, _frame: object) -> None:
        nonlocal interrupted_sig, defer_raise
        if interrupted_sig == 0:
            interrupted_sig = signum
        proc = child
        if proc is not None:
            _signal_child_group(proc, signum)
        if not defer_raise:
            defer_raise = True
            raise _Interrupted(signum)

    signal.signal(signal.SIGHUP, _on_signal)
    signal.signal(signal.SIGINT, _on_signal)
    signal.signal(signal.SIGTERM, _on_signal)

    try:
        ctl_fd, ctl_id = _acquire_flock(ctl_path, fcntl.LOCK_EX, timeout_s)
        lock_st = _check_not_symlink_or_nonreg(crate_lock, "lockfile")
        _check_not_symlink_or_nonreg(owned_path, "lock marker")
        hold_fd, hold_id = _acquire_flock(hold_path, fcntl.LOCK_SH, timeout_s)
        if lock_st is None:
            _unlink_if_regular(owned_path)
            _stage_and_link_lock(crate_dir, root_lock, crate_lock, owned_path)
        defer_raise = True
        fd_to_close = ctl_fd
        ctl_fd = None
        _close_quiet(fd_to_close)
        if interrupted_sig:
            raise _Interrupted(interrupted_sig)
        try:
            child = subprocess.Popen(cmd, close_fds=True, start_new_session=True)
        except FileNotFoundError:
            _fail_msg(f"command not found: {cmd[0]}")
            rc = 127
        except PermissionError as exc:
            _fail_msg(f"cannot execute {cmd[0]}: {exc.strerror or exc}")
            rc = 126
        except OSError as exc:
            _fail_msg(f"failed to execute {cmd[0]}: {exc.strerror or exc}")
            rc = 1

        if child is not None:
            try:
                defer_raise = False
                if interrupted_sig:
                    defer_raise = True
                    _signal_child_group(child, interrupted_sig)
                    _wait_after_signal(child)
                    rc = 128 + interrupted_sig
                else:
                    raw_rc = child.wait()
                    defer_raise = True
                    if interrupted_sig:
                        rc = 128 + interrupted_sig
                    elif raw_rc < 0:
                        rc = 128 + (-raw_rc)
                    else:
                        rc = raw_rc
            except _Interrupted:
                defer_raise = True
                _wait_after_signal(child)
                rc = 128 + interrupted_sig
        else:
            defer_raise = False
            if interrupted_sig:
                rc = 128 + interrupted_sig
    except _RunnerError as exc:
        _fail_msg(str(exc))
        rc = 1
    except _Interrupted:
        rc = 128 + interrupted_sig
    finally:
        defer_raise = True
        try:
            if hold_fd is not None:
                try:
                    if ctl_fd is None:
                        ctl_fd, ctl_id = _acquire_flock(ctl_path, fcntl.LOCK_EX, timeout_s)
                except _RunnerError as exc:
                    fd_to_close = hold_fd
                    hold_fd = None
                    _close_quiet(fd_to_close)
                    _fail_msg(str(exc))
                    if rc == 0:
                        rc = 1
                except OSError as exc:
                    fd_to_close = hold_fd
                    hold_fd = None
                    _close_quiet(fd_to_close)
                    _fail_msg(f"failed to clean up lockfile at {ctl_path}: {exc.strerror or exc}")
                    if rc == 0:
                        rc = 1
                else:
                    fd_to_close = hold_fd
                    hold_fd = None
                    _close_quiet(fd_to_close)
                    try:
                        _try_teardown_if_last(
                            crate_lock, owned_path, hold_path, hold_id, ctl_path, ctl_id
                        )
                    except _RunnerError as exc:
                        _fail_msg(str(exc))
                        if rc == 0:
                            rc = 1
                    except OSError as exc:
                        _fail_msg(f"failed to clean up lockfile: {exc.strerror or exc}")
                        if rc == 0:
                            rc = 1
            elif ctl_fd is not None:
                try:
                    hst = os.lstat(hold_path)
                    has_hold = not stat.S_ISLNK(hst.st_mode) and stat.S_ISREG(hst.st_mode)
                except FileNotFoundError:
                    has_hold = False
                except OSError:
                    has_hold = True
                if not has_hold:
                    try:
                        _unlink_if_same(ctl_path, ctl_id)
                    except OSError:
                        pass
        finally:
            if hold_fd is not None:
                fd_to_close = hold_fd
                hold_fd = None
                _close_quiet(fd_to_close)
            if ctl_fd is not None:
                fd_to_close = ctl_fd
                ctl_fd = None
                _close_quiet(fd_to_close)
    return rc


if __name__ == "__main__":
    if len(sys.argv) < 6 or sys.argv[4] != "--":
        _fail_msg("internal error: invalid lock helper arguments")
        sys.exit(2)
    sys.exit(lock_and_run_cargo(sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[5:]))
PY

  BUILD_PID=""
  on_build_signal() {
    local sig="$1"
    local pid="$BUILD_PID"
    trap - HUP INT TERM
    if [[ -n "$pid" ]]; then
      # Always forward TERM because POSIX ignores INT for background jobs before Python installs handlers.
      kill -TERM "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
    case "$sig" in
      HUP) exit 129 ;;
      INT) exit 130 ;;
      *) exit 143 ;;
    esac
  }
  trap 'on_build_signal HUP' HUP
  trap 'on_build_signal INT' INT
  trap 'on_build_signal TERM' TERM
  python3 -I -B -c "$LOCK_HELPER" "$CRATE_DIR" "$ROOT_LOCK" "$CRATE_LOCK" -- "${BUILD_CMD[@]}" &
  BUILD_PID=$!
  build_rc=0
  wait "$BUILD_PID" || build_rc=$?
  BUILD_PID=""
  trap - HUP INT TERM
  if [[ "$build_rc" -ne 0 ]]; then
    exit "$build_rc"
  fi
fi

if [[ "$BUILD_ONLY" -eq 1 ]]; then
  exit 0
fi

if [[ "$PROFILE" == "release" ]]; then
  BIN_PATH="$CARGO_TARGET_DIR/release/wings-render-states"
else
  BIN_PATH="$CARGO_TARGET_DIR/debug/wings-render-states"
fi

if [[ ! -x "$BIN_PATH" ]]; then
  echo "run-render-states: binary not found at $BIN_PATH" >&2
  exit 1
fi

cd "$REPO_ROOT"
exec env \
  VK_ICD_FILENAMES="$VK_ICD_FILENAMES" \
  VK_DRIVER_FILES="$VK_DRIVER_FILES" \
  WGPU_BACKEND="$WGPU_BACKEND" \
  RUST_LOG="${RUST_LOG:-error}" \
  "$BIN_PATH" "${PASS_ARGS[@]+"${PASS_ARGS[@]}"}"
