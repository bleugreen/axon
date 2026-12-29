"""Records the Calculator fixtures in this directory from a running macOS daemon.

    python3 sdk/fixtures/record.py <output directory>

Open Calculator in its Basic view first. AXON_SOCKET_PATH picks the daemon. The recorder presses 7 once.
Each file is one JSON-RPC result, written exactly as the daemon answered it apart from indentation.
"""

import json
import os
import pathlib
import socket
import sys
import time
from typing import Any

SOCKET = os.environ.get("AXON_SOCKET_PATH", "/tmp/axon.sock")
APP = "Calculator"


def call(method: str, params: dict[str, Any]) -> dict[str, Any]:
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(30)
        connection.connect(SOCKET)
        request = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
        connection.sendall((json.dumps(request) + "\n").encode())
        response = json.loads(connection.makefile(encoding="utf-8").readline())
    if "result" not in response:
        raise SystemExit(f"{method} {params} failed: {response}")
    return response["result"]


def button(identifier: str) -> dict[str, Any]:
    look = call("look", {"app": APP, "screenshot": False, "frames": True})
    queue = [window["root"] for window in look["app"]["windows"]]
    while queue:
        element = queue.pop()
        if element.get("identifier") == identifier:
            return element
        queue += element.get("children", [])
    raise SystemExit(f"Calculator shows no {identifier} button")


def check_until(since: str, key: str) -> dict[str, Any] | None:
    """The first change check against `since` that carries `key`. The daemon keeps old tokens usable."""
    for _ in range(20):
        answer = call("look", {"app": APP, "since": since})
        if key in answer:
            return answer
        time.sleep(0.25)
    return None


def record() -> dict[str, dict[str, Any]]:
    seven = button("Seven")
    # `depth` trims what is shown and `childDepth` what is captured. Only the first leaves a baseline
    # that a change check can be compared with.
    look = call("look", {"app": APP, "screenshot": False, "depth": 0})
    unchanged = check_until(look["since"], "unchanged")
    if unchanged is None:
        raise SystemExit("Calculator never looked unchanged")
    click = call("click", {"target": {"app": APP, "name": seven["name"]}})
    diff = check_until(unchanged["since"], "diff")
    if diff is None:
        raise SystemExit("pressing 7 produced no diff")
    frame = seven["frame"]
    point = {
        "app": APP,
        "coordinateSpace": "screen",
        "x": frame["x"] + frame["width"] / 2,
        "y": frame["y"] + frame["height"] / 2,
    }
    refused = call("click", {"target": {"point": point}})
    # A click never reports `success`: the daemon cannot read back what pressing something achieved.
    if not click.get("dispatchSuccess") or not refused.get("refusal"):
        raise SystemExit(f"unexpected click results: {click} / {refused}")
    return {
        "socket-look-calculator-macos.json": look,
        "socket-look-since-unchanged-macos.json": unchanged,
        "socket-look-since-diff-macos.json": diff,
        "socket-click-calculator-macos.json": click,
        "socket-click-refused-macos.json": refused,
    }


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    destination = pathlib.Path(sys.argv[1])
    destination.mkdir(parents=True, exist_ok=True)
    for name, result in record().items():
        text = json.dumps(result, indent=2, ensure_ascii=False) + "\n"
        (destination / name).write_text(text, encoding="utf-8")
        print(destination / name)
