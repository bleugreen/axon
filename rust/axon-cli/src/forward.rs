//! The verbs that send one request to the daemon and print its answer.

use crate::{Answer, Failure, args};
use axon_core::{JsonRpcId, JsonRpcRequest, exit_code};
use axon_tool_surface::{Availability, tools};
use serde_json::Value;
use std::time::Duration;

/// How long the daemon may stay silent before a request is given up.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The same for the waits, which answer only once a condition holds or their own timeout passes.
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(300);

/// One request to the daemon, and how to print the answer.
#[derive(Debug, PartialEq)]
pub struct Call {
    method: &'static str,
    params: Option<args::Params>,
    output: Output,
    pub timeout: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Output {
    /// The JSON-RPC answer on one line, errors included.
    Envelope,
    Look {
        json: bool,
    },
}

impl Call {
    /// The request as the one line the daemon reads, without its newline.
    pub fn line(&self) -> String {
        let request = JsonRpcRequest::new(
            Some(JsonRpcId::String(self.method.into())),
            self.method,
            self.params.clone().map(Value::Object),
        );
        serde_json::to_string(&request).expect("a request serializes")
    }

    /// What to print for the daemon's answer, and the exit code it earns.
    pub fn render(&self, answer: &str) -> Result<Answer, Failure> {
        let answer: Value = serde_json::from_str(answer).map_err(|error| {
            Failure::failed(format!("the daemon's answer is not JSON: {error}"))
        })?;
        if answer.get("result").is_none() && answer.get("error").is_none() {
            return Err(Failure::failed(format!(
                "the daemon's answer has neither a result nor an error: {answer}"
            )));
        }
        match self.output {
            Output::Envelope => Ok(Answer {
                code: envelope_code(&answer),
                text: answer.to_string(),
            }),
            Output::Look { json } => render_look(answer, json).map(Answer::from),
        }
    }
}

/// The exit code for an answer that is printed whole. It reports delivery, not verification: an
/// action that was delivered with `success: false` is a success here.
fn envelope_code(answer: &Value) -> i32 {
    let result = &answer["result"];
    if answer.get("error").is_some() {
        exit_code::FAILURE
    } else if result["dispatchSuccess"] == false || result["wait"]["success"] == false {
        exit_code::UNSUCCESSFUL
    } else {
        exit_code::SUCCESS
    }
}

/// The call a command line asks for, or `None` when `verb` is not one of these.
pub fn parse(verb: &str, arguments: &[String]) -> Option<Result<Call, Failure>> {
    let envelope = |method, params: Result<args::Params, Failure>, timeout| {
        params.map(|params| Call {
            method,
            params: Some(params),
            output: Output::Envelope,
            timeout,
        })
    };
    Some(match verb {
        "look" => args::look(arguments).map(|look| Call {
            method: "look",
            params: Some(look.params),
            output: Output::Look { json: look.json },
            timeout: REQUEST_TIMEOUT,
        }),
        "wait_for_value" => envelope(
            "wait_for_value",
            args::wait_for_value(arguments),
            WAIT_TIMEOUT,
        ),
        "wait_for_stability" => envelope(
            "wait_for_stability",
            args::wait_for_stability(arguments),
            WAIT_TIMEOUT,
        ),
        "click" => envelope("click", args::click(arguments), REQUEST_TIMEOUT),
        "type" => envelope("type", args::type_text(arguments), REQUEST_TIMEOUT),
        "keyboard" => envelope("keyboard", args::keyboard(arguments), REQUEST_TIMEOUT),
        "scroll" => envelope("scroll", args::scroll(arguments), REQUEST_TIMEOUT),
        "drag" => envelope("drag", args::drag(arguments), REQUEST_TIMEOUT),
        "invoke" => envelope("invoke", args::invoke(arguments), REQUEST_TIMEOUT),
        "permit" => Ok(Call {
            method: "permit",
            params: None,
            output: Output::Envelope,
            timeout: REQUEST_TIMEOUT,
        }),
        _ => return None,
    })
}

/// Runs a forwarded verb over `send`, which delivers one line and returns the daemon's, or `None`
/// when `verb` is not one of these.
pub fn run(
    verb: &str,
    arguments: &[String],
    send: impl FnOnce(&str, Duration) -> Result<String, String>,
) -> Option<Result<Answer, Failure>> {
    Some(parse(verb, arguments)?.and_then(|call| {
        let answer = send(&call.line(), call.timeout).map_err(Failure::failed)?;
        call.render(&answer)
    }))
}

/// The usage line of each forwarded verb whose tool is served where `served` says, for the program
/// the user runs as `program`.
pub fn usage(program: &str, served: impl Fn(Availability) -> bool) -> Vec<String> {
    tools()
        .iter()
        .filter(|tool| served(tool.availability))
        .filter_map(|tool| tool.cli_usage?.strip_prefix("axon "))
        .map(|usage| format!("{program} {usage}"))
        .collect()
}

fn render_look(mut answer: Value, json: bool) -> Result<String, Failure> {
    if let Some(error) = answer.get("error") {
        let message = error["message"].as_str();
        return Err(Failure::failed(
            message.map_or_else(|| error.to_string(), str::to_owned),
        ));
    }
    let result = &mut answer["result"];
    if json {
        // A page prints alone; the app list and an observation keep their envelope.
        return Ok(match result.get("children") {
            Some(children) => children.to_string(),
            None => answer.to_string(),
        });
    }
    if let Some(apps) = result.get("apps").and_then(Value::as_array) {
        return Ok(app_list(apps));
    }
    let mut shown = match result.get_mut("children") {
        Some(children) => children.take(),
        None => result.take(),
    };
    drop_image_bytes(&mut shown);
    Ok(serde_json::to_string_pretty(&shown).expect("JSON values serialize"))
}

/// Removes the encoded bytes of every image and leaves its type and size. A terminal cannot show
/// them, and one screenshot is hundreds of kilobytes of base64.
fn drop_image_bytes(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if object.contains_key("mediaType") {
                object.remove("base64Data");
            }
            object.values_mut().for_each(drop_image_bytes);
        }
        Value::Array(values) => values.iter_mut().for_each(drop_image_bytes),
        _ => {}
    }
}

