"""axn/302 bench on bgsrv-mac: does Axon without recording update, keep its grants, and need fewer?

    python3 bench.py check <files>   reads only; changes no install and no job
    python3 bench.py go <files>      the whole run; always restores the published build

<files> holds: update-bench, Axon-<version>-macos-aarch64.zip and its .sha256, 0.5.0.md, and sdk/axon_cmd.
Run `go` over ssh as the console user: a sandboxed executor cannot load launchd jobs (tenets 146, 152).

Touches: the install the dev.axon.daemon job runs from, the dev.axon.daemon / .menu / .updater jobs,
temporary dev.axon.bench302.* jobs, Calculator, and ~/AxonBench/u302. The privacy database is read, never
written; its rows stay in ~/AxonBench/u302/private and only counts and Axon's own rows are printed.
"""
import hashlib, json, os, pathlib, plistlib, re, shutil, socket, subprocess, sys, time

HOME = pathlib.Path.home()
BENCH = HOME / "AxonBench/u302"
AGENTS = HOME / "Library/LaunchAgents"
USER_TCC = HOME / "Library/Application Support/com.apple.TCC/TCC.db"
SYSTEM_TCC = pathlib.Path("/Library/Application Support/com.apple.TCC/TCC.db")
PUBLISHED_MAIN = "debbb87e8e18fed1e6160cf217d91bb785dc29e37f28d46d2ae84dd2ddc74dd1"
SOCK, EYES_SOCK = "/tmp/axon.sock", "/tmp/axon-302.sock"
DOMAIN = f"gui/{os.getuid()}"
DAEMON, MENU, UPDATER = "dev.axon.daemon", "dev.axon.menu", "dev.axon.updater"
PROBE, EYES = "dev.axon.bench302.probe", "dev.axon.bench302.eyes"
MENU_ID, CALC = "com.bleugreen.axon.menu", "com.apple.calculator"
REMOVED = ["run", "save", "recording.start", "recording.status", "recording.stop", "editor.recordFromHere",
           "debug.create", "debug.start", "debug.step", "debug.retry", "debug.continue", "debug.resume",
           "debug.runTo", "debug.setBreakpoints", "debug.stop"]
PAUSE = 1.0  # scales every settling sleep; the off-bench rehearsal shortens it
results = []
jobs_proven = False  # set only by can_load_jobs(); nothing stops a job without it


def say(step, **f):
    line = json.dumps({"at": time.strftime("%H:%M:%S"), "step": step, **f})
    print(line, flush=True)
    with (BENCH / "transcript.jsonl").open("a") as out:
        out.write(line + "\n")


def verdict(step, ok, **f):
    results.append((step, bool(ok)))
    say(step, verdict="pass" if ok else "FAIL", **f)
    return bool(ok)


def rest(seconds):
    time.sleep(seconds * PAUSE)


def sh(*argv, timeout=120, env=None):
    try:
        r = subprocess.run([str(a) for a in argv], capture_output=True, text=True, timeout=timeout, env=env)
        return r.returncode, (r.stdout + r.stderr).strip()
    except (OSError, subprocess.TimeoutExpired) as e:
        return 127, str(e)


def sha(path):
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()


def rpc(method, params=None, sock=None, timeout=30):
    try:
        with socket.socket(socket.AF_UNIX) as c:
            c.settimeout(timeout)
            c.connect(sock or SOCK)
            c.sendall((json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}) + "\n").encode())
            return json.loads(c.makefile().readline())
    except (OSError, ValueError) as e:
        return {"transport": str(e)}


def wait_for(f, seconds):
    end = time.time() + seconds
    while True:
        v = f()
        if v or time.time() >= end:
            return v
        time.sleep(0.25)


def job(label):
    code, out = sh("/bin/launchctl", "print", f"{DOMAIN}/{label}")
    f = {}
    for line in out.splitlines() if code == 0 else []:
        for key in ("state", "pid", "runs", "last exit code", "program"):
            if line.strip().startswith(key + " = "):
                f.setdefault(key, line.split(" = ", 1)[1])
    return f


