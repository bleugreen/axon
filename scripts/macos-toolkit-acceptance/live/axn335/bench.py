"""axn/335 bench: does macOS end with one Axon at ~/Applications/Axon.app, however it got there, and stop asking about
screen capture at each update?

    python3 bench.py refusals <files>   any Mac: the signed command line against bad and good archives, in scratch copies
    python3 bench.py check <files>      bgsrv-mac: the same, and whether that Mac is ready; changes no install, no job
    python3 bench.py go <files>         bgsrv-mac: the whole run; always restores what was there

<files> holds three archives, Axon-<version>-macos-aarch64.zip with their .sha256: the published 0.5.0, and two builds
of the commit under test with higher versions. Run from a checkout of that commit. `go` runs over ssh as the console
user: a sandboxed executor cannot load launchd jobs. Calculator must be closed. Terminal may be open: the bench adds one
window, and quits Terminal only if it started it.

Touches: what ../axn320/bench.py touches, with ~/AxonBench/u335 in place of its folder, and Terminal. macOS's record of
screen-capture approvals is the user's consent: it is read, never written. So are the privacy database and log.
"""
import datetime, fcntl, importlib.util, json, os, pathlib, plistlib, queue, shlex, shutil, signal, subprocess, sys, threading, time, urllib.parse

REPO = pathlib.Path(__file__).resolve().parents[4]
spec = importlib.util.spec_from_file_location("axn320", REPO / "scripts/macos-toolkit-acceptance/live/axn320/bench.py")
u = importlib.util.module_from_spec(spec)
spec.loader.exec_module(u)
t, b, earlier = u.t, u.b, u.earlier
BENCH = b.BENCH = earlier.BENCH = t.BENCH = u.BENCH = pathlib.Path(os.environ.get("AXON_BENCH_DIR") or b.HOME / "AxonBench/u335")
ROOT, LINK, MARKER, FIXED = u.ROOT, u.LINK, u.MARKER, u.IN_PLACE
INSTALLER = REPO / "site/public/install.sh"
# The release whose own updater, already on people's Macs, makes the last version folder.
RELEASED = "0.5.0"
RELEASED_ZIP = "6b50e30041621046b1189d9efa39203318563dc37083eaa139ebdcfb24c6efb9"
APPROVALS = b.HOME / "Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist"
FORGOTTEN = datetime.timedelta(days=30)  # without a capture, after which macOS asks about a path again
PATIENCE, GRACE = 300, 60  # seconds for install.sh to end, and then to put back what it replaced once it is asked to stop


# ------------------------------------------------------------------------------------- macOS's record of approvals

def utc_now():
    """In whole seconds and without a zone, as plistlib reads the record's dates."""
    return datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None, microsecond=0)


def approval(app):
    """When macOS last asked about the bundle at `app`, and when it last captured. Raises if the record cannot be read."""
    entry = plistlib.loads(APPROVALS.read_bytes()).get(f"file://{urllib.parse.quote(str(app))}/") or {}
    return {"asked": entry.get("kScreenCaptureApprovalLastAlerted"), "captured": entry.get("kScreenCaptureApprovalLastUsed")}


def asked_once(step, since, before):
    """After a stage that captured from the fixed place: macOS recorded the capture, and asked only if it had to, which
    is when it had no capture from there in the last 30 days."""
    must_ask = before["captured"] is None or since - before["captured"] > FORGOTTEN
    recorded = b.wait_for(lambda: (now := approval(FIXED))["captured"] and now["captured"] >= since and now, 30)
    now = recorded or approval(FIXED)
    asked = now["asked"] != before["asked"]
    return b.verdict(f"{step}-asked-about-capture-only-if-new", recorded and asked == must_ask, expectedToAsk=must_ask, asked=asked,
                     before={k: str(v) for k, v in before.items()}, now={k: str(v) for k, v in now.items()}, since=str(since))


