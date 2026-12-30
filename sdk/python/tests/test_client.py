"""The handle-state layer: connecting, what it warns about, and the params each wrapper sends."""

from __future__ import annotations

import json
from collections.abc import Callable
from typing import Any

import pytest

from axon_cmd import Axon, AxonError, AxonRpcError, AxonWarning, SocketTransport
from axon_cmd._generated import SCHEMA_PRODUCT_VERSION
from axon_cmd.client import RawAxonClient

from .daemon import (
    SCHEMA_FIXTURES,
    FakeDaemon,
    ReceivedRequest,
    ok,
    rpc_error,
    schema_fixture,
    socket_fixture,
    socket_health,
)

Result = dict[str, Any]
Route = Callable[[ReceivedRequest], Result]


def connect_to(
    health: Result,
    route: Route | None = None,
    warn: Callable[[str], None] | None = None,
) -> tuple[FakeDaemon, Axon]:
    """A daemon that answers ``health`` from a recording and routes tools through ``route``."""
    answer: Route = route or (lambda _: {})
    daemon = FakeDaemon.start(
        lambda received: ok(received, health if received.method == "health" else answer(received))
    )
    return daemon, Axon.connect(
        transport=SocketTransport(daemon.path), warn=warn or (lambda _: None)
    )


def test_the_recorded_health_lists_exactly_the_capabilities_the_schema_knows() -> None:
    schema = json.loads((SCHEMA_FIXTURES.parent / "health-v1.schema.json").read_text(encoding="utf-8"))
    recorded = [entry["capability"] for entry in socket_health()["capabilities"]]
    assert recorded == schema["$defs"]["knownCapabilities"]["enum"]


class TestConnect:
    def test_reports_the_version_and_platform_after_a_health_handshake(self) -> None:
        daemon, axon = connect_to(socket_health(version=SCHEMA_PRODUCT_VERSION))
        try:
            assert daemon.only.method == "health"
            assert axon.version == SCHEMA_PRODUCT_VERSION
            assert axon.health["platform"] == "macos"
        finally:
            daemon.stop()

    def test_warns_without_failing_when_the_daemon_version_differs(self) -> None:
        warnings: list[str] = []
        daemon, axon = connect_to(socket_health(version="0.0.1"), warn=warnings.append)
        try:
            assert axon.version == "0.0.1"
            assert len(warnings) == 1
            assert SCHEMA_PRODUCT_VERSION in warnings[0]
            assert "0.0.1" in warnings[0]
        finally:
            daemon.stop()

    def test_warns_through_its_own_category_by_default(self) -> None:
        daemon = FakeDaemon.start(
            lambda received: ok(received, socket_health(version="0.0.1"))
        )
        try:
            with pytest.warns(AxonWarning, match=SCHEMA_PRODUCT_VERSION):
                Axon.connect(transport=SocketTransport(daemon.path))
        finally:
            daemon.stop()

    def test_refuses_a_client_when_the_daemon_reports_itself_unready(self) -> None:
        unready = socket_health(
            ready=False,
            session={
                "interactive": True,
                "graphical": False,
                "reason": "no-display",
                "detail": "No graphical session is available",
            },
        )
        daemon = FakeDaemon.start(lambda received: ok(received, unready))
        try:
            with pytest.raises(AxonError, match="not ready: No graphical session is available"):
                Axon.connect(transport=SocketTransport(daemon.path))
        finally:
            daemon.stop()

    def test_names_an_ungranted_permission_rather_than_leaving_it_to_a_later_refusal(self) -> None:
        warnings: list[str] = []
        daemon, _ = connect_to(
            socket_health(
                version=SCHEMA_PRODUCT_VERSION,
                permissions=[
                    {"name": "accessibility", "granted": False, "reason": "not-granted"},
                    {"name": "screenRecording", "granted": True},
                ],
            ),
            warn=warnings.append,
        )
        try:
            assert "not granted accessibility" in "\n".join(warnings)
        finally:
            daemon.stop()

    def test_explains_an_unreachable_daemon_rather_than_leaking_the_socket_error(self) -> None:
        with pytest.raises(AxonError, match="not running or could not be reached"):
            Axon.connect("/tmp/axon-py-test-absent.sock")


