"""axn/318 bench on bgsrv-mac: does the published 0.4.1 update to a build whose `axon` is a Rust program, does
every verb work from a terminal, and does macOS record nothing new?

    python3 bench.py check <files>   reads and unpacks only; changes no install and no job
    python3 bench.py go <files>      the whole run; always restores the published build

<files> holds update-bench (the harness axn/302 used; ~/AxonBench/u302b-files has it), and
Axon-<version>-macos-aarch64.zip with its .sha256. Run from a checkout of the commit the archive was built from,
over ssh as the console user: a sandboxed executor cannot load launchd jobs. Calculator and TextEdit must be closed
first. Terminal may be open: the bench adds one window and quits Terminal only if it started it.

Touches: the install the dev.axon.daemon job runs from, the dev.axon.daemon / .menu / .updater jobs, a temporary
dev.axon.bench302.probe job, processes of Calculator, TextEdit and Terminal that it starts, and ~/AxonBench/u318.
The privacy database and log are read, never written; their rows stay in ~/AxonBench/u318/private.

The published menu cannot be pointed at an unpublished archive, so update-bench stands in for it: 0.4.1's own
installer and update finisher, with only the download replaced. The shared steps, the restore included, are
imported from ../axn302/bench.py.
"""
import importlib.util, json, os, pathlib, re, shlex, shutil, sys, time

REPO = pathlib.Path(__file__).resolve().parents[4]
spec = importlib.util.spec_from_file_location("axn302", REPO / "scripts/macos-toolkit-acceptance/live/axn302/bench.py")
b = importlib.util.module_from_spec(spec)
spec.loader.exec_module(b)
b.BENCH = BENCH = b.HOME / "AxonBench/u318"
TEAM = "JBS95V8M7P"
HELPER = "Contents/Resources/libexec/axon-lifecycle"
LINK, LINK_TO_LINK = BENCH / "bin/axon", BENCH / "bin/axon-again"
TYPED = "typed by the axn 318 bench"
# No daemon accepts a locator, though `find` is declared to take one. The bench asks for the published refusal exactly.
FIND = ["find", b.CALC, '{"role":"AXButton","identifier":"Seven"}']


def cli(*argv, link=LINK, timeout=90):
    """(exit code, output) of the installed CLI, through a link unless told otherwise."""
    return b.sh(link, *argv, timeout=timeout)


def answer(out):
    try:
        return json.loads(out)
    except ValueError:
        return {}


def running(name):
    return b.sh("/usr/bin/pgrep", "-x", name)[0] == 0


def signature(path):
    """What codesign says about one executable."""
    text = b.sh("/usr/bin/codesign", "-d", "--verbose=4", path)[1]
    field = lambda pattern: (re.search(pattern, text, re.M) or [None, None])[1]
    entitlements = b.sh("/usr/bin/codesign", "-d", "--entitlements", "-", "--xml", path)[1]
    return {"identifier": field(r"^Identifier=(.*)$"), "authority": field(r"^Authority=(.*)$"),
            "flags": field(r"^CodeDirectory .*flags=(\S+)"), "team": field(r"^TeamIdentifier=(.*)$"),
            "cdhash": field(r"^CDHash=(.*)$"), "entitled": "<key>" in entitlements}


