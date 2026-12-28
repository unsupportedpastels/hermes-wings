# Runs on the other machine, sent over stdin. It starts, reuses or stops the
# private `hermes serve` that Wings owns there, for a Hermes too old to share
# its gateway. It never touches a process it cannot prove is its own.
import base64, ctypes, fcntl, hashlib, json, os, re, resource, signal, stat, subprocess, sys, time

READY = re.compile(r"(?<!\w)HERMES_(?:BACKEND|DASHBOARD)_READY port=(\d+)")


def done(**out):
    print(json.dumps(out), flush=True)
    sys.exit(0)


def mac_argv(pid):
    """Asks the kernel. `ps` joins the arguments, and then a space in a path
    cannot be told from the end of one."""
    kernel, size, most = ctypes.CDLL(None), ctypes.c_size_t(4), ctypes.c_int(0)
    names = (ctypes.c_int * 2)(1, 8)  # CTL_KERN, KERN_ARGMAX
    kernel.sysctl(names, 2, ctypes.byref(most), ctypes.byref(size), None, ctypes.c_size_t(0))
    raw, size = ctypes.create_string_buffer(max(most.value, 4)), ctypes.c_size_t(most.value)
    names = (ctypes.c_int * 3)(1, 49, pid)  # CTL_KERN, KERN_PROCARGS2
    if kernel.sysctl(names, 3, raw, ctypes.byref(size), None, ctypes.c_size_t(0)):
        return []
    # A count, the program's path, some zero bytes, then the arguments.
    data = raw.raw[: size.value]
    rest = data[4:].partition(b"\0")[2].lstrip(b"\0").split(b"\0")
    return [a.decode("utf-8", "surrogateescape") for a in rest[: int.from_bytes(data[:4], sys.byteorder)]]


def argv(pid):
    if sys.platform == "darwin":
        return mac_argv(pid)
    try:
        with open("/proc/%d/cmdline" % pid, "rb") as f:
            return [a.decode("utf-8", "surrogateescape") for a in f.read().split(b"\0") if a]
    except OSError:
        return []


def after(args, flag):
    at = [i for i, a in enumerate(args) if a == flag]
    return args[at[0] + 1] if len(at) == 1 and at[0] + 1 < len(args) else None


def owned(lock, folder):
    args, nonce = argv(lock["pid"]), lock["spawnNonce"]
    token = os.path.join(folder, nonce + ".token")
    return (
        "serve" in args
        and "--isolated" in args
        and after(args, "--ssh-owner-nonce") == nonce
        and after(args, "--ssh-session-token-file") == token
    )


def stop(lock, folder):
    pid = lock["pid"]
    for sig, waits in ((signal.SIGTERM, 50), (signal.SIGKILL, 20)):
        if not owned(lock, folder):
            return True
        try:
            os.kill(pid, sig)
        except OSError:
            return True
        for _ in range(waits):
            time.sleep(0.1)
            try:
                os.waitpid(pid, os.WNOHANG)
            except OSError:
                pass
            if not owned(lock, folder):
                return True
    return False


def forget(folder, nonce):
    for name in ("backend.lock.json", nonce + ".log", nonce + ".token"):
        try:
            os.unlink(os.path.join(folder, name))
        except OSError:
            pass


def read_lock(folder, owner):
    """The record, None, or "skew" for one another program wrote."""
    try:
        with open(os.path.join(folder, "backend.lock.json")) as f:
            lock = json.load(f)
    except FileNotFoundError:
        return None
    except (OSError, ValueError):
        return "skew"
    ok = (
        isinstance(lock, dict)
        and lock.get("schemaVersion") == 2
        and lock.get("ownershipId") == owner
        and type(lock.get("pid")) is int
        and lock["pid"] > 1
        and type(lock.get("port")) is int
        and re.fullmatch("[0-9a-f]{16}", str(lock.get("spawnNonce")))
    )
    return lock if ok else "skew"


def write_lock(folder, lock):
    path = os.path.join(folder, "backend.lock.json")
    fd = os.open(path + ".tmp", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(lock, f)
    os.replace(path + ".tmp", path)


def started(pid):
    try:
        with open("/proc/%d/stat" % pid) as f:
            raw = f.read()
        with open("/proc/stat") as f:
            boot = next(int(line.split()[1]) for line in f if line.startswith("btime "))
        return boot + int(raw[raw.rfind(")") + 2 :].split()[19]) / os.sysconf("SC_CLK_TCK")
    except (OSError, ValueError, StopIteration, IndexError):
        return None


def updating(root):
    """True while an update of Hermes runs there. An unreadable marker counts."""
    try:
        with open(os.path.join(root, ".hermes-update-in-progress"), "rb") as f:
            lines = f.read(4097).decode("utf-8", "replace").lstrip("\ufeff").split("\n")
    except FileNotFoundError:
        return False
    except OSError:
        return True
    lines = [line.strip() for line in lines]
    if len(lines) < 2 or not lines[0].isdigit() or not lines[1].isdigit():
        return True
    found = [(lines[0], lines[2][3:] if len(lines) > 2 and lines[2].startswith("ct:") else "")]
    for line in lines[3:]:
        m = re.fullmatch(r"delegate:(\d+) ct:([\d.]+)", line)
        if m:
            found.append(m.groups())
            break
    for pid, ct in found:
        pid = int(pid[:10])
        try:
            os.kill(pid, 0)
        except (ProcessLookupError, OverflowError):
            continue
        except OSError:
            pass
        real = started(pid)
        try:
            recorded = float(ct)
        except ValueError:
            recorded = None
        if real is None or recorded is None:
            if time.time() - int(lines[1][:12]) <= 1200:
                return True
        elif abs(real - recorded) <= 2:
            return True
    return False


def update_lock(root):
    """Holds the updater's own lock, so an update cannot begin meanwhile."""
    path = os.path.join(root, ".hermes-update-in-progress.lock")
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC, 0o644)
    for _ in range(200):
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return fd
        except OSError:
            time.sleep(0.05)
    done(error="update-in-progress")


