import { describe, expect, test } from "bun:test";
import { Axon, AxonRpcError } from "../src/client.js";
import { SocketTransport } from "../src/transport.js";
import { schemaProductVersion } from "../src/generated.js";
import {
  FakeDaemon, fixture, ok, rpcError, socketFixture, socketHealth, type ReceivedRequest,
} from "./daemon.js";

type Result = Record<string, unknown>;
type Route = (request: ReceivedRequest) => Result | undefined;

/** A daemon that answers `health` from a fixture and routes tools through `route`. */
async function connectTo(
  health: Record<string, unknown>,
  route: Route = () => ({}),
  options: { warn?: (message: string) => void } = {},
) {
  const daemon = await FakeDaemon.start((received) =>
    ok(received.id, received.method === "health" ? health : route(received) ?? {}));
  const axon = await Axon.connect({
    transport: new SocketTransport({ socketPath: daemon.path }),
    warn: options.warn ?? (() => {}),
  });
  return { daemon, axon };
}

test("the recorded health lists exactly the capabilities the schema knows", () => {
  const schema = fixture<{ $defs: { knownCapabilities: { enum: string[] } } }>("../health-v1.schema.json");
  const recorded = socketHealth().capabilities as { capability: string }[];
  expect(recorded.map((entry) => entry.capability)).toEqual(schema.$defs.knownCapabilities.enum);
});

describe("connect", () => {
  test("reports the daemon version and platform after a health handshake", async () => {
    const { daemon, axon } = await connectTo(socketHealth({ version: schemaProductVersion }));
    try {
      expect(daemon.only.method).toBe("health");
      expect(axon.version).toBe(schemaProductVersion);
      expect(axon.health.platform).toBe("macos");
    } finally {
      await daemon.stop();
    }
  });

  test("warns without failing when the daemon version differs from the schema", async () => {
    const warnings: string[] = [];
    const { daemon, axon } = await connectTo(
      socketHealth({ version: "0.0.1" }), () => ({}), { warn: (message) => warnings.push(message) },
    );
    try {
      expect(axon.version).toBe("0.0.1");
      expect(warnings).toHaveLength(1);
      expect(warnings[0]).toContain(schemaProductVersion);
      expect(warnings[0]).toContain("0.0.1");
    } finally {
      await daemon.stop();
    }
  });

  test("refuses to hand back a client when the daemon reports itself unready", async () => {
    const unready = socketHealth({
      ready: false,
      session: { interactive: true, graphical: false, reason: "no-display", detail: "No graphical session is available" },
    });
    const daemon = await FakeDaemon.start((received) => ok(received.id, unready));
    try {
      await expect(Axon.connect({
        transport: new SocketTransport({ socketPath: daemon.path }),
      })).rejects.toThrow(/not ready: No graphical session is available/);
    } finally {
      await daemon.stop();
    }
  });

  test("names an ungranted permission at connect rather than leaving it to a later refusal", async () => {
    const warnings: string[] = [];
    const { daemon } = await connectTo(
      socketHealth({
        version: schemaProductVersion,
        permissions: [
          { name: "accessibility", granted: false, reason: "accessibility-not-granted" },
          { name: "screenRecording", granted: true },
        ],
      }),
      () => ({}),
      { warn: (message) => warnings.push(message) },
    );
    try {
      expect(warnings.join("\n")).toMatch(/not granted accessibility/);
    } finally {
      await daemon.stop();
    }
  });

  test("explains an unreachable daemon rather than surfacing a socket error", async () => {
    await expect(Axon.connect({ socketPath: "/tmp/axon-ts-test-absent.sock" }))
      .rejects.toThrow(/daemon is not running or could not be reached/);
  });
});

describe("errors and refusals", () => {
  test("throws on a JSON-RPC error", async () => {
    const daemon = await FakeDaemon.start((received) => received.method === "health"
      ? ok(received.id, socketHealth({ version: schemaProductVersion }))
      : rpcError(received.id, -32602, "click requires a target"));
    try {
      const axon = await Axon.connect({
        transport: new SocketTransport({ socketPath: daemon.path }), warn: () => {},
      });
      const failure = axon.app("Safari").click("checkout/submit");
      await expect(failure).rejects.toThrow(AxonRpcError);
      await expect(failure).rejects.toThrow(/-32602.*click requires a target/);
    } finally {
      await daemon.stop();
    }
  });

  test("returns a refusal as an ordinary result", async () => {
    const refusal = fixture<{ cases: Result[] }>("delivery/results.json").cases
      .find((entry: Result) => entry.refusal !== null)!;
    const { daemon, axon } = await connectTo(socketHealth({ version: schemaProductVersion }), () => refusal);
    try {
      const result = await axon.app("Safari").click("checkout/submit");
      expect(result.dispatchSuccess).toBe(false);
      expect(result.refusal).toEqual(refusal.refusal as never);
    } finally {
      await daemon.stop();
    }
  });
});

