"""look() then changed_since() through the Python SDK. Usage: live.py <Calculator's pid>; prints one JSON line."""
import json, sys, time

from axon_cmd import Axon

app = Axon.connect(warn=lambda _: None).app("Calculator")


def until(key, since):
    for _ in range(20):
        answer = app.changed_since(since)
        if key in answer:
            break
        time.sleep(0.25)
    return answer


queue = [w["root"] for w in app.look(screenshot=False)["app"]["windows"]]
name = None
while queue and not name:
    element = queue.pop()
    name = element.get("name") if element.get("identifier") == "Seven" else None
    queue += element.get("children", [])

selector = app.app_selector
first = app.last_since
bare = app.changed_since()  # the call that always raised
chained = app.last_since == bare.get("since") != first
settled = until("unchanged", first)
click = app.click(name)
changed = until("diff", settled.get("since"))
ok = (selector == sys.argv[1] and chained and settled.get("unchanged") is True
      and click.get("dispatchSuccess") is True and "diff" in changed)
print(json.dumps({"ok": ok, "selector": selector, "noArgumentKeys": sorted(bare), "chained": chained,
                  "beforePress": sorted(settled), "clickDispatched": click.get("dispatchSuccess"), "afterPress": changed}))
sys.exit(not ok)