def private_dir(owner):
    base = os.path.join(os.path.expanduser("~"), ".hermes", "desktop-ssh")
    folder = os.path.join(base, owner)
    os.makedirs(folder, mode=0o700, exist_ok=True)
    info = os.lstat(folder)
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid():
        done(error="spawn-failed")
    os.chmod(folder, 0o700)
    return folder


def log_text(path):
    try:
        with open(path, "rb") as f:
            return f.read(1 << 20).decode("utf-8", "replace")
    except OSError:
        return ""


def limit_files():
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    want = 65536 if hard == resource.RLIM_INFINITY else min(65536, hard)
    if soft != resource.RLIM_INFINITY and soft < want:
        try:
            resource.setrlimit(resource.RLIMIT_NOFILE, (want, hard))
        except (OSError, ValueError):
            pass


def fingerprint(token):
    return hashlib.sha256(token.encode()).hexdigest()[:32]


def start(a):
    folder, token = private_dir(a["owner"]), a["token"]
    mark = fingerprint(token)
    lock = read_lock(folder, a["owner"])
    if lock == "skew":
        done(error="remote-lockfile-skew")
    if lock:
        same = lock.get("tokenFingerprint") == mark and lock.get("profile") == a["profile"]
        if same and lock["port"] > 0 and lock.get("hermesPath") == a["hermes"] and owned(lock, folder):
            done(port=lock["port"])
        if not stop(lock, folder):
            done(error="spawn-failed")
        forget(folder, lock["spawnNonce"])
    try:
        text = subprocess.run(
            [a["hermes"], "serve", "--help"], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, timeout=60).stdout.decode("utf-8", "replace")
    except (OSError, subprocess.TimeoutExpired):
        done(error="spawn-failed")
    if "ssh-session-token-file" not in text or "ssh-owner-nonce" not in text:
        done(error="update-required")
    nonce = os.urandom(8).hex()
    token_file, log = (os.path.join(folder, nonce + end) for end in (".token", ".log"))
    held = update_lock(a["root"])
    if updating(a["root"]):
        done(error="update-in-progress")
    fd = os.open(token_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(token)
    env = dict(os.environ, HERMES_DESKTOP="1")
    env.pop("HERMES_DESKTOP_DEV_SERVER", None)
    limit_files()
    out = os.open(log, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    args = [a["hermes"], "--profile", a["profile"], "serve", "--isolated", "--host", "127.0.0.1", "--port", "0",
            "--ssh-session-token-file", token_file, "--ssh-owner-nonce", nonce]
    try:
        child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=out, stderr=out, env=env,
                                 start_new_session=True)
    except OSError:
        forget(folder, nonce)
        done(error="spawn-failed")
    lock = dict(schemaVersion=2, protocolVersion=1, ownershipId=a["owner"], spawnNonce=nonce, pid=child.pid,
                port=0, profile=a["profile"], hermesPath=a["hermes"], hermesHome=a["root"], logPath=log,
                tokenFingerprint=mark, startedAt=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()))
    write_lock(folder, lock)
    os.close(held)
    end, why, detail = time.monotonic() + a["ready"], "ready-timeout", ""
    try:
        while time.monotonic() < end:
            text = log_text(log)
            m = READY.search(text)
            if m:
                lock["port"] = int(m.group(1))
                write_lock(folder, lock)
                done(port=lock["port"])
            if child.poll() is not None:
                why = "spawn-failed"
                m = re.search(r"Error: Profile ['\"][^'\"]+['\"] does not exist", text)
                if m:
                    why, detail = "remote-profile-missing", m.group(0)
                break
            # An empty line. It fails once Wings is gone, and then nothing stays.
            print("", flush=True)
            time.sleep(0.25)
    except OSError:
        stop(lock, folder)
        forget(folder, nonce)
        os._exit(1)
    stop(lock, folder)
    forget(folder, nonce)
    done(error=why, detail=detail)


def main(a):
    if a["op"] == "check":
        done(updating=updating(a["root"]))
    if a["op"] == "stop":
        folder = private_dir(a["owner"])
        lock = read_lock(folder, a["owner"])
        # Another token is a server that a later connection started.
        ours = lock and lock != "skew" and lock.get("tokenFingerprint") == fingerprint(a["token"])
        if ours and stop(lock, folder):
            forget(folder, lock["spawnNonce"])
        done(stopped=True)
    start(a)


