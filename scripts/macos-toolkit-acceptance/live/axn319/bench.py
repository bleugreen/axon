"""axn/319 bench on bgsrv-mac: when the Rust command line installs Axon, does an updating 0.4.1 user keep a
working daemon and every permission, and is there a way back?

    python3 bench.py check <files>   reads and unpacks only; changes no install and no job
    python3 bench.py go <files>      the whole run; always restores what was there

<files> holds update-bench (0.4.1's installer and update finisher, as axn/302 and axn/318 used it) and
Axon-<version>-macos-aarch64.zip with its .sha256, of a version higher than 0.4.1. Run from a checkout of the
commit under test, over ssh as the console user: a sandboxed executor cannot load launchd jobs. Calculator must
be closed. Needs the network, because the rollback runs the published installer.

Touches: ~/.local/lib/axon, ~/.local/bin/axon, the dev.axon.daemon / .menu / .updater jobs and plists, a
temporary dev.axon.bench302.probe job, Calculator, and ~/AxonBench/u319. Everything in the first group is saved
before it is changed and compared after it is put back. The privacy database and log are read, never written;
their rows stay in ~/AxonBench/u319/private.
"""
import importlib.util, os, pathlib, re, shlex, shutil, sys, time

REPO = pathlib.Path(__file__).resolve().parents[4]
spec = importlib.util.spec_from_file_location("axn318", REPO / "scripts/macos-toolkit-acceptance/live/axn318/bench.py")
earlier = importlib.util.module_from_spec(spec)
spec.loader.exec_module(earlier)
b = earlier.b
b.BENCH = earlier.BENCH = BENCH = b.HOME / "AxonBench/u319"
ROOT, LINK = b.HOME / ".local/lib/axon", b.HOME / ".local/bin/axon"
MARKER = ".axon-install-complete"
OLDEST = ROOT / "0.0.1"  # a finished install the bench adds, so that there is one for the update to prune
JOBS = (b.DAEMON, b.MENU)
GONE_WITHIN = 60  # seconds after which a restore stops asking launchd to end them; a question already asked can take longer


def plist_of(label):
    return b.AGENTS / f"{label}.plist"


def plists():
    return {label: plist_of(label).read_text() if plist_of(label).exists() else None for label in JOBS}


def state():
    """Everything of Axon's that launchd, the disk and the process table hold, to show there is one of each."""
    listed = b.sh("/bin/launchctl", "print", b.DOMAIN)[1]
    running = b.sh("/bin/ps", "-axo", "command=")[1].splitlines()
    return {
        # The service table's rows only: further down launchd also names every label ever enabled or disabled.
        "loaded": sorted(set(re.findall(r"^\s+\d+\s+\S+\s+(dev\.axon\.\S+)\s*$", listed, re.M)) - {b.UPDATER}),
        "plists": sorted(path.name for path in b.AGENTS.glob("dev.axon.*")),
        "daemons": [line for line in running if line.endswith("Axon.app/Contents/MacOS/Axon")],
        "menus": [line for line in running if line.endswith("/Contents/MacOS/AxonMenu")],
    }


def one_of_each(app, now):
    return (now["loaded"] == sorted(JOBS) and now["plists"] == sorted(f"{label}.plist" for label in JOBS)
            and now["daemons"] == [str(b.main_of(app))] and len(now["menus"]) == 1 and now["menus"][0].startswith(f"{app}/"))


wait_for_a_person = b.settle_dialogs
# macOS raises this once for each path that captures the screen, so once for each versioned install, whoever
# installed it. The grant is already held and capture works while it is open.
REMINDER = ("\u201cAxon\u201d is requesting to bypass the system private window picker and directly access your "
            "screen and audio.")


def is_reminder(app, window):
    return app == "UserNotificationCenter" and isinstance(window, list) and window[:1] == [REMINDER]


def no_dialog(step):
    """Any dialog but the reminder is a failure, whether or not someone then answers it. Called at the end of every
    serving()."""
    dialogs = b.alerts()
    reminders = [w for app, windows in dialogs.items() for w in windows if is_reminder(app, w)]
    if reminders:
        b.say(f"{step}-screen-capture-reminder", verdict="informational", open=len(reminders))
    if not b.verdict(f"{step}-no-dialog", sum(map(len, dialogs.values())) == len(reminders), dialogs=dialogs):
        wait_for_a_person(step)