def answering():
    return rpc("health", timeout=3).get("result")


def main_of(app):
    return app / "Contents/MacOS/Axon"


def cli_of(app):
    return app / "Contents/Resources/bin/axon"


def version_of(app):
    return plistlib.loads((app / "Contents/Info.plist").read_bytes())["CFBundleShortVersionString"]


# ------------------------------------------------------------------------------------- jobs

def require_jobs():
    if not jobs_proven:
        raise RuntimeError("loading jobs was not proven in this run; refusing to stop any")


def bootout(label):
    require_jobs()
    return sh("/bin/launchctl", "bootout", f"{DOMAIN}/{label}")


def can_load_jobs():
    """Loads and removes a job that only sleeps, so a session that cannot do both is caught before the swap."""
    global jobs_proven
    plist = BENCH / f"{PROBE}.plist"
    plist.write_bytes(plistlib.dumps({"Label": PROBE, "ProgramArguments": ["/bin/sleep", "60"], "RunAtLoad": True}))
    loaded = sh("/bin/launchctl", "bootstrap", DOMAIN, plist)
    ran = bool(loaded[0] == 0 and wait_for(lambda: job(PROBE).get("pid"), 5))
    unloaded = sh("/bin/launchctl", "bootout", f"{DOMAIN}/{PROBE}") if loaded[0] == 0 else (None, "not loaded")
    gone = bool(wait_for(lambda: not job(PROBE), 10))
    jobs_proven = verdict("0-can-load-jobs", ran and unloaded[0] == 0 and gone, bootstrap=loaded, ran=ran, bootout=unloaded, gone=gone)
    return jobs_proven


def restart_daemon():
    """A fresh process, so each build's launch-time permission checks fall inside its own window."""
    require_jobs()
    old = job(DAEMON).get("pid")
    out = sh("/bin/launchctl", "kickstart", "-k", f"{DOMAIN}/{DAEMON}")
    up = bool(wait_for(lambda: job(DAEMON).get("pid") not in (None, old) and answering(), 30))
    say("restart-daemon", kickstart=out, before=old, after=job(DAEMON).get("pid"), answering=up)
    return up


# ------------------------------------------------------------------------------------- permissions

def tcc(name):
    """Every row, kept on this Mac; returns the rows, Axon's own service rows, and how each database was read."""
    q = ("select service, client, client_type, auth_value, coalesce(indirect_object_identifier,''), hex(csreq) "
         "from access order by 1,2,5;")
    rows, routes = [], {}
    for which, db in (("user", USER_TCC), ("system", SYSTEM_TCC)):
        code, out = sh("/usr/bin/sqlite3", "-readonly", "-separator", "\t", db, q)
        routes[which] = "read" if code == 0 else out[:160]
        rows += [which + "\t" + line for line in out.splitlines()] if code == 0 else []
    private = BENCH / "private"
    private.mkdir(exist_ok=True)
    (private / f"{name}.tsv").write_text("\n".join(rows) + "\n")
    axon = sorted(" ".join(r.split("\t")[i] for i in (1, 2, 4, 5)).strip() for r in rows if "\tcom.bleugreen.axon" in r)
    return set(rows), axon, routes


def requests_in(text):
    """Privacy requests the log attributes to the daemon itself (not the menu), by service and kind."""
    groups = {}
    for line in text.splitlines():
        try:
            message = str(json.loads(line).get("eventMessage") or "")
        except (ValueError, AttributeError):
            continue
        found = re.search(r"msgID=([\w.]+)", message)
        if found:
            groups.setdefault(found.group(1), []).append(message)
    counts = {}
    for parts in groups.values():
        whole = " | ".join(parts)
        service = re.search(r"\bkTCCService(\w+)", whole)
        if service and re.search(r"identifier=com\.bleugreen\.axon,", whole):
            silent = "preflight=yes" in whole or "preflight=true" in whole
            entry = counts.setdefault(service.group(1), {"silentCheck": 0, "request": 0})
            entry["silentCheck" if silent else "request"] += 1
    return counts


