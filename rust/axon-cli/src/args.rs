//! From a command line to the parameters the daemon reads.
//!
//! `axon-tool-surface` states what a tool's parameters are; this states how a command line spells
//! them. Values are not validated beyond their type: the daemon owns that, and answers with the
//! same refusal whichever client asked.
//!
//! Every function takes the arguments after the verb.

use crate::Failure;
use serde_json::{Map, Value, json};

pub type Params = Map<String, Value>;

#[derive(Debug, PartialEq)]
pub struct Look {
    pub params: Params,
    pub json: bool,
}

/// The arguments after a verb, read left to right.
struct Reader<'a> {
    verb: &'static str,
    rest: std::slice::Iter<'a, String>,
}

impl<'a> Reader<'a> {
    fn new(verb: &'static str, arguments: &'a [String]) -> Self {
        Self {
            verb,
            rest: arguments.iter(),
        }
    }

    fn next(&mut self) -> Option<&'a str> {
        self.rest.next().map(String::as_str)
    }

    /// The argument after `option`, whatever it looks like: `--dy -40` is a value, not a flag.
    fn value(&mut self, option: &str, wanted: &str) -> Result<&'a str, Failure> {
        self.next().ok_or_else(|| self.requires(option, wanted))
    }

    fn integer(&mut self, option: &str) -> Result<Value, Failure> {
        self.next()
            .and_then(|value| value.parse::<i64>().ok())
            .map(Value::from)
            .ok_or_else(|| self.requires(option, "an integer"))
    }

    fn number(&mut self, option: &str) -> Result<Value, Failure> {
        self.next()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite())
            .map(Value::from)
            .ok_or_else(|| self.requires(option, "a number"))
    }

    fn requires(&self, option: &str, wanted: &str) -> Failure {
        Failure::usage(format!("{} {option} requires {wanted}", self.verb))
    }

    fn unexpected(&self, argument: &str) -> Failure {
        Failure::usage(format!("unexpected {} argument: {argument}", self.verb))
    }
}

pub fn look(arguments: &[String]) -> Result<Look, Failure> {
    let mut params = Params::new();
    let mut json = false;
    let mut frames = false;
    let mut positional = None;
    let mut reader = Reader::new("look", arguments);
    while let Some(argument) = reader.next() {
        match argument {
            "--since" => {
                let since = reader.value(argument, "a snapshot id")?;
                params.insert("since".into(), since.into());
            }
            "--screenshot" => {
                params.insert("screenshot".into(), true.into());
            }
            "--no-screenshot" => {
                params.insert("screenshot".into(), false.into());
            }
            "--screen-text" => {
                params.insert("screenText".into(), true.into());
            }
            "--frames" => frames = true,
            "--json" => json = true,
            "--details" => {
                json = false;
                params.insert("all".into(), true.into());
            }
            "--debug" => {
                json = true;
                params.insert("all".into(), true.into());
                params.insert("format".into(), "debug".into());
            }
            "--no-tree" => {
                params.insert("tree".into(), false.into());
            }
            "--offset" => {
                params.insert("offset".into(), reader.integer(argument)?);
            }
            "--limit" => {
                params.insert("limit".into(), reader.integer(argument)?);
            }
            "--depth" => {
                params.insert("depth".into(), reader.integer(argument)?);
            }
            _ if positional.is_none() => positional = Some(argument),
            _ => return Err(reader.unexpected(argument)),
        }
    }
    if let Some(positional) = positional {
        // One positional spells two parameters: `target` is an {app,name} object whose children are
        // paged, and anything else names an app. A pid parses as JSON and is still an app.
        match serde_json::from_str(positional) {
            Ok(Value::Object(target)) => params.insert("target".into(), Value::Object(target)),
            _ => params.insert("app".into(), positional.into()),
        };
        // The app list has no frames, and the daemon refuses the parameter there.
        if frames {
            params.insert("frames".into(), true.into());
        }
    }
    Ok(Look { params, json })
}