b.settle_dialogs = no_dialog


def settled(app, expected_main, step, before, name):
    """Serving with its grants, no dialog, one of everything, and the same privacy rows as at the start."""
    b.serving(app, expected_main, f"{step}-serving")
    now = state()
    b.verdict(f"{step}-one-of-each", one_of_each(app, now), **now)
    earlier.grants(f"{step}-grants-unchanged", before, b.tcc(name))


def preconditions(files):
    d, m = b.job(b.DAEMON), b.job(b.MENU)
    program = pathlib.Path(d.get("program") or "/nowhere")
    published = program.parents[2] if len(program.parents) > 2 else program
    zips, harness = list(files.glob("Axon-*-macos-aarch64.zip")), files / "update-bench"
    facts = {"app": published}
    checks = {
        "publishedMain": program.exists() and b.sha(program) == b.PUBLISHED_MAIN,
        "versionedInstall": published == ROOT / "0.4.1/Axon.app" and (ROOT / "0.4.1" / MARKER).exists(),
        "jobsRunning": d.get("state") == m.get("state") == "running",
        "oneOfEach": one_of_each(published, state()),
        "noLeftoverJobs": not any(b.job(label) for label in (b.UPDATER, b.PROBE, b.EYES)),
        "noLiveLane": b.sh("/usr/bin/pgrep", "-f", "Runner.Worker")[0] == 1,
        "calculatorClosed": not earlier.running("Calculator"),
        "noDialogOpen": not any(b.alerts().values()),
        "freshFolder": not (BENCH / "backup").exists() and not OLDEST.exists(),
        "linkIsALink": LINK.is_symlink() or not LINK.exists(),
        "oneArchive": len(zips) == 1,
    }
    verify = layout = ""
    signed = {}
    if len(zips) == 1:
        archive = facts["zip"] = zips[0]
        checks["archiveChecksum"] = b.sha(archive) == pathlib.Path(f"{archive}.sha256").read_text().split()[0]
        candidate = facts["candidate"] = BENCH / "candidate/Axon.app"
        shutil.rmtree(candidate.parent, ignore_errors=True)
        b.sh("/usr/bin/ditto", "-x", "-k", archive, candidate.parent)
        facts["version"], facts["main"] = b.version_of(candidate), b.sha(b.main_of(candidate))
        checks["higherVersion"] = [int(n) for n in facts["version"].split(".")] > [0, 4, 1]
        checks["notInstalledYet"] = not (ROOT / facts["version"]).exists()
        code, layout = b.sh(REPO / "scripts/check-app-layout", candidate, facts["version"], "--team", earlier.TEAM)
        checks["releaseLayout"] = code == 0
        code, verify = b.sh(harness, "verify", archive, facts["version"])
        checks["publishedInstallerAcceptsArchive"] = code == 0
        # The harness is v0.4.1's code: that tag's installer still knows the editor, which this branch's does not.
        checks["harnessIsThePublishedInstaller"] = (
            "linked AxonClient 0.4.1" in verify and "Axon Editor.app" in b.sh("/usr/bin/strings", "-a", harness)[1])
        signed = {"update-bench": earlier.signature(harness), "candidate CLI": earlier.signature(b.cli_of(candidate))}
        s = signed["candidate CLI"]
        checks["harnessSignedByTeam"] = signed["update-bench"]["team"] == earlier.TEAM
        checks["cliSignedHardenedNotEntitled"] = (s["identifier"] == "axon" and s["team"] == earlier.TEAM
                                                  and "runtime" in (s["flags"] or "") and not s["entitled"])
    ok = b.verdict("0-preconditions", all(checks.values()), checks=checks, facts={k: str(v) for k, v in facts.items()},
                   installs=sorted(p.name for p in ROOT.iterdir()) if ROOT.exists() else [], signatures=signed,
                   harness=verify.splitlines(), layout=layout.splitlines(), state=state())
    return facts if ok else None


