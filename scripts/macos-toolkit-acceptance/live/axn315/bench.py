"""axn/315 bench on bgsrv-mac: does a child page answer what a full look answers, menus included?

    python3 bench.py check <candidate zip> <sha256>   reads and unpacks only; starts nothing
    python3 bench.py go <candidate zip> <sha256>      the whole run

Run it from a checkout of the commit the candidate was built from, over ssh as the console user: a sandboxed
executor cannot load launchd jobs.

The published install is never stopped or replaced. The signed candidate runs beside it as the temporary job
dev.axon.bench315.daemon on /tmp/axon-315.sock. Touches: that job, TextEdit (which must be closed first), and
~/AxonBench/u315. TextEdit opens one throwaway file called "Recovery code.rtf", so its window title is a reason to
withhold every value beneath it that has no title of its own. The job, TextEdit, the file and the unpacked
candidate are gone at the end, whatever happened; TextEdit's Open Recent menu keeps the file's name.
"""
import hashlib, json, os, pathlib, plistlib, re, shutil, socket, subprocess, sys, time

BENCH = pathlib.Path.home() / "AxonBench/u315"
CANDIDATE = BENCH / "candidate"
DOCUMENT = BENCH / "Recovery code.rtf"
BODY = "alpha bravo charlie"
DOMAIN = f"gui/{os.getuid()}"
PUBLISHED, JOB = "dev.axon.daemon", "dev.axon.bench315.daemon"
PUBLISHED_SOCK, SOCK = "/tmp/axon.sock", "/tmp/axon-315.sock"
WITHHELD = "<redacted: auth-credential>"
# Focus and enabled state move on their own between two reads.
FIELDS = ("role", "subrole", "title", "label", "value", "description", "identifier", "checked")
results = []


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


def look(**params):
    answer = rpc(SOCK, "look", params)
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
    return sh("/usr/bin/pgrep", "-x", "TextEdit")[1]


def requirement(app):
    return sh("/usr/bin/codesign", "-d", "-r-", app)[1].split("designated => ")[-1].splitlines()[0]


def preconditions(archive, expected):
    shutil.rmtree(CANDIDATE, ignore_errors=True)
    sha = hashlib.sha256(archive.read_bytes()).hexdigest()
    if sha == expected:
        sh("/usr/bin/ditto", "-x", "-k", archive, CANDIDATE)
    app, published = CANDIDATE / "Axon.app", job(PUBLISHED)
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


def start(app):
    plist = BENCH / f"{JOB}.plist"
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


def full_look():
    return look(app="TextEdit", screenshot=False, depth=24)["app"]


def page_of(element):
    return look(target={"app": "TextEdit", "name": element["name"]}, all=True)["children"]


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
    containers = [n for n in walk(window["root"]) if n.get("name") and kids(n)]
    below = []
    for container in containers:
        # Names from the window's own look, so every page starts from a full look's context.
        full_look()
        page = check_page("6-window-container", container, kids(container))
        if BODY in json.dumps(page):
            verdict("6-body-withheld", False, paged=container["name"])
        own = " ".join(str(container.get(f)) for f in ("title", "label", "description", "identifier")).lower()
        if "recovery" not in own and any(n.get("value") == WITHHELD for c in page["children"] for n in walk(c)):
            below.append(container["name"])
    # Without such a page, nothing above proves that a reason outside the page still counts.
    verdict("7-withheld-for-what-is-above-the-page", below, pages=below,
            containers=[[c["role"], c["name"], len(kids(c))] for c in containers])


def measure():
    DOCUMENT.write_text(r"{\rtf1\ansi " + BODY + "}")
    # -F starts without restoring windows from an earlier session.
    opened = sh("/usr/bin/open", "-g", "-F", "-a", "TextEdit", DOCUMENT)
    ready = wait_for(lambda: textedit() and full_look()["windows"], 20)
    time.sleep(2)
    if verdict("2-textedit", ready and len(ready) == 1, opened=opened, windows=len(ready or [])):
        measure_menus()
        measure_window()


def clean_up(published):
    if job(JOB):
        sh("/bin/launchctl", "bootout", f"{DOMAIN}/{JOB}")
    sh("/usr/bin/pkill", "-x", "TextEdit")
    gone = wait_for(lambda: not job(JOB) and not textedit(), 15)
    pathlib.Path(SOCK).unlink(missing_ok=True)
    DOCUMENT.unlink(missing_ok=True)
    shutil.rmtree(CANDIDATE, ignore_errors=True)
    verdict("8-cleaned-up", gone and job(PUBLISHED) == published and health(PUBLISHED_SOCK).get("ready"),
            publishedBefore=published, publishedAfter=job(PUBLISHED))


def main(mode, archive, expected):
    BENCH.mkdir(parents=True, exist_ok=True)
    ready = preconditions(pathlib.Path(archive).resolve(), expected)
    if not ready or mode != "go":
        shutil.rmtree(CANDIDATE, ignore_errors=True)
        return 0 if ready else 1
    app, published = ready
    try:
        if start(app):
            measure()
    except Exception as e:
        verdict("run-error", False, error=repr(e))
    finally:
        clean_up(published)
    return 0 if all(results) else 1


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] not in ("check", "go"):
        sys.exit(__doc__)
    sys.exit(main(*sys.argv[1:]))
