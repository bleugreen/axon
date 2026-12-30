"""axn/315 bench on bgsrv-mac: does a child page answer what a full look answers, menus included?

    python3 bench.py check <candidate zip> <sha256>   reads and unpacks only; starts nothing
    python3 bench.py go <candidate zip> <sha256>      the whole run

Run it from a checkout of the commit the candidate was built from, over ssh as the console user: a sandboxed
executor cannot load launchd jobs.

The published install is never stopped or replaced. The signed candidate runs beside it as the temporary job
dev.axon.bench315.daemon on /tmp/axon-315.sock. Touches: that job, a TextEdit process of its own (TextEdit must be
closed first), and ~/AxonBench/u315, where each run unpacks into a directory of its own and a lock admits one run at a
time. TextEdit opens one throwaway file called "Recovery code.rtf", so its window title is a reason to withhold every
value beneath it that has no title of its own. TextEdit has no named group holding a value, so fixture.m, compiled here
with clang, shows two small windows that do. The job, both processes and the run's directory are gone at the end,
unless the bench itself is killed; TextEdit's Open Recent menu keeps the file's name.
"""
import fcntl, hashlib, json, os, pathlib, plistlib, re, shutil, socket, subprocess, sys, tempfile, time

HERE = pathlib.Path(__file__).resolve().parent
BENCH = pathlib.Path.home() / "AxonBench/u315"
BODY = "alpha bravo charlie"
DOMAIN = f"gui/{os.getuid()}"
PUBLISHED, JOB = "dev.axon.daemon", "dev.axon.bench315.daemon"
PUBLISHED_SOCK, SOCK = "/tmp/axon.sock", "/tmp/axon-315.sock"
WITHHELD = "<redacted: auth-credential>"
# Focus and enabled state move on their own between two reads.
FIELDS = ("role", "subrole", "title", "label", "value", "description", "identifier", "checked")
results = []
started = []  # the processes this run started; looks address the last one


def verdict(step, ok, **fields):
    results.append(bool(ok))
    line = json.dumps({"at": time.strftime("%H:%M:%S"), "step": step, "verdict": "pass" if ok else "FAIL", **fields})
    print(line, flush=True)
    with (BENCH / "transcript.jsonl").open("a") as out:
        out.write(line + "\n")
    return bool(ok)


def sh(*argv, timeout=120):
    try:
        r = subprocess.run([str(a) for a in argv], capture_output=True, text=True, timeout=timeout)
        return r.returncode, (r.stdout + r.stderr).strip()
    except (OSError, subprocess.TimeoutExpired) as e:
        return 127, str(e)


def rpc(sock, method, params, timeout=60):
    with socket.socket(socket.AF_UNIX) as c:
        c.settimeout(timeout)
        c.connect(sock)
        c.sendall(json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode() + b"\n")
        return json.loads(c.makefile().readline())


def health(sock):
    try:
        return rpc(sock, "health", {}, 3).get("result") or {}
    except (OSError, ValueError):
        return {}


def look(sock=SOCK, **params):
    answer = rpc(sock, "look", params)
    if "result" not in answer:
        raise RuntimeError(f"look {params} answered {answer.get('error')}")
    return answer["result"]


def wait_for(f, seconds):
    end = time.time() + seconds
    while not (value := f()) and time.time() < end:
        time.sleep(0.25)
    return value


def job(label):
    code, out = sh("/bin/launchctl", "print", f"{DOMAIN}/{label}")
    pairs = re.findall(r"^\s+(state|pid|program) = (.*)$", out, re.M) if code == 0 else []
    # The job's own fields come first; nested endpoints repeat some of the same keys after them.
    return dict(reversed(pairs))


def textedit():
    return set(map(int, sh("/usr/bin/pgrep", "-x", "TextEdit")[1].split()))


def launch(*argv):
    started.append(subprocess.Popen([str(a) for a in argv], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL))
    return started[-1].pid


def selector():
    """This run's process by pid, so no look can answer for another one of the same name."""
    return str(started[-1].pid)


def requirement(app):
    return sh("/usr/bin/codesign", "-d", "-r-", app)[1].split("designated => ")[-1].splitlines()[0]


def preconditions(archive, expected, staging):
    sha = hashlib.sha256(archive.read_bytes()).hexdigest()
    if sha == expected:
        sh("/usr/bin/ditto", "-x", "-k", archive, staging / "candidate")
    app, published = staging / "candidate/Axon.app", job(PUBLISHED)
    program = pathlib.Path(published.get("program", "/nowhere"))
    installed = program.parents[2] if len(program.parents) > 2 else program
    checks = {
        "archiveChecksum": sha == expected,
        "candidateSigned": sh("/usr/bin/codesign", "--verify", "--deep", "--strict", app)[0] == 0,
        "sameSigningIdentity": bool(requirement(app)) and requirement(app) == requirement(installed),
        "publishedRunning": published.get("state") == "running" and bool(health(PUBLISHED_SOCK).get("ready")),
        "noLeftoverJob": not job(JOB),
        "noLiveLane": sh("/usr/bin/pgrep", "-f", "Runner.Worker")[0] == 1,
        "textEditClosed": not textedit(),
    }
    ok = verdict("0-preconditions", all(checks.values()), checks=checks, archiveSha256=sha, installed=str(installed))
    return (app, published) if ok else None