# ------------------------------------------------------------------------------------- the signed command line, in a scratch home

def placements(older, newer):
    """`axon update install` run from a version folder, in a home of its own. It starts nothing, so no job is involved."""
    home = BENCH / "scratch-home"
    folder, fixed = home / ".local/lib/axon" / older["version"], home / "Applications/Axon.app"
    feed = u.Feed()
    env = {**os.environ, u.FEED: feed.url, "CFFIXED_USER_HOME": str(home)}

    def fresh():
        shutil.rmtree(home, ignore_errors=True)
        b.sh("/usr/bin/ditto", older["app"], folder / "Axon.app")
        (folder / MARKER).write_text(older["version"] + "\n")
        feed.requests.clear()
        feed.offer(newer["version"], newer["zip"])

    def install():
        code, out = b.sh(b.cli_of(folder / "Axon.app"), "update", "install", "--json", env=env)
        return code, ([json.loads(line) for line in out.splitlines() if line.startswith("{")] or [{}])[-1]

    fresh()
    code, last = install()
    placed, kept = u.same(newer["app"], fixed), u.same(older["app"], folder / "Axon.app")
    mode = oct(fixed.parent.stat().st_mode & 0o777) if fixed.parent.exists() else None
    b.verdict("R-version-folder-updates-to-the-fixed-place", code == 0 and last.get("bundlePath") == str(fixed) and placed is True
              and kept is True and mode == "0o755" and not u.leftovers(fixed.parent), exit=code, said=last, placed=placed, kept=kept, folderMode=mode)

    def another_app():
        b.sh("/usr/bin/ditto", older["app"], fixed)
        u.rename_identity(fixed)

    def a_link():
        fixed.parent.mkdir()
        fixed.symlink_to(folder / "Axon.app")

    for name, occupy, expected in (("another-app", another_app, "is not Axon"), ("a-link", a_link, "is a link")):
        fresh()
        occupy()
        before = sorted((str(p), p.lstat().st_mtime_ns) for p in home.glob("Applications/**/*"))
        code, last = install()
        untouched = before == sorted((str(p), p.lstat().st_mtime_ns) for p in home.glob("Applications/**/*"))
        b.verdict(f"R-fixed-place-holds-{name}", code == 1 and expected in last.get("message", "") and untouched
                  and "/zip" not in feed.requests, exit=code, said=last, untouched=untouched, requests=list(feed.requests))
    feed.server.shutdown()


# ------------------------------------------------------------------------------------- this Mac

def finished_folders():
    return sorted(p.name for p in ROOT.iterdir() if (p / MARKER).exists() and (p / "Axon.app").exists()) if ROOT.exists() else []


def other_folders():
    """Beside the finished ones. No install may touch these."""
    return sorted({p.name for p in ROOT.iterdir()} - set(finished_folders())) if ROOT.exists() else []


def preconditions(released, older, newer):
    d, m = b.job(b.DAEMON), b.job(b.MENU)
    program = pathlib.Path(d.get("program") or "/nowhere")
    registered = program.parents[2] if len(program.parents) > 2 else program
    already = ROOT / RELEASED / "Axon.app"
    try:
        capture = approval(FIXED)
    except (OSError, ValueError) as error:
        capture = repr(error)
    checks = {
        "versionedInstall": registered.parent.parent == ROOT and (registered.parent / MARKER).exists(),
        "jobsRunning": d.get("state") == m.get("state") == "running",
        "oneOfEach": t.one_of_each(registered, t.state()),
        "noLeftoverJobs": not any(b.job(label) for label in (b.UPDATER, b.PROBE, b.EYES, u.LAUNCHCTL)),
        "noLiveLane": b.sh("/usr/bin/pgrep", "-f", "Runner.Worker")[0] == 1,
        "calculatorClosed": not earlier.running("Calculator"),
        "noDialogOpen": not any(b.alerts().values()),
        "freshFolder": not (BENCH / "backup").exists(),
        "linkIsALink": LINK.is_symlink() or not LINK.exists(),
        "testVersionsNotInstalled": not any((ROOT / build["version"]).exists() for build in (older, newer)),
        "releasedCopyIsTheRelease": not already.parent.exists() or u.same(released["app"], already) is True,
        "nothingInPlace": not os.path.lexists(FIXED),
        "noOtherFeed": u.desktop_feed() == "",
        "approvalsReadable": isinstance(capture, dict),
    }
    facts = {"app": registered, "main": b.sha(program) if program.exists() else None, "others": other_folders(),
             "terminalWasOpen": earlier.running("Terminal")}
    ok = b.verdict("0-preconditions", all(checks.values()), checks=checks, facts={k: str(v) for k, v in facts.items()}, state=t.state(),
                   finished=finished_folders(), notOurs=u.not_ours(), dialogs=b.alerts(), fixedPlaceCapture=str(capture))
    return facts if ok else None