# ------------------------------------------------------------------------------------- saving and putting back

def save():
    """All of it, because installing a third version deletes the oldest: the 0.4.1 folder alone is not enough."""
    backup = BENCH / "backup"
    b.sh("/usr/bin/ditto", ROOT, backup / "root")
    for label in JOBS:
        shutil.copy2(plist_of(label), backup)
    link = os.readlink(LINK) if LINK.is_symlink() else None
    same, diff = b.sh("/usr/bin/diff", "-r", ROOT, backup / "root")
    ok = same == 0 and all((backup / plist_of(label).name).read_bytes() == plist_of(label).read_bytes() for label in JOBS)
    return b.verdict("0-backup", ok, diff=diff[:300], link=link, installs=sorted(p.name for p in ROOT.iterdir())), link


def none_loaded(labels):
    """Those of `labels` launchd has not said it does not have. 113 is that answer; a question that failed is no answer."""
    return [label for label in labels if b.sh("/bin/launchctl", "print", f"{b.DOMAIN}/{label}")[0] != 113]


# The daemons, menus and commands that can change an install. An `axon mcp` cannot.
PROCESSES = r"/Axon\.app/Contents/(MacOS/Axon$|Resources/bin/axon (daemon|update))|/MacOS/AxonMenu$"


def axon_processes():
    """Those that run, or why they could not be listed."""
    code, out = b.sh("/usr/bin/pgrep", "-fl", PROCESSES)
    return [] if code == 1 and not out else out.splitlines() or [f"pgrep ended with {code}"]


def by_hand(link):
    """The restore as commands, for a person, when the bench could not be sure that it was safe."""
    backup, aside, place = BENCH / "backup", BENCH / f"removed/by-hand-{int(time.time())}", b.HOME / "Applications/Axon.app"
    q = lambda path: shlex.quote(str(path))
    plists = [(backup / plist_of(label).name, plist_of(label)) for label in JOBS]
    builds = sorted([*BENCH.glob("candidate/Axon.app"), *BENCH.glob("candidates/*/Axon.app")])
    return "\n".join([
        "To restore by hand:",
        "1. Repeat both of these until, one right after the other, the first says three times that it could not find the service",
        "   and the second prints nothing. Until then change nothing else, because Axon can still be changing the install.",
        f"     for job in {b.MENU} {b.UPDATER} {b.DAEMON}; do launchctl bootout {b.DOMAIN}/$job; launchctl print {b.DOMAIN}/$job; done",
        f"     pgrep -fl {shlex.quote(PROCESSES)}",
        "   A process that stays has to be ended with `kill` and the number in front of it.",
        "2. Set the test's folders aside. Copying the backup over them would leave them there.",
        f"     mkdir -p {q(aside)}",
        f"     mv {q(ROOT)} {q(aside)}/",
        f"3. If there is a {place}, compare it with the bench's builds. Move it only if one of these prints nothing;",
        "   otherwise it is someone else's and stays.",
        *(f"     diff -rq {q(build)} {q(place)}" for build in builds),
        f"     mv {q(place)} {q(aside)}/",
        "4. Put the backup in place.",
        f"     ditto {q(backup / 'root')} {q(ROOT)}",
        *(f"     cp -p {q(saved)} {q(plist)}" for saved, plist in plists),
        f"     ln -sfn {q(link)} {q(LINK)}" if link else f"     rm -f {q(LINK)}",
        "5. Start it.",
        *(f"     launchctl bootstrap {b.DOMAIN} {q(plist)}" for _, plist in plists)])


def stop_axon(link):
    """Returns only when nothing of Axon's that launchd runs is left to change what is about to be put back. Otherwise it
    ends the bench, with the backup untouched."""
    b.require_jobs()
    labels, end, clear = (b.PROBE, b.MENU, b.UPDATER, b.DAEMON), time.time() + GONE_WITHIN, 0
    while time.time() < end:
        loaded, running = none_loaded(labels), axon_processes()
        # Twice in a row, because the menu loads the updater, and the updater loads the menu and the daemon.
        clear = 0 if loaded or running else clear + 1
        if clear == 2:
            return
        for label in loaded:
            b.bootout(label)
        time.sleep(0.5)
    b.verdict("9-axon-stopped", False, stillLoaded=loaded, stillRunning=running)
    b.finish()
    sys.exit(f"NOTHING WAS RESTORED, because Axon could not be shown to have stopped (loaded: {loaded}, running: {running}).\n{by_hand(link)}")