def read_log(window, start, end):
    argv = ["/usr/bin/log", "show", "--style", "ndjson", "--info", "--debug", "--start", start, "--end", end,
            "--predicate", 'subsystem == "com.apple.TCC"']
    code, out = sh(*argv, timeout=600)
    route = "direct"
    if code:
        # The bench's sudoers rule allows exactly `/usr/bin/log show ...`.
        code, out = sh("/usr/bin/sudo", "-n", *argv, timeout=600)
        route = "sudo" if code == 0 else "unreadable"
    (BENCH / "private").mkdir(exist_ok=True)
    (BENCH / "private" / f"tcc-log-{window}.ndjson").write_text(out)
    counts = requests_in(out) if code == 0 else None
    say(f"permission-requests-{window}", start=start, end=end, route=route, daemonRequests=counts)
    return counts


class Window:
    """A whole-second span of the privacy log. The gaps on both sides keep neighbours out of it."""
    spans = {}

    def __init__(self, name):
        self.name = name

    def __enter__(self):
        rest(3)
        self.start = time.strftime("%Y-%m-%d %H:%M:%S")
        rest(1)

    def __exit__(self, *_):
        rest(3)
        self.spans[self.name] = (self.start, time.strftime("%Y-%m-%d %H:%M:%S"))


# ------------------------------------------------------------------------------------- desktop

def alerts():
    out = {}
    for app in ("UserNotificationCenter", "CoreServicesUIAgent"):
        r = rpc("look", {"app": app, "screenshot": False})
        windows = r["result"]["app"].get("windows") or [] if "result" in r else [str(r)[:160]]
        out[app] = [w if isinstance(w, str) else [c.get("value") or c.get("title") for c in w["root"].get("children") or []
                                                  if c.get("value") or c.get("title")] for w in windows]
    return out


def settle_dialogs(step):
    """Records any system dialog and gives whoever is watching three minutes to answer it. Presses nothing."""
    seen = alerts()
    if not any(seen.values()):
        return say(step + "-dialogs", dialogs=seen)
    say(step + "-DIALOG-OPEN", dialogs=seen, waitingSeconds=180)
    cleared = wait_for(lambda: not any(alerts().values()), 180 * PAUSE)
    say(step + "-dialogs-after", cleared=bool(cleared), dialogs=alerts())


def calculator(screenshot=False):
    """(whole answer, elements by identifier) for Calculator."""
    r = rpc("look", {"app": CALC, "screenshot": screenshot, "frames": True}, timeout=60)
    found, queue = {}, [w["root"] for w in r["result"]["app"]["windows"]] if "result" in r else []
    while queue:
        e = queue.pop()
        found[e.get("identifier")] = e
        queue += e.get("children") or []
    return r, found


def open_calculator():
    sh("/usr/bin/open", "-g", "-b", CALC)
    ready = wait_for(lambda: "Equals" in calculator()[1], 20)
    if not ready:
        raise RuntimeError("Calculator did not show its keypad")


def quit_calculator():
    sh("/usr/bin/pkill", "-x", "Calculator")


def press_key(identifier):
    name = calculator()[1][identifier]["name"]
    return rpc("invoke", {"target": {"app": CALC, "name": name}, "name": "AXPress"})


def outcome(r):
    if "result" not in r:
        return {"error": (r.get("error") or {}).get("code"), "message": str((r.get("error") or r).get("message", r))[:200]}
    res = r["result"]
    if "app" in res:
        return {"answered": True, "screenshot": bool(res.get("screenshot")), "unavailable": res.get("screenshotUnavailable")}
    return {"dispatchSuccess": res.get("dispatchSuccess"), "mechanism": (res.get("dispatch") or {}).get("mechanism")}