def one_axon(step, build, facts):
    """The command on PATH leads to the fixed place, and no other Axon that `install.sh` or the updater made is left."""
    found = os.readlink(LINK) if LINK.is_symlink() else None
    says = b.sh(LINK, "version")
    stray = sorted(p.name for p in FIXED.parent.glob(".axon-*"))
    return b.verdict(f"{step}-one-axon", found == str(b.cli_of(FIXED)) and says == (0, build["version"]) and u.same(build["app"], FIXED) is True
                     and not finished_folders() and other_folders() == facts["others"] and not stray,
                     link=found, says=says, finished=finished_folders(), others=other_folders(), stray=stray)


# ------------------------------------------------------------------------------------- an MCP client

class Client:
    """A client that starts `<command> mcp` once and keeps it, as Claude and Codex do."""

    def __init__(self, command):
        self.lines, self.last = queue.Queue(), 0
        self.process = subprocess.Popen([str(command), "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.DEVNULL, text=True)
        threading.Thread(target=lambda: [self.lines.put(line) for line in self.process.stdout], daemon=True).start()
        self.server = self.ask("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                              "clientInfo": {"name": "axn335", "version": "1"}}).get("serverInfo")

    def ask(self, method, params):
        self.last += 1
        try:
            self.process.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.last, "method": method, "params": params}) + "\n")
            self.process.stdin.flush()
            while True:
                answer = json.loads(self.lines.get(timeout=30))
                if answer.get("id") == self.last:
                    return answer.get("result") or {"error": answer.get("error")}
        except (OSError, ValueError, queue.Empty) as error:
            return {"error": repr(error)}

    def looks(self):
        """Whether a call reaches the daemon and is answered, and what came back."""
        answer = self.ask("tools/call", {"name": "look", "arguments": {"app": b.MENU_ID, "screenshot": False}})
        return "structuredContent" in answer and not answer.get("isError"), json.dumps(answer)[:300]

    def close(self):
        self.process.kill()
        self.process.wait(10)


def client_answers(step, client, which):
    ok, answer = client.looks()
    return b.verdict(f"{step}-{which}-client-is-answered", bool(client.server) and ok, server=client.server, answer=answer)


# ------------------------------------------------------------------------------------- install.sh

CURL = """#!/bin/sh
# Stands in for GitHub: the latest release is whatever {latest} names, and the archives are the bench's.
out= previous= url=
for argument; do
  [ "$previous" != --output ] || out=$argument
  previous=$argument url=$argument
done
case $url in
  https://api.github.com/repos/bleugreen/axon/releases/latest) printf '{{"tag_name": "v%s"}}\\n' "$(cat {latest})" ;;
  https://github.com/bleugreen/axon/releases/download/v*/Axon-*) cp {files}/"${{url##*/}}" "$out" ;;
  *) echo "no such page: $url" >&2; exit 22 ;;
esac
"""