def restore(facts, link):
    """The folder, the link and both plists as they were, loaded by launchd and not by either installer."""
    stop_axon(link)
    b.quit_calculator()
    backup, removed = BENCH / "backup", BENCH / "removed"
    removed.mkdir(exist_ok=True)
    if ROOT.exists():
        shutil.move(str(ROOT), str(removed / f"root-{int(time.time())}"))
    if plist_of(b.UPDATER).exists():
        shutil.move(str(plist_of(b.UPDATER)), str(removed / plist_of(b.UPDATER).name))
    copied = b.sh("/usr/bin/ditto", backup / "root", ROOT)
    if LINK.is_symlink():
        LINK.unlink()
    if link is not None:
        LINK.symlink_to(link)
    loaded = {}
    for label in JOBS:
        shutil.copy2(backup / plist_of(label).name, plist_of(label))
        loaded[label] = b.sh("/bin/launchctl", "bootstrap", b.DOMAIN, plist_of(label))
        if label == b.DAEMON:
            b.wait_for(b.answering, 30)
    if any(code for code, _ in loaded.values()) or not b.wait_for(lambda: b.job(b.MENU).get("pid") and b.answering(), 30):
        b.say("9-restore-fallback", install=b.sh(b.cli_of(facts["app"]), "daemon", "install"))
    b.rest(5)
    same, diff = b.sh("/usr/bin/diff", "-r", backup / "root", ROOT)
    b.verdict("9-identical-to-backup", same == 0 and (os.readlink(LINK) if LINK.is_symlink() else None) == link and all(
        (backup / plist_of(label).name).read_bytes() == plist_of(label).read_bytes() for label in JOBS),
        copied=copied, loaded=loaded, diff=diff[:300], link=link)


# ------------------------------------------------------------------------------------- the three steps

def update(files, facts, app, original, link):
    """0.4.1's installer places the build and arms its finisher. Whatever runs `daemon install` after that is launchd's."""
    (OLDEST / "Axon.app").mkdir(parents=True)
    (OLDEST / MARKER).write_text("0.0.1\n")
    before = {label: b.job(label).get("pid") for label in JOBS}
    log = b.HOME / "Library/Logs/Axon/updater.out.log"
    logged = log.stat().st_size if log.exists() else 0
    code, out = b.sh(files / "update-bench", "install", facts["zip"], facts["version"], facts["app"], b.SOCK)
    if not b.verdict("1-installer-accepted", code == 0, output=out.splitlines()):
        return False
    # The menu this install starts clears the finished job, so launchd's record of how it ended has to be caught
    # while it is there. A run that misses it proves nothing about the exit, and fails.
    sightings, finished, end, plist = [], None, time.time() + 60, plist_of(b.UPDATER)
    while time.time() < end:
        job = b.job(b.UPDATER)
        if job.get("last exit code", "").split(":")[0].isdigit() and not job.get("pid"):
            finished = job
        seen = earlier.updater_seen() if job.get("pid") else None
        if seen and seen not in sightings:
            sightings.append(seen)
        if not job.get("pid") and (finished or not job) and not plist.exists() and b.job(b.MENU).get("pid") not in (
                None, before[b.MENU]) and b.answering():
            break
        time.sleep(0.005)
    with log.open("rb") as stream:
        stream.seek(logged)
        printed = stream.read().decode(errors="replace").splitlines()
    cli = str(b.cli_of(app))
    ran = [s for s in sightings if s["process"].split(None, 2)[2:] == [f"{cli} daemon install"]]
    b.verdict("1-launchd-ran-the-rust-install", bool(ran) and all(
        s["launchdProgram"] == cli and s["process"].split()[:2] == [s["launchdPid"], "1"] for s in ran)
        and finished is not None and finished.get("last exit code") == "0" and finished.get("runs") == "1" and not plist.exists() and any(l.startswith("daemon ready (pid ") for l in printed),
        sightings=sightings, jobAsItEnded=finished, plistLeft=plist.exists(), log=printed)
    now = plists()
    old, new = str(facts["app"]), str(app)
    b.verdict("1-only-the-path-changed", all(now[label] == original[label].replace(old, new) != original[label] for label in JOBS), plists=now)
    kept = sorted(p.name for p in ROOT.iterdir() if (p / MARKER).exists())
    b.verdict("1-pruned-to-two", kept == sorted(["0.4.1", facts["version"]]) and b.sha(b.main_of(facts["app"])) == b.PUBLISHED_MAIN, kept=kept)
    # The installer moves the link only when it already led into this folder.
    follows = cli if link and link.startswith(f"{ROOT}/") else link
    found = os.readlink(LINK) if LINK.is_symlink() else None
    b.verdict("1-link-follows", found == follows, link=found, was=link)
    return b.job(b.DAEMON).get("program") == str(b.main_of(app))