pub fn find(arguments: &[String]) -> Result<Params, Failure> {
    let [app, locator @ ..] = arguments else {
        return Err(Failure::usage("find requires an app and locator JSON"));
    };
    if locator.is_empty() {
        return Err(Failure::usage("find requires an app and locator JSON"));
    }
    Ok(params([
        ("app", json!(app)),
        (
            "locator",
            required_json("find locator", &locator.join(" "))?,
        ),
    ]))
}

pub fn wait_for_value(arguments: &[String]) -> Result<Params, Failure> {
    let [target, rest @ ..] = arguments else {
        return Err(wait_for_value_usage());
    };
    if rest.len() < 2 {
        return Err(wait_for_value_usage());
    }
    let mut params = params([("target", required_json("wait_for_value target", target)?)]);
    let mut reader = Reader::new("wait_for_value", rest);
    while let Some(argument) = reader.next() {
        let (key, value) = match argument {
            "--contains" => ("contains", reader.value(argument, "text")?.into()),
            "--equals" => ("equals", reader.value(argument, "text")?.into()),
            "--matches" => ("matches", reader.value(argument, "a regex")?.into()),
            "--timeout-ms" => ("timeoutMs", reader.integer(argument)?),
            "--interval-ms" => ("intervalMs", reader.integer(argument)?),
            _ => return Err(reader.unexpected(argument)),
        };
        params.insert(key.into(), value);
    }
    Ok(params)
}

fn wait_for_value_usage() -> Failure {
    Failure::usage("wait_for_value requires a target JSON and exactly one predicate")
}

pub fn wait_for_stability(arguments: &[String]) -> Result<Params, Failure> {
    let [app, rest @ ..] = arguments else {
        return Err(Failure::usage("wait_for_stability requires an app"));
    };
    let mut params = params([("app", json!(app))]);
    let mut reader = Reader::new("wait_for_stability", rest);
    while let Some(argument) = reader.next() {
        let (key, value) = match argument {
            "--condition" => ("condition", reader.value(argument, "a value")?.into()),
            "--stable-ms" => ("stableMs", reader.integer(argument)?),
            "--timeout-ms" => ("timeoutMs", reader.integer(argument)?),
            "--interval-ms" => ("intervalMs", reader.integer(argument)?),
            _ => return Err(reader.unexpected(argument)),
        };
        params.insert(key.into(), value);
    }
    Ok(params)
}

pub fn click(arguments: &[String]) -> Result<Params, Failure> {
    let (rest, policy) = delivery_policy(arguments);
    let [pointer, ..] = rest.as_slice() else {
        return Err(Failure::usage("click requires a target"));
    };
    Ok(policy.applied(params([("target", target(pointer))])))
}

pub fn invoke(arguments: &[String]) -> Result<Params, Failure> {
    let (rest, policy) = delivery_policy(arguments);
    let [element, name, ..] = rest.as_slice() else {
        return Err(Failure::usage("invoke requires a target and action name"));
    };
    Ok(policy.applied(params([("target", target(element)), ("name", json!(name))])))
}

pub fn type_text(arguments: &[String]) -> Result<Params, Failure> {
    let (rest, policy) = delivery_policy(arguments);
    let [element, value @ ..] = rest.as_slice() else {
        return Err(Failure::usage("type requires a target and value"));
    };
    if value.is_empty() {
        return Err(Failure::usage("type requires a target and value"));
    }
    Ok(policy.applied(params([
        ("target", target(element)),
        ("value", json!(value.join(" "))),
    ])))
}

