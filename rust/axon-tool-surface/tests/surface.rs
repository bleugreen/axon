use axon_tool_surface::{Availability, artifact, signature_block, tools};
use serde_json::{Value, json};
use std::path::Path;

fn input_schema(name: &str) -> Value {
    artifact()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("no tool {name}"))["inputSchema"]
        .clone()
}

#[test]
fn every_tool_declares_which_daemons_serve_it() {
    const ALL: Availability = Availability::ALL;
    const MAC: Availability = Availability::MAC;
    let declared: Vec<_> = tools()
        .iter()
        .map(|tool| (tool.name, tool.availability))
        .collect();
    assert_eq!(
        declared,
        [
            ("capture_screen", Availability::LINUX),
            ("look", ALL),
            ("navigate", MAC),
            ("windows", MAC),
            ("tabs", MAC),
            ("wait_for_value", ALL),
            ("wait_for_stability", ALL),
            ("permit", MAC),
            ("click", ALL),
            ("type", ALL),
            ("keyboard", ALL),
            ("scroll", Availability::MAC_AND_WINDOWS),
            ("drag", Availability::NONE),
            ("invoke", ALL),
        ]
    );
}

#[test]
fn exactly_the_mutating_tools_take_a_delivery_policy() {
    let tools = tools();
    let mutating: Vec<_> = tools
        .iter()
        .filter_map(|tool| {
            let policy = tool.params.iter().find(|p| p.name == "deliveryPolicy")?;
            assert!(!policy.required, "{}", tool.name);
            assert_eq!(policy.default, Some(json!("backgroundOnly")));
            Some(tool.name)
        })
        .collect();
    assert_eq!(
        mutating,
        ["click", "type", "keyboard", "scroll", "drag", "invoke"]
    );
}

#[test]
fn the_documented_signatures_match() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/tool-surface.md");
    let docs = std::fs::read_to_string(docs).unwrap().replace("\r\n", "\n");
    let block = format!("```text\n{}\n```", signature_block());
    assert!(
        docs.contains(&block),
        "docs/tool-surface.md should contain:\n{block}"
    );
}

#[test]
fn parameters_carry_their_constraints() {
    let look = &input_schema("look")["properties"];
    assert_eq!(look["screenshot"]["default"], true);
    assert_eq!(look["format"]["enum"], json!(["observation", "debug"]));
    for name in ["offset", "limit", "childDepth", "depth"] {
        assert_eq!(look[name]["minimum"], 0, "{name}");
    }

    let stability = &input_schema("wait_for_stability")["properties"];
    for name in ["stableMs", "timeoutMs", "intervalMs"] {
        assert_eq!(stability[name]["type"], "integer", "{name}");
    }

    assert_eq!(input_schema("type")["required"], json!(["target", "value"]));

    let keyboard = input_schema("keyboard");
    assert_eq!(
        keyboard["oneOf"],
        json!([{"required": ["text"]}, {"required": ["key"]}])
    );
    assert_eq!(keyboard["additionalProperties"], false);

    assert_eq!(
        input_schema("scroll")["anyOf"],
        json!([{"required": ["target"]}, {"required": ["app"]}])
    );

    let wait = input_schema("wait_for_value");
    assert_eq!(wait["required"], json!(["target"]));
    assert_eq!(
        wait["oneOf"],
        json!([{"required": ["contains"]}, {"required": ["equals"]}, {"required": ["matches"]}])
    );
}

#[test]
fn an_element_target_admits_only_a_semantic_name() {
    let target = &input_schema("invoke")["properties"]["target"]["anyOf"];
    assert_eq!(target.as_array().unwrap().len(), 1);
    assert_eq!(target[0]["required"], json!(["app", "name"]));
}

#[test]
fn a_pointer_target_declares_each_shape_exactly() {
    let target = &input_schema("click")["properties"]["target"]["anyOf"];
    assert_eq!(target.as_array().unwrap().len(), 4);

    let semantic = &target[0];
    assert_eq!(semantic["properties"]["app"]["type"], "string");
    assert_eq!(semantic["properties"]["name"]["type"], "string");
    assert_eq!(semantic["required"], json!(["app", "name"]));
    assert_eq!(semantic["additionalProperties"], false);

    let wrapped = &target[1];
    assert_eq!(wrapped["required"], json!(["point"]));
    assert_eq!(
        wrapped["properties"]["point"]["required"],
        json!(["x", "y"])
    );
    assert_eq!(
        wrapped["properties"]["point"]["additionalProperties"],
        false
    );

    let point = &target[2];
    assert_eq!(
        point["properties"]["coordinateSpace"]["enum"],
        json!(["screen", "window", "screenshot"])
    );
    assert_eq!(point["additionalProperties"], false);
    // A screenshot coordinate names the observation it was measured on, wherever the point says it.
    for shape in [wrapped, point] {
        assert_eq!(shape["properties"]["observation"]["type"], "string");
    }

    let location = &target[3]["properties"]["location"];
    assert_eq!(location["required"], json!(["app", "text"]));
    assert_eq!(location["properties"]["source"]["default"], "auto");
    assert_eq!(location["additionalProperties"], false);
}

#[test]
fn target_descriptions_state_what_a_caller_cannot_infer() {
    let click = input_schema("click").to_string();
    for phrase in [
        "platform accessibility coordinate system",
        "encoded-image pixels",
        "stale-point",
        "falls back to screenshot OCR when accessibility matches nothing",
        "ax and screenshot use only that source and never fall back",
        "Rendered web content frequently exposes no accessibility text",
    ] {
        assert!(click.contains(phrase), "{phrase}");
    }
}