def menu_says_where_the_login_item_points(version):
    """The menu asks the CLI. Silence proves nothing, so it is also shown a plist that points elsewhere."""
    items, seen = b.read_menu()
    text = " | ".join(items)
    b.verdict("1-menu-has-no-warning", f"Daemon {version}: ready" in text and "Login item" not in text, items=items, **seen)
    path = plist_of(b.DAEMON)
    real = path.read_bytes()
    try:
        path.write_bytes(re.sub(rb"<string>[^<]*/Contents/MacOS/Axon</string>", b"<string>/nowhere/Axon.app/Contents/MacOS/Axon</string>", real))
        items = b.wait_for(lambda: (i := b.read_menu()[0]) and "Login item points at /nowhere" in " | ".join(i) and i, 20)
        b.verdict("1-menu-warns-when-it-should", bool(items), items=items or b.menu_state()[0])
    finally:
        path.write_bytes(real)
    items = b.wait_for(lambda: (i := b.read_menu()[0]) and "Login item" not in " | ".join(i) and i, 20)
    b.verdict("1-menu-warning-clears", bool(items), items=items or b.menu_state()[0])


def uninstall_and_install(app):
    cli, installed = b.cli_of(app), plists()
    pids = lambda: [b.job(label).get("pid") for label in JOBS]
    out = b.sh(cli, "daemon", "uninstall")
    b.wait_for(lambda: not state()["daemons"] and not state()["menus"], 10)
    now = state()
    b.verdict("2-uninstall", out[0] == 0 and not any(now.values()) and not b.answering(), output=out, **now)
    out = b.sh(cli, "daemon", "install")
    b.wait_for(lambda: None not in pids(), 20)
    b.verdict("2-install", out[0] == 0 and plists() == installed, output=(out[0], out[1].splitlines()))
    was = pids()
    out = b.sh(cli, "daemon", "restart")
    b.wait_for(lambda: None not in pids(), 20)
    b.verdict("2-restart", out[0] == 0 and None not in pids() and not set(was) & set(pids()), output=out, before=was, after=pids())
    out = b.sh(cli, "shutdown")
    b.verdict("2-shutdown", out[0] == 0 and not any(b.job(label) for label in JOBS) and plists() == installed, output=out)
    # `start` loads the jobs and returns, as 0.4.1's did; only install, restart and bare `axon` wait for an answer.
    out = b.sh(cli, "start")
    at_once = bool(b.answering())
    up = bool(b.wait_for(lambda: None not in pids() and b.answering(), 30))
    b.verdict("2-start", out[0] == 0 and str(app) in out[1] and up, output=out, answeringAtOnce=at_once, answering=up, after=pids())
    was = pids()
    out = b.sh(cli)
    b.verdict("2-setup", out[0] == 0 and "Daemon: running" in out[1] and "Accessibility: granted" in out[1] and was == pids(), output=out)