def preconditions(files):
    d, m = b.job(b.DAEMON), b.job(b.MENU)
    program = pathlib.Path(d.get("program") or "/nowhere")
    published = program.parents[2] if len(program.parents) > 2 else program
    zips, harness = list(files.glob("Axon-*-macos-aarch64.zip")), files / "update-bench"
    facts = {"app": published, "terminalWasOpen": running("Terminal")}
    checks = {
        "publishedMain": program.exists() and b.sha(program) == b.PUBLISHED_MAIN,
        "jobsRunning": d.get("state") == m.get("state") == "running",
        "noLeftoverJobs": not any(b.job(label) for label in (b.UPDATER, b.PROBE, b.EYES)),
        "noLiveLane": b.sh("/usr/bin/pgrep", "-f", "Runner.Worker")[0] == 1,
        "appsClosed": not any(running(name) for name in ("Calculator", "TextEdit")),
        "freshFolder": not (BENCH / "backup").exists(),
        "oneArchive": len(zips) == 1,
    }
    verify = layout = signed = ""
    if len(zips) == 1:
        archive = facts["zip"] = zips[0]
        checks["archiveChecksum"] = b.sha(archive) == pathlib.Path(f"{archive}.sha256").read_text().split()[0]
        candidate = facts["candidate"] = BENCH / "candidate/Axon.app"
        shutil.rmtree(candidate.parent, ignore_errors=True)
        b.sh("/usr/bin/ditto", "-x", "-k", archive, candidate.parent)
        facts["version"], facts["main"] = b.version_of(candidate), b.sha(b.main_of(candidate))
        checks["differentBuild"] = facts["main"] != b.PUBLISHED_MAIN
        code, layout = b.sh(REPO / "scripts/check-app-layout", candidate, facts["version"], "--team", TEAM)
        checks["releaseLayout"] = code == 0
        code, verify = b.sh(harness, "verify", archive, facts["version"])
        checks["publishedInstallerAcceptsArchive"] = code == 0
        # The harness is v0.4.1's code, not this branch's: it prints the version compiled into the AxonClient it
        # links, and that tag's installer still knows the editor, which this branch's does not.
        strings = b.sh("/usr/bin/strings", "-a", harness)[1]
        checks["harnessIsThePublishedInstaller"] = "linked AxonClient 0.4.1" in verify and "Axon Editor.app" in strings
        signed = {"update-bench": signature(harness), "published CLI": signature(b.cli_of(published)),
                  "candidate CLI": signature(b.cli_of(candidate)), "candidate helper": signature(candidate / HELPER)}
        checks["harnessSignedByTeam"] = signed["update-bench"]["team"] == TEAM
        checks["sameCLIIdentifier"] = signed["published CLI"]["identifier"] == signed["candidate CLI"]["identifier"]
        for name in ("candidate CLI", "candidate helper"):
            s = signed[name]
            checks[f"{name} signed, hardened, not entitled"] = (
                (s["authority"] or "").startswith("Developer ID Application") and s["team"] == TEAM
                and "runtime" in (s["flags"] or "") and not s["entitled"])
    ok = b.verdict("0-preconditions", all(checks.values()), checks=checks, facts={k: str(v) for k, v in facts.items()},
                   harness={"sha256": b.sha(harness), "output": verify.splitlines()}, signatures=signed,
                   layout=layout.splitlines(), dialogs=b.alerts())
    return facts if ok else None


def same_status(facts):
    """Both CLIs describe the running published daemon. Nothing is changed by asking."""
    old, new = b.cli_of(facts["app"]), b.cli_of(facts["candidate"])
    for argv in (("status", "--json"), ("status",), ("doctor",)):
        one, other = b.sh(old, *argv), b.sh(new, *argv)
        same = one[0] == other[0] and (answer(one[1]) == answer(other[1]) != {} if "--json" in argv else one[1] == other[1])
        b.verdict("2-same-" + "-".join(argv).replace("---", "-"), same, exit=[one[0], other[0]],
                  published=one[1].splitlines(), candidate=other[1].splitlines())
    one, other = b.sh(old, *FIND), b.sh(new, *FIND)
    facts["findRefusal"] = answer(one[1])
    b.verdict("2-same-find-refusal", one[0] == other[0] == 0 and answer(one[1]) == answer(other[1])
              and answer(one[1]).get("error", {}).get("code") == -32602, published=one, candidate=other)


def updater_seen():
    """The finisher job while it runs: launchd's own record of what it started and its pid."""
    job = b.job(b.UPDATER)
    if not job.get("pid"):
        return None
    listing = b.sh("/bin/ps", "-o", "pid=,ppid=,command=", "-p", job["pid"])[1]
    return {"launchdPid": job["pid"], "launchdProgram": job.get("program"), "process": listing}


