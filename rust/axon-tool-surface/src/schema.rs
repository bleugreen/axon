//! Tool declarations to MCP JSON Schema, and to the artifact's exact bytes.

use crate::{Param, ParamKind, Tool, availability_json, targets, tools};
use serde_json::{Map, Value, json};

pub fn artifact() -> Value {
    let tools: Vec<Value> = tools()
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "title": tool.name,
                "socketMethod": tool.name,
                "description": tool.description,
                "inputSchema": input_schema(tool),
                "availability": availability_json(tool.availability),
            })
        })
        .collect();
    json!({
        "formatVersion": 1,
        "productVersion": env!("CARGO_PKG_VERSION"),
        "tools": tools,
    })
}

/// The contents of `schema/tool-surface-v1.json`.
///
/// Keys are sorted and spaced as `"key" : value`, and an empty container spans three lines. That is
/// the layout the checked-in file has always had, kept so its history diffs only by content.
pub fn render_artifact() -> String {
    let mut out = String::new();
    write_value(&mut out, &artifact(), 0);
    out.push('\n');
    out
}

fn write_value(out: &mut String, value: &Value, depth: usize) {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<_> = object.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            write_container(out, depth, ('{', '}'), entries, |out, (key, value)| {
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push_str(" : ");
                write_value(out, value, depth + 1);
            });
        }
        Value::Array(values) => {
            write_container(
                out,
                depth,
                ('[', ']'),
                values.iter().collect(),
                |out, value| {
                    write_value(out, value, depth + 1);
                },
            );
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

fn write_container<T>(
    out: &mut String,
    depth: usize,
    (open, close): (char, char),
    items: Vec<T>,
    write_item: impl Fn(&mut String, T),
) {
    out.push(open);
    out.push('\n');
    for (index, item) in items.into_iter().enumerate() {
        if index > 0 {
            out.push_str(",\n");
        }
        out.push_str(&"  ".repeat(depth + 1));
        write_item(out, item);
    }
    out.push('\n');
    out.push_str(&"  ".repeat(depth));
    out.push(close);
}

fn input_schema(tool: &Tool) -> Value {
    let properties: Map<String, Value> = tool
        .params
        .iter()
        .map(|param| (param.name.to_string(), param_schema(param)))
        .collect();
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
    });
    let required: Vec<&str> = tool
        .params
        .iter()
        .filter(|param| param.required)
        .map(|param| param.name)
        .collect();
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    if !tool.exactly_one_of.is_empty() {
        schema["oneOf"] = tool
            .exactly_one_of
            .iter()
            .map(|name| json!({"required": [name]}))
            .collect();
    }
    schema
}

fn param_schema(param: &Param) -> Value {
    let mut schema = match param.kind {
        ParamKind::String => described("string", param.description),
        ParamKind::Boolean => described("boolean", param.description),
        ParamKind::Integer => described("integer", param.description),
        ParamKind::Number => described("number", param.description),
        ParamKind::Locator => {
            let mut schema = described("object", param.description);
            schema["additionalProperties"] = json!(true);
            schema
        }
        ParamKind::Element => json!({
            "description": param.description,
            "anyOf": [targets::semantic_name()],
        }),
        ParamKind::Pointer => json!({
            "description": param.description,
            "anyOf": [
                targets::semantic_name(),
                targets::wrapped_point(),
                targets::point(),
                targets::text_location(),
            ],
        }),
    };
    if !param.accepted.is_empty() {
        schema["enum"] = json!(param.accepted);
    }
    if let Some(minimum) = param.minimum {
        schema["minimum"] = json!(minimum);
    }
    if let Some(default) = &param.default {
        schema["default"] = default.clone();
    }
    schema
}

pub(crate) fn described(kind: &str, description: &str) -> Value {
    json!({"type": kind, "description": description})
}

pub(crate) fn enumerated(values: &[&str], description: &str) -> Value {
    json!({"type": "string", "enum": values, "description": description})
}