pub fn keyboard(arguments: &[String]) -> Result<Params, Failure> {
    let (rest, policy) = delivery_policy(arguments);
    let mut params = Params::new();
    let mut reader = Reader::new("keyboard", &rest);
    while let Some(argument) = reader.next() {
        match argument {
            "--app" => {
                params.insert("app".into(), reader.value(argument, "an app")?.into());
            }
            "--text" | "--key" => {
                let value = reader.value(argument, "a value")?;
                if params.insert(argument[2..].into(), value.into()).is_some() {
                    return Err(Failure::usage(format!(
                        "keyboard {argument} may only be provided once"
                    )));
                }
            }
            _ => {
                return Err(Failure::usage(format!(
                    "unexpected keyboard argument: {argument}; use --text or --key"
                )));
            }
        }
    }
    if params.contains_key("text") == params.contains_key("key") {
        return Err(Failure::usage(
            "keyboard requires exactly one of --text or --key",
        ));
    }
    Ok(policy.applied(params))
}

pub fn scroll(arguments: &[String]) -> Result<Params, Failure> {
    let (rest, policy) = delivery_policy(arguments);
    let mut params = Params::new();
    let mut reader = Reader::new("scroll", &rest);
    while let Some(argument) = reader.next() {
        let (key, value) = match argument {
            "--app" => ("app", reader.value(argument, "an app")?.into()),
            "--target" => (
                "target",
                target(reader.value(argument, "target JSON or handle")?),
            ),
            "--dx" => ("deltaX", reader.number(argument)?),
            "--dy" => ("deltaY", reader.number(argument)?),
            _ => return Err(reader.unexpected(argument)),
        };
        params.insert(key.into(), value);
    }
    Ok(policy.applied(params))
}

pub fn drag(arguments: &[String]) -> Result<Params, Failure> {
    let (rest, policy) = delivery_policy(arguments);
    let mut params = Params::new();
    let mut endpoints = Vec::new();
    let mut reader = Reader::new("drag", &rest);
    while let Some(argument) = reader.next() {
        match argument {
            "--app" => {
                params.insert("app".into(), reader.value(argument, "an app")?.into());
            }
            "--duration-ms" => {
                params.insert("durationMs".into(), reader.integer(argument)?);
            }
            _ => endpoints.push(target(argument)),
        }
    }
    let Ok([from, to]) = <[Value; 2]>::try_from(endpoints) else {
        return Err(Failure::usage("drag requires from-json and to-json"));
    };
    params.insert("from".into(), from);
    params.insert("to".into(), to);
    Ok(policy.applied(params))
}

