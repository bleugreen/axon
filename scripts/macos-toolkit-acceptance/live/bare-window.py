#!/usr/bin/env python3
"""Proves `look` against an application with no .app bundle, answering and then hung.

Usage: bare-window.py <axon-cli> <build-dir>

Talks to whichever daemon AXON_SOCKET_PATH names. Requires that a bare windowed executable is
listed and can be looked at by pid and by name, and that once it is stopped it stays listed while
`look` refuses promptly with `application-not-answering`. The fixture is resumed and killed on every
exit this process controls; the live lane also kills it by name (`axon-live-bare`).
"""

import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

NAME = "axon-live-bare"
TITLE = "Axon live bare window"
# The daemon gives a first read 2 s and a grant check at most 0.75 s; the rest is process startup.
REFUSAL_SECONDS = 5.0
LIST_SECONDS = 3.0


def look(cli, **arguments):
    request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": "look", "arguments": arguments}}
    started = time.monotonic()
    done = subprocess.run([cli, "mcp"], input=json.dumps(request) + "\n",
                          capture_output=True, text=True, timeout=60)
    elapsed = time.monotonic() - started
    if done.returncode != 0:
        sys.exit(f"::error::axon mcp exited {done.returncode}: {done.stderr[-500:]}")
    return json.loads(done.stdout)["result"], elapsed


def listed(cli):
    result, elapsed = look(cli)
    require(not result["isError"], "the application list was refused", result)
    return [app["name"] for app in result["structuredContent"]["apps"]], elapsed


def require(condition, message, evidence):
    if not condition:
        sys.exit(f"::error::{message}\n{json.dumps(evidence)[:2000]}")


def main(cli, build_dir):
    # Turned into an exception so the `finally` below runs.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    fixture = Path(build_dir) / NAME
    source = Path(__file__).with_name("bare-window.m")
    subprocess.run(["clang", "-fobjc-arc", "-framework", "AppKit", str(source), "-o", str(fixture)],
                   check=True)
    process = subprocess.Popen([str(fixture)])
    try:
        names = []
        for _ in range(40):
            names, _ = listed(cli)
            if NAME in names:
                break
            time.sleep(0.25)
        require(NAME in names, "a windowed application outside any .app bundle is not listed", names)
        print(f"listed {len(names)} applications: {', '.join(names)}")

        for app in (f"pid:{process.pid}", NAME):
            result, elapsed = look(cli, app=app, screenshot=False)
            require(not result["isError"], f"look at {app} was refused", result)
            windows = result["structuredContent"]["app"]["windows"]
            require(TITLE in json.dumps(windows), f"look at {app} did not return its window", result)
            print(f"looked at {app} in {elapsed:.2f} s")

        os.kill(process.pid, signal.SIGSTOP)
        result, elapsed = look(cli, app=f"pid:{process.pid}", screenshot=False)
        error = result["structuredContent"]
        require(result["isError"] and (error.get("data") or {}) ==
                {"kind": "application-not-answering", "processId": process.pid},
                "a stopped application was not refused as application-not-answering", result)
        require(elapsed < REFUSAL_SECONDS, f"the refusal took {elapsed:.2f} s", result)
        print(f"stopped, refused in {elapsed:.2f} s: {error['message']}")

        names, elapsed = listed(cli)
        require(NAME in names, "a stopped application left the list", names)
        require(elapsed < LIST_SECONDS, f"listing beside a stopped application took {elapsed:.2f} s", names)
        print(f"listed beside the stopped application in {elapsed:.2f} s")
    finally:
        process.send_signal(signal.SIGCONT)
        process.kill()
        process.wait()

    result, _ = look(cli, app=f"pid:{process.pid}", screenshot=False)
    require(result["isError"] and "application not found" in result["structuredContent"]["message"],
            "an application that exited was not reported as not found", result)
    print("after it exited, look answers application not found")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
