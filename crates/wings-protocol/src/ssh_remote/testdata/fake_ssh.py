#!/usr/bin/env python3
# Stands in for `ssh` in tests: runs the "remote" command here, in the lab's
# own home folder, and really forwards ports. The lab folder is next to this
# file. Files in it steer it:
#   fail    text for stderr, then exit 255        hang    never answer
#   windows the other side has no sh              slowport  forwards take 3 s
#   noport  refuse this many forwards             frozen  half-open: no traffic
import os, select, signal, socket, subprocess, sys, threading, time

LAB = os.path.dirname(os.path.abspath(__file__))


def there(name):
    return os.path.exists(os.path.join(LAB, name))


def log(line):
    with open(os.path.join(LAB, "log"), "a") as f:
        f.write(line + "\n")


def parse(args):
    o, flags, i = {"L": None, "O": None}, set(), 0
    opts = {}
    while args[i] != "--":
        a = args[i]
        if a in ("-o", "-L", "-O", "-p", "-i"):
            i += 1
            if a == "-o":
                k, _, v = args[i].partition("=")
                opts.setdefault(k, v)
            else:
                o[a[1]] = args[i]
        else:
            flags.add(a)
        i += 1
    return o, flags, opts, args[i + 1], args[i + 2 :]


def pump(a, b):
    try:
        while True:
            data = a.recv(65536)
            if not data:
                break
            while there("frozen"):
                time.sleep(0.02)
            b.sendall(data)
    except OSError:
        pass
    for s in (a, b):
        try:
            s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass


def forward(spec):
    host, port, rest = spec.split(":", 2)
    assert host == "127.0.0.1", spec
    rhost, _, rport = rest.rpartition(":")
    ln = socket.create_server((host, int(port)))

    def serve():
        while True:
            try:
                near, _ = ln.accept()
                far = socket.create_connection((rhost.strip("[]"), int(rport)))
            except OSError:
                if ln.fileno() < 0:
                    return
                near.close()
                continue
            for pair in ((near, far), (far, near)):
                threading.Thread(target=pump, args=pair, daemon=True).start()

    threading.Thread(target=serve, daemon=True).start()
    return ln


def refuse_port():
    path = os.path.join(LAB, "noport")
    if not os.path.exists(path):
        return False
    left = int(open(path).read())
    if left <= 1:
        os.unlink(path)
    else:
        open(path, "w").write(str(left - 1))
    return True


def master(path):
    """The background login: a control socket, forwards, and its sessions."""
    ln = socket.socket(socket.AF_UNIX)
    ln.bind(path)
    ln.listen(16)
    if os.fork():
        return
    os.setsid()
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)
    log("master %d" % os.getpid())
    ports, sessions = {}, {}
    while True:
        ready = select.select([ln, *sessions], [], [])[0]
        for s in [s for s in ready if s in sessions]:
            sessions.pop(s)
            s.close()
        if ln not in ready:
            continue
        c, _ = ln.accept()
        op, _, arg = c.recv(4096).decode().partition(" ")
        if op == "session":
            sessions[c] = int(arg)
            continue
        ok = True
        if op == "forward":
            ok = not refuse_port()
            if ok:
                ports[arg] = forward(arg)
        elif op == "cancel":
            p = ports.pop(arg, None)
            if p:
                p.close()
        c.sendall(b"ok" if ok else b"no")
        c.close()
        if op == "exit":
            for pid in sessions.values():
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
            os.unlink(path)
            log("master ended")
            os._exit(0)


def ask(path, text):
    c = socket.socket(socket.AF_UNIX)
    c.connect(path)
    c.sendall(text.encode())
    return c


def remote(argv, env, home):
    """Runs a command the way sshd does: apart from this program, joined by
    pipes only. Killing `ssh` closes them and never signals the command."""
    into, out, err = os.pipe(), os.pipe(), os.pipe()
    pid = os.fork()
    if not pid:
        os.setsid()
        for fd, end in ((0, into[0]), (1, out[1]), (2, err[1])):
            os.dup2(end, fd)
        os.closerange(3, 256)
        os.chdir(home)
        os.execvpe(argv[0], argv, env)
    for fd in (into[0], out[1], err[1]):
        os.close(fd)

    def copy(src, dst, close):
        try:
            while True:
                data = os.read(src, 65536)
                if not data:
                    break
                while data:
                    data = data[os.write(dst, data) :]
        except OSError:
            pass
        if close:
            os.close(dst)

    threading.Thread(target=copy, args=(0, into[1], True), daemon=True).start()
    readers = [threading.Thread(target=copy, args=(a, b, False), daemon=True) for a, b in ((out[0], 1), (err[0], 2))]
    for t in readers:
        t.start()
    for t in readers:
        t.join()
    code = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    os._exit(code if code >= 0 else 255)


def main():
    o, flags, opts, dest, command = parse(sys.argv[1:])
    log("run " + repr(sys.argv[1:]))
    assert opts["BatchMode"] == "yes" and opts["StrictHostKeyChecking"] == "accept-new"
    path = opts.get("ControlPath")
    if o["O"]:
        if o["O"] == "forward" and there("slowport"):
            time.sleep(3)
        try:
            c = ask(path, (o["O"] + " " + (o["L"] or "")).strip())
        except OSError:
            sys.exit("Control socket connect: No such file or directory")
        if c.recv(8) != b"ok":
            print("mux_client_forward: forwarding request failed: Port forwarding failed", file=sys.stderr)
            sys.exit(255)
        sys.exit(0)
    if there("hang"):
        time.sleep(600)
    if there("fail"):
        sys.stderr.write(open(os.path.join(LAB, "fail")).read())
        sys.exit(255)
    if "-M" in flags:
        log("login " + dest)
        return master(path)
    if o["L"]:
        if refuse_port():
            sys.exit("bind [127.0.0.1]:1: Address already in use")
        ln = forward(o["L"])
        print("debug1: Local forwarding listening on 127.0.0.1 port %d." % ln.getsockname()[1], file=sys.stderr, flush=True)
        while True:
            time.sleep(600)
    if path:
        keep = ask(path, "session %d" % os.getpid())
        keep.setblocking(True)
    if there("windows"):
        print("'sh' is not recognized as an internal or external command,", file=sys.stderr)
        sys.exit(1)
    while there("frozen"):
        time.sleep(0.02)
    home = os.path.join(LAB, "home")
    env = {"HOME": home, "PATH": "/usr/bin:/bin", "LAB": LAB}
    remote(["sh", "-c", command[0]], env, home)


main()