class Installer:
    """One run of install.sh, by a script that takes a lock first. Whatever that script starts inherits the lock, however far
    removed and whoever its parent becomes. So when the bench is given the lock, none of it is running, and nothing else
    counts as knowing that."""
    every = []

    def __init__(self, folder):
        self.folder, self.lock, self.over = folder, (folder / "lock").open("a"), False
        self.every.append(self)

    def script(self, command):
        """A Terminal that comes to this late finds the lock taken, or the run over, and does nothing."""
        lock, over, printed, code = (shlex.quote(str(self.folder / name)) for name in ("lock", "over", "printed", "code"))
        take = shlex.join([sys.executable, "-c", "import fcntl; fcntl.flock(8, fcntl.LOCK_EX | fcntl.LOCK_NB)"])
        path = self.folder / "install.command"
        path.write_text(f"#!/bin/zsh\nexec 8>> {lock}\n{take} && [ ! -e {over} ] || exit 1\n{shlex.join(command)} > {printed} 2>&1\n"
                        f"print $? > {code}.part && mv {code}.part {code}\n")
        path.chmod(0o755)
        return path

    def call_off(self):
        """From here on the script does nothing if it has not started. It takes the lock and then looks for this, so whoever
        writes this and then finds the lock free knows that it neither runs nor will."""
        (self.folder / "over").touch()

    def ended(self):
        if not self.over:
            self.call_off()
            try:
                fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return False
            self.over = True
        return True

    def ends_within(self, seconds):
        return b.wait_for(lambda: u.attempt(self.ended) is True, seconds)

    def holders(self):
        """What there is to signal. Only that: it proves nothing about what is running."""
        out = b.sh("/usr/sbin/lsof", "-t", self.folder / "lock")[1]
        return {int(line) for line in out.splitlines() if line.isdigit()} - {os.getpid()}

    def signal(self, number):
        for pid in self.holders():
            try:
                os.kill(pid, number)
            except ProcessLookupError:
                pass

    def stop(self):
        """Returns only once it has ended, however long that takes. Whatever fails on the way, the wait goes on."""
        if self.ends_within(5):
            return
        # Asked first, because install.sh then puts back what it replaced.
        u.attempt(self.signal, signal.SIGTERM)
        if self.ends_within(GRACE):
            return
        while True:
            # Held still first, so that less is started while it is being killed. What is missed is met on the next round.
            for number in (signal.SIGSTOP, signal.SIGSTOP, signal.SIGKILL):
                u.attempt(self.signal, number)
            if self.ends_within(10):
                return
            u.attempt(b.say, "INSTALLER-STILL-RUNNING", folder=str(self.folder), processes=repr(u.attempt(self.holders)),
                      waiting="nothing is restored until it ends")


def install_sh(files, latest, version=None, terminal=False):
    """This checkout's install.sh, as a person runs it with `latest` published, over ssh or in Terminal. Returns its exit
    code, or None if it had to be stopped, and what it printed. However this is left, the installer is not running."""
    stub, published = BENCH / "stub/curl", BENCH / "latest"
    stub.parent.mkdir(exist_ok=True)
    stub.write_text(CURL.format(latest=shlex.quote(str(published)), files=shlex.quote(str(files))))
    stub.chmod(0o755)
    published.write_text(latest)
    # No Homebrew on this PATH: a stale cask receipt would make the installer stop before it starts.
    env = {"HOME": str(b.HOME), "PATH": f"{stub.parent}:/usr/bin:/bin:/usr/sbin:/sbin", "TMPDIR": os.environ.get("TMPDIR", "/tmp"),
           **({"AXON_VERSION": version} if version else {})}
    out = BENCH / f"install-{time.time_ns()}"
    out.mkdir()
    installer, shell = Installer(out), None
    try:
        script = installer.script(["/usr/bin/env", "-i", *(f"{k}={v}" for k, v in env.items()), "/bin/sh", str(INSTALLER)])
        if terminal:
            b.sh("/usr/bin/open", "-a", "Terminal", script)
        else:
            shell = subprocess.Popen(["/bin/zsh", str(script)], stdin=subprocess.DEVNULL, start_new_session=True)
        ended = b.wait_for((out / "code").exists, PATIENCE)
    finally:
        installer.stop()
        if shell:
            shell.wait()
    said = (out / "printed").read_text() if (out / "printed").exists() else "the script did not start"
    return int((out / "code").read_text()) if ended else None, said.strip()


