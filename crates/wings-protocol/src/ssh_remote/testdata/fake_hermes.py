#!/usr/bin/env python3
# Stands in for `hermes` on the other machine. The lab folder is $LAB; files
# in it steer it:  old (no ticket support)  older (no private server either)
#   stuck (the private server never says it is ready)
#   slowhelp (the private server takes 2 s to say what it can do)
#   refuse / absent (text of the gateway's own message)  slow (hang on probe)
import json, os, signal, subprocess, sys, time

LAB = os.environ["LAB"]
args = sys.argv[1:]


def path(name):
    return os.path.join(LAB, name)


def log(line):
    with open(path("log"), "a") as f:
        f.write(line + "\n")


def running():
    try:
        g = json.load(open(path("gateway.json")))
        os.kill(g["pid"], 0)
        return g
    except (OSError, ValueError):
        return None


def mock(*extra):
    node = [open(path("node")).read(), open(path("mock")).read(), "--port", "0", *extra]
    p = subprocess.Popen(node, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, start_new_session=True)
    with open(path("pids"), "a") as f:
        f.write("%d\n" % p.pid)
    return p, json.loads(p.stdout.readline())


def endpoint(g):
    return {"profile_id": os.path.expanduser("~"), "instance_id": g["id"], "runtime_protocol": 1,
            "api_origin": "http://127.0.0.1:%d" % g["port"], "capabilities": ["session-authority-v1"]}


log("hermes " + " ".join(args))
profile = "default"
if args[:1] == ["--profile"]:
    profile, args = args[1], args[2:]
if args[:2] == ["gateway", "tickets"] and "--probe" in args:
    if os.path.exists(path("slow")):
        time.sleep(600)
    if os.path.exists(path("old")):
        sys.exit(2)
    print("a banner first")
    print(json.dumps({"protocol": 1, "purposes": ["native-http", "native-profile-create", "native-profile-registry", "interactive"]}))
elif args[:2] == ["gateway", "attach"]:
    for name, state in (("refuse", "blocked"), ("absent", "absent")):
        if os.path.exists(path(name)):
            print(json.dumps({"state": state, "reason_code": "x", "message": open(path(name)).read()}))
            sys.exit(1)
    g = running()
    if not g:
        assert "--start" in args
        os.makedirs(path("tickets"), exist_ok=True)
        p, up = mock("--ticket-dir", path("tickets"))
        g = {"pid": p.pid, "port": up["port"], "id": "gw-%d" % p.pid}
        json.dump(g, open(path("gateway.json"), "w"))
        log("gateway started")
    print(json.dumps({"state": "ready", "reason_code": "", "endpoint": endpoint(g)}))
elif args[:2] == ["gateway", "tickets"]:
    g = running()
    print(json.dumps({"type": "hello", "protocol": 1, "endpoint": endpoint(g)}), flush=True)
    for line in sys.stdin:
        r = json.loads(line)
        if r.get("profile") == "ghost":
            out = {"ok": False, "error": {"code": "profile_not_served", "message": "not served"}}
        else:
            t = os.urandom(16).hex()
            with open(os.path.join(path("tickets"), t), "w") as f:
                f.write(r["purpose"])
            log("ticket %s %s" % (r["purpose"], r.get("profile")))
            out = {"ok": True, "ticket": t}
        print(json.dumps({**out, "id": r["id"]}), flush=True)
elif args[:2] == ["serve", "--help"]:
    if os.path.exists(path("slowhelp")):
        time.sleep(2)
    print("" if os.path.exists(path("older")) else "--ssh-session-token-file --ssh-owner-nonce")
elif args[:1] == ["serve"]:
    if profile == "ghost":
        sys.exit("Error: Profile 'ghost' does not exist. Create it with: hermes profile create ghost")
    token = open(args[args.index("--ssh-session-token-file") + 1]).read()
    p, up = mock("--token", token)
    signal.signal(signal.SIGTERM, lambda *_: (p.kill(), log("private ended"), os._exit(0)))
    log("private started")
    if os.path.exists(path("stuck")):
        p.wait()
    print("xHERMES_BACKEND_READY port=1", flush=True)
    print("[1]HERMES_DASHBOARD_READY port=%d" % up["port"], flush=True)
    p.wait()
