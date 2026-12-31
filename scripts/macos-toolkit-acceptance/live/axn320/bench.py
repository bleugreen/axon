"""axn/320 bench: does a signed build's own menu, through the Rust `axon update`, find a newer signed build,
verify it, put it in place and come back running it with no prompt, and does it refuse a tampered one?

    python3 bench.py refusals <files>   any Mac: signed command line against bad and good archives, in a scratch copy
    python3 bench.py check <files>      bgsrv-mac: the same, and whether that Mac is ready; changes no install, no job
    python3 bench.py go <files>         bgsrv-mac: the whole run; always restores what was there

<files> holds two archives of one source, Axon-<version>-macos-aarch64.zip with their .sha256, both versions higher
than the published 0.4.1. Run from a checkout of the commit under test. `go` runs over ssh as the console user: a
sandboxed executor cannot load launchd jobs. Calculator must be closed.

Touches: ~/.local/lib/axon, ~/.local/bin/axon, the dev.axon.daemon / .menu / .updater jobs and plists, the desktop
session's AXON_UPDATE_RELEASE_URL, IN_PLACE below, temporary dev.axon.bench302.probe and dev.axon.bench320.launchctl
jobs, Calculator, Axon's update.lock, and ~/AxonBench/u320. Installs, link and plists are saved first and compared after they are put back. The privacy
database and log are read, never written; their rows stay in ~/AxonBench/u320/private.
"""
import hashlib, http.server, importlib.util, json, os, pathlib, plistlib, re, shutil, subprocess, sys, threading, time

REPO = pathlib.Path(__file__).resolve().parents[4]
spec = importlib.util.spec_from_file_location("axn319", REPO / "scripts/macos-toolkit-acceptance/live/axn319/bench.py")
t = importlib.util.module_from_spec(spec)
spec.loader.exec_module(t)
b, earlier = t.b, t.earlier
BENCH = b.BENCH = earlier.BENCH = t.BENCH = pathlib.Path(os.environ.get("AXON_BENCH_DIR") or b.HOME / "AxonBench/u320")
ROOT, LINK, MARKER = t.ROOT, t.LINK, t.MARKER
# Where the second leg's bundle lives. Not /Applications: that Mac has an older Axon.app there, and its console user is
# no administrator. The bundle is replaced where it stands by the same code either way.
IN_PLACE = b.HOME / "Applications/Axon.app"
FEED = "AXON_UPDATE_RELEASE_URL"
NESTED_MENU = "Contents/Library/Applications/Axon Menu.app"
MENU_MAIN = f"{NESTED_MENU}/Contents/MacOS/AxonMenu"
LAUNCHCTL = "dev.axon.bench320.launchctl"  # the job that runs launchctl inside the desktop session
LOGS = b.HOME / "Library/Logs/Axon"
OURS = []  # the unpacked builds: the only bundles this bench puts at IN_PLACE, so the only ones it may take away


# ------------------------------------------------------------------------------------- the release feed

class Feed:
    """Answers like GitHub's releases/latest, for whatever is on offer."""

    def __init__(self):
        self.requests, self.pages, self.seconds = [], {}, 0
        feed = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                feed.requests.append(self.path)
                body = feed.pages.get(self.path)
                self.send_response(200 if body is not None else 404)
                self.send_header("Content-Length", str(len(body or b"")))
                self.end_headers()
                parts = 20 if self.path == "/zip" and feed.seconds else 1
                size = len(body or b"") // parts + 1
                try:
                    for n in range(parts):
                        self.wfile.write((body or b"")[n * size:(n + 1) * size])
                        time.sleep(feed.seconds / parts)
                except OSError:
                    pass

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self.server.server_port}"
        self.url = f"{self.base}/latest"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def offer(self, version, archive, digest=None, seconds=0):
        """`seconds` is how long the archive takes to arrive, so that progress can be seen."""
        body = pathlib.Path(archive).read_bytes()
        name = f"Axon-{version}-macos-aarch64.zip"
        self.seconds = seconds
        self.pages = {
            "/zip": body, "/sum": f"{digest or hashlib.sha256(body).hexdigest()}  {name}\n".encode(),
            "/latest": json.dumps({"tag_name": f"v{version}", "html_url": f"{self.base}/page", "assets": [
                {"name": name, "browser_download_url": f"{self.base}/zip", "size": len(body)},
                {"name": f"{name}.sha256", "browser_download_url": f"{self.base}/sum"}]}).encode()}