def installed(step, result, build, facts, rows, since, before):
    """What has to be true once install.sh has put `build` in place."""
    code, said = result
    b.wait_for(lambda: b.job(b.MENU).get("pid") and b.answering(), 30)
    ok = b.verdict(f"{step}-installer", code == 0 and "installed successfully" in said and f"claude mcp add axon -- '{LINK}' mcp" in said,
                   exit=code, printed=said.splitlines()[-25:])
    t.settled(FIXED, build["main"], step, rows, f"tcc-{step}")
    asked_once(step, since, before)
    return one_axon(step, build, facts) and ok


# ------------------------------------------------------------------------------------- the run

def updated(step, feed, build, facts, rows, app=FIXED, finisher=None):
    """The menu of the copy at `app` installs `build`, and Axon ends at the fixed place."""
    log = u.LOGS / "updater.out.log"
    logged, since, before = u.length(log), utc_now(), approval(FIXED)
    done = u.menu_updates(step, feed, app, FIXED, build, rows, finisher)
    asked_once(step, since, before)
    return one_axon(step, build, facts) and done, u.printed_since(log, logged)


def out_of_the_version_folder(feed, released, older, facts, rows, clients):
    """0.5.0 as its users have it. Its updater makes one more version folder, and the new release moves out of it."""
    folder, made = ROOT / RELEASED, ROOT / older["version"] / "Axon.app"
    app = folder / "Axon.app"
    if not folder.exists():
        b.sh("/usr/bin/ditto", released["app"], app)
        (folder / MARKER).write_text(RELEASED + "\n")
    LINK.parent.mkdir(parents=True, exist_ok=True)
    LINK.unlink(missing_ok=True)
    LINK.symlink_to(b.cli_of(app))
    if not u.register("3-released", app, released, rows):
        return False
    clients.append(Client(LINK))
    client_answers("3", clients[-1], "new")
    done, printed = updated("4", feed, older, facts, rows, app, made)
    b.verdict("4-says-where-it-went", any(line == f"moved Axon {older['version']} from {made} to {FIXED}, where every later version goes too"
                                          for line in printed), log=printed)
    client_answers("4", clients[-1], "still-open")
    clients.append(Client(LINK))
    client_answers("4", clients[-1], "new")
    return done


def back_to_the_release(files, released, older, newer, facts, rows):
    """Not by accident, and then on request. Terminal asks, because App Management is about who changes an app."""
    was, before = [b.job(label).get("pid") for label in t.JOBS], approval(FIXED)
    code, said = install_sh(files, older["version"])
    untouched = u.same(newer["app"], FIXED)
    b.verdict("6-older-release-needs-naming", code == 1 and f"set AXON_VERSION={older['version']}" in said and untouched is True
              and was == [b.job(label).get("pid") for label in t.JOBS], exit=code, printed=said.splitlines(), untouched=untouched)
    since = utc_now()
    result = install_sh(files, newer["version"], RELEASED, terminal=True)
    b.verdict("6-says-it-goes-back", f"Going back from Axon {newer['version']} to {RELEASED}" in result[1], printed=result[1].splitlines()[:5])
    return installed("6", result, released, facts, rows, since, before)


