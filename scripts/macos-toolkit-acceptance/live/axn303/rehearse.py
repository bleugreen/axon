"""axn/303 rehearsal on bgsrv-mac: published 0.4.1's installer code installs the editor-less build,
then the published 0.4.1 is put back. `check` only reads. `go` does the swap and always restores.

Touches: ~/.local/lib/axon/0.4.1, the dev.axon.daemon / dev.axon.menu / dev.axon.updater jobs, a
temporary dev.axon.bench303.probe and .eyes jobs, and ~/AxonBench/u303b. Run `go` over ssh as the console
user: the sandboxed executor cannot load launchd jobs (tenets 146 and 152). Nothing else under ~/.local/lib/axon.
"""
import datetime, hashlib, json, os, pathlib, plistlib, shutil, socket, subprocess, sys, time

GO = sys.argv[1] == "go"
HOME = pathlib.Path.home()
WORK = pathlib.Path(sys.argv[2])
ROOT = HOME / ".local/lib/axon"
LIVE = ROOT / "0.4.1"
APP = LIVE / "Axon.app"
BENCH = HOME / "AxonBench/u303b" if GO else WORK / "check"
BACKUP = BENCH / "backup-0.4.1"
HARNESS = WORK / "update-bench"
ZIP = WORK / "candidate/x/Axon-0.4.1-macos-aarch64.zip"
PUBLISHED_MAIN = "debbb87e8e18fed1e6160cf217d91bb785dc29e37f28d46d2ae84dd2ddc74dd1"
SOCK, EYES_SOCK = "/tmp/axon.sock", "/tmp/axon-303.sock"
DOMAIN = f"gui/{os.getuid()}"
DAEMON, MENU, UPDATER, EYES = "dev.axon.daemon", "dev.axon.menu", "dev.axon.updater", "dev.axon.bench303.eyes"
results = []
jobs_proven = False  # set only by can_load_jobs(); nothing unloads a job without it


def say(step, **f):
    line = json.dumps({"at": time.strftime("%H:%M:%S"), "step": step, **f})
    print(line, flush=True)
    with (BENCH / "transcript.jsonl").open("a") as out:
        out.write(line + "\n")


def verdict(step, ok, **f):
    results.append((step, bool(ok)))
    say(step, verdict="pass" if ok else "FAIL", **f)
    return bool(ok)


def sh(*argv, timeout=120):
    r = subprocess.run([str(a) for a in argv], capture_output=True, text=True, timeout=timeout)
    return r.returncode, (r.stdout + r.stderr).strip()


def sha(path):
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()


def rpc(method, params=None, sock=SOCK, timeout=30):
    try:
        with socket.socket(socket.AF_UNIX) as c:
            c.settimeout(timeout)
            c.connect(sock)
            c.sendall((json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}) + "\n").encode())
            return json.loads(c.makefile().readline())
    except (OSError, ValueError) as e:
        return {"transport": str(e)}


def wait_for(f, seconds):
    end = time.time() + seconds
    while time.time() < end:
        v = f()
        if v:
            return v
        time.sleep(0.5)


def job(label):
    code, out = sh("/bin/launchctl", "print", f"{DOMAIN}/{label}")
    if code:
        return {}
    f = {}
    for line in out.splitlines():
        for key in ("state", "pid", "runs", "last exit code", "program"):
            if line.strip().startswith(key + " = "):
                f.setdefault(key, line.split(" = ", 1)[1])
    return f


def menu_state(sock=SOCK):
    """(titles with enabled flags, frame of the drop-down); the frame is empty when it is closed."""
    r = rpc("look", {"app": "com.bleugreen.axon.menu", "screenshot": False, "frames": True}, sock)
    try:
        menu = r["result"]["app"]["menuBars"][0]["children"][0]["children"][0]
    except (KeyError, IndexError):
        return None, str(r)[:300]
    return [(i.get("title") or "---") + ("" if i.get("enabled") or not i.get("title") else " (disabled)") for i in menu["children"]], menu.get("frame")