def desktop_feed():
    """Where launchd sends the jobs of the desktop session, the menu among them: an address, "" for nowhere, or None if
    its answer could not be read. Over ssh `launchctl getenv` reads user/<uid>, which those jobs do not inherit."""
    block = re.search(r"^\tenvironment = \{\n(.*?)^\t\}", b.sh("/bin/launchctl", "print", b.DOMAIN)[1], re.M | re.S)
    if not block:
        return None
    found = re.search(rf"^\t\t{FEED} => (.*)$", block[1], re.M)
    return found[1] if found else ""


def feed_job(url):
    """The plist of the job that names the feed, or clears it for "". Written once, so that clearing needs no room on disk."""
    plist = BENCH / f"{LAUNCHCTL}.{'set' if url else 'clear'}.plist"
    action = ["setenv", FEED, url] if url else ["unsetenv", FEED]
    content = plistlib.dumps({"Label": LAUNCHCTL, "ProgramArguments": ["/bin/launchctl", *action], "RunAtLoad": True})
    if not plist.exists() or plist.read_bytes() != content:
        plist.write_bytes(content)
    return plist


def set_desktop_feed(url):
    """Names the feed to the desktop session, or clears it for "". A job in that session runs launchctl, because
    launchctl changes the domain it is run from. Returns whether launchd now says so, and what happened."""
    loaded = b.sh("/bin/launchctl", "bootstrap", b.DOMAIN, feed_job(url))
    ended = b.wait_for(lambda: (job := b.job(LAUNCHCTL)).get("last exit code", "").split(":")[0].isdigit() and job, 10) if loaded[0] == 0 else None
    unloaded = b.sh("/bin/launchctl", "bootout", f"{b.DOMAIN}/{LAUNCHCTL}")
    now = desktop_feed()
    return now == url, {"feed": now, "bootstrap": loaded, "jobAsItEnded": ended, "bootout": unloaded}


# ------------------------------------------------------------------------------------- the two builds

def number(version):
    return [int(n) for n in version.split(".")]


def builds(files, count=2):
    """The archives, unpacked and checked, oldest first. None unless there are `count`, all signed, notarized release
    bundles."""
    found, checks = [], {}
    for archive in files.glob("Axon-*-macos-aarch64.zip"):
        unpacked = BENCH / "candidates" / archive.stem
        shutil.rmtree(unpacked, ignore_errors=True)
        b.sh("/usr/bin/ditto", "-x", "-k", archive, unpacked)
        app = unpacked / "Axon.app"
        version = b.version_of(app)
        found.append({"version": version, "zip": archive, "app": app, "main": b.sha(b.main_of(app)), "zipSha256": b.sha(archive)})
        checks[f"{version} checksum"] = b.sha(archive) == pathlib.Path(f"{archive}.sha256").read_text().split()[0]
        code, layout = b.sh(REPO / "scripts/check-app-layout", app, version, "--team", earlier.TEAM)
        checks[f"{version} release layout"] = code == 0 or layout
        code, assessed = b.sh("/usr/sbin/spctl", "-a", "-t", "exec", "-vv", app)
        checks[f"{version} notarized"] = (code == 0 and "Notarized Developer ID" in assessed) or assessed
        checks[f"{version} higher than 0.4.1"] = number(version) > [0, 4, 1]
    found.sort(key=lambda build: number(build["version"]))
    OURS[:] = [build["app"] for build in found]
    checks[f"{count} versions"] = len({build["version"] for build in found}) == len(found) == count
    ok = b.verdict("0-builds", all(value is True for value in checks.values()), checks=checks,
                   builds=[{k: str(v) for k, v in build.items()} for build in found])
    return found if ok else None


def quarantined(path):
    return [line for line in b.sh("/usr/bin/xattr", "-r", path)[1].splitlines() if "com.apple.quarantine" in line]


def same(one, other):
    code, out = b.sh("/usr/bin/diff", "-r", one, other)
    return code == 0 or out[:300]


def leftovers(directory):
    return sorted(path.name for path in directory.glob(".axon-update-*"))


def length(log):
    return log.stat().st_size if log.exists() else 0


def printed_since(log, offset):
    """The lines added to a log after it was `offset` bytes long."""
    if not log.exists():
        return []
    with log.open("rb") as stream:
        stream.seek(offset)
        return stream.read().decode(errors="replace").splitlines()


