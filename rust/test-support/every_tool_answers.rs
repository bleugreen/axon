//! The contract each daemon's tests hold its router to: a tool the daemon lists answers a call that
//! gives only what the tool's declaration demands.
//!
//! A refusal under the delivery policy is an answer. A JSON-RPC error is not.

use axon_core::{
    JsonRpcId, JsonRpcRequest, JsonRpcResponse, ToolBackend, backend_tools, validate_tools_call,
};
use serde_json::Value;

/// Tools the daemon answers before its router. Each has its own test of a minimal call through the
/// daemon's dispatch.
const ANSWERED_BEFORE_THE_ROUTER: &[(ToolBackend, &str)] = &[
    // Shows the Accessibility prompt: `a_minimal_permit_call_prompts_and_answers`.
    (ToolBackend::Mac, "permit"),
    // Waits on the desktop portal: `a_minimal_capture_screen_call_is_dispatched_and_answers`.
    (ToolBackend::Linux, "capture_screen"),
];

/// Parameters a daemon needs although the declaration leaves them optional.
const NEEDED_BUT_OPTIONAL: &[(&str, &str)] = &[
    // macOS takes a target or an app and Windows only a target, and one schema serves both.
    ("scroll", "target"),
];

/// Sends every tool `backend` lists its `minimal_arguments`, validated as a facade validates them.
pub fn check(
    backend: ToolBackend,
    minimal_arguments: impl Fn(&str) -> Option<Value>,
    mut send: impl FnMut(JsonRpcRequest) -> Option<JsonRpcResponse>,
) {
    let tools = backend_tools(backend).unwrap();
    for (_, name) in ANSWERED_BEFORE_THE_ROUTER
        .iter()
        .filter(|(on, _)| *on == backend)
    {
        assert!(
            tools.iter().any(|tool| tool["name"] == *name),
            "{name} is excepted but not listed"
        );
    }
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        if ANSWERED_BEFORE_THE_ROUTER.contains(&(backend, name)) {
            continue;
        }
        let arguments = minimal_arguments(name)
            .unwrap_or_else(|| panic!("{name} is listed, so this test needs a call to it"));
        for key in arguments.as_object().unwrap().keys() {
            assert!(
                demands(&tool["inputSchema"], key)
                    || NEEDED_BUT_OPTIONAL.contains(&(name, key.as_str())),
                "{name} does not demand {key}, so a minimal call must not give it"
            );
        }
        let call = validate_tools_call(
            backend,
            Some(serde_json::json!({"name": name, "arguments": arguments})),
        )
        .unwrap_or_else(|error| panic!("{name} {arguments} is not a valid call: {error:?}"));
        let response = send(JsonRpcRequest::new(
            Some(JsonRpcId::Integer(1)),
            call.socket_method,
            Some(call.arguments),
        ));
        assert!(
            matches!(response, Some(JsonRpcResponse::Success(_))),
            "{name} is listed but refused {arguments}: {response:?}"
        );
    }
}

/// Whether the schema requires `key`, outright or as one member of an exactly-one-of group.
fn demands(schema: &Value, key: &str) -> bool {
    let requires = |schema: &Value| {
        schema["required"]
            .as_array()
            .is_some_and(|required| required.iter().any(|name| name == key))
    };
    requires(schema)
        || schema["oneOf"]
            .as_array()
            .is_some_and(|branches| branches.iter().any(requires))
}
