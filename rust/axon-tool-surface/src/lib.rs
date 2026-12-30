//! The source of truth for Axon's public tool surface, and the renderer of what is generated from it.
//!
//! This is a crate of its own because `axon-core` embeds the rendered `schema/tool-surface-v1.json`
//! at compile time: the daemons read the artifact, and only `scripts/check-tool-surface` runs this.

mod schema;
mod targets;
mod tools;

pub use schema::{artifact, render_artifact};
pub use tools::tools;

use serde_json::{Value, json};

/// Which daemons serve a tool. A facade lists exactly the tools its own daemon serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Availability {
    pub mac: bool,
    pub windows: bool,
    pub linux: bool,
}

impl Availability {
    pub const NONE: Self = Self {
        mac: false,
        windows: false,
        linux: false,
    };
    pub const ALL: Self = Self {
        mac: true,
        windows: true,
        linux: true,
    };
    pub const MAC: Self = Self {
        mac: true,
        ..Self::NONE
    };
    pub const LINUX: Self = Self {
        linux: true,
        ..Self::NONE
    };
    pub const MAC_AND_WINDOWS: Self = Self {
        linux: false,
        ..Self::ALL
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    String,
    Boolean,
    Integer,
    Number,
    Locator,
    /// A target naming an element.
    Element,
    /// A target naming an element, a point, or visible text.
    Pointer,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub name: &'static str,
    pub kind: ParamKind,
    pub description: &'static str,
    pub required: bool,
    pub default: Option<Value>,
    pub accepted: &'static [&'static str],
    pub minimum: Option<i64>,
}

impl Param {
    fn new(name: &'static str, kind: ParamKind, description: &'static str) -> Self {
        Self {
            name,
            kind,
            description,
            required: false,
            default: None,
            accepted: &[],
            minimum: None,
        }
    }

    fn string(name: &'static str, description: &'static str) -> Self {
        Self::new(name, ParamKind::String, description)
    }

    fn boolean(name: &'static str, description: &'static str) -> Self {
        Self::new(name, ParamKind::Boolean, description)
    }

    fn integer(name: &'static str, description: &'static str) -> Self {
        Self::new(name, ParamKind::Integer, description)
    }

    fn number(name: &'static str, description: &'static str) -> Self {
        Self::new(name, ParamKind::Number, description)
    }

    fn locator(name: &'static str, description: &'static str) -> Self {
        Self::new(name, ParamKind::Locator, description)
    }

    fn element(name: &'static str, description: &'static str) -> Self {
        Self::new(name, ParamKind::Element, description)
    }

    fn pointer(name: &'static str, description: &'static str) -> Self {
        Self::new(name, ParamKind::Pointer, description)
    }

    /// The one public control over what an action may do to the session, shared verbatim by every
    /// tool that can change it.
    fn delivery_policy() -> Self {
        Self::string(
            "deliveryPolicy",
            "backgroundOnly (default) forbids activation, focus changes, real pointer movement, global keyboard input, and the clipboard, and returns a structured refusal instead. foregroundPermitted allows this one action to escalate; it is never inherited by later actions.",
        )
        .default("backgroundOnly")
    }

    fn required(mut self) -> Self {
        self.required = true;
        self
    }

    fn default(mut self, value: impl Into<Value>) -> Self {
        self.default = Some(value.into());
        self
    }

    fn accepted(mut self, values: &'static [&'static str]) -> Self {
        self.accepted = values;
        self
    }

    fn minimum(mut self, value: i64) -> Self {
        self.minimum = Some(value);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    /// Both the public name and the daemon's socket method.
    pub name: &'static str,
    pub description: &'static str,
    pub params: Vec<Param>,
    /// The macOS CLI's usage line, for a tool that CLI has a verb for.
    pub cli_usage: Option<&'static str>,
    /// Parameters of which a call must give exactly one.
    pub exactly_one_of: &'static [&'static str],
    pub availability: Availability,
}

/// One `name(param, optional?)` line per tool, as `docs/tool-surface.md` shows them.
pub fn signature_block() -> String {
    let lines: Vec<String> = tools()
        .iter()
        .map(|tool| {
            let params: Vec<String> = tool
                .params
                .iter()
                .map(|param| format!("{}{}", param.name, if param.required { "" } else { "?" }))
                .collect();
            format!("{}({})", tool.name, params.join(", "))
        })
        .collect();
    lines.join("\n")
}

/// The usage lines the Swift CLI prints, as Swift source.
///
/// The JSON artifact does not carry them, and `axon help` has to work with no file beside it.
pub fn render_swift_usage() -> String {
    let lines: String = tools()
        .iter()
        .filter_map(|tool| tool.cli_usage)
        .map(|usage| {
            assert!(
                !usage.contains(['"', '\\']),
                "usage needs Swift escaping: {usage}"
            );
            format!("        \"{usage}\",\n")
        })
        .collect();
    format!(
        "// Generated by scripts/check-tool-surface --write from rust/axon-tool-surface. Do not edit.\n\
         //\n\
         // A temporary bridge for the Swift CLI's help text, not a lasting second output: axn/318\n\
         // deletes this file and its generator together with the Swift CLI.\n\
         enum ToolUsage {{\n    static let lines = [\n{lines}    ]\n}}\n"
    )
}

fn availability_json(availability: Availability) -> Value {
    json!({
        "mac": availability.mac,
        "windows": availability.windows,
        "linux": availability.linux,
    })
}