def press(name, sock=SOCK):
    r = rpc("invoke", {"target": {"app": "com.bleugreen.axon.menu", "name": name}, "name": "AXPress"}, sock)
    return (r.get("result") or r).get("dispatch") or r


def read_open_menu(sock=SOCK):
    """Opens the menu on screen, reads it as drawn, and closes it again."""
    opened = press("status/axon", sock)
    time.sleep(1.5)
    items, frame = menu_state(sock)
    rpc("keyboard", {"app": "com.bleugreen.axon.menu", "key": "Escape"}, sock)
    time.sleep(1)
    _, closed = menu_state(sock)
    drawn = isinstance(frame, dict) and frame["height"] > 0
    return items or [], {"opened": opened, "frame": frame, "drawn": drawn, "closedFrame": closed}


def alerts():
    out = {}
    for app in ("UserNotificationCenter", "CoreServicesUIAgent"):
        r = rpc("look", {"app": app, "screenshot": False})
        windows = r["result"]["app"].get("windows") or [] if "result" in r else [str(r)[:160]]
        out[app] = [w if isinstance(w, str) else [c.get("value") or c.get("title") for c in w["root"].get("children") or []
                                                  if c.get("value") or c.get("title")] for w in windows]
    return out


def tcc(name):
    q = ("select service, client, client_type, auth_value, coalesce(indirect_object_identifier,''), hex(csreq) "
         "from access order by 1,2,5;")
    rows, routes = [], {}
    for which, db in (("user", HOME / "Library/Application Support/com.apple.TCC/TCC.db"),
                      ("system", "/Library/Application Support/com.apple.TCC/TCC.db")):
        r = subprocess.run(["/usr/bin/sqlite3", "-readonly", "-separator", "\t", str(db), q], capture_output=True, text=True)
        routes[which] = "read" if r.returncode == 0 else r.stderr.strip()[:160]
        rows += [which + "\t" + line for line in r.stdout.splitlines()]
    (BENCH / name).write_text("\n".join(rows) + "\n")
    return set(rows), routes


def looks():
    """A look at a real window. Nothing on this desktop has one open, so Calculator is opened and closed again."""
    app, was_open = "com.apple.calculator", sh("/usr/bin/pgrep", "-x", "Calculator")[0] == 0
    opened = sh("/usr/bin/open", "-g", "-b", app)
    r = wait_for(lambda: (x := rpc("look", {"app": app, "screenshot": True}, timeout=60)).get("result", {}).get("screenshot") and x, 20)
    r = r or rpc("look", {"app": app, "screenshot": True}, timeout=60)
    if not was_open:
        sh("/usr/bin/pkill", "-x", "Calculator")
    result = r.get("result") or {}
    shot = result.get("screenshot") or {}
    return {"answered": "result" in r, "screenshot": bool(shot), "opened": opened, "unavailable": result.get("screenshotUnavailable"),
            "image": {k: v if len(str(v)) < 80 else f"{len(str(v))} chars" for k, v in shot.items()} if isinstance(shot, dict) else len(str(shot))}


def settle_dialogs(step):
    """Records any system dialog and gives whoever is watching three minutes to answer it. Presses nothing."""
    seen = alerts()
    if not any(seen.values()):
        return say(step + "-dialogs", dialogs=seen)
    say(step + "-DIALOG-OPEN", dialogs=seen, waitingSeconds=180)
    cleared = wait_for(lambda: not any(alerts().values()), 180)
    say(step + "-dialogs-after", cleared=bool(cleared), dialogs=alerts())