def roll_back(facts):
    """What a person would do: the published installer, pinned to 0.4.1, over what the Rust CLI registered."""
    published = facts["app"]
    # Out of the way, so that the installer downloads the release instead of finding it already here.
    (BENCH / "removed").mkdir(exist_ok=True)
    shutil.move(str(published.parent), str(BENCH / "removed/0.4.1"))
    script = BENCH / "install.sh"
    fetched = b.sh("/usr/bin/curl", "-fsSL", "-o", script, "https://axn.dev/install.sh")
    # No Homebrew on this PATH: a stale cask receipt on this Mac would make the installer stop before it starts.
    env = {"HOME": str(b.HOME), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "AXON_VERSION": "0.4.1", "TMPDIR": os.environ.get("TMPDIR", "/tmp")}
    code, out = b.sh("/bin/sh", script, timeout=600, env=env) if fetched[0] == 0 else fetched
    b.wait_for(lambda: b.job(b.MENU).get("pid") and b.answering(), 30)
    b.verdict("3-installer", code == 0 and "installed successfully" in out, output=out.splitlines()[-25:],
              installerSha256=b.sha(script) if script.exists() else None, sameAsThisCheckout=script.exists()
              and script.read_bytes() == (REPO / "site/public/install.sh").read_bytes())
    same, diff = b.sh("/usr/bin/diff", "-r", BENCH / "backup/root/0.4.1", published.parent)
    b.verdict("3-published-bytes", same == 0, diff=diff[:300])
    now = plists()
    b.verdict("3-plists-name-only-0.4.1", all(now[label] and facts["version"] not in now[label] and str(published) in now[label] for label in JOBS), plists=now)
    b.verdict("3-link", LINK.is_symlink() and os.readlink(LINK) == str(b.cli_of(published)), link=os.readlink(LINK) if LINK.is_symlink() else None)


def privacy_log(start, end):
    """From before the update to after the rollback, no request macOS logged may name either version's command line,
    whether launchd, the menu, the installer or this script ran it."""
    b.read_log("candidate", start, end)
    lines = (BENCH / "private/tcc-log-candidate.ndjson").read_text().splitlines()
    naming = [line for line in lines if "Resources/bin/axon" in line]
    b.verdict("4-no-privacy-request-names-the-cli", any("com.bleugreen.axon" in line for line in lines) and not naming,
              lines=len(lines), naming=[line[:600] for line in naming[:5]])


def main(mode, files):
    files = pathlib.Path(files).resolve()
    BENCH.mkdir(parents=True, exist_ok=True)
    facts = preconditions(files)
    if not facts or mode != "go" or not b.can_load_jobs():
        print("nothing was changed", flush=True)
        return b.finish()
    saved, link = save()
    if not saved:
        print("the backup is not identical; nothing was changed", flush=True)
        return b.finish()
    app, original, before = ROOT / facts["version"] / "Axon.app", plists(), b.tcc("tcc-before")
    menu_log = b.HOME / "Library/Logs/Axon/menu.err.log"
    logged = menu_log.stat().st_size if menu_log.exists() else 0
    try:
        start = time.strftime("%Y-%m-%d %H:%M:%S")
        if update(files, facts, app, original, link):
            settled(app, facts["main"], "1", before, "tcc-updated")
            menu_says_where_the_login_item_points(facts["version"])
            uninstall_and_install(app)
            settled(app, facts["main"], "2", before, "tcc-reinstalled")
            with menu_log.open("rb") as stream:
                stream.seek(logged)
                complaints = [l for l in stream.read().decode(errors="replace").splitlines() if "registration" in l]
            b.verdict("2-menu-could-always-ask", not complaints, complaints=complaints)
            roll_back(facts)
            settled(facts["app"], b.PUBLISHED_MAIN, "3", before, "tcc-rolled-back")
            time.sleep(3)
            privacy_log(start, time.strftime("%Y-%m-%d %H:%M:%S"))
    except Exception as e:
        b.verdict("run-error", False, error=repr(e))
    finally:
        restore(facts, link)
    settled(facts["app"], b.PUBLISHED_MAIN, "9", before, "tcc-after")
    return b.finish()


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("check", "go"):
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], sys.argv[2]))