/// The running apps by name, in the daemon's order, with how many processes share a name.
fn app_list(apps: &[Value]) -> String {
    let mut names: Vec<(&str, usize)> = Vec::new();
    for name in apps.iter().filter_map(|app| app["name"].as_str()) {
        if name.is_empty() {
            continue;
        }
        match names.iter_mut().find(|(seen, _)| *seen == name) {
            Some((_, count)) => *count += 1,
            None => names.push((name, 1)),
        }
    }
    let mut lines = vec![if names.len() == apps.len() {
        format!("apps: {}", apps.len())
    } else {
        format!("apps: {} running, {} names", apps.len(), names.len())
    }];
    lines.extend(names.iter().map(|(name, count)| match count {
        1 => format!("- {name}"),
        _ => format!("- {name} ({count})"),
    }));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(verb: &str, arguments: &[&str]) -> Call {
        let arguments: Vec<String> = arguments.iter().map(|value| (*value).into()).collect();
        parse(verb, &arguments).unwrap().unwrap()
    }

    fn rendered(verb: &str, arguments: &[&str], answer: Value) -> Result<String, Failure> {
        call(verb, arguments)
            .render(&answer.to_string())
            .map(|answer| answer.text)
    }

    #[test]
    fn every_tool_with_a_usage_line_is_a_verb() {
        let lines = usage("axon", |_| true);
        let declared: Vec<_> = tools().iter().filter_map(|tool| tool.cli_usage).collect();
        assert_eq!(lines, declared);
        for line in lines {
            let verb = line.split(' ').nth(1).unwrap();
            assert!(parse(verb, &[]).is_some(), "{line}");
        }
        assert!(parse("serve", &[]).is_none());
    }

    #[test]
    fn usage_names_the_program_and_only_what_its_platform_serves() {
        let verbs = |program: &str, served: fn(Availability) -> bool| -> Vec<String> {
            usage(program, served)
                .iter()
                .map(|line| {
                    let (name, rest) = line.split_once(' ').unwrap();
                    assert_eq!(name, program, "{line}");
                    rest.split(' ').next().unwrap().to_owned()
                })
                .collect()
        };
        let shared = [
            "look",
            "wait_for_value",
            "wait_for_stability",
            "click",
            "type",
            "keyboard",
        ];
        assert_eq!(
            verbs("axon-linux", |served| served.linux),
            [&shared[..], &["invoke"]].concat()
        );
        assert_eq!(
            verbs("axon-win", |served| served.windows),
            [&shared[..], &["scroll", "invoke"]].concat()
        );
    }

    #[test]
    fn a_request_names_its_method_and_omits_absent_params() {
        let sent = |call: Call| serde_json::from_str::<Value>(&call.line()).unwrap();
        assert_eq!(
            sent(call("look", &["Notes"])),
            json!({"jsonrpc": "2.0", "id": "look", "method": "look", "params": {"app": "Notes"}})
        );
        assert_eq!(
            sent(call("permit", &[])),
            json!({"jsonrpc": "2.0", "id": "permit", "method": "permit"})
        );
    }

    #[test]
    fn only_waits_outlast_the_ordinary_timeout() {
        assert_eq!(call("look", &[]).timeout, REQUEST_TIMEOUT);
        assert_eq!(call("wait_for_stability", &["Notes"]).timeout, WAIT_TIMEOUT);
    }

    #[test]
    fn look_reports_a_daemon_error_without_printing_the_answer() {
        let answer = json!({"jsonrpc": "2.0", "id": "x", "error": {"code": -32000, "message": "no such app"}});
        for arguments in [&["Notes"][..], &["Notes", "--json"]] {
            assert_eq!(
                rendered("look", arguments, answer.clone()),
                Err(Failure {
                    code: exit_code::FAILURE,
                    message: "no such app".into()
                })
            );
        }
    }

    #[test]
    fn the_other_verbs_print_every_answer_and_exit_by_what_it_says() {
        let error = json!({"code": -32000, "message": "no such app"});
        for (verb, arguments, key, value, code) in [
            ("click", &["x"][..], "error", error, exit_code::FAILURE),
            (
                "click",
                &["x"],
                "result",
                json!({"success": false, "dispatchSuccess": false, "delivery": null,
                    "refusal": {"reason": "foregroundNotPermitted"}}),
                exit_code::UNSUCCESSFUL,
            ),
            (
                "invoke",
                &["x", "AXPress"],
                "result",
                json!({"success": false, "dispatchSuccess": false, "delivery": "semantic", "refusal": null}),
                exit_code::UNSUCCESSFUL,
            ),
            (
                "type",
                &["x", "text"],
                "result",
                json!({"success": false, "dispatchSuccess": true, "delivery": "semantic"}),
                exit_code::SUCCESS,
            ),
            (
                "wait_for_value",
                &[r#"{"app":"Notes","name":"x"}"#, "--equals", "y"],
                "result",
                json!({"wait": {"success": false, "status": "predicate_timeout"}}),
                exit_code::UNSUCCESSFUL,
            ),
            (
                "wait_for_stability",
                &["Notes"],
                "result",
                json!({"wait": {"success": true}}),
                exit_code::SUCCESS,
            ),
            (
                "permit",
                &[],
                "result",
                json!({"accessibility": "denied", "prompted": true}),
                exit_code::SUCCESS,
            ),
        ] {
            let answer = json!({"jsonrpc": "2.0", "id": verb, key: value}).to_string();
            assert_eq!(
                call(verb, arguments).render(&answer),
                Ok(Answer { text: answer, code }),
                "{verb}"
            );
        }
    }

    #[test]
    fn an_unintelligible_answer_is_a_failure() {
        for answer in ["", "null", "{}", "not json"] {
            assert!(call("click", &["x"]).render(answer).is_err(), "{answer:?}");
        }
    }

    #[test]
    fn the_app_list_counts_processes_that_share_a_name() {
        let apps = |names: &[&str]| {
            let apps: Vec<Value> = names.iter().map(|name| json!({"name": name})).collect();
            json!({"jsonrpc": "2.0", "id": "look", "result": {"apps": apps}})
        };
        assert_eq!(
            rendered("look", &[], apps(&["Safari", "Code", "Code"])).unwrap(),
            "apps: 3 running, 2 names\n- Safari\n- Code (2)"
        );
        assert_eq!(
            rendered("look", &[], apps(&["Safari"])).unwrap(),
            "apps: 1\n- Safari"
        );
        assert_eq!(
            rendered("look", &["--json"], apps(&["Safari"])).unwrap(),
            apps(&["Safari"]).to_string()
        );
    }

    #[test]
    fn an_observation_prints_indented_without_image_bytes() {
        let answer = json!({"jsonrpc": "2.0", "id": "look", "result": {
            "app": {"name": "Notes"},
            "screenshot": {"mediaType": "image/png", "base64Data": "AAAA", "width": 2, "height": 1}
        }});
        let shown = rendered("look", &["Notes"], answer.clone()).unwrap();
        assert!(shown.contains('\n'));
        assert_eq!(
            serde_json::from_str::<Value>(&shown).unwrap(),
            json!({
                "app": {"name": "Notes"},
                "screenshot": {"mediaType": "image/png", "width": 2, "height": 1}
            })
        );
        assert_eq!(
            rendered("look", &["Notes", "--json"], answer.clone()).unwrap(),
            answer.to_string()
        );
    }

    #[test]
    fn a_child_page_prints_without_its_envelope() {
        let page = json!({"format": "children", "offset": 0, "children": [{"role": "AXButton"}]});
        let answer = json!({"jsonrpc": "2.0", "id": "look", "result": {"children": page}});
        let target = r#"{"app":"Notes","name":"list"}"#;
        assert_eq!(
            rendered("look", &[target, "--json"], answer.clone()).unwrap(),
            page.to_string()
        );
        let shown = rendered("look", &[target], answer).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&shown).unwrap(), page);
    }

    #[test]
    fn a_transport_error_is_a_failure_with_its_own_words() {
        let outcome = run("look", &[], |_, _| Err("no daemon".into())).unwrap();
        assert_eq!(outcome, Err(Failure::failed("no daemon")));
        let outcome = run("click", &["x".into()], |_, _| Err("no daemon".into())).unwrap();
        assert_eq!(outcome, Err(Failure::failed("no daemon")));
    }
}