fn params<const N: usize>(entries: [(&str, Value); N]) -> Params {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// A target argument: JSON as its own shape, anything else as a string, so that the daemon words the
/// refusal of a malformed one.
fn target(argument: &str) -> Value {
    serde_json::from_str(argument).unwrap_or_else(|_| argument.into())
}

fn required_json(what: &str, argument: &str) -> Result<Value, Failure> {
    serde_json::from_str(argument)
        .map_err(|error| Failure::failed(format!("{what} is not valid JSON: {error}")))
}

/// `--foreground`, the command line's spelling of `deliveryPolicy: foregroundPermitted`.
#[derive(Clone, Copy)]
struct DeliveryPolicy {
    foreground: bool,
}

impl DeliveryPolicy {
    fn applied(self, mut params: Params) -> Params {
        if self.foreground {
            params.insert("deliveryPolicy".into(), "foregroundPermitted".into());
        }
        params
    }
}

/// Takes `--foreground` out of the arguments, wherever it appears.
fn delivery_policy(arguments: &[String]) -> (Vec<String>, DeliveryPolicy) {
    let rest: Vec<String> = arguments
        .iter()
        .filter(|argument| *argument != "--foreground")
        .cloned()
        .collect();
    let foreground = rest.len() != arguments.len();
    (rest, DeliveryPolicy { foreground })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_core::exit_code;

    const TARGET: &str = r#"{"app":"Notes","name":"main/submit"}"#;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn semantic() -> Value {
        json!({"app": "Notes", "name": "main/submit"})
    }

    #[track_caller]
    fn sends(actual: Result<Params, Failure>, expected: Value) {
        assert_eq!(actual.map(Value::Object), Ok(expected));
    }

    #[track_caller]
    fn refuses<T: std::fmt::Debug + PartialEq>(actual: Result<T, Failure>, message: &str) {
        assert_eq!(
            actual,
            Err(Failure {
                code: exit_code::USAGE,
                message: message.into()
            })
        );
    }

    fn look_params(values: &[&str]) -> Result<Params, Failure> {
        look(&args(values)).map(|look| look.params)
    }

    #[test]
    fn look_without_a_positional_asks_for_the_app_list() {
        sends(look_params(&[]), json!({}));
        // The daemon refuses `frames` for the list.
        sends(look_params(&["--frames"]), json!({}));
    }

    #[test]
    fn look_with_a_plain_positional_observes_that_app() {
        for app in ["Notes", "com.apple.Notes", "4213"] {
            sends(look_params(&[app]), json!({"app": app}));
        }
    }

    #[test]
    fn look_with_a_semantic_object_pages_that_element() {
        sends(look_params(&[TARGET]), json!({"target": semantic()}));
    }

    #[test]
    fn look_sends_every_display_option_and_keeps_json_to_itself() {
        let command = look(&args(&[
            "Notes",
            "--since",
            "s12",
            "--screenshot",
            "--screen-text",
            "--no-tree",
            "--offset",
            "5",
            "--limit",
            "20",
            "--depth",
            "3",
            "--frames",
            "--json",
        ]))
        .unwrap();
        assert_eq!(
            Value::Object(command.params),
            json!({
                "app": "Notes", "since": "s12", "screenshot": true, "screenText": true,
                "tree": false, "offset": 5, "limit": 20, "depth": 3, "frames": true
            })
        );
        assert!(command.json);
    }

    #[test]
    fn look_details_and_debug_differ_in_format_and_in_json() {
        let details = look(&args(&["--json", "--details"])).unwrap();
        assert_eq!(Value::Object(details.params), json!({"all": true}));
        assert!(!details.json);

        let debug = look(&args(&["--debug"])).unwrap();
        assert_eq!(
            Value::Object(debug.params),
            json!({"all": true, "format": "debug"})
        );
        assert!(debug.json);
    }

    #[test]
    fn look_screenshot_flags_are_explicit_in_both_directions() {
        sends(
            look_params(&["Notes", "--no-screenshot"]),
            json!({"app": "Notes", "screenshot": false}),
        );
        sends(
            look_params(&["Notes", "--screenshot"]),
            json!({"app": "Notes", "screenshot": true}),
        );
    }

    #[test]
    fn look_refuses_what_it_cannot_place() {
        refuses(
            look(&args(&["Notes", "Mail"])),
            "unexpected look argument: Mail",
        );
        refuses(
            look(&args(&["Notes", "--depth", "deep"])),
            "look --depth requires an integer",
        );
        refuses(
            look(&args(&["--since"])),
            "look --since requires a snapshot id",
        );
    }

    #[test]
    fn every_element_target_is_sent_as_the_semantic_object() {
        for params in [
            click(&args(&[TARGET])),
            invoke(&args(&[TARGET, "AXPress"])),
            type_text(&args(&[TARGET, "hello"])),
            wait_for_value(&args(&[TARGET, "--contains", "done"])),
            look_params(&[TARGET]),
        ] {
            assert_eq!(params.unwrap()["target"], semantic());
        }
        // Anything that is not JSON reaches the daemon as text, and the daemon refuses it.
        sends(click(&args(&["s1:4"])), json!({"target": "s1:4"}));
    }

    #[test]
    fn actions_send_their_arguments() {
        sends(
            invoke(&args(&[TARGET, "AXPress"])),
            json!({"target": semantic(), "name": "AXPress"}),
        );
        sends(
            type_text(&args(&[TARGET, "hello", "there"])),
            json!({"target": semantic(), "value": "hello there"}),
        );
        refuses(click(&[]), "click requires a target");
        refuses(
            invoke(&args(&[TARGET])),
            "invoke requires a target and action name",
        );
        refuses(
            type_text(&args(&[TARGET])),
            "type requires a target and value",
        );
    }

    #[test]
    fn foreground_may_appear_anywhere_and_becomes_the_delivery_policy() {
        for params in [
            click(&args(&["--foreground", TARGET])),
            invoke(&args(&[TARGET, "AXPress", "--foreground"])),
            type_text(&args(&["--foreground", TARGET, "hello"])),
            keyboard(&args(&["--key", "Return", "--foreground"])),
            scroll(&args(&["--foreground"])),
            drag(&args(&[TARGET, "--foreground", TARGET])),
        ] {
            assert_eq!(params.unwrap()["deliveryPolicy"], "foregroundPermitted");
        }
        assert!(
            !click(&args(&[TARGET]))
                .unwrap()
                .contains_key("deliveryPolicy")
        );
    }

    #[test]
    fn scroll_sends_its_app_target_and_deltas() {
        sends(
            scroll(&args(&[
                "--app", "Notes", "--target", TARGET, "--dx", "10", "--dy", "-40",
            ])),
            json!({"app": "Notes", "target": semantic(), "deltaX": 10.0, "deltaY": -40.0}),
        );
        sends(scroll(&[]), json!({}));
        for value in ["down", "nan", "inf"] {
            refuses(
                scroll(&args(&["--dy", value])),
                "scroll --dy requires a number",
            );
        }
    }

    #[test]
    fn drag_sends_both_endpoints() {
        sends(
            drag(&args(&[
                "--duration-ms",
                "250",
                TARGET,
                r#"{"app":"Notes","name":"main/well"}"#,
            ])),
            json!({
                "durationMs": 250, "from": semantic(), "to": {"app": "Notes", "name": "main/well"}
            }),
        );
        refuses(
            drag(&args(&[TARGET])),
            "drag requires from-json and to-json",
        );
    }

    #[test]
    fn keyboard_requires_exactly_one_input_kind() {
        sends(
            keyboard(&args(&["--app", "Notes", "--key", "cmd+s"])),
            json!({"app": "Notes", "key": "cmd+s"}),
        );
        for arguments in [&["--text", "a", "--key", "Return"][..], &["--app", "Notes"]] {
            refuses(
                keyboard(&args(arguments)),
                "keyboard requires exactly one of --text or --key",
            );
        }
        refuses(
            keyboard(&args(&["--key", "a", "--key", "b"])),
            "keyboard --key may only be provided once",
        );
        refuses(
            keyboard(&args(&["hello"])),
            "unexpected keyboard argument: hello; use --text or --key",
        );
    }

    #[test]
    fn find_sends_the_app_beside_the_locator() {
        sends(
            find(&args(&["Notes", r#"{"role":"AXButton"}"#])),
            json!({"app": "Notes", "locator": {"role": "AXButton"}}),
        );
        refuses(
            find(&args(&["Notes"])),
            "find requires an app and locator JSON",
        );
        assert_eq!(
            find(&args(&["Notes", "AXButton"])).unwrap_err().code,
            exit_code::FAILURE
        );
    }

    #[test]
    fn waits_send_their_target_and_bounds() {
        sends(
            wait_for_value(&args(&[
                TARGET,
                "--contains",
                "done",
                "--timeout-ms",
                "1500",
            ])),
            json!({"target": semantic(), "contains": "done", "timeoutMs": 1500}),
        );
        refuses(
            wait_for_value(&args(&[TARGET])),
            "wait_for_value requires a target JSON and exactly one predicate",
        );
        // Unlike look's, this positional has one meaning, so a bare word is an error.
        assert_eq!(
            wait_for_value(&args(&["Notes", "--contains", "done"]))
                .unwrap_err()
                .code,
            exit_code::FAILURE
        );

        sends(
            wait_for_stability(&args(&[
                "Notes",
                "--condition",
                "changed",
                "--stable-ms",
                "500",
            ])),
            json!({"app": "Notes", "condition": "changed", "stableMs": 500}),
        );
        refuses(
            wait_for_stability(&args(&["Notes", "--stable-ms", "soon"])),
            "wait_for_stability --stable-ms requires an integer",
        );
    }
}