class TestAvailability:
    def test_admits_exactly_what_the_macos_daemon_serves(self) -> None:
        daemon, axon = connect_to(socket_health())
        try:
            assert axon.supports("click")
            assert axon.supports("navigate")
            assert not axon.supports("capture_screen")
            assert not axon.supports("drag")  # no daemon serves it
        finally:
            daemon.stop()

    def test_refuses_a_tool_the_platform_does_not_advertise_without_a_round_trip(self) -> None:
        daemon, axon = connect_to(socket_health())
        try:
            before = daemon.connections
            with pytest.raises(AxonError, match='"capture_screen" is not available on macos'):
                axon.raw.capture_screen()
            assert daemon.connections == before
        finally:
            daemon.stop()

    def test_assumes_support_before_a_platform_is_known(self) -> None:
        assert RawAxonClient(SocketTransport("/tmp/unused.sock")).supports("capture_screen")


class TestErrorsAndRefusals:
    def test_raises_on_a_json_rpc_error(self) -> None:
        daemon = FakeDaemon.start(
            lambda received: ok(received, socket_health())
            if received.method == "health"
            else rpc_error(received, -32602, "could not resolve target")
        )
        try:
            axon = Axon.connect(transport=SocketTransport(daemon.path), warn=lambda _: None)
            with pytest.raises(AxonRpcError) as raised:
                axon.app("Safari").click("button:Go")
            assert raised.value.code == -32602
            assert raised.value.method == "click"
            assert "could not resolve target" in str(raised.value)
        finally:
            daemon.stop()

    def test_returns_a_refusal_as_an_ordinary_result(self) -> None:
        # A refusal is the delivery ladder declining to act, not a protocol failure. Raising here
        # would hide the reason the caller needs in order to choose foregroundPermitted.
        recorded = socket_fixture("socket-click-refused-macos.json")
        daemon, axon = connect_to(socket_health(), lambda _: recorded)
        try:
            result = axon.app("Calculator").click("button:7")
            assert result == recorded
            assert result["success"] is False
            assert result["dispatchSuccess"] is False
            assert result["refusal"]["reason"] == "foregroundNotPermitted"
        finally:
            daemon.stop()

    def test_a_click_that_landed_unconfirmed_comes_back_verbatim(self) -> None:
        # The press was delivered, but no click can read back its effect, so `success` stays false.
        # That is an ordinary result: raising would make every working click look like a failure.
        recorded = socket_fixture("socket-click-calculator-macos.json")
        daemon, axon = connect_to(socket_health(), lambda _: recorded)
        try:
            assert axon.app("Calculator").click("button:7") == recorded
            assert recorded["deliveryPolicy"] == "backgroundOnly"
            assert recorded["delivery"] == "semantic"
            assert recorded["dispatchSuccess"] is True
            assert recorded["success"] is False
            assert recorded["refusal"] is None
        finally:
            daemon.stop()