def start(app, staging):
    plist = staging / f"{JOB}.plist"
    plist.write_bytes(plistlib.dumps({
        "Label": JOB, "ProgramArguments": [str(app / "Contents/MacOS/Axon")], "RunAtLoad": True,
        "LimitLoadToSessionType": "Aqua", "ProcessType": "Interactive",
        "EnvironmentVariables": {"AXON_SOCKET_PATH": SOCK, "AXON_DAEMON_MANAGED_BY_LAUNCHD": "1"},
        "StandardOutPath": str(BENCH / "daemon.out.log"), "StandardErrorPath": str(BENCH / "daemon.err.log")}))
    loaded = sh("/bin/launchctl", "bootstrap", DOMAIN, plist)
    report = wait_for(lambda: health(SOCK), 20) or {}
    grants = {p["name"]: p["granted"] for p in report.get("permissions", [])}
    return verdict("1-candidate-daemon", report.get("ready") and grants.get("accessibility"), bootstrap=loaded,
                   grants=grants, provenance=report.get("provenance"))


def full_look(sock=SOCK):
    return look(sock, app=selector(), screenshot=False, depth=24)["app"]


def page_of(element, sock=SOCK):
    return look(sock, target={"app": selector(), "name": element["name"]}, all=True)["children"]


def kids(node):
    return node.get("children") or []


def walk(node):
    yield node
    for child in kids(node):
        yield from walk(child)


def same_name(one, other):
    """A page names elements relative to itself, and siblings outside it can add a suffix to a full look's name."""
    if not one or not other:
        return one == other
    a, b = one.split("/")[-1], other.split("/")[-1]
    return a == b or a.startswith(b + "-") or b.startswith(a + "-")


def compare(expected, shown, at, differences):
    """Compares two lists of siblings and what is beneath them; returns how many elements were compared."""
    if len(expected) != len(shown):
        differences.append({"at": at, "children": [len(expected), len(shown)]})
    count = 0
    for index, (one, other) in enumerate(zip(expected, shown)):
        here, count = f"{at}/{index}", count + 1
        for field in FIELDS:
            if one.get(field) != other.get(field):
                differences.append({"at": here, field: [one.get(field), other.get(field)]})
        if not same_name(one.get("name"), other.get("name")):
            differences.append({"at": here, "name": [one.get("name"), other.get("name")]})
        # A full look stops at a menu's items; a page goes on.
        if not one.get("truncationReason"):
            count += compare(kids(one), kids(other), here, differences)
    return count


def check_page(step, element, expected):
    page, differences = page_of(element), []
    count = compare(expected, page["children"], element["name"], differences)
    names = [[one.get("name"), other.get("name")] for one, other in zip(expected, page["children"])]
    verdict(step, count > 0 and page["total"] == len(expected) and not differences, paged=element["name"],
            compared=count, total=page["total"], differences=differences[:20], names=names[:12])
    return page


def menu_items(item):
    """The elements of a menu-bearing item's one menu, which a page answers in place of the menu."""
    menus = kids(item)
    return kids(menus[0]) if len(menus) == 1 and menus[0].get("role") == "AXMenu" else []


def format_menu(app):
    return next(item for bar in app["menuBars"] for item in kids(bar) if item.get("title") == "Format")


def measure_menus():
    item = format_menu(full_look())
    page = check_page("3-menu-bar-item", item, menu_items(item))
    # The full look stops above a submenu's items, so they are compared with the page of the whole menu.
    nested = next(entry for entry in page["children"] if entry.get("title") == "Font")
    item = next(entry for entry in menu_items(format_menu(full_look())) if entry.get("title") == "Font")
    check_page("4-submenu-item", item, menu_items(nested))


def measure_window():
    window = full_look()["windows"][0]
    withheld = [n for n in walk(window["root"]) if n.get("value") == WITHHELD]
    shown = json.dumps(window)
    verdict("5-full-look-withholds", withheld and BODY not in shown, windowTitle=window.get("title"),
            withheld=[[n["role"], n.get("name")] for n in withheld][:20])
    for container in [n for n in walk(window["root"]) if n.get("name") and kids(n)]:
        # Names from the window's own look, so every page starts from a full look's context.
        full_look()
        page = check_page("6-window-container", container, kids(container))
        if BODY in json.dumps(page):
            verdict("6-body-withheld", False, paged=container["name"])


def labelled(nodes, label):
    return next(n for root in nodes for n in walk(root) if n.get("label") == label)


def fixture_roots(sock=SOCK):
    return [w["root"] for w in full_look(sock)["windows"]]


