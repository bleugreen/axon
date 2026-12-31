//! The shapes an action target may take.

use crate::schema::{described, enumerated};
use serde_json::{Map, Value, json};

const SEMANTIC_NAME: &str = "Semantic element target object with required app and name fields. Run look first to observe canonical names.";
const POINT: &str = "Point target object: { point: { x, y, coordinateSpace, app, observation } }, { app, coordinateSpace, observation, point: { x, y } }, or { x, y, coordinateSpace, observation }. screen and window coordinates are logical points in the platform accessibility coordinate system and are converted to native pointer coordinates for dispatch. screenshot coordinates are pixels in the encoded image a look returned, after capture and any downscaling, and a screenshot point must name that look's since token as observation; a screenshot point without one is refused rather than read against a newer image. Axon converts the pixels through that observation's own image and the window it depicts, by the encoded-image-to-window size ratios, never by assuming a fixed display scale. Before anything is activated or posted, Axon captures that window's accessibility content again and refuses the point as stale-point when it differs from the observation, as it does when the content scrolled inside an unmoved window; look again and measure on the new screenshot. app, coordinateSpace, and observation may be stated on the point itself or beside it on the target object, and the most specific statement wins: the point, then the target object around it, then the top-level app parameter. window and screenshot points require an app from one of those places. Naming the app is what lets a point activate that application before it is clicked; it does not by itself qualify the coordinate for background delivery. Where a backend has a background pixel rung, it needs the window frame a coordinate was measured against, which only a derived point carries — from a window or screenshot conversion, or from a text location. macOS has no background pointer rung for any point or application: a mouse or wheel event posted to a process bypasses window-server hit testing and arrives with window number 0, and in every application measured no window received it, so a macOS click that is not an accessibility press refuses under backgroundOnly, derived point or not. A caller-supplied screen point likewise reaches its target only through foreground delivery. Under backgroundOnly these refuse with foregroundNotPermitted rather than posting into a process that may accept the events and do nothing; retry the action with foregroundPermitted, which activates the named app, proves it frontmost, and dispatches once. Raw points dispatch without element identity or occlusion verification; use a semantic name when fail-closed target validation is required.";
const TEXT_LOCATION: &str = "Text location target object: { location: { app, text, source? } }. Resolves visible text to a click/drag/scroll point using AX text or screenshot OCR without callers providing coordinates. Text that look withholds as <redacted: ...> is never matched; target that element by its semantic name instead. Rendered web content frequently exposes no accessibility text at all, so auto or screenshot is the reliable path for web links on macOS.";

pub(crate) fn semantic_name() -> Value {
    json!({
        "type": "object",
        "description": SEMANTIC_NAME,
        "properties": {
            "app": described("string", "Bundle id, pid, app name, or partial app name."),
            "name": described("string", "Semantic element name returned by look."),
        },
        "required": ["app", "name"],
        "additionalProperties": false,
    })
}

/// What a point says about itself beyond its coordinates: which application owns it and which space
/// its numbers are in. Both are accepted on the point and on the target object wrapping it, because
/// callers write them in both places and they mean the same thing either way.
fn point_ownership() -> Map<String, Value> {
    const SPACES: &[&str] = &["screen", "window", "screenshot"];
    Map::from_iter([
        (
            "coordinateSpace".into(),
            enumerated(
                SPACES,
                "Coordinate space. Defaults to screen. screen and window use logical points in the platform accessibility coordinate system; screenshot uses returned encoded-image pixels.",
            ),
        ),
        (
            "space".into(),
            enumerated(SPACES, "Legacy alias for coordinateSpace."),
        ),
        (
            "app".into(),
            described(
                "string",
                "Application that owns this point. Required for a window or screenshot coordinate, and what binds a screen coordinate to a process instead of the shared input devices.",
            ),
        ),
        (
            "observation".into(),
            described(
                "string",
                "The since token of the look whose screenshot a screenshot coordinate was measured on. Required for a screenshot coordinate and refused for any other space.",
            ),
        ),
    ])
}

pub(crate) fn point() -> Value {
    let mut properties = point_ownership();
    properties.insert("x".into(), described("number", "Horizontal coordinate."));
    properties.insert("y".into(), described("number", "Vertical coordinate."));
    json!({
        "type": "object",
        "description": POINT,
        "properties": properties,
        "required": ["x", "y"],
        "additionalProperties": false,
    })
}

pub(crate) fn wrapped_point() -> Value {
    let mut properties = point_ownership();
    properties.insert("point".into(), point());
    json!({
        "type": "object",
        "description": POINT,
        "properties": properties,
        "required": ["point"],
        "additionalProperties": false,
    })
}

pub(crate) fn text_location() -> Value {
    let mut source = enumerated(
        &["auto", "ax", "screenshot"],
        "Text source. auto, the default, matches accessibility text first and falls back to screenshot OCR when accessibility matches nothing. ax and screenshot use only that source and never fall back.",
    );
    source["default"] = json!("auto");
    json!({
        "type": "object",
        "description": TEXT_LOCATION,
        "properties": {"location": {
            "type": "object",
            "properties": {
                "app": described("string", "App containing the visible text."),
                "text": {
                    "description": "Text to match exactly, or an exact/contains matcher object.",
                    "anyOf": [
                        {"type": "string"},
                        {
                            "type": "object",
                            "properties": {
                                "exact": described("string", "Text to match exactly."),
                                "contains": described("string", "Text fragment to match."),
                                "caseSensitive": {
                                    "type": "boolean",
                                    "default": false,
                                    "description": "Whether matching preserves case.",
                                },
                            },
                            "oneOf": [{"required": ["exact"]}, {"required": ["contains"]}],
                            "additionalProperties": false,
                        },
                    ],
                },
                "source": source,
            },
            "required": ["app", "text"],
            "additionalProperties": false,
        }},
        "required": ["location"],
        "additionalProperties": false,
    })
}