def serving(expected_main, step):
    health = rpc("health").get("result") or {}
    d, m = job(DAEMON), job(MENU)
    grants = {p["name"]: p["granted"] for p in health.get("permissions", [])}
    cs, csout = sh("/usr/bin/codesign", "--verify", "--deep", "--strict", APP)
    sp, spout = sh("/usr/sbin/spctl", "-a", "-t", "exec", "-vv", APP)
    say(step + "-dialogs-before-screenshot", dialogs=alerts())
    look = looks()
    time.sleep(3)
    main = sha(APP / "Contents/MacOS/Axon")
    nested = sorted(p.name for p in (APP / "Contents/Library/Applications").iterdir())
    ok = (main == expected_main and d.get("state") == m.get("state") == "running"
          and d.get("program", "").startswith(str(APP) + "/") and m.get("program", "").startswith(str(APP) + "/")
          and grants == {"accessibility": True, "screenRecording": True} and cs == 0 and sp == 0
          and look["answered"] and look["screenshot"])
    verdict(step, ok, mainSha256=main, nestedApps=nested, daemonJob=d, menuJob=m, grants=grants, version=health.get("version"),
            codesign=csout or "ok", spctl=spout, windowLook=look, alerts=alerts())
    settle_dialogs(step)
    say(step + "-status", axonStatus=sh(APP / "Contents/Resources/bin/axon", "status")[1].splitlines())
    return d, m


def require_jobs():
    if not jobs_proven:
        raise RuntimeError("loading jobs was not proven in this run; refusing to unload any")


def bootout(label):
    require_jobs()
    return sh("/bin/launchctl", "bootout", f"{DOMAIN}/{label}")


def can_load_jobs():
    """Loads and removes a job that only sleeps, so a session that cannot do both is caught before the swap."""
    global jobs_proven
    label = "dev.axon.bench303.probe"
    plist = BENCH / f"{label}.plist"
    plist.write_bytes(plistlib.dumps({"Label": label, "ProgramArguments": ["/bin/sleep", "60"], "RunAtLoad": True}))
    loaded = sh("/bin/launchctl", "bootstrap", DOMAIN, plist)
    ran = bool(wait_for(lambda: job(label).get("pid"), 5)) if loaded[0] == 0 else False
    unloaded = sh("/bin/launchctl", "bootout", f"{DOMAIN}/{label}") if loaded[0] == 0 else None
    gone = bool(wait_for(lambda: not job(label), 10)) if unloaded else False
    jobs_proven = verdict("0-can-load-jobs", ran and unloaded[0] == 0 and gone, bootstrap=loaded, ran=ran, bootout=unloaded, gone=gone)
    return jobs_proven


def preconditions():
    ok = sha(APP / "Contents/MacOS/Axon") == PUBLISHED_MAIN
    d, m = job(DAEMON), job(MENU)
    busy = sh("/usr/bin/pgrep", "-fl", "Runner.Worker")[1]
    digest = ZIP.with_name(ZIP.name + ".sha256").read_text().split()[0]
    code, out = sh(HARNESS, "verify", ZIP, "0.4.1")
    return verdict("0-preconditions", ok and d.get("state") == m.get("state") == "running" and not job(UPDATER) and not job(EYES)
                   and not busy and sha(ZIP) == digest and code == 0 and not (LIVE.parent / "0.4.1.installing").exists(),
                   publishedMain=ok, daemonJob=d, menuJob=m, liveLane=busy or "idle", zipSha256=digest, verify=out.splitlines())


def back_up():
    if BACKUP.exists():
        raise RuntimeError(f"{BACKUP} already exists")
    sh("/usr/bin/ditto", LIVE, BACKUP)
    same, diff = sh("/usr/bin/diff", "-r", LIVE, BACKUP)
    cs, _ = sh("/usr/bin/codesign", "--verify", "--deep", "--strict", BACKUP / "Axon.app")
    return verdict("1-backup", same == 0 and cs == 0 and sha(BACKUP / "Axon.app/Contents/MacOS/Axon") == PUBLISHED_MAIN, copy=str(BACKUP), diff=diff[:300])


