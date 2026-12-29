"""axn/306 bench on bgsrv-mac: do both SDKs track changes and pin the process against a Rust daemon?

    python3 bench.py check <candidate zip> <sha256>   reads and unpacks only; starts nothing
    python3 bench.py go <candidate zip> <sha256>      the whole run

Run it from a checkout of the commit the candidate was built from, over ssh as the console user: a sandboxed
executor cannot load launchd jobs.

The published install is never stopped or replaced. The signed candidate runs beside it as the temporary job
dev.axon.bench306.daemon on /tmp/axon-306.sock. Touches: that job, Calculator (which must be closed first),
and ~/AxonBench/u306. The job and the unpacked candidate are removed at the end, whatever happened.
"""
import hashlib, json, os, pathlib, plistlib, re, shutil, socket, subprocess, sys, time

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[3]
BENCH = pathlib.Path.home() / "AxonBench/u306"
CANDIDATE = BENCH / "candidate"
DOMAIN = f"gui/{os.getuid()}"
PUBLISHED, JOB = "dev.axon.daemon", "dev.axon.bench306.daemon"
PUBLISHED_SOCK, SOCK = "/tmp/axon.sock", "/tmp/axon-306.sock"
results = []


def verdict(step, ok, **fields):
    results.append(bool(ok))
    line = json.dumps({"at": time.strftime("%H:%M:%S"), "step": step, "verdict": "pass" if ok else "FAIL", **fields})
    print(line, flush=True)
    with (BENCH / "transcript.jsonl").open("a") as out:
        out.write(line + "\n")
    return bool(ok)


def sh(*argv, timeout=120, env=None):
    try:
        r = subprocess.run([str(a) for a in argv], capture_output=True, text=True, timeout=timeout, env=env)
        return r.returncode, (r.stdout + r.stderr).strip()
    except (OSError, subprocess.TimeoutExpired) as e:
        return 127, str(e)


def health(sock):
    try:
        with socket.socket(socket.AF_UNIX) as c:
            c.settimeout(3)
            c.connect(sock)
            c.sendall(b'{"jsonrpc":"2.0","id":1,"method":"health","params":{}}\n')
            return json.loads(c.makefile().readline()).get("result") or {}
    except (OSError, ValueError):
        return {}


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


def calculator():
    return sh("/usr/bin/pgrep", "-x", "Calculator")[1]


def requirement(app):
    return sh("/usr/bin/codesign", "-d", "-r-", app)[1].split("designated => ")[-1].splitlines()[0]


def tool(names, *probe):
    for name in names:
        path = shutil.which(name) or (os.path.expanduser(name) if os.path.exists(os.path.expanduser(name)) else None)
        if path and sh(path, *probe)[0] == 0:
            return path


def preconditions(archive, expected):
    shutil.rmtree(CANDIDATE, ignore_errors=True)
    sha = hashlib.sha256(archive.read_bytes()).hexdigest()
    if sha == expected:
        sh("/usr/bin/ditto", "-x", "-k", archive, CANDIDATE)
    app, published = CANDIDATE / "Axon.app", job(PUBLISHED)
    program = pathlib.Path(published.get("program", "/nowhere"))
    installed = program.parents[2] if len(program.parents) > 2 else program
    python = tool(["python3", "/opt/homebrew/bin/python3", *(f"/opt/homebrew/bin/python3.{n}" for n in (14, 13, 12, 11))],
                  "-c", "import sys; sys.exit(sys.version_info < (3, 11))")
    bun = tool(["bun", "~/.cairn-exec/bin/bun", "~/.bun/bin/bun", "/opt/homebrew/bin/bun"], "--version")
    checks = {
        "archiveChecksum": sha == expected,
        "candidateSigned": sh("/usr/bin/codesign", "--verify", "--deep", "--strict", app)[0] == 0,
        "sameSigningIdentity": bool(requirement(app)) and requirement(app) == requirement(installed),
        "publishedRunning": published.get("state") == "running" and bool(health(PUBLISHED_SOCK).get("ready")),
        "noLeftoverJob": not job(JOB),
        "noLiveLane": sh("/usr/bin/pgrep", "-f", "Runner.Worker")[0] == 1,
        "calculatorClosed": not calculator(),
        "python311": bool(python),
        "bun": bool(bun),
    }
    ok = verdict("0-preconditions", all(checks.values()), checks=checks, archiveSha256=sha, installed=str(installed),
                 python=python, bun=bun)
    return (app, published, python, bun) if ok else None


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


def measure(python, bun):
    sh("/usr/bin/open", "-g", "-b", "com.apple.calculator")
    pid = wait_for(calculator, 20)
    time.sleep(3)
    env = {**os.environ, "AXON_SOCKET_PATH": SOCK, "PYTHONPATH": str(REPO / "sdk/python"), "PYTHONDONTWRITEBYTECODE": "1"}
    code, out = sh(python, REPO / "sdk/fixtures/record.py", BENCH / "fixtures", env=env)
    if verdict("2-fixtures", code == 0, output=out.splitlines()):
        look = json.loads((BENCH / "fixtures/socket-look-calculator-macos.json").read_text())
        verdict("2-look-names-the-process", str(look["app"].get("processIdentifier")) == pid,
                reported=look["app"].get("processIdentifier"), actual=pid)
    for step, argv in (("3-python-sdk", (python, HERE / "live.py")), ("3-typescript-sdk", (bun, HERE / "live.ts"))):
        code, out = sh(*argv, pid, env=env)
        try:
            shown = json.loads(out.splitlines()[-1])
        except (ValueError, IndexError):
            shown = out[-1500:]
        verdict(step, code == 0, result=shown)


def clean_up(published):
    if job(JOB):
        sh("/bin/launchctl", "bootout", f"{DOMAIN}/{JOB}")
    sh("/usr/bin/pkill", "-x", "Calculator")
    gone = wait_for(lambda: not job(JOB) and not calculator(), 15)
    pathlib.Path(SOCK).unlink(missing_ok=True)
    shutil.rmtree(CANDIDATE, ignore_errors=True)
    verdict("4-cleaned-up", gone and job(PUBLISHED) == published and health(PUBLISHED_SOCK).get("ready"),
            publishedBefore=published, publishedAfter=job(PUBLISHED))


def main(mode, archive, expected):
    BENCH.mkdir(parents=True, exist_ok=True)
    ready = preconditions(pathlib.Path(archive).resolve(), expected)
    if not ready or mode != "go":
        shutil.rmtree(CANDIDATE, ignore_errors=True)
        return 0 if ready else 1
    app, published, python, bun = ready
    try:
        if start(app):
            measure(python, bun)
    except Exception as e:
        verdict("run-error", False, error=repr(e))
    finally:
        clean_up(published)
    return 0 if all(results) else 1


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] not in ("check", "go"):
        sys.exit(__doc__)
    sys.exit(main(*sys.argv[1:]))