describe("app handle state", () => {
  test("pins the observed process and chains recorded change checks", async () => {
    // The same recordings the Python SDK's fake replays. A handle that reads the daemon's own
    // response correctly here reads it correctly there, and neither can drift onto a shape the
    // other invented.
    const look = socketFixture<{ app: { processIdentifier: number }; since: string }>(
      "socket-look-calculator-macos.json",
    );
    const unchanged = socketFixture<{ unchanged: true; since: string }>("socket-look-since-unchanged-macos.json");
    const diff = socketFixture<{ diff: object; since: string }>("socket-look-since-diff-macos.json");
    const pid = String(look.app.processIdentifier);
    const { daemon, axon } = await connectTo(socketHealth({ version: schemaProductVersion }), (received) => {
      if (received.params.since === undefined) return look;
      return received.params.since === unchanged.since ? diff : unchanged;
    });
    try {
      const app = axon.app("Calculator");
      expect(app.appSelector).toBe("Calculator");
      await app.look({ screenshot: false });
      expect(app.lastSince).toBe(look.since);
      // The name resolved to a process; every later call names that process instead.
      expect(app.appSelector).toBe(pid);

      expect(await app.changedSince()).toEqual(unchanged);
      expect(unchanged.unchanged).toBe(true);
      expect(daemon.last("look").params).toEqual({ app: pid, since: look.since });

      // Each answer's own token becomes the baseline, so a loop needs no bookkeeping.
      expect((await app.changedSince()).diff).toEqual(diff.diff);
      expect(daemon.last("look").params).toEqual({ app: pid, since: unchanged.since });
      expect(app.lastSince).toBe(diff.since);
      // A change check does not name the process, and must not lose the one already held.
      expect(app.appSelector).toBe(pid);

      await app.changedSince("obs-explicit");
      expect(daemon.last("look").params.since).toBe("obs-explicit");
    } finally {
      await daemon.stop();
    }
  });

  test("reads a debug look and a full fallback", async () => {
    const look = socketFixture<{ app: { processIdentifier: number }; since: string }>(
      "socket-look-calculator-macos.json",
    );
    // The fallback's form is pinned for the daemon by schema/fixtures/look-since-responses.json.
    const fallback = JSON.parse(
      fixture<{ baselineExpired: string }>("look-since-responses.json").baselineExpired,
    ) as Result & { since: string };
    const { daemon, axon } = await connectTo(
      socketHealth({ version: schemaProductVersion }),
      (received) => received.params.since === undefined ? { format: "debug", observation: look } : fallback,
    );
    try {
      const app = axon.app("Calculator");
      await app.look({ format: "debug" });
      expect(app.lastSince).toBe(look.since);
      expect(app.appSelector).toBe(String(look.app.processIdentifier));
      expect(await app.changedSince()).toEqual(fallback);
      expect(app.lastSince).toBe(fallback.since);
    } finally {
      await daemon.stop();
    }
  });

  test("asks for a look before it can report what changed", async () => {
    const { daemon, axon } = await connectTo(socketHealth({ version: schemaProductVersion }));
    try {
      await expect(axon.app("Safari").changedSince())
        .rejects.toThrow(/needs a since token or a prior look/);
      expect(daemon.received.map((r) => r.method)).toEqual(["health"]);
    } finally {
      await daemon.stop();
    }
  });

  test("maps each wrapper onto exactly one socket call", async () => {
    const { daemon, axon } = await connectTo(socketHealth({ version: schemaProductVersion }));
    try {
      const app = axon.app("Safari");
      await app.type("form/email", "ada@example.com");
      expect(daemon.last("type").params).toEqual({
        target: { app: "Safari", name: "form/email" }, value: "ada@example.com",
      });

      await app.waitForValue("status", { contains: "Done", timeoutMs: 2_000 });
      expect(daemon.last("wait_for_value").params).toEqual({
        contains: "Done", timeoutMs: 2_000, target: { app: "Safari", name: "status" },
      });

      await app.waitForStability();
      expect(daemon.last("wait_for_stability").params).toEqual({ app: "Safari" });

      await app.key("cmd+s");
      expect(daemon.last("keyboard").params).toEqual({ app: "Safari", key: "cmd+s" });

      await app.invoke("row/first", "AXPress");
      expect(daemon.last("invoke").params).toEqual({
        target: { app: "Safari", name: "row/first" }, name: "AXPress",
      });

      // Nine wrapper calls, nine requests: the SDK never polls on the client side.
      expect(daemon.received).toHaveLength(6);
    } finally {
      await daemon.stop();
    }
  });
});

describe("platform availability", () => {
  test("refuses a tool the connected platform does not advertise, before the call", async () => {
    const { daemon, axon } = await connectTo(socketHealth({ version: schemaProductVersion }));
    try {
      expect(axon.supports("navigate")).toBe(true);
      expect(axon.supports("capture_screen")).toBe(false);
      expect(axon.supports("drag")).toBe(false); // no daemon serves it
      await expect(axon.raw.capture_screen()).rejects.toThrow(/not available on macos/);
      expect(daemon.received.map((r) => r.method)).toEqual(["health"]);
    } finally {
      await daemon.stop();
    }
  });

  test("reads availability from the connected platform, not the host", async () => {
    const { daemon, axon } = await connectTo(
      socketHealth({ platform: "linux", version: schemaProductVersion }),
    );
    try {
      expect(axon.supports("capture_screen")).toBe(true);
      expect(axon.supports("navigate")).toBe(false);
      await expect(axon.raw.navigate({ app: "Safari", url: "https://example.com" }))
        .rejects.toThrow(/not available on linux/);
    } finally {
      await daemon.stop();
    }
  });
});