def update(files, facts, app):
    before = {label: b.job(label).get("pid") for label in (b.DAEMON, b.MENU)}
    log = b.HOME / "Library/Logs/Axon/updater.out.log"
    logged = log.stat().st_size if log.exists() else 0
    code, out = b.sh(files / "update-bench", "install", facts["zip"], facts["version"], facts["app"], b.SOCK)
    if not b.verdict("3-installer-accepted", code == 0, output=out.splitlines()):
        return False
    # The harness has returned, so whatever runs `daemon install` from here on is launchd's.
    sightings, end = [], time.time() + 60
    plist = b.AGENTS / f"{b.UPDATER}.plist"
    while time.time() < end:
        seen = updater_seen()
        if seen and seen not in sightings:
            sightings.append(seen)
        if not seen and not plist.exists() and b.job(b.MENU).get("pid") not in (None, before[b.MENU]) and b.answering():
            break
        time.sleep(0.02)
    finished = b.job(b.UPDATER)
    with log.open("rb") as stream:
        stream.seek(logged)
        printed = stream.read().decode(errors="replace").splitlines()
    helped = [s for s in sightings if HELPER in s["process"]]
    # The helper removes the job's plist only when launchd's pid for the job is its own. So an absent plist after a
    # clean exit, and the helper seen at the pid launchd started `bin/axon` as, both say the exec kept the pid.
    b.verdict("3-finisher-run-by-launchd", bool(helped) and all(
        s["launchdProgram"].endswith("/Contents/Resources/bin/axon") and s["process"].split()[:2] == [s["launchdPid"], "1"]
        for s in helped) and finished.get("last exit code") == "0" and not plist.exists(),
        sightings=sightings, jobAfterwards=finished, plistLeft=plist.exists(), log=printed)
    return b.serving(app, facts["main"], "3-updated")


def links(app):
    LINK.parent.mkdir(exist_ok=True)
    for link, target in ((LINK, b.cli_of(app)), (LINK_TO_LINK, LINK)):
        link.unlink(missing_ok=True)
        link.symlink_to(target)
    request = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
    for link in (LINK, LINK_TO_LINK):
        version = cli("version", link=link)
        helper = cli("daemon", link=link)
        code, out = b.sh("/bin/sh", "-c", f"printf '%s\\n' {shlex.quote(request)} | {shlex.quote(str(link))} mcp")
        server = answer(out).get("result", {}).get("serverInfo", {}).get("name")
        b.verdict("4-through-" + link.name, version[0] == 0 and helper == (2, "axon: daemon requires install, uninstall, or restart")
                  and server == "axon-mac", link=os.readlink(link), version=version, helper=helper, mcp=[code, server])


def in_terminal(commands):
    """Runs each command in a Terminal window, as a person would, and returns {name: (exit code, stdout, stderr)}."""
    out = BENCH / "terminal"
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir()
    script = BENCH / "terminal.command"
    lines = ["#!/bin/zsh", f"ps -o command= -p $PPID > {shlex.quote(str(out / 'parent'))}"]
    for name, argv in commands.items():
        base = shlex.quote(str(out / name))
        lines.append(f"{shlex.join([str(LINK), *argv])} > {base}.out 2> {base}.err; print $? > {base}.code")
    script.write_text("\n".join([*lines, f"touch {shlex.quote(str(out / 'done'))}", ""]))
    script.chmod(0o755)
    b.sh("/usr/bin/open", "-a", "Terminal", script)
    # `open` succeeds even when macOS has paused Terminal, as it does when memory runs out.
    if not b.wait_for((out / "parent").exists, 10):
        raise RuntimeError("Terminal did not start the script; is a Force Quit window open on the desktop?")
    if not b.wait_for((out / "done").exists, 180):
        raise RuntimeError("the commands in Terminal did not finish")
    return {name: (int((out / f"{name}.code").read_text()), (out / f"{name}.out").read_text(), (out / f"{name}.err").read_text())
            for name in commands}


def nodes(value):
    if isinstance(value, dict):
        yield value
        for child in value.values():
            yield from nodes(child)
    elif isinstance(value, list):
        for child in value:
            yield from nodes(child)