def onto_nothing(files, newer, facts, rows, made_folder):
    code, out = b.sh(b.cli_of(FIXED), "daemon", "uninstall")
    b.wait_for(lambda: not any(b.job(label) for label in t.JOBS) and not b.answering(), 20)
    gone = u.remove_in_place()
    LINK.unlink()
    if made_folder and gone:
        FIXED.parent.rmdir()
    now = t.state()
    if not b.verdict("8-nothing-installed", code == 0 and gone and not any(now.values()) and not finished_folders(), output=out.splitlines(), **now):
        return
    since, before = utc_now(), approval(FIXED)
    installed("8", install_sh(files, newer["version"]), newer, facts, rows, since, before)


def run(files, feed, released, older, newer, facts, rows, made_folder, clients):
    if not u.serve_updates(feed) or not out_of_the_version_folder(feed, released, older, facts, rows, clients):
        return
    if not updated("5", feed, newer, facts, rows)[0]:
        return
    client_answers("5", clients[-1], "still-open")
    if not back_to_the_release(files, released, older, newer, facts, rows):
        return
    # What a person who went back has: the released updater, at the fixed place.
    if updated("7", feed, older, facts, rows)[0]:
        onto_nothing(files, newer, facts, rows, made_folder)


def quit_terminal(facts):
    if not facts["terminalWasOpen"]:
        b.sh("/usr/bin/pkill", "-x", "Terminal")


def no_installer_left(link):
    """The restore depends on this. It fails only if someone interrupts the wait, and then nothing is restored."""
    try:
        for installer in Installer.every:
            installer.stop()
    except BaseException:
        for installer in Installer.every:
            u.attempt(installer.call_off)
        overs, locks = (shlex.join(str(installer.folder / name) for installer in Installer.every) for name in ("over", "lock"))
        print("NOTHING WAS RESTORED: an install.sh may still be running, or be about to start in Terminal. First run these, in this\n"
              "order. The first keeps one that has not started from doing anything. End what the second lists, until it lists nothing.\n"
              f"     touch {overs}\n     lsof {locks}\n{t.by_hand(link)}", flush=True)
        raise


def go(files, facts, released, older, newer):
    if not b.can_load_jobs():
        return
    made_folder, others = not FIXED.parent.exists(), u.not_ours()
    saved, link = t.save()
    if not saved:
        print("the backup is not identical; nothing was changed", flush=True)
        return
    rows, feed, clients = b.tcc("tcc-before"), u.Feed(), []
    if not u.still_free():
        return
    try:
        start = time.strftime("%Y-%m-%d %H:%M:%S")
        if u.can_remove(older, newer):
            run(files, feed, released, older, newer, facts, rows, made_folder, clients)
        time.sleep(3)
        asked = u.app_management(start, time.strftime("%Y-%m-%d %H:%M:%S"))
        # Who replaced the app is in here: the updater, this script's shell, and Terminal.
        b.say("8-app-management-requests", requests=[text[:600] for text in asked[:20]])
    except Exception as error:
        b.verdict("run-error", False, error=repr(error))
    finally:
        no_installer_left(link)
        for client in clients:
            u.attempt(client.close)
        u.attempt(quit_terminal, facts)
        u.restore(facts, link, made_folder, others["besideInPlace"])
        b.verdict("9-other-copies-and-apps-untouched", u.not_ours() == others, before=others, after=u.not_ours())
    t.settled(facts["app"], facts["main"], "9", rows, "tcc-after")


def main(mode, files):
    files = pathlib.Path(files).resolve()
    BENCH.mkdir(parents=True, exist_ok=True)
    found = u.builds(files, 3)
    if found and b.verdict("0-starts-from-the-published-release", found[0]["version"] == RELEASED and found[0]["zipSha256"] == RELEASED_ZIP,
                           version=found[0]["version"], zipSha256=found[0]["zipSha256"]):
        facts = None if mode == "refusals" else preconditions(*found)
        if mode == "refusals" or facts:
            u.refusals(*found[1:])
            placements(*found[1:])
        if mode == "go" and facts and all(ok for _, ok in b.results):
            go(files, facts, *found)
    return b.finish()


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("refusals", "check", "go"):
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], sys.argv[2]))