class TestAppHandle:
    def test_chains_the_since_token_through_recorded_change_checks(self) -> None:
        look = socket_fixture("socket-look-calculator-macos.json")
        unchanged = socket_fixture("socket-look-since-unchanged-macos.json")
        diff = socket_fixture("socket-look-since-diff-macos.json")
        pid = str(look["app"]["processIdentifier"])

        def route(received: ReceivedRequest) -> Result:
            since = received.params.get("since")
            if since is None:
                return look
            return diff if since == unchanged["since"] else unchanged

        daemon, axon = connect_to(socket_health(), route)
        try:
            app = axon.app("Calculator")
            app.look(screenshot=False)
            assert app.last_since == look["since"]

            assert app.changed_since() == unchanged
            assert daemon.last("look").params == {"app": pid, "since": look["since"]}
            assert unchanged["unchanged"] is True

            # Each answer's own token becomes the baseline, so a loop needs no bookkeeping.
            assert app.changed_since()["diff"] == diff["diff"]
            assert daemon.last("look").params == {"app": pid, "since": unchanged["since"]}
            assert app.last_since == diff["since"]

            # A change check does not name the process, and must not lose the one already held.
            assert app.app_selector == pid
        finally:
            daemon.stop()

    def test_reads_a_debug_look_and_a_full_fallback(self) -> None:
        look = socket_fixture("socket-look-calculator-macos.json")
        # The fallback's form is pinned for the daemon by schema/fixtures/look-since-responses.json.
        fallback: Result = json.loads(schema_fixture("look-since-responses.json")["baselineExpired"])
        daemon, axon = connect_to(
            socket_health(),
            lambda received: fallback
            if "since" in received.params
            else {"format": "debug", "observation": look},
        )
        try:
            app = axon.app("Calculator")
            app.look(format="debug")
            assert app.last_since == look["since"]
            assert app.app_selector == str(look["app"]["processIdentifier"])
            assert app.changed_since() == fallback
            assert app.last_since == fallback["since"]
        finally:
            daemon.stop()

    def test_pins_the_process_the_first_look_observed(self) -> None:
        look = socket_fixture("socket-look-calculator-macos.json")
        pid: int = look["app"]["processIdentifier"]
        daemon, axon = connect_to(socket_health(), lambda _: look)
        try:
            app = axon.app("Calculator")
            assert app.app_selector == "Calculator"
            app.look()
            assert app.app_selector == str(pid)
            app.click("button:7")
            assert daemon.last("click").params["target"] == {
                "app": str(pid),
                "name": "button:7",
            }
        finally:
            daemon.stop()

    def test_a_change_check_needs_a_token_to_check_against(self) -> None:
        daemon, axon = connect_to(socket_health())
        try:
            with pytest.raises(AxonError, match="needs a since token or a prior look"):
                axon.app("Safari").changed_since()
        finally:
            daemon.stop()

    def test_each_wrapper_sends_the_params_its_tool_declares(self) -> None:
        daemon, axon = connect_to(socket_health(), lambda _: {})
        try:
            app = axon.app("Safari")
            target = {"app": "Safari", "name": "field:Search"}

            app.type("field:Search", "axon")
            assert daemon.last("type").params == {"target": target, "value": "axon"}

            app.invoke("field:Search", "AXPress")
            assert daemon.last("invoke").params == {"target": target, "name": "AXPress"}

            app.key("cmd+s", deliveryPolicy="foregroundPermitted")
            assert daemon.last("keyboard").params == {
                "app": "Safari",
                "key": "cmd+s",
                "deliveryPolicy": "foregroundPermitted",
            }

            app.text("hello")
            assert daemon.last("keyboard").params == {"app": "Safari", "text": "hello"}

            app.wait_for_value("field:Search", equals="axon", timeoutMs=1000)
            assert daemon.last("wait_for_value").params == {
                "target": target,
                "equals": "axon",
                "timeoutMs": 1000,
            }

            app.wait_for_stability(condition="changed")
            assert daemon.last("wait_for_stability").params == {
                "app": "Safari",
                "condition": "changed",
            }

            app.find({"role": "AXButton"})
            assert daemon.last("find").params == {"app": "Safari", "locator": {"role": "AXButton"}}
        finally:
            daemon.stop()

    def test_drag_names_both_ends_and_is_refused_where_no_daemon_serves_it(self) -> None:
        daemon, axon = connect_to(socket_health(), lambda _: {})
        try:
            app = axon.app("Safari")
            with pytest.raises(AxonError, match='"drag" is not available on macos'):
                app.drag("row:1", "row:4")

            axon.raw.platform = None  # without a platform the client sends every call
            app.drag("row:1", "row:4")
            assert daemon.last("drag").params == {
                "from": {"app": "Safari", "name": "row:1"},
                "to": {"app": "Safari", "name": "row:4"},
            }
        finally:
            daemon.stop()

    def test_scroll_names_a_target_only_when_one_is_given(self) -> None:
        daemon, axon = connect_to(socket_health(), lambda _: {})
        try:
            app = axon.app("Safari")
            app.scroll(deltaY=-240)
            assert daemon.last("scroll").params == {"app": "Safari", "deltaY": -240}
            app.scroll("list:Results")
            assert daemon.last("scroll").params == {
                "app": "Safari",
                "target": {"app": "Safari", "name": "list:Results"},
            }
        finally:
            daemon.stop()
