//! The public tools, in the order every facade lists them.
//!
//! Generated clients, MCP tool lists and `docs/tool-surface.md` all follow from these declarations.
//! After a change, run `scripts/check-tool-surface --write`.

use crate::{Availability, Param, Tool};

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "capture_screen",
            description: "Capture the user-authorized desktop ScreenCast source. The selected source is not associated with any application.",
            params: vec![
                Param::boolean("reauthorize", "Ignore any stored restore token and request fresh portal authorization. The token is replaced only after ScreenCast Start succeeds.").default(false),
            ],
            cli_usage: None,
            exactly_one_of: &[],
            availability: Availability::LINUX,
        },
        Tool {
            name: "look",
            description: "Observe Axon's current surface: no app lists apps, app captures state, a semantic target pages children, and since returns a change check. On macOS the observation also carries app.menuBars: the menu bar, whose items are named menu/<menu>/<item>, and the application's status items. An observation whose note is no-windows means the application is running with no window open; its menu bars are still there, so open a window by invoking a menu item such as menu/file/new before acting.",
            params: vec![
                Param::string("app", "Bundle id, pid, app name, or partial app name. Omit with target to list apps."),
                Param::element("target", "App-scoped semantic name returned by a prior look; pages that element's children."),
                Param::string("since", "The since token from a prior look response. Returns what changed in the app's windows since then instead of a tree. macOS only."),
                Param::boolean("screenshot", "Include a downscaled window screenshot with a full app observation. Defaults to true; since change checks and semantic-target child pages are always imageless.").default(true),
                Param::boolean("screenText", "OCR visible text from the app window screenshot and include it as organized screenText. Defaults to false.").default(false),
                Param::boolean("tree", "Include the nested AX tree for app observations. Defaults to true for observation format and false for debug format."),
                Param::integer("offset", "Zero-based, nonnegative child offset for a semantic target. Defaults to 0.").default(0).minimum(0),
                Param::integer("limit", "Nonnegative maximum children for a semantic target. Defaults to Axon's sibling page size; 0 requests all remaining children when all is true.").minimum(0),
                Param::boolean("direct", "For semantic targets, return only direct children without recursively capturing descendants.").default(false),
                Param::integer("childDepth", "Nonnegative initial child depth for app observations. Use 0 to retain top-level windows only and page children by semantic target.").minimum(0),
                Param::integer("depth", "Nonnegative maximum tree depth to display for app observations, with windows at depth 0.").minimum(0),
                Param::boolean("all", "For no-target app lists, include all running processes. For direct semantic child requests, include all direct children."),
                Param::string("format", "Output format: observation or debug. Defaults to observation; use debug only when diagnosing Axon internals.").accepted(&["observation", "debug"]),
                Param::boolean("frames", "Include frames in observation output. Defaults to false.").default(false),
            ],
            cli_usage: Some("axon look [app | target-json] [--since snapshot-id] [--no-screenshot] [--screen-text] [--frames] [--json] [--details] [--debug] [--no-tree] [--offset n] [--limit n] [--depth n]"),
            exactly_one_of: &[],
            availability: Availability::ALL,
        },
        Tool {
            name: "navigate",
            description: "Navigate the active tab of a supported browser through its application scripting dictionary and verify the URL by read-back once the tab settles.",
            params: vec![
                Param::string("app", "Safari or Google Chrome, by name or exact bundle identifier.").required(),
                Param::string("url", "Absolute http or https URL, limited to 8192 bytes.").required(),
            ],
            cli_usage: None,
            exactly_one_of: &[],
            availability: Availability::MAC,
        },
        Tool {
            name: "windows",
            description: "Enumerate browser windows authoritatively through the supported app's scripting dictionary and cross-check them against AX when available.",
            params: vec![
                Param::string("app", "Safari or Google Chrome, by name or exact bundle identifier.").required(),
            ],
            cli_usage: None,
            exactly_one_of: &[],
            availability: Availability::MAC,
        },
        Tool {
            name: "tabs",
            description: "Enumerate browser tabs authoritatively through the supported app's scripting dictionary.",
            params: vec![
                Param::string("app", "Safari or Google Chrome, by name or exact bundle identifier.").required(),
                Param::integer("window", "Optional one-based window index from windows()."),
            ],
            cli_usage: None,
            exactly_one_of: &[],
            availability: Availability::MAC,
        },
        Tool {
            name: "find",
            description: "Resolve an AX locator against a fresh app snapshot.",
            params: vec![
                Param::string("app", "Bundle id, pid, exact app name, or partial app name.").required(),
                Param::locator("locator", "AX locator with role, subrole, label, title, value, description, identifier, actions, and ancestors.").required(),
            ],
            cli_usage: Some("axon find <app> '<locator-json>'"),
            exactly_one_of: &[],
            availability: Availability::ALL,
        },
        Tool {
            name: "wait_for_value",
            description: "Poll readable accessibility state from an app-scoped semantic name until a contains, equals, or regex predicate holds, or a bounded timeout reports the last observed state.",
            params: vec![
                Param::element("target", "App-scoped semantic name target returned by look.").required(),
                Param::string("contains", "Succeed when any readable field contains this text."),
                Param::string("equals", "Succeed when any readable field exactly equals this text."),
                Param::string("matches", "Succeed when any readable field matches this regular expression."),
                Param::integer("timeoutMs", "Maximum time to poll before returning a failed timeout result. Defaults to 5000 ms and is capped at 60000 ms.").default(5_000),
                Param::integer("intervalMs", "Delay between polls. Defaults to 100 ms and is capped by the remaining timeout.").default(100),
            ],
            cli_usage: Some("axon wait_for_value '<target-json>' (--contains text | --equals text | --matches regex) [--timeout-ms n] [--interval-ms n]"),
            exactly_one_of: &[],
            availability: Availability::ALL,
        },
        Tool {
            name: "wait_for_stability",
            description: "Poll full app observations until the accessibility surface remains unchanged for a stability window or changes from its initial state; timeout returns the final observation.",
            params: vec![
                Param::string("app", "Bundle id, pid, exact app name, or partial app name.").required(),
                Param::string("condition", "stable waits for an unchanged stability window; changed waits for an observable app, tree, or focus change.").default("stable"),
                Param::integer("stableMs", "Required unchanged duration for the stable condition. Defaults to 300 ms and is capped at 10000 ms.").default(300),
                Param::integer("timeoutMs", "Maximum wait. Defaults to 5000 ms and is capped at 60000 ms.").default(5_000),
                Param::integer("intervalMs", "Delay between observations. At least 10 ms and capped by the remaining timeout.").default(100),
            ],
            cli_usage: Some("axon wait_for_stability <app> [--condition stable|changed] [--stable-ms n] [--timeout-ms n] [--interval-ms n]"),
            exactly_one_of: &[],
            availability: Availability::ALL,
        },
        Tool {
            name: "permit",
            description: "Ask macOS to show the Accessibility permission prompt for the running Axon daemon identity.",
            params: vec![
            ],
            cli_usage: Some("axon permit"),
            exactly_one_of: &[],
            availability: Availability::MAC,
        },
        Tool {
            name: "click",
            description: "Click an app-scoped semantic element name, explicit point, or text location.",
            params: vec![
                Param::pointer("target", "Target to click.").required(),
                Param::delivery_policy(),
            ],
            cli_usage: Some("axon click [--foreground] <target-json>"),
            exactly_one_of: &[],
            availability: Availability::ALL,
        },
        Tool {
            name: "type",
            description: "Fill a writable field by setting AXValue directly on a target, avoiding focus and keystroke timing races.",
            params: vec![
                Param::element("target", "App-scoped semantic name target for the writable field.").required(),
                Param::string("value", "New string value.").required(),
                Param::delivery_policy(),
            ],
            cli_usage: Some("axon type [--foreground] <target-json> <value>"),
            exactly_one_of: &[],
            availability: Availability::ALL,
        },
        Tool {
            name: "keyboard",
            description: "Post keyboard input for shortcuts, special keys, or raw text when field-level type is not the right intent.",
            params: vec![
                Param::string("text", "Arbitrary text to enter exactly as provided."),
                Param::string("key", "Recognized key or keystroke, for example End, Return, or cmd+shift+p. Unknown names are rejected."),
                Param::string("app", "Application that receives the input. Required for background delivery; without it only foregroundPermitted can reach the frontmost app."),
                Param::delivery_policy(),
            ],
            cli_usage: Some("axon keyboard [--app app] [--foreground] (--text text | --key keystroke)"),
            exactly_one_of: &["text", "key"],
            availability: Availability::ALL,
        },
        Tool {
            name: "scroll",
            description: "Scroll by deltaX and deltaY, or set both to 0 to bring a semantic target into view. On macOS a nonzero delta posts wheel events at the target, or at the center of app's focused window; they have no background rung, so they refuse under backgroundOnly and need foregroundPermitted. On Windows scroll requires a semantic target and runs in the background. success is true only when a changed scroll position was read back, which only a nonzero delta on Windows does; otherwise look again to see the result.",
            params: vec![
                Param::pointer("target", "Optional target to scroll or resolve into view."),
                Param::string("app", "Application whose focused window is scrolled when there is no target, or that owns a point target. On macOS foregroundPermitted activates it for a nonzero delta, then attempts to restore the previous app and the pointer; foreground.restored and foreground.pointerRestored in the result report whether that worked, and a failed restoration does not fail the scroll."),
                Param::number("deltaX", "Horizontal scroll delta in pixels. Defaults to 0.").default(0),
                Param::number("deltaY", "Vertical scroll delta in pixels. Defaults to -120.").default(-120),
                Param::delivery_policy(),
            ],
            cli_usage: Some("axon scroll [--app app] [--target target-json] [--dx n] [--dy n]"),
            exactly_one_of: &[],
            availability: Availability::MAC_AND_WINDOWS,
        },
        Tool {
            name: "drag",
            description: "Drag from one semantic name, explicit point, or text location to another. Pointer dispatch and verified semantic outcome are reported separately.",
            params: vec![
                Param::pointer("from", "Starting semantic name, point, or text location.").required(),
                Param::pointer("to", "Ending semantic name, point, or text location.").required(),
                Param::string("app", "Application that owns the drag, and the app foregroundPermitted activates and restores. Background delivery needs it where a backend has a background pointer rung; macOS has none, so a drag there refuses under backgroundOnly with or without it."),
                Param::integer("durationMs", "Optional drag duration in milliseconds. The pointer path still emits threshold and intermediate drag events."),
                Param::delivery_policy(),
            ],
            cli_usage: Some("axon drag [--app app] [--duration-ms n] [--foreground] <from-json> <to-json>"),
            exactly_one_of: &[],
            availability: Availability::NONE,
        },
        Tool {
            name: "invoke",
            description: "Invoke a named accessibility action on an app-scoped semantic element name.",
            params: vec![
                Param::element("target", "App-scoped semantic name target.").required(),
                Param::string("name", "Accessibility action name, for example AXPress or AXShowMenu.").required(),
                Param::delivery_policy(),
            ],
            cli_usage: Some("axon invoke [--foreground] <target-json> <action-name>"),
            exactly_one_of: &[],
            availability: Availability::ALL,
        },
    ]
}