def rehearse(candidate_main):
    old, inode = job(DAEMON).get("pid"), LIVE.stat().st_ino
    listing = sorted(p.name for p in ROOT.iterdir())
    code, out = sh(HARNESS, "install", ZIP, "0.4.1", APP, SOCK)
    say("2-install", exit=code, output=out.splitlines(), versionDirectoryReplaced=LIVE.stat().st_ino != inode,
        rootBefore=listing, rootAfter=sorted(p.name for p in ROOT.iterdir()))
    if not verdict("2-installer-accepted", code == 0):
        return
    started = time.time()
    wait_for(lambda: job(DAEMON).get("pid") not in (None, old) and job(MENU).get("pid") and rpc("health", timeout=3).get("result"), 60)
    wait_for(lambda: not job(UPDATER).get("pid"), 30)
    say("3-finisher", seconds=round(time.time() - started, 1), updaterJob=job(UPDATER),
        updaterPlistLeft=(HOME / f"Library/LaunchAgents/{UPDATER}.plist").exists(),
        log=sh("/usr/bin/tail", "-6", HOME / "Library/Logs/Axon/updater.out.log")[1].splitlines(),
        errors=sh("/usr/bin/tail", "-6", HOME / "Library/Logs/Axon/updater.err.log")[1])
    time.sleep(3)
    _, menu_job = serving(candidate_main, "4-updated")
    verdict("4-no-editor", [p.name for p in (APP / "Contents/Library/Applications").iterdir()] == ["Axon Menu.app"])

    items, seen = read_open_menu()
    text = " | ".join(items)
    verdict("5-menu-running", seen["drawn"] and "Daemon 0.4.1: ready" in text and "Check for Updates..." in items and "Quit Axon Menu" in items
            and not any(w in text for w in ("Record", ".axn", "Editor")), items=items, **seen)
    say("6-check-for-updates", pressed=press("status/axon/check-for-updates"))
    time.sleep(6)
    items, seen = read_open_menu()
    verdict("6-update-check-answers", any("Up to Date" in i for i in items), items=items)

    say("6-dialogs", dialogs=alerts())
    # A second instance of the same bundle's daemon on a private socket, to read the menu while the real one is down.
    eyes = BENCH / f"{EYES}.plist"
    eyes.write_bytes(plistlib.dumps({"Label": EYES, "ProgramArguments": [str(APP / "Contents/MacOS/Axon")], "RunAtLoad": True,
        "LimitLoadToSessionType": "Aqua", "ProcessType": "Interactive",
        "EnvironmentVariables": {"AXON_SOCKET_PATH": EYES_SOCK, "AXON_DAEMON_MANAGED_BY_LAUNCHD": "1"},
        "StandardOutPath": str(BENCH / "eyes.out.log"), "StandardErrorPath": str(BENCH / "eyes.err.log")}))
    try:
        say("7-eyes", bootstrap=sh("/bin/launchctl", "bootstrap", DOMAIN, eyes), up=bool(wait_for(lambda: rpc("health", sock=EYES_SOCK, timeout=3).get("result"), 20)))
        say("7-daemon-bootout", result=bootout(DAEMON))
        gone = wait_for(lambda: "transport" in rpc("health", timeout=2), 15)
        time.sleep(6)
        items, seen = read_open_menu(EYES_SOCK)
        verdict("7-menu-stopped", gone and seen["drawn"] and items[:1] == ["Axon (disabled)"] and "not running" in " ".join(items)
                and not any(w in " ".join(items) for w in ("Record", ".axn", "Browser Automation")) and items[-1:] == ["Quit Axon Menu"], items=items, **seen)
    finally:
        say("8-daemon-bootstrap", result=sh("/bin/launchctl", "bootstrap", DOMAIN, HOME / f"Library/LaunchAgents/{DAEMON}.plist"),
            up=bool(wait_for(lambda: rpc("health", timeout=3).get("result"), 20)))
        bootout(EYES)
    time.sleep(6)
    items, seen = read_open_menu()
    verdict("8-menu-recovers", any("Daemon 0.4.1: ready" in i for i in items) and job(MENU).get("pid") == menu_job.get("pid"), items=items, menuJob=job(MENU))
    say("9-quit", pressed=press("status/axon/quit-axon-menu"))
    time.sleep(8)
    m = job(MENU)
    verdict("9-quit-stays-quit", m.get("state") != "running" and m.get("last exit code") == "0" and "result" in rpc("health"), menuJob=m)