def same_calls():
    """The calls both builds make, in one order. Pointer and keyboard use the foreground, to post real input."""
    front = {"deliveryPolicy": "foregroundPermitted"}
    done = {}
    wait_for(lambda: outcome(calculator(True)[0]).get("screenshot"), 20 * PAUSE)
    r, keys = calculator(True)
    done["look and screenshot"] = outcome(r)
    done["invoke"] = outcome(press_key("Seven"))
    done["semantic click"] = outcome(rpc("click", {"target": {"app": CALC, "name": keys["Eight"]["name"]}}))
    f = keys["Nine"]["frame"]
    point = {"x": f["x"] + f["width"] / 2, "y": f["y"] + f["height"] / 2, "coordinateSpace": "screen", "app": CALC}
    done["pointer click"] = outcome(rpc("click", {"target": {"point": point}, **front}))
    done["scroll"] = outcome(rpc("scroll", {"target": {"point": point}, "deltaY": 10, **front}))
    done["keyboard"] = outcome(rpc("keyboard", {"app": CALC, "key": "Escape", **front}))
    return done


def worked(calls):
    return calls["look and screenshot"].get("screenshot") and all(
        c.get("dispatchSuccess") for name, c in calls.items() if name != "look and screenshot")


def serving(app, expected_main, step):
    health = answering() or {}
    d, m = job(DAEMON), job(MENU)
    grants = {p["name"]: p["granted"] for p in health.get("permissions", [])}
    cs, csout = sh("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    sp, spout = sh("/usr/sbin/spctl", "-a", "-t", "exec", "-vv", app)
    open_calculator()
    shot = wait_for(lambda: (o := outcome(calculator(True)[0])).get("screenshot") and o, 20 * PAUSE) or outcome(calculator(True)[0])
    quit_calculator()
    main = sha(main_of(app))
    ok = (main == expected_main and d.get("state") == m.get("state") == "running"
          and d.get("program", "").startswith(f"{app}/") and m.get("program", "").startswith(f"{app}/")
          and grants == {"accessibility": True, "screenRecording": True} and cs == 0 and sp == 0 and shot.get("screenshot"))
    verdict(step, ok, mainSha256=main, daemonJob=d, menuJob=m, grants=grants, version=health.get("version"),
            shellContract=health.get("shellContract"), codesign=csout or "ok", spctl=spout.splitlines(), calculatorLook=shot)
    settle_dialogs(step)
    return ok


# ------------------------------------------------------------------------------------- the menu

def menu_state(sock=None):
    r = rpc("look", {"app": MENU_ID, "screenshot": False, "frames": True}, sock)
    try:
        menu = r["result"]["app"]["menuBars"][0]["children"][0]["children"][0]
    except (KeyError, IndexError):
        return [], str(r)[:300]
    return [(i.get("title") or "---") + ("" if i.get("enabled") or not i.get("title") else " (disabled)")
            for i in menu["children"]], menu.get("frame")


def press_menu(name, sock=None):
    menu_state(sock)  # a daemon only knows the names a look in its own session gave out
    r = rpc("invoke", {"target": {"app": MENU_ID, "name": name}, "name": "AXPress"}, sock)
    return (r.get("result") or r).get("dispatch") or r


def read_menu(sock=None):
    """The menu's items, and whether it was seen drawn. Drawn is recorded, not judged: a status menu can refuse a press."""
    opened = press_menu("status/axon", sock)
    rest(1.5)
    items, frame = menu_state(sock)
    rpc("keyboard", {"app": MENU_ID, "key": "Escape"}, sock)
    rest(1)
    return items, {"opened": opened, "frame": frame, "drawn": isinstance(frame, dict) and frame.get("height", 0) > 0}


def menu_checks(app, version):
    ready, pid = f"Daemon {version}: ready", job(MENU).get("pid")
    items, seen = read_menu()
    text = " | ".join(items)
    verdict("5-menu-and-daemon-agree", ready in text and "Incompatible" not in text and "Quit Axon Menu" in items
            and not any(w in text for w in ("Record", ".axn", "Editor")), items=items, **seen)
    # A second daemon from the same bundle on a private socket reads the menu while the real one is down.
    plist = BENCH / f"{EYES}.plist"
    plist.write_bytes(plistlib.dumps({
        "Label": EYES, "ProgramArguments": [str(main_of(app))], "RunAtLoad": True,
        "LimitLoadToSessionType": "Aqua", "ProcessType": "Interactive",
        "EnvironmentVariables": {"AXON_SOCKET_PATH": EYES_SOCK, "AXON_DAEMON_MANAGED_BY_LAUNCHD": "1"},
        "StandardOutPath": str(BENCH / "eyes.out.log"), "StandardErrorPath": str(BENCH / "eyes.err.log")}))
    try:
        say("6-eyes", bootstrap=sh("/bin/launchctl", "bootstrap", DOMAIN, plist),
            up=bool(wait_for(lambda: rpc("health", sock=EYES_SOCK, timeout=3).get("result"), 20)))
        say("6-daemon-bootout", result=bootout(DAEMON))
        gone = wait_for(lambda: not answering(), 15)
        rest(6)
        items, seen = read_menu(EYES_SOCK)
        verdict("6-menu-without-daemon", gone and "not running" in " ".join(items) and items[-1:] == ["Quit Axon Menu"], items=items, **seen)
    finally:
        say("7-daemon-bootstrap", result=sh("/bin/launchctl", "bootstrap", DOMAIN, AGENTS / f"{DAEMON}.plist"),
            up=bool(wait_for(answering, 20)))
        bootout(EYES)
    rest(6)
    items, seen = read_menu()
    verdict("7-menu-recovers", ready in " ".join(items) and job(MENU).get("pid") == pid, items=items, menuPid=job(MENU).get("pid"), was=pid)


# ------------------------------------------------------------------------------------- the run

def python_for_sdk():
    for argv in (["python3"], ["/opt/homebrew/bin/python3"], *([f"/opt/homebrew/bin/python3.{n}"] for n in (14, 13, 12, 11)),
                 *([str(uv), "run", "--no-project", "--python", "3.12", "python"] for uv in
                   (HOME / ".local/bin/uv", HOME / ".cargo/bin/uv", "/opt/homebrew/bin/uv"))):
        if sh(*argv, "-c", "import sys; sys.exit(sys.version_info < (3, 11))", timeout=300)[0] == 0:
            return argv


def preconditions(files):
    """Everything that can be known before anything changes. Returns the facts the run needs, or None."""
    d, m = job(DAEMON), job(MENU)
    program = pathlib.Path(d.get("program") or "/nowhere")
    app = program.parents[2] if len(program.parents) > 2 else program
    zips = list(files.glob("Axon-*-macos-aarch64.zip"))
    facts = {"app": app, "zip": zips[0] if len(zips) == 1 else None, "python": python_for_sdk()}
    checks = {"publishedMain": program.exists() and sha(program) == PUBLISHED_MAIN,
              "jobsRunning": d.get("state") == m.get("state") == "running",
              "noLeftoverJobs": not any(job(l) for l in (UPDATER, PROBE, EYES)),
              "noLiveLane": sh("/usr/bin/pgrep", "-f", "Runner.Worker")[0] == 1,
              "calculatorClosed": sh("/usr/bin/pgrep", "-x", "Calculator")[0] == 1,
              "oneArchive": len(zips) == 1, "pythonForSdk": bool(facts["python"]),
              "freshFolder": not (BENCH / "backup").exists(),
              "exampleFound": "axon_cmd" in example(files), "sdkFound": (files / "sdk/axon_cmd/client.py").exists()}
    verify = ""
    if len(zips) == 1:
        checks["archiveChecksum"] = sha(zips[0]) == pathlib.Path(f"{zips[0]}.sha256").read_text().split()[0]
        unpacked = BENCH / "candidate"
        shutil.rmtree(unpacked, ignore_errors=True)
        sh("/usr/bin/ditto", "-x", "-k", zips[0], unpacked)
        facts["version"] = version_of(unpacked / "Axon.app")
        facts["main"] = sha(main_of(unpacked / "Axon.app"))
        code, verify = sh(files / "update-bench", "verify", zips[0], facts["version"])
        checks["publishedInstallerAcceptsArchive"] = code == 0
        checks["differentBuild"] = facts["main"] != PUBLISHED_MAIN
    ok = verdict("0-preconditions", all(checks.values()), checks=checks, facts={k: str(v) for k, v in facts.items()},
                 verify=verify.splitlines(), dialogs=alerts())
    return facts if ok else None


def example(files):
    """The published script, taken from the release notes themselves."""
    return re.search(r"```python\n(.*?)```", (files / "0.5.0.md").read_text(), re.S).group(1)


def run_example(files, python):
    script = BENCH / "example.py"
    script.write_text(example(files))
    env = {**os.environ, "PYTHONPATH": str(files / "sdk")}
    env.pop("AXON_SOCKET_PATH", None)
    for step, leftover in (("4-example-after-pending-input", ("Seven", "Add", "Eight")), ("4-example-again", ())):
        for key in leftover:
            press_key(key)
        code, out = sh(*python, script, timeout=120, env=env)
        shown = calculator()[1]["StandardInputView"]["children"][0]["value"].strip("\u200e")
        verdict(step, code == 0 and out.splitlines()[-1:] == ["5"] and shown == "5", exit=code, output=out[-600:],
                calculatorShows=shown, pendingInputFirst=list(leftover), exampleSha256=sha(script))


def measure_published():
    calls = None
    with Window("published"):
        if not restart_daemon():
            raise RuntimeError("the published daemon did not come back")
        open_calculator()
        calls = same_calls()
    verdict("2-published-calls", worked(calls), calls=calls)
    with Window("published-recording"):
        scope = {"scope": "application", "app": {"bundleIdentifier": CALC, "name": "Calculator"}}
        started = rpc("recording.start", {"scope": scope})
        press_key("One")
        rest(1)
        stopped = rpc("recording.stop")
    say("2-published-recording", started=str(started.get("result") or started)[:200], stopped="result" in stopped)
    quit_calculator()
    settle_dialogs("2-published")
    return calls


def removed_surface(app):
    codes = {m: (rpc(m).get("error") or {}).get("code") for m in REMOVED}
    request = '{"jsonrpc":"2.0","id":1,"method":"tools/list"}\n'
    try:
        r = subprocess.run([str(cli_of(app)), "mcp"], input=request, capture_output=True, text=True, timeout=30)
        tools = sorted(t["name"] for t in json.loads(r.stdout.splitlines()[0])["result"]["tools"])
    except Exception as e:
        tools = [repr(e)]
    verdict("4-removed-surface", set(codes.values()) == {-32601} and "look" in tools and not {"run", "save"} & set(tools), codes=codes, tools=tools)
    health = answering() or {}
    (BENCH / "socket-health-macos.json").write_text(json.dumps(health, indent=2) + "\n")
    names = [c["capability"] for c in health.get("capabilities", [])]
    verdict("4-health", len(names) == 13 and not {"observeGlobalInput", "serializeHistory"} & set(names) and health.get("shellContract") == 2, health=health)


def measure_candidate(files, facts, app, old_calls):
    old = job(DAEMON).get("pid")
    with Window("candidate"):
        code, out = sh(files / "update-bench", "install", facts["zip"], facts["version"], facts["app"], SOCK)
        if not verdict("3-installer-accepted", code == 0, output=out.splitlines()):
            return
        started = time.time()
        wait_for(lambda: job(DAEMON).get("pid") not in (None, old) and job(MENU).get("pid") and answering(), 60)
        wait_for(lambda: not job(UPDATER).get("pid"), 30)
        say("3-finisher", seconds=round(time.time() - started, 1), updaterPlistLeft=(AGENTS / f"{UPDATER}.plist").exists(),
            log=sh("/usr/bin/tail", "-3", HOME / "Library/Logs/Axon/updater.out.log")[1].splitlines())
        open_calculator()
        calls = same_calls()
    verdict("3-candidate-calls", worked(calls) and calls == old_calls, calls=calls, sameAsPublished=calls == old_calls)
    quit_calculator()
    serving(app, facts["main"], "3-updated")
    removed_surface(app)
    open_calculator()
    try:
        run_example(files, facts["python"])
    finally:
        quit_calculator()
    menu_checks(app, facts["version"])


def restore(facts, app):
    """The published copy back in place and running, whatever happened before."""
    require_jobs()
    published = facts["app"]
    for label in (EYES, PROBE):
        if job(label):
            bootout(label)
    quit_calculator()
    aside = BENCH / "removed"
    aside.mkdir(exist_ok=True)
    for directory in {published.parent, app.parent}:
        if directory.exists():
            shutil.move(str(directory), str(aside / directory.name))
    leftover = AGENTS / f"{UPDATER}.plist"
    if leftover.exists():
        shutil.move(str(leftover), str(aside / leftover.name))
    copied = sh("/usr/bin/ditto", BENCH / "backup", published.parent)
    code, out = sh(cli_of(published), "daemon", "install")
    say("8-restore", ditto=copied, install=(code, out.splitlines()))
    wait_for(lambda: job(MENU).get("pid") and answering(), 60)
    rest(5)
    same, diff = sh("/usr/bin/diff", "-r", BENCH / "backup", published.parent)
    verdict("8-identical-to-backup", same == 0, diff=diff[:300])
    serving(published, PUBLISHED_MAIN, "8-restored")
    say("8-leftovers", updaterPlist=leftover.exists(), jobs={l: job(l) for l in (UPDATER, PROBE, EYES)})


def compare_permissions(before, after, spans):
    rows, axon, routes = before
    rows2, axon2, routes2 = after
    read = {*routes.values(), *routes2.values()} == {"read"}
    verdict("9-grants-unchanged", read and rows == rows2, rowsBefore=len(rows), rowsAfter=len(rows2), added=len(rows2 - rows),
            removed=len(rows - rows2), axonBefore=axon, axonAfter=axon2, routes=routes)
    found = {name: read_log(name, *span) for name, span in spans.items()}
    old, recording, new = (found.get(n) for n in ("published", "published-recording", "candidate"))
    readable = None not in (old, recording, new) and bool(old) and bool(new)
    verdict("9-permission-comparison", readable and set(new) <= set(old) | set(recording),
            published=old, publishedWhileRecording=recording, candidate=new,
            noLongerAskedFor=sorted((set(old) | set(recording)) - set(new)) if readable else None,
            newlyAskedFor=sorted(set(new) - set(old) - set(recording)) if readable else None)


def finish():
    evidence = BENCH / "evidence"
    evidence.mkdir(exist_ok=True)
    say("summary", passed=[s for s, ok in results if ok], failed=[s for s, ok in results if not ok])
    for name in ("transcript.jsonl", "socket-health-macos.json"):
        if (BENCH / name).exists():
            shutil.copy(BENCH / name, evidence / name)
    return 1 if any(not ok for _, ok in results) else 0


def main(mode, files):
    files = pathlib.Path(files).resolve()
    BENCH.mkdir(parents=True, exist_ok=True)
    facts = preconditions(files)
    if not facts or mode != "go":
        print("nothing was changed", flush=True)
        return finish()
    if not can_load_jobs():
        print("this session cannot load jobs; nothing was changed", flush=True)
        return finish()
    published = facts["app"]
    app = published.parent.parent / facts["version"] / "Axon.app"
    sh("/usr/bin/ditto", published.parent, BENCH / "backup")
    same, diff = sh("/usr/bin/diff", "-r", published.parent, BENCH / "backup")
    if not verdict("1-backup", same == 0 and sha(main_of(BENCH / "backup/Axon.app")) == PUBLISHED_MAIN, diff=diff[:300]):
        print("the backup is not identical; nothing was changed", flush=True)
        return finish()
    before = tcc("tcc-before")
    try:
        measure_candidate(files, facts, app, measure_published())
    except Exception as e:
        verdict("run-error", False, error=repr(e))
    finally:
        restore(facts, app)
    compare_permissions(before, tcc("tcc-after"), Window.spans)
    return finish()


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("check", "go"):
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], sys.argv[2]))