def forwarders(facts):
    """Every verb that asks the daemon something, from Terminal, against Calculator and TextEdit."""
    document = BENCH / "axn318.txt"
    document.write_text("before\n")
    b.open_calculator()
    b.sh("/usr/bin/open", "-g", "-a", "TextEdit", document)
    text_area = b.wait_for(lambda: next((n["name"] for n in nodes(answer(cli("look", "TextEdit", "--json", "--no-screenshot")[1]))
                                         if n.get("role") == "AXTextArea" and n.get("name")), None), 20)
    keys = b.calculator()[1]
    key = lambda identifier: json.dumps({"app": b.CALC, "name": keys[identifier]["name"]})
    pad = next(n["name"] for n in nodes(b.calculator()[0]) if n.get("name") and "Seven" in
               [c.get("identifier") for c in n.get("children") or []])
    page = json.dumps({"app": b.CALC, "name": pad})
    field = json.dumps({"app": "TextEdit", "name": text_area})
    done = in_terminal({
        "apps": ["look"], "look": ["look", b.CALC], "look-json": ["look", b.CALC, "--json"],
        "look-frames": ["look", b.CALC, "--no-screenshot", "--frames"], "page": ["look", page], "page-json": ["look", page, "--json"],
        "look-nothing": ["look", "no such app 318"], "find": FIND,
        "invoke": ["invoke", key("Seven"), "AXPress"], "click": ["click", key("Eight")],
        "stability": ["wait_for_stability", b.CALC], "type": ["type", field, *TYPED.split()],
        "value": ["wait_for_value", field, "--contains", TYPED, "--timeout-ms", "3000"],
        "keyboard": ["keyboard", "--app", b.CALC, "--key", "Escape", "--foreground"],
        "scroll": ["scroll", "--target", key("Nine"), "--dy", "10", "--foreground"],
        "scroll-refused": ["scroll", "--target", key("Nine"), "--dy", "10"], "drag": ["drag", key("One"), key("Two")],
        "permit": ["permit"], "usage": ["click"], "status": ["status", "--json"], "doctor": ["doctor"],
    })
    parsed = {name: answer(out) for name, (_, out, _) in done.items()}
    result = lambda name: parsed[name].get("result") or {}
    sent = lambda name: result(name).get("dispatchSuccess") is True
    shot = parsed["look"].get("screenshot") or {}
    checks = {
        "apps": done["apps"][1].startswith("apps: ") and "- Calculator" in done["apps"][1],
        "look": "windows" in parsed["look"].get("app", {}) and shot.get("width", 0) > 0 and "base64Data" not in shot,
        "look-json": bool((result("look-json").get("screenshot") or {}).get("base64Data")),
        "look-frames": any("frame" in n for n in nodes(parsed["look-frames"].get("app"))) and not any(
            "frame" in n for n in nodes(parsed["look"].get("app"))),
        "page": parsed["page"].get("format") == "children" and parsed["page"].get("total", 0) > 0,
        "page-json": parsed["page-json"].get("format") == "children" and "\n" not in done["page-json"][1].strip(),
        "look-nothing": not done["look-nothing"][1] and done["look-nothing"][2].startswith("axon: "),
        "find": parsed["find"] == facts["findRefusal"] and "error" in parsed["find"],
        "invoke": sent("invoke"), "click": sent("click"), "keyboard": sent("keyboard"), "scroll": sent("scroll"),
        "stability": (result("stability").get("wait") or {}).get("success") is True,
        "type": result("type").get("success") is True, "value": (result("value").get("wait") or {}).get("success") is True,
        "scroll-refused": bool(result("scroll-refused").get("refusal")) and not sent("scroll-refused"),
        "drag": "error" in parsed["drag"], "permit": result("permit").get("accessibility") == "trusted",
        "usage": done["usage"][2] == "axon: click requires a target\n",
        "status": parsed["status"].get("daemon", {}).get("ready") is True,
        "doctor": done["doctor"][1] == "accessibility: granted\nscreenRecording: granted\n",
    }
    codes = {name: code for name, (code, _, _) in done.items()}
    expected = {name: {"look-nothing": 1, "usage": 2}.get(name, 0) for name in done}
    failed = [name for name in done if not checks[name] or codes[name] != expected[name]]
    b.verdict("5-forwarders-in-terminal", not failed, parent=(BENCH / "terminal/parent").read_text().strip(), failed=failed,
              exitCodes=codes, failures={name: [part[:600] for part in done[name][1:]] for name in failed})


def close_apps(terminal_was_open):
    names = ("Calculator", "TextEdit") if terminal_was_open else ("Calculator", "TextEdit", "Terminal")
    for name in names:
        b.sh("/usr/bin/pkill", "-x", name)
    b.wait_for(lambda: not any(running(name) for name in names), 10)