# ------------------------------------------------------------------------------------- refusals

def flip_a_byte(path):
    content = bytearray(path.read_bytes())
    content[len(content) // 2] ^= 1
    path.write_bytes(content)


def stand_in(path):
    path.unlink()
    path.mkdir()


def rename_identity(app):
    info = app / "Contents/Info.plist"
    info.write_bytes(plistlib.dumps({**plistlib.loads(info.read_bytes()), "CFBundleIdentifier": "com.example.axon"}))


def sign_ad_hoc(app):
    """Each piece by name, inside out. `codesign --deep` leaves Contents/Resources/bin/axon and the nested menu with the
    signature they had, and the command's own signature is where `axon update` takes the team from."""
    for piece in (b.cli_of(app), app / NESTED_MENU, app):
        code, out = b.sh("/usr/bin/codesign", "--force", "--sign", "-", piece)
        if code:
            raise RuntimeError(f"could not sign {piece} ad hoc: {out}")


TAMPERED = {
    "changed-menu": (lambda app: flip_a_byte(app / MENU_MAIN), "signature verification"),
    "changed-daemon": (lambda app: flip_a_byte(b.main_of(app)), "signature verification"),
    "signed-ad-hoc": (sign_ad_hoc, "signature verification"),
    "no-menu": (lambda app: shutil.rmtree(app / NESTED_MENU), "no matching nested Axon Menu.app"),
    "folder-for-the-cli": (lambda app: stand_in(b.cli_of(app)), "no executable Contents/Resources/bin/axon"),
    "folder-for-the-daemon": (lambda app: stand_in(b.main_of(app)), "identity and main executable"),
    "other-identity": (rename_identity, "identity and main executable"),
}


def pack(app, archive):
    archive.unlink(missing_ok=True)
    b.sh("/usr/bin/ditto", "-c", "-k", "--norsrc", "--noextattr", "--keepParent", app, archive)
    return archive


def refusals(old, new):
    """The signed command line replacing a scratch copy of itself. No install, job or link is involved."""
    feed, work = Feed(), BENCH / "refusals"
    shutil.rmtree(work, ignore_errors=True)
    app = work / "installed/Axon.app"
    # The one file the command writes outside the bundle is its lock, in the user's Library.
    env = {**os.environ, FEED: feed.url, "CFFIXED_USER_HOME": str(BENCH / "home")}

    def fresh():
        shutil.rmtree(app.parent, ignore_errors=True)
        b.sh("/usr/bin/ditto", old["app"], app)

    def install(*argv, program=app):
        code, out = b.sh(b.cli_of(program), "update", "install", *argv, env=env)
        lines = [json.loads(line) for line in out.splitlines() if line.startswith("{")]
        return code, out, (lines or [{}])[-1]

    def refused(name, expected):
        code, _, last = install("--json")
        untouched = same(old["app"], app)
        b.verdict(f"R-{name}", code == 1 and last.get("event") == "failed" and expected in last.get("message", "")
                  and untouched is True and not leftovers(app.parent), exit=code, said=last, untouched=untouched)

    fresh()
    feed.offer(new["version"], new["zip"], digest="b" * 64)
    refused("wrong-checksum", "Checksum verification failed")
    feed.offer("9.9.9", new["zip"])
    refused("wrong-version", f"reports version {new['version']}, not 9.9.9")
    for version in (old["version"], "0.4.1"):
        feed.offer(version, new["zip"])
        refused(f"not-newer-{version}", "is not newer than")
    for name, (tamper, expected) in TAMPERED.items():
        copy = work / "tampered/Axon.app"
        shutil.rmtree(copy.parent, ignore_errors=True)
        b.sh("/usr/bin/ditto", new["app"], copy)
        tamper(copy)
        # The checksum matches, so what refuses it is the check named.
        feed.offer(new["version"], pack(copy, work / "tampered.zip"))
        refused(name, expected)

    ad_hoc, reference = work / "ad-hoc/Axon.app", work / "ad-hoc-reference/Axon.app"
    b.sh("/usr/bin/ditto", old["app"], ad_hoc)
    sign_ad_hoc(ad_hoc)
    b.sh("/usr/bin/ditto", ad_hoc, reference)
    team = earlier.signature(b.cli_of(ad_hoc))["team"]
    feed.offer(new["version"], new["zip"])
    code, _, last = install("--json", program=ad_hoc)
    untouched = same(reference, ad_hoc)
    b.verdict("R-running-copy-signed-ad-hoc", team == "not set" and code == 1
              and "not signed with a Developer ID" in last.get("message", "") and untouched is True and not leftovers(ad_hoc.parent),
              commandTeam=team, exit=code, said=last, untouched=untouched)

    # Two at once: the second is refused while the first is downloading, and the first is not disturbed.
    feed.offer(new["version"], new["zip"], seconds=6)
    first = subprocess.Popen([str(b.cli_of(app)), "update", "install", "--json"], env=env, stdout=subprocess.PIPE, text=True)
    started = b.wait_for(lambda: "/zip" in feed.requests[-1:], 20)
    code, _, last = install("--json")
    untouched = same(old["app"], app)
    printed = first.communicate(timeout=120)[0].splitlines()
    placed = same(new["app"], app)
    b.verdict("R-second-install-refused", started and code == 1 and "already running" in last.get("message", "") and untouched is True
              and first.returncode == 0 and placed is True, second=last, untouchedMeanwhile=untouched, firstEnded=printed[-1:], placed=placed)

    # The control: the same command accepts the real archive, and says what a person has to do next.
    fresh()
    feed.offer(new["version"], new["zip"])
    code, out, _ = install()
    placed = same(new["app"], app)
    b.verdict("R-accepts-the-real-one", code == 0 and placed is True and not quarantined(app) and not leftovers(app.parent)
              and f"{b.cli_of(app.resolve())} daemon install" in [line.strip() for line in out.splitlines()]
              and b.sh("/usr/sbin/spctl", "-a", "-t", "exec", app)[0] == 0,
              exit=code, printed=out.splitlines(), placed=placed, quarantined=quarantined(app))
    feed.server.shutdown()


# ------------------------------------------------------------------------------------- this Mac

def preconditions(old, new):
    d, m = b.job(b.DAEMON), b.job(b.MENU)
    program = pathlib.Path(d.get("program") or "/nowhere")
    published = program.parents[2] if len(program.parents) > 2 else program
    checks = {
        "publishedMain": program.exists() and b.sha(program) == b.PUBLISHED_MAIN,
        "versionedInstall": published == ROOT / "0.4.1/Axon.app" and (ROOT / "0.4.1" / MARKER).exists(),
        "jobsRunning": d.get("state") == m.get("state") == "running",
        "oneOfEach": t.one_of_each(published, t.state()),
        "noLeftoverJobs": not any(b.job(label) for label in (b.UPDATER, b.PROBE, b.EYES, LAUNCHCTL)),
        "noLiveLane": b.sh("/usr/bin/pgrep", "-f", "Runner.Worker")[0] == 1,
        "calculatorClosed": not earlier.running("Calculator"),
        "noDialogOpen": not any(b.alerts().values()),
        "freshFolder": not (BENCH / "backup").exists(),
        "linkIsALink": LINK.is_symlink() or not LINK.exists(),
        "neitherVersionInstalled": not any((ROOT / build["version"]).exists() for build in (old, new)),
        "nothingInPlace": not IN_PLACE.exists(),
        "noOtherFeed": desktop_feed() == "",
    }
    ok = b.verdict("0-preconditions", all(checks.values()), checks=checks, published=str(published), state=t.state(),
                   inPlace=str(IN_PLACE), notOurs=not_ours(), dialogs=b.alerts())
    return {"app": published} if ok else None


def not_ours():
    """What this bench must leave exactly as it is: an older copy in /Applications, and whatever else is in the folder the
    second leg uses."""
    other = pathlib.Path("/Applications/Axon.app")
    return {"applicationsCopy": [b.version_of(other), other.stat().st_mtime_ns, b.sha(b.main_of(other))] if other.exists() else None,
            "besideInPlace": sorted(path.name for path in IN_PLACE.parent.iterdir()) if IN_PLACE.parent.exists() else None}


def is_ours(app):
    """Whether it is one of the bench's builds, byte for byte. Everything that places one there does it in one step, so an
    unfinished copy is never at that path."""
    return not app.is_symlink() and any(same(build, app) is True for build in OURS)


def remove_in_place():
    """The one way this bench takes that bundle away again, proven before anything depends on it. Whatever else is there
    belongs to someone, and stays."""
    if not os.path.lexists(IN_PLACE):
        return True
    aside = BENCH / "removed" / f"in-place-{time.time_ns()}"
    aside.parent.mkdir(exist_ok=True)
    if not is_ours(IN_PLACE):
        b.say("in-place-left-alone", why="it is not one of this bench's builds", path=str(IN_PLACE))
        return False
    try:
        IN_PLACE.rename(aside)
        # What was moved is what had to be ours. It can have been exchanged since it was looked at.
        if not is_ours(aside):
            aside.rename(IN_PLACE)
            b.say("in-place-put-back", why="it is not one of this bench's builds", path=str(IN_PLACE))
    except OSError as error:
        b.say("in-place-removal-error", error=repr(error), removed=not os.path.lexists(IN_PLACE), aside=str(aside))
    return not os.path.lexists(IN_PLACE)


def put_in_place(build):
    """In one step, and never over something."""
    IN_PLACE.parent.mkdir(exist_ok=True)
    staging = IN_PLACE.parent / f".axon-bench-{time.time_ns()}"
    staging.mkdir()
    copied = b.sh("/usr/bin/ditto", build["app"], staging / "Axon.app")
    if copied[0] == 0 and not os.path.lexists(IN_PLACE):
        (staging / "Axon.app").rename(IN_PLACE)
        staging.rmdir()
        return copied
    shutil.rmtree(staging)
    return copied if copied[0] else (1, f"something is at {IN_PLACE}")


def still_free():
    """Asked last before the first change, because the checks were minutes ago."""
    return b.verdict("0-still-nothing-in-place", not os.path.lexists(IN_PLACE), path=str(IN_PLACE))


def clear_staging(beside):
    """An updater or installer that was killed leaves its staging folder. `beside` names what was there before the run."""
    (BENCH / "removed").mkdir(exist_ok=True)
    for path in IN_PLACE.parent.glob(".axon-*"):
        if path.name not in (beside or []):
            shutil.move(str(path), str(BENCH / "removed" / f"{path.name}-{time.time_ns()}"))


def can_remove(old, new):
    """macOS can refuse to let a program change an app bundle it did not create. So the updater places one here, with
    nothing registered from it, and the restore's own removal has to work on that. Called when the backup is made and the
    restore is certain to follow, because this is the first change to the Mac."""
    feed, made_folder = Feed(), not IN_PLACE.parent.exists()
    feed.offer(new["version"], new["zip"])
    placed = put_in_place(old)
    if placed[0]:
        feed.server.shutdown()
        return b.verdict("1-can-remove-what-the-updater-placed", False, placed=placed)
    code, out = b.sh(b.cli_of(IN_PLACE), "update", "install", env={**os.environ, FEED: feed.url})
    feed.server.shutdown()
    updated = same(new["app"], IN_PLACE)
    status = b.sh(b.cli_of(IN_PLACE), "status")[1]
    b.verdict("1-status-names-what-is-not-running", f"Not yet running:  {new['version']} at {IN_PLACE}" in status
              and f"{b.cli_of(IN_PLACE)} daemon install" in status, status=status.splitlines()[:4])
    gone = remove_in_place()
    if made_folder and gone:
        IN_PLACE.parent.rmdir()  # so that what comes next finds the Mac as it was
    return b.verdict("1-can-remove-what-the-updater-placed", placed[0] == code == 0 and updated is True and gone,
                     placed=placed, exit=code, printed=out.splitlines(), updated=updated, gone=gone)


# ------------------------------------------------------------------------------------- the menu, pressed through Axon

def menu_nodes():
    r = b.rpc("look", {"app": b.MENU_ID, "screenshot": False})
    return (r.get("result") or {}).get("app") or {}


def press(name):
    r = b.rpc("invoke", {"target": {"app": b.MENU_ID, "name": name}, "name": "AXPress"})
    return outcome if (outcome := (r.get("result") or {}).get("dispatchSuccess")) is not None else r


def press_item(title):
    """Presses the menu item whose title starts with `title`, once it is there."""
    item = b.wait_for(lambda: next((n for n in earlier.nodes(menu_nodes().get("menuBars") or [])
                                    if (n.get("title") or "").startswith(title) and n.get("name")), None), 30)
    pressed = press(item["name"]) if item else f"no item {title!r} in {b.menu_state()[0]}"
    b.say("press-item", title=title, name=(item or {}).get("name"), pressed=pressed)
    return bool(item)


def dialog():
    """The menu's own alert: everything it says, and its buttons by title."""
    nodes = list(earlier.nodes(menu_nodes().get("windows") or []))
    buttons = {n["title"]: n["name"] for n in nodes if n.get("role") == "AXButton" and n.get("title") and n.get("name")}
    said = [n.get("value") for n in nodes if n.get("role") == "AXStaticText" and n.get("value")]
    return {"said": " ".join(said), "buttons": buttons} if buttons else None


def titles():
    return b.menu_state()[0]


def ask_for_update(step, app, version):
    """Check for Updates, then Update, up to the confirmation. Returns whether the right question was put."""
    again = any(title.startswith("Check Again") for title in titles())
    if not press_item("Check Again" if again else "Check for Updates") or not press_item(f"Update to {version}"):
        return b.verdict(f"{step}-menu-offers-it", False, items=titles())
    asked = b.wait_for(lambda: (d := dialog()) and "Update" in d["buttons"] and d, 20)
    return b.verdict(f"{step}-menu-asks", asked and f"replace {app}" in asked["said"] and "Homebrew" not in asked["said"], dialog=asked)


def menu_refuses(step, app, old, version, expected, may_be_withheld=False):
    """What a person sees when the archive on offer as `version` is refused: `expected`, in the alert and then in the menu.
    Axon withholds text holding a long digest from whoever reads the menu through it (axn/332). With `may_be_withheld`,
    the command's own words in the menu's error log stand in for what was withheld."""
    log = LOGS / "menu.err.log"
    logged, before = length(log), [b.job(label).get("pid") for label in t.JOBS]
    if not ask_for_update(step, app, version):
        return False
    press(dialog()["buttons"]["Update"])
    told = b.wait_for(lambda: (d := dialog()) and "OK" in d["buttons"] and d, 60)
    if told:
        press(told["buttons"]["OK"])
    b.wait_for(lambda: not dialog(), 10)
    items, untouched = titles(), same(old["app"], app)
    command_said = [line for line in printed_since(log, logged) if expected in line]
    seen = {"alert": told["said"] if told else "", "menu": " | ".join(items)}
    read = {where: expected in text for where, text in seen.items()}
    withheld = {where: "<redacted:" in text for where, text in seen.items()}
    explained = all(read[where] or (may_be_withheld and withheld[where] and command_said) for where in seen)
    return b.verdict(f"{step}-menu-shows-the-refusal", "Update Failed" in seen["alert"] and explained
                     and any("Open Release Page" in item for item in items) and untouched is True
                     and before == [b.job(label).get("pid") for label in t.JOBS], dialog=told, items=items, untouched=untouched,
                     textRead=read, textWithheld=withheld, commandSaid=command_said)


def menu_updates(step, feed, app, target, new, before_rows, finisher=None):
    """The menu of the older build installs the newer one and hands over to launchd. Axon ends at `target`. launchd is
    told to run the command in `finisher`, for an older build that places the newer one somewhere else first."""
    feed.offer(new["version"], new["zip"], seconds=6)
    original, was = t.plists(), {label: b.job(label).get("pid") for label in t.JOBS}
    log = LOGS / "updater.out.log"
    logged = length(log)
    if not ask_for_update(step, app, new["version"]):
        return False
    shown, watching = [], True

    def watch():
        while watching:
            for item in titles():
                if item.startswith(("Downloading", "Installing", "Restarting")) and item not in shown:
                    shown.append(item)
            time.sleep(0.1)

    watcher = threading.Thread(target=watch)
    watcher.start()
    pressed = press(dialog()["buttons"]["Update"])
    # The menu the install starts clears the finished job, so launchd's record of how it ended is caught while it is
    # there. A run that misses it proves nothing about the exit, and fails.
    sightings, finished, end, plist = [], None, time.time() + 120, t.plist_of(b.UPDATER)
    while time.time() < end:
        job = b.job(b.UPDATER)
        if job.get("last exit code", "").split(":")[0].isdigit() and not job.get("pid"):
            finished = job
        seen = earlier.updater_seen() if job.get("pid") else None
        if seen and seen not in sightings:
            sightings.append(seen)
        if not job.get("pid") and (finished or not job) and not plist.exists() and b.job(b.MENU).get("pid") not in (
                None, was[b.MENU]) and b.answering():
            break
        time.sleep(0.005)
    watching = False
    watcher.join()
    printed = printed_since(log, logged)
    percents = {found[1] for item in shown if (found := re.match(rf"Downloading {re.escape(new['version'])}\.\.\. (\d+)%", item))}
    b.verdict(f"{step}-menu-shows-progress", len(percents) > 1, shown=shown, pressed=pressed)
    # The finished record has to name the command. The sightings of it running can be missed, so they only corroborate.
    told = str(b.cli_of(finisher or target))
    b.verdict(f"{step}-launchd-finished-it", finished is not None and finished.get("last exit code") == "0" and finished.get("runs") == "1"
              and finished.get("program") == told and all(s["launchdProgram"] == told for s in sightings)
              and not plist.exists() and any(line.startswith("daemon ready (pid ") for line in printed),
              sightings=sightings, jobAsItEnded=finished, plistLeft=plist.exists(), log=printed)
    now, placed = t.plists(), same(new["app"], target)
    b.verdict(f"{step}-the-new-bytes-are-there", placed is True and not quarantined(target) and not leftovers(target.parent)
              and not leftovers(ROOT), placed=placed, quarantined=quarantined(target))
    b.verdict(f"{step}-only-the-path-changed", all(now[label] == original[label].replace(str(app), str(target)) for label in t.JOBS), plists=now)
    t.settled(target, new["main"], step, before_rows, f"tcc-{step}")
    items = b.wait_for(lambda: (i := titles()) and any(f"Daemon {new['version']}: ready" in item for item in i) and i, 20)
    b.verdict(f"{step}-new-menu-agrees", items and not any("differs" in item or "Login item" in item for item in items), items=items or titles())
    return b.job(b.DAEMON).get("program") == str(b.main_of(target))


# ------------------------------------------------------------------------------------- the run

def serve_updates(feed):
    """Tells launchd, and so every menu it starts from here on, where to look."""
    feed_job("")
    named, how = set_desktop_feed(feed.url)
    return b.verdict("2-feed-named", named, url=feed.url, **how)


def attempt(action, *arguments, **fields):
    """For whatever comes before the installs are put back: nothing it raises may stop that, not even a transcript that
    cannot be written. Returns the result, or the exception."""
    try:
        return action(*arguments, **fields)
    except Exception as error:
        return error


def forget_feed():
    """Never raises. `9-nothing-left-behind` judges the outcome."""
    for _ in range(3):
        outcome = attempt(set_desktop_feed, "")
        cleared, how = (False, {"error": repr(outcome)}) if isinstance(outcome, Exception) else outcome
        attempt(b.say, "9-feed-forgotten", cleared=cleared, **how)
        if cleared:
            return


def note_open_dialog():
    if open_dialog := dialog():
        # Ours, not macOS's: a confirmation the run stopped in front of.
        b.say("9-menu-dialog-left-open", dialog=open_dialog)


def register(step, app, build, before_rows):
    """The older build, registered by its own command line. Its menu is what the leg then uses."""
    code, out = b.sh(b.cli_of(app), "daemon", "install")
    b.wait_for(lambda: b.job(b.MENU).get("pid") and b.answering(), 30)
    b.verdict(f"{step}-registered", code == 0, output=out.splitlines())
    t.settled(app, build["main"], step, before_rows, f"tcc-{step}")
    return code == 0


def versioned_leg(feed, old, new, before_rows):
    folder = ROOT / old["version"]
    app, target = folder / "Axon.app", ROOT / new["version"] / "Axon.app"
    folder.mkdir()
    b.sh("/usr/bin/ditto", old["app"], app)
    (folder / MARKER).write_text(old["version"] + "\n")
    # As install.sh leaves it. This Mac has none, so that the link follows has never been seen.
    LINK.parent.mkdir(parents=True, exist_ok=True)
    LINK.unlink(missing_ok=True)
    LINK.symlink_to(b.cli_of(app))
    if not register("3-old", app, old, before_rows):
        return False
    feed.offer(new["version"], new["zip"], digest="b" * 64)
    if not menu_refuses("4", app, old, new["version"], "Checksum verification failed", may_be_withheld=True):
        return False
    # A refusal with no digest in it, so that one is read in the menu itself.
    feed.offer("9.9.9", new["zip"])
    if not menu_refuses("4b", app, old, "9.9.9",
                        f"The downloaded archive reports version {new['version']}, not 9.9.9. Nothing was installed."):
        return False
    updated = menu_updates("5", feed, app, target, new, before_rows)
    found = os.readlink(LINK) if LINK.is_symlink() else None
    b.verdict("5-link-follows", found == str(b.cli_of(target)) and b.sh(LINK, "version") == (0, new["version"]), link=found)
    b.verdict("5-the-older-one-is-kept-whole", same(old["app"], app) is True and (ROOT / new["version"] / MARKER).read_text() == new["version"] + "\n",
              installs=sorted(path.name for path in ROOT.iterdir()))
    return updated


def in_place_leg(feed, old, new, before_rows):
    link = os.readlink(LINK)
    if not b.verdict("6-put-in-place", (placed := put_in_place(old))[0] == 0, placed=placed) or not register("6-old", IN_PLACE, old, before_rows):
        return
    menu_updates("7", feed, IN_PLACE, IN_PLACE, new, before_rows)
    b.verdict("7-link-left-alone", os.readlink(LINK) == link, link=os.readlink(LINK))


def app_management(start, end):
    """macOS asks this service whether a program may change another app. Denied, it can show only a passing banner, so the
    log is asked as well as the screen. Returns every such request, whoever made it."""
    t.privacy_log(start, end)
    groups = {}
    for line in (BENCH / "private/tcc-log-candidate.ndjson").read_text().splitlines():
        try:
            message = str(json.loads(line).get("eventMessage") or "")
        except ValueError:
            continue
        if found := re.search(r"msgID=([\w.]+)", message):
            groups.setdefault(found[1], []).append(message)
    asked = [" | ".join(parts) for parts in groups.values() if "SystemPolicyAppBundles" in " ".join(parts)]
    axons = [text for text in asked if "com.bleugreen.axon" in text or "bin/axon" in text]
    b.verdict("8-app-management-never-refused-axon", not any("authValue=0" in text for text in axons),
              requests=len(asked), aboutAxon=[text[:600] for text in axons[:5]])
    return asked


def restore(facts, link, made_folder, beside):
    forget_feed()
    attempt(note_open_dialog)
    t.restore(facts, link)
    # Last, when nothing is registered from it any more.
    gone = remove_in_place()
    attempt(clear_staging, beside)
    if made_folder and gone:
        try:
            IN_PLACE.parent.rmdir()
        except OSError as error:
            b.say("9-applications-folder-kept", error=repr(error))
    named, jobs = desktop_feed(), {label: b.job(label) for label in (b.UPDATER, LAUNCHCTL)}
    b.verdict("9-nothing-left-behind", gone and named == "" and not any(jobs.values()) and not leftovers(ROOT),
              inPlace=IN_PLACE.exists(), feed=named, jobs=jobs)


def go(facts, old, new):
    if not b.can_load_jobs():
        return
    made_folder, others = not IN_PLACE.parent.exists(), not_ours()
    saved, link = t.save()
    if not saved:
        print("the backup is not identical; nothing was changed", flush=True)
        return
    before, feed = b.tcc("tcc-before"), Feed()
    if not still_free():
        return
    try:
        start = time.strftime("%Y-%m-%d %H:%M:%S")
        if can_remove(old, new) and serve_updates(feed) and versioned_leg(feed, old, new, before):
            in_place_leg(feed, old, new, before)
        time.sleep(3)
        app_management(start, time.strftime("%Y-%m-%d %H:%M:%S"))
    except Exception as error:
        b.verdict("run-error", False, error=repr(error))
    finally:
        restore(facts, link, made_folder, others["besideInPlace"])
        b.verdict("9-other-copies-and-apps-untouched", not_ours() == others, before=others, after=not_ours())
    t.settled(facts["app"], b.PUBLISHED_MAIN, "9", before, "tcc-after")


def main(mode, files):
    BENCH.mkdir(parents=True, exist_ok=True)
    found = builds(pathlib.Path(files).resolve())
    if found:
        facts = None if mode == "refusals" else preconditions(*found)
        if mode == "refusals" or facts:
            refusals(*found)
        if mode == "go" and facts and all(ok for _, ok in b.results):
            go(facts, *found)
    return b.finish()


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("refusals", "check", "go"):
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], sys.argv[2]))
