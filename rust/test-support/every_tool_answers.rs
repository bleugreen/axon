//! The contract each daemon's tests hold its router to: a tool the daemon lists answers a call that
//! gives only what the tool's declaration demands, whichever declared alternative the call picks.
//!
//! A refusal under the delivery policy is an answer. A JSON-RPC error is not.

use axon_core::{
    JsonRpcId, JsonRpcRequest, JsonRpcResponse, ToolBackend, backend_tools, validate_tools_call,
};
use serde_json::{Value, json};

/// Tools the daemon answers before its router. Each has its own test of a minimal call through the
/// daemon's dispatch.
const ANSWERED_BEFORE_THE_ROUTER: &[(ToolBackend, &str)] = &[
    // Shows the Accessibility prompt: `a_minimal_permit_call_prompts_and_answers`.
    (ToolBackend::Mac, "permit"),
    // Waits on the desktop portal: `a_minimal_capture_screen_call_is_dispatched_and_answers`.
    (ToolBackend::Linux, "capture_screen"),
];

/// Declared alternatives that one daemon refuses.
const REFUSED_ALTERNATIVES: &[(ToolBackend, &str, &str)] = &[
    // Windows scrolls only a target. One schema serves every platform, so it cannot say so, and the
    // tool's description does.
    (ToolBackend::Windows, "scroll", "app"),
];

/// Sends every tool `backend` lists its `minimal_calls`, validated as a facade validates them.
///
/// A tool that declares alternatives needs one call for each, giving that alternative alone.
pub fn check(
    backend: ToolBackend,
    minimal_calls: impl Fn(&str) -> Vec<Value>,
    mut send: impl FnMut(JsonRpcRequest) -> Option<JsonRpcResponse>,
) {
    let tools = backend_tools(backend).unwrap();
    let excepted = ANSWERED_BEFORE_THE_ROUTER.iter().copied().chain(
        REFUSED_ALTERNATIVES
            .iter()
            .map(|(on, name, _)| (*on, *name)),
    );
    for (_, name) in excepted.filter(|(on, _)| *on == backend) {
        assert!(
            tools.iter().any(|tool| tool["name"] == name),
            "{name} is excepted but not listed"
        );
    }
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        if ANSWERED_BEFORE_THE_ROUTER.contains(&(backend, name)) {
            continue;
        }
        let calls = minimal_calls(name);
        assert!(
            !calls.is_empty(),
            "{name} is listed, so this test needs a call to it"
        );
        let schema = &tool["inputSchema"];
        let required = required(schema);
        let mut untried = alternatives(schema);
        for arguments in calls {
            let given: Vec<&String> = arguments
                .as_object()
                .unwrap()
                .keys()
                .filter(|key| !required.contains(&key.as_str()))
                .collect();
            let refused = match given[..] {
                [] => false,
                [alternative] if untried.contains(&alternative.as_str()) => {
                    untried.retain(|name| name != alternative);
                    REFUSED_ALTERNATIVES.contains(&(backend, name, alternative.as_str()))
                }
                _ => panic!("{name} {arguments} gives more than the declaration demands"),
            };
            let call =
                validate_tools_call(backend, Some(json!({"name": name, "arguments": arguments})))
                    .unwrap_or_else(|error| {
                        panic!("{name} {arguments} is not a valid call: {error:?}")
                    });
            let response = send(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(1)),
                call.socket_method,
                Some(call.arguments),
            ));
            let answered = matches!(response, Some(JsonRpcResponse::Success(_)));
            assert!(
                answered != refused,
                "{name} {arguments} should be {}: {response:?}",
                if refused { "refused" } else { "answered" }
            );
        }
        assert!(
            untried.is_empty(),
            "{name} also declares {untried:?}, so this test needs a call giving each"
        );
    }
}

fn required(schema: &Value) -> Vec<&str> {
    schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// The parameters of the schema's exactly-one-of and at-least-one-of groups.
fn alternatives(schema: &Value) -> Vec<&str> {
    ["oneOf", "anyOf"]
        .into_iter()
        .filter_map(|keyword| schema[keyword].as_array())
        .flatten()
        .flat_map(required)
        .collect()
}