def lifecycle(app):
    """The verbs that act on the jobs: restart, shutdown and start, and setup with no verb at all."""
    b.require_jobs()
    pids = lambda: [b.job(b.DAEMON).get("pid"), b.job(b.MENU).get("pid")]
    before = pids()
    out = cli("daemon", "restart")
    b.verdict("6-daemon-restart", out[0] == 0 and None not in pids() and not set(before) & set(pids()), output=out, before=before, after=pids())
    out = cli("shutdown", link=LINK_TO_LINK)
    status, doctor = answer(cli("status", "--json")[1]), cli("doctor")
    b.verdict("6-shutdown", out[0] == 0 and out[1].startswith("stopped daemon (pid ") and not b.job(b.DAEMON) and not b.job(b.MENU)
              and status["daemon"]["reason"] == "daemon-not-running" and status["registration"]["registered"]
              and doctor == (1, "Daemon: not running (daemon-not-running)"), output=out, daemon=status["daemon"],
              registration=status["registration"], doctor=doctor)
    out = cli("shutdown")
    b.verdict("6-shutdown-again", out == (0, "no daemon was running; registration left in place"), output=out)
    out = cli("start")
    b.wait_for(b.answering, 30)
    b.verdict("6-start", out[0] == 0 and str(app) in out[1] and None not in pids() and b.answering(), output=out, after=pids())
    out = cli()
    b.verdict("6-setup", out[0] == 0 and "Daemon: running" in out[1] and "Accessibility: granted" in out[1], output=out)


def privacy_log(start, end):
    """No request macOS logged may name the CLI or its helper, whoever ran them."""
    b.read_log("candidate", start, end)
    text = (BENCH / "private/tcc-log-candidate.ndjson").read_text()
    naming = [line for line in text.splitlines() if "Resources/bin/axon" in line or "axon-lifecycle" in line or str(LINK.parent) in line]
    b.verdict("7-no-privacy-request-names-the-cli", "com.bleugreen.axon" in text and not naming, lines=len(text.splitlines()),
              naming=[line[:600] for line in naming[:5]])


def grants(step, before, after):
    rows, axon, routes = before
    rows2, axon2, routes2 = after
    read = {*routes.values(), *routes2.values()} == {"read"}
    b.verdict(step, read and rows == rows2, rowsBefore=len(rows), rowsAfter=len(rows2), added=len(rows2 - rows), removed=len(rows - rows2),
              axonBefore=axon, axonAfter=axon2, routes=routes2)


def main(mode, files):
    files = pathlib.Path(files).resolve()
    BENCH.mkdir(parents=True, exist_ok=True)
    facts = preconditions(files)
    if not facts or mode != "go" or not b.can_load_jobs():
        print("nothing was changed", flush=True)
        return b.finish()
    published = facts["app"]
    app = published.parent.parent / facts["version"] / "Axon.app"
    b.sh("/usr/bin/ditto", published.parent, BENCH / "backup")
    same, diff = b.sh("/usr/bin/diff", "-r", published.parent, BENCH / "backup")
    if not b.verdict("1-backup", same == 0 and b.sha(b.main_of(BENCH / "backup/Axon.app")) == b.PUBLISHED_MAIN, diff=diff[:300]):
        print("the backup is not identical; nothing was changed", flush=True)
        return b.finish()
    before = b.tcc("tcc-before")
    try:
        same_status(facts)
        start = time.strftime("%Y-%m-%d %H:%M:%S")
        if update(files, facts, app):
            links(app)
            try:
                forwarders(facts)
            finally:
                close_apps(facts["terminalWasOpen"])
            lifecycle(app)
            b.settle_dialogs("7")
            time.sleep(3)
            privacy_log(start, time.strftime("%Y-%m-%d %H:%M:%S"))
            grants("7-grants-unchanged-by-the-candidate", before, b.tcc("tcc-candidate"))
    except Exception as e:
        b.verdict("run-error", False, error=repr(e))
    finally:
        b.restore(facts, app)
    grants("9-grants-unchanged-after-the-restore", before, b.tcc("tcc-after"))
    return b.finish()


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("check", "go"):
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], sys.argv[2]))
