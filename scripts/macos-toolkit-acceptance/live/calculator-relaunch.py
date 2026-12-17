#!/usr/bin/env python3
"""Run one Calculator relaunch qualification trial against a private daemon."""

import argparse
import itertools
import json
import os
from pathlib import Path
import socket
import subprocess
import time
import unicodedata


APP = "Calculator"
BUNDLE = "com.apple.calculator"
LOOK = {"app": APP, "screenshot": False}
IDS = itertools.count(1)


def rpc(path, method, params):
    request_id = next(IDS)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(30)
        client.connect(path)
        request = {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}
        client.sendall(json.dumps(request).encode("utf-8") + b"\n")
        with client.makefile("rb") as response:
            reply = json.loads(response.readline())
    require(reply.get("id") == request_id, f"wrong response ID: {reply}")
    require("error" not in reply, f"{method}: {reply.get('error')}")
    return reply["result"]


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def pid():
    result = subprocess.run(
        ["/usr/bin/pgrep", "-u", str(os.getuid()), "-x", APP],
        capture_output=True, text=True, timeout=10,
    )
    if result.returncode == 1:
        return None
    result.check_returncode()
    return int(result.stdout.strip())  # Refuse to touch Calculator if there are multiple PIDs.


def wait_for(probe, ready, reason):
    deadline = time.monotonic() + 10
    while True:
        value = probe()
        if ready(value):
            return value
        require(time.monotonic() < deadline, f"{reason}: last observed {value!r}")
        time.sleep(0.1)


def launch():
    subprocess.run(["/usr/bin/open", "-b", BUNDLE], check=True, timeout=10)
    running = wait_for(pid, lambda value: value is not None, "Calculator did not launch")
    # Process creation precedes AX window creation; avoid an AX look on the new PID.
    time.sleep(1)
    return running


def quit_calculator():
    if pid() is not None:
        subprocess.run(
            ["/usr/bin/osascript", "-e", f'tell application id "{BUNDLE}" to quit'],
            check=True, timeout=15,
        )
        wait_for(pid, lambda value: value is None, "Calculator did not quit")


def walk(node):
    yield node
    for child in node.get("children", []):
        yield from walk(child)


def nodes(look):
    for window in look["app"]["windows"]:
        yield from walk(window["root"])


def display(look):
    field, = [node for node in nodes(look) if node.get("identifier") == "StandardInputView"]
    value, = [node["value"] for node in walk(field)
              if node.get("role") == "AXStaticText" and "value" in node]
    return "".join(char for char in value if unicodedata.category(char) != "Cf").strip()


def press(path, name):
    result = rpc(path, "invoke", {"target": {"app": APP, "name": name}, "name": "AXPress"})
    require(result.get("dispatchSuccess") is True, f"press {name}: {result}")


def clear(path):
    for _ in range(4):
        look = rpc(path, "look", LOOK)
        buttons = {node["identifier"]: node["name"] for node in nodes(look)
                   if node.get("identifier") in ("Clear", "AllClear") and node.get("name")}
        if display(look) == "0" and "AllClear" in buttons:
            return
        press(path, buttons.get("AllClear") or buttons["Clear"])
        time.sleep(0.1)
    raise RuntimeError("Calculator did not return to All Clear")


def trial(args, evidence):
    require(pid() is None, "Calculator is already running; refusing to change an existing session")
    try:
        evidence["pid_before"] = launch()
        if args.mode != "never-looked":
            clear(args.socket)
            initial = rpc(args.socket, "look", LOOK)
            require(initial["app"]["processId"] == evidence["pid_before"], "initial look PID mismatch")
            evidence["first_name"] = next(node["name"] for node in nodes(initial)
                                          if node.get("identifier") == "One")
        quit_calculator()
        evidence["pid_after"] = launch()
        require(evidence["pid_before"] != evidence["pid_after"], "Calculator PID did not change")

        # Nothing between launch and dispatch may seed semantic names in this daemon.
        if args.mode == "invoke":
            press(args.socket, evidence["first_name"])
        else:
            batch = rpc(args.socket, "run", {"path": str(args.recording)})["batch"]
            evidence["batch_success"] = batch["success"]
            evidence["steps"] = [
                {"success": step["success"], "error": step.get("error"),
                 "dispatch_success": (step.get("result") or {}).get("dispatchSuccess")}
                for step in batch["trace"]
            ]
        expected = "1" if args.mode == "invoke" else "3"

        def observed_display():
            look = rpc(args.socket, "look", LOOK)
            require(look["app"]["processId"] == evidence["pid_after"], "replacement look PID mismatch")
            evidence["display"] = display(look)
            return evidence["display"]

        wait_for(observed_display, lambda value: value == expected, "wrong Calculator result")
        if args.mode != "invoke":
            steps = evidence["steps"]
            require(evidence["batch_success"] and len(steps) == 4
                    and all(step["success"] and step["dispatch_success"] and not step["error"]
                            for step in steps), f"incomplete replay: {steps}")
        if args.mode == "replay":
            press(args.socket, evidence["first_name"])
            evidence["post_look_press"] = True
    finally:
        if pid() is not None:
            try:
                clear(args.socket)
                evidence["all_clear"] = True
            except Exception as error:
                evidence["cleanup_error"] = str(error)
            finally:
                quit_calculator()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("socket", help="Unix socket of a fresh private daemon for this trial")
    parser.add_argument("recording", type=Path, help="Calculator 1 + 2 = recording")
    parser.add_argument("--mode", choices=("invoke", "replay", "never-looked"), required=True,
                        help="never-looked requires Calculator already saved at All Clear")
    args = parser.parse_args()
    args.recording = args.recording.resolve()
    evidence = {"mode": args.mode, "pid_before": None, "pid_after": None,
                "batch_success": None, "steps": [], "display": None}
    try:
        require(args.recording.is_file(), "recording does not exist")
        trial(args, evidence)
        require(evidence.get("all_clear"), "All Clear cleanup was not verified")
    except Exception as error:
        evidence.update(status="fail", error=str(error))
    else:
        evidence["status"] = "pass"
    print(json.dumps(evidence, sort_keys=True))
    return int(evidence["status"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