def restore():
    aside = BENCH / "rehearsal-build-removed"
    require_jobs()
    if job(EYES):
        bootout(EYES)
    if LIVE.exists():
        shutil.move(str(LIVE), str(aside))
    leftover = HOME / f"Library/LaunchAgents/{UPDATER}.plist"
    if leftover.exists():
        shutil.move(str(leftover), str(BENCH / leftover.name))
    code, out = sh("/usr/bin/ditto", BACKUP, LIVE)
    inst, text = sh(APP / "Contents/Resources/bin/axon", "daemon", "install")
    say("10-restore", ditto=(code, out), install=(inst, text.splitlines()))
    wait_for(lambda: job(MENU).get("pid") and rpc("health", timeout=3).get("result"), 60)
    time.sleep(5)
    same, diff = sh("/usr/bin/diff", "-r", BACKUP, LIVE)
    serving(PUBLISHED_MAIN, "10-restored")
    verdict("10-identical-to-backup", same == 0, diff=diff[:300])
    say("10-leftovers", dialogs=alerts(), updater=job(UPDATER), updaterPlist=(HOME / f"Library/LaunchAgents/{UPDATER}.plist").exists(), eyes=job(EYES),
        root=sorted(p.name for p in ROOT.iterdir()))


def main():
    BENCH.mkdir(parents=True, exist_ok=True)
    start = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    if not preconditions() or (GO and not can_load_jobs()):
        sys.exit("preconditions failed; nothing was changed")
    before, routes = tcc("tcc-before.tsv")
    say("0-tcc", rows=len(before), routes=routes)
    candidate_main = sha(WORK / "candidate/x/app/Axon.app/Contents/MacOS/Axon")
    if not GO:
        items, seen = read_open_menu()
        say("check-menu", items=items, **seen)
        serving(PUBLISHED_MAIN, "check-serving")
        return
    if not back_up():
        sys.exit("backup failed; nothing was changed")
    try:
        rehearse(candidate_main)
    except Exception as e:
        verdict("rehearsal-error", False, error=repr(e))
    finally:
        restore()
    after, routes = tcc("tcc-after.tsv")
    verdict("11-tcc-unchanged", before == after and routes["user"] == routes["system"] == "read", routes=routes,
            added=sorted(after - before)[:10], removed=sorted(before - after)[:10])
    code, out = sh("/usr/bin/log", "show", "--style", "compact", "--start", start, "--predicate", 'subsystem == "com.apple.TCC"', timeout=180)
    (BENCH / "tccd.log").write_text(out)
    hits = [l for l in out.splitlines() if "SystemPolicyAppBundles" in l or ("bleugreen" in l and "rompt" in l)]
    say("11-tccd-log", exit=code, lines=len(out.splitlines()), promptOrAppManagement=[h[:300] for h in hits[:8]])
    say("summary", passed=[s for s, ok in results if ok], failed=[s for s, ok in results if not ok])
    evidence = WORK / "evidence"
    evidence.mkdir(exist_ok=True)
    for name in ("transcript.jsonl", "tcc-before.tsv", "tcc-after.tsv", "eyes.err.log"):
        if (BENCH / name).exists():
            shutil.copy(BENCH / name, evidence / name)
    sys.exit(1 if any(not ok for _, ok in results) else 0)


if __name__ == "__main__":
    main()