def values(nodes):
    return [n["value"] for root in nodes for n in walk(root) if n.get("role") == "AXStaticText" and "value" in n]


def measure_reasons_above(staging):
    """The case the issue is about: nothing on the page says why its value is withheld."""
    binary = staging / "axon-bench-315"
    built = sh("/usr/bin/clang", "-fobjc-arc", "-framework", "AppKit", HERE / "fixture.m", "-o", binary)
    if not verdict("7-fixture-built", built[0] == 0, output=built[1][-800:]):
        return
    launch(binary)
    time.sleep(3)
    roots = fixture_roots()
    shown = {label: values([labelled(roots, label)]) for label in ("First", "Second", "Cities")}
    # Unless the full look withholds the two and shows the third, the pages below prove nothing.
    if not verdict("8-fixture-full-look", shown == {"First": [WITHHELD], "Second": [WITHHELD], "Cities": ["Paris"]},
                   shown=shown, windows=[w.get("title") for w in full_look()["windows"]]):
        return
    for label, expected in (("First codes", WITHHELD), ("Second codes", WITHHELD), ("Cities", "Paris")):
        element = labelled(fixture_roots(), label)
        page = check_page("9-reason-above-the-page", element, kids(element))
        verdict("9-value", values(page["children"]) == [expected] and "alpha" not in json.dumps(page), paged=label,
                values=values(page["children"]), names=[n.get("name") for c in page["children"] for n in walk(c)])
    # "First" is paged from a full look, then "First codes" by the name that page gave it.
    outer = page_of(labelled(fixture_roots(), "First"))
    inner = page_of(labelled(outer["children"], "First codes"))
    verdict("10-page-of-a-page", values(inner["children"]) == [WITHHELD] and "alpha" not in json.dumps([outer, inner]),
            values=values(inner["children"]))
    # For the record, not a requirement: the same page from the published release, which lacks the fix.
    try:
        old = page_of(labelled(fixture_roots(PUBLISHED_SOCK), "First codes"), PUBLISHED_SOCK)
        note = {"publishedPagePrintsTheValue": BODY in json.dumps(old), "values": values(old["children"])}
    except Exception as e:
        note = {"notMeasured": repr(e)}
    print(json.dumps(note), flush=True)
    with (BENCH / "transcript.jsonl").open("a") as out:
        out.write(json.dumps({"step": "published-for-comparison", **note}) + "\n")


def measure(staging):
    document = staging / "Recovery code.rtf"
    document.write_text(r"{\rtf1\ansi " + BODY + "}")
    # Started directly, not through `open`, because that names no pid and could hand the file to another TextEdit.
    # The second argument keeps it from restoring windows of an earlier session.
    pid = launch("/System/Applications/TextEdit.app/Contents/MacOS/TextEdit", "-ApplePersistenceIgnoreState", "YES")
    wait_for(lambda: pid in textedit(), 10)
    time.sleep(2)
    alone = textedit() == {pid}
    handed = sh("/usr/bin/open", "-g", "-a", "TextEdit", document) if alone else None
    time.sleep(3)
    windows = full_look()["windows"] if alone else []
    titled = [w.get("title") for w in windows if "Recovery code" in (w.get("title") or "")]
    if verdict("2-textedit", alone and len(windows) == len(titled) == 1, pid=pid, onlyTextEdit=alone,
               opened=handed, windows=len(windows)):
        measure_menus()
        measure_window()
    measure_reasons_above(staging)


def clean_up(published):
    """Only what this run started: the lock and the preconditions say the job is its own."""
    if job(JOB):
        sh("/bin/launchctl", "bootout", f"{DOMAIN}/{JOB}")
    for process in started:
        process.kill()
        process.wait()
    gone = wait_for(lambda: not job(JOB), 15)
    pathlib.Path(SOCK).unlink(missing_ok=True)
    verdict("11-cleaned-up", gone and job(PUBLISHED) == published and health(PUBLISHED_SOCK).get("ready"),
            publishedBefore=published, publishedAfter=job(PUBLISHED))


def main(mode, archive, expected):
    BENCH.mkdir(parents=True, exist_ok=True)
    # Held until this process ends. Nothing shared is touched without it.
    lock = (BENCH / "lock").open("w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        sys.exit("another axn/315 bench is running; nothing was touched")
    staging = pathlib.Path(tempfile.mkdtemp(prefix="run-", dir=BENCH))
    try:
        ready = preconditions(pathlib.Path(archive).resolve(), expected, staging)
        if not ready or mode != "go":
            return 0 if ready else 1
        app, published = ready
        try:
            if start(app, staging):
                measure(staging)
        except Exception as e:
            verdict("run-error", False, error=repr(e))
        finally:
            clean_up(published)
        return 0 if all(results) else 1
    finally:
        shutil.rmtree(staging, ignore_errors=True)


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] not in ("check", "go"):
        sys.exit(__doc__)
    sys.exit(main(*sys.argv[1:]))
