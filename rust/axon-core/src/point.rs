//! Point targets: a caller-supplied coordinate, the space it was measured in, and the application
//! it belongs to.
//!
//! The accepted shapes are the ones the public schema documents for every backend:
//! `{point:{x,y,coordinateSpace,app}}`, `{app,coordinateSpace,point:{x,y}}`, and
//! `{x,y,coordinateSpace}`, with the same precedence the Swift daemon used until 0.4.0, so a
//! `{app, point}` fallback recorded by either daemon means the same thing.
//!
//! A `screenshot` point additionally names the observation whose image its pixels were measured
//! on. Pixels mean something only against one particular picture, so a screenshot point without
//! that name is refused rather than read against whichever capture happens to be newest.

use crate::{Rect, SinceToken, SnapshotWindowSummary, Window};
use serde_json::{Map, Value};

/// Which coordinate system a point's `x` and `y` are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointSpace {
    /// Logical screen points in the platform accessibility coordinate system.
    Screen,
    /// Logical points relative to the origin of the application's focused window.
    Window,
    /// Pixels in an encoded screenshot of the application's window.
    Screenshot,
}

impl PointSpace {
    pub fn key(self) -> &'static str {
        match self {
            PointSpace::Screen => "screen",
            PointSpace::Window => "window",
            PointSpace::Screenshot => "screenshot",
        }
    }
}

/// One parsed point target.
#[derive(Clone, Debug, PartialEq)]
pub struct PointTarget {
    pub x: f64,
    pub y: f64,
    pub space: PointSpace,
    /// The application the point names, from the most specific place that named one.
    pub app: Option<String>,
    /// The observation whose screenshot a `screenshot` point was measured on: the `since` token
    /// of that `look`. Present exactly when the space is `Screenshot`.
    pub observation: Option<SinceToken>,
}

/// Why a `screenshot` point with no observation is refused, worded for the caller who sent one.
pub const UNBOUND_SCREENSHOT_POINT: &str = "a screenshot point must name the observation whose \
     image it was measured on: pass the since token of that look as observation. Coordinates \
     without one are not converted through a newer screenshot, because the same pixels can show \
     different content there; call look again and measure on its screenshot";

/// Whether a target value is shaped like a point rather than a semantic name or a text location.
pub fn pointer_target_is_point(target: &Value) -> bool {
    target.get("point").is_some() || (target.get("x").is_some() && target.get("y").is_some())
}

impl PointTarget {
    /// Parses `target`, falling back to `top_level_app` for the application.
    ///
    /// The point is the most specific statement of what it means, so what it declares wins and the
    /// target object around it only fills in what the point left unsaid; the top-level `app`
    /// parameter is the last resort. `window` and `screenshot` points are relative to a window, so
    /// they require an application from one of those three places.
    pub fn parse(target: &Value, top_level_app: Option<&str>) -> Result<PointTarget, String> {
        let wrapper = target
            .as_object()
            .ok_or_else(|| "point target must be an object".to_string())?;
        let (point, wrapper) = match wrapper.get("point") {
            Some(point) => (
                point
                    .as_object()
                    .ok_or_else(|| "point must be an object".to_string())?,
                Some(wrapper),
            ),
            None => (wrapper, None),
        };
        let number = |key: &str| point.get(key).and_then(Value::as_f64);
        let (Some(x), Some(y)) = (number("x"), number("y")) else {
            return Err("point requires numeric x and y".into());
        };
        let space = match declared_space(point)? {
            Some(space) => space,
            None => match wrapper {
                Some(wrapper) => declared_space(wrapper)?.unwrap_or(PointSpace::Screen),
                None => PointSpace::Screen,
            },
        };
        let app = non_empty(point, "app")
            .or_else(|| wrapper.and_then(|wrapper| non_empty(wrapper, "app")))
            .or_else(|| {
                top_level_app
                    .filter(|app| !app.is_empty())
                    .map(str::to_owned)
            });
        if space != PointSpace::Screen && app.is_none() {
            return Err(format!(
                "point coordinateSpace {} requires app",
                space.key()
            ));
        }
        let observation = match point
            .get("observation")
            .or_else(|| wrapper.and_then(|wrapper| wrapper.get("observation")))
        {
            None => None,
            Some(raw) => Some(
                raw.as_str()
                    .and_then(|raw| SinceToken::parse(raw).ok())
                    .ok_or_else(|| {
                        "point observation must be the since token returned by the look whose \
                         screenshot the point was measured on"
                            .to_string()
                    })?,
            ),
        };
        match (space, &observation) {
            (PointSpace::Screenshot, None) => return Err(UNBOUND_SCREENSHOT_POINT.into()),
            (PointSpace::Screen | PointSpace::Window, Some(_)) => {
                return Err(format!(
                    "point observation binds screenshot pixels to the image they were measured \
                     on; a {} point is not measured on an image",
                    space.key()
                ));
            }
            _ => {}
        }
        Ok(PointTarget {
            x,
            y,
            space,
            app,
            observation,
        })
    }
}

/// The image a screenshot point's pixels index, as capture recorded it: the encoded size, and the
/// frame in screen points of the window the image depicts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenshotGeometry {
    pub width: u32,
    pub height: u32,
    pub frame: Rect,
}

impl ScreenshotGeometry {
    /// The screen point a pixel of this image depicts.
    ///
    /// Each axis scales by its own image-to-window ratio: downscaling rounds the two dimensions
    /// separately, and a display's scale factor is never assumed. A pixel outside the image depicts
    /// nothing of the window, so it is refused rather than extrapolated.
    pub fn to_screen(&self, (x, y): (f64, f64)) -> Result<(f64, f64), String> {
        let (width, height) = (f64::from(self.width), f64::from(self.height));
        if !(x.is_finite()
            && y.is_finite()
            && (0.0..width).contains(&x)
            && (0.0..height).contains(&y))
        {
            return Err(format!(
                "screenshot point {x},{y} is outside the {}x{} image it names",
                self.width, self.height
            ));
        }
        Ok((
            self.frame.x + x * self.frame.width / width,
            self.frame.y + y * self.frame.height / height,
        ))
    }
}

/// How far a window may drift between capture and dispatch and still be the same window, and how
/// closely an accessibility window frame must agree with the window-server bounds of the window an
/// image photographed for the two to be paired.
pub const WINDOW_IDENTITY_TOLERANCE: f64 = 4.0;

/// What one window showed, as accessibility reported it, for deciding whether pixels measured on
/// an image of it still depict the same content.
///
/// It is the window's title and its whole captured subtree — structure, roles, text, values,
/// states, and every frame — with focus removed. Frames are what make it sensitive to scrolling:
/// content scrolled inside an unchanged window reports its elements at new positions, and
/// virtualized lists and editors also change which elements exist. Focus is removed because moving
/// focus repaints a ring, not the layout, and activating an application to click it can move focus
/// by itself.
///
/// It exists only for a complete capture: a window any of whose nodes was cut off by a depth bound
/// or a node budget has no signature, because comparing two partial captures can only prove that
/// the parts that were read did not change, and "nothing to compare" must never pass as
/// "unchanged". It cannot see what accessibility does not report: pixels drawn into a canvas,
/// image, video, or mirrored surface that exposes one opaque element, and changes to elements that
/// report no frame and no text.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowContentSignature(SnapshotWindowSummary);

impl WindowContentSignature {
    /// The signature of a completely captured window, or `None` when the capture was truncated.
    pub fn of(window: &Window) -> Option<Self> {
        fn complete(node: &crate::Node) -> bool {
            node.truncation_reason.is_none() && node.children.iter().all(complete)
        }
        fn unfocus(node: &mut crate::Node) {
            node.focused = None;
            node.children.iter_mut().for_each(unfocus);
        }
        if !complete(&window.root) {
            return None;
        }
        let mut root = window.root.clone();
        unfocus(&mut root);
        Some(Self(SnapshotWindowSummary {
            title: window.title.clone(),
            root,
        }))
    }
}

/// Whether a pointer target is a point measured in `screenshot` space, wherever it says so.
///
/// Such a target names an observation that exists only in the daemon that issued it, so it can
/// never be replayed later.
pub fn targets_screenshot_space(target: &Value) -> bool {
    let says_screenshot = |object: &Value| {
        object
            .get("coordinateSpace")
            .or_else(|| object.get("space"))
            .and_then(Value::as_str)
            == Some("screenshot")
    };
    pointer_target_is_point(target)
        && (says_screenshot(target) || target.get("point").is_some_and(says_screenshot))
}

/// The window of a capture that an image with bounds `frame` photographed: the one whose
/// accessibility frame agrees with them. `None` when no window agrees, or more than one does and
/// the image cannot be attributed without a guess.
pub fn window_depicted_by<'a>(windows: &'a [Window], frame: &Rect) -> Option<&'a Window> {
    let mut matching = windows.iter().filter(|window| {
        window
            .root
            .frame
            .is_some_and(|root| root.is_close(frame, WINDOW_IDENTITY_TOLERANCE))
    });
    match (matching.next(), matching.next()) {
        (Some(window), None) => Some(window),
        _ => None,
    }
}

fn non_empty(object: &Map<String, Value>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The space an object states, or `None` when it states none. `space` is the legacy spelling.
fn declared_space(object: &Map<String, Value>) -> Result<Option<PointSpace>, String> {
    let Some(raw) = object
        .get("coordinateSpace")
        .or_else(|| object.get("space"))
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    match raw {
        "screen" => Ok(Some(PointSpace::Screen)),
        "window" => Ok(Some(PointSpace::Window)),
        "screenshot" => Ok(Some(PointSpace::Screenshot)),
        _ => Err("point coordinateSpace must be screen, window, or screenshot".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(target: Value, app: Option<&str>) -> Result<PointTarget, String> {
        PointTarget::parse(&target, app)
    }

    #[test]
    fn all_three_shapes_parse_to_the_same_point() {
        let expected = PointTarget {
            x: 10.0,
            y: 20.0,
            space: PointSpace::Window,
            app: Some("TextEdit".into()),
            observation: None,
        };
        for target in [
            json!({"point":{"x":10,"y":20,"coordinateSpace":"window","app":"TextEdit"}}),
            json!({"app":"TextEdit","coordinateSpace":"window","point":{"x":10,"y":20}}),
            json!({"x":10,"y":20,"coordinateSpace":"window","app":"TextEdit"}),
        ] {
            assert_eq!(parse(target.clone(), None).unwrap(), expected, "{target}");
        }
    }

    #[test]
    fn the_point_outranks_the_wrapper_which_outranks_the_top_level_app() {
        let point = parse(
            json!({"app":"Wrapper","coordinateSpace":"screen",
                   "point":{"x":1,"y":2,"app":"Point","coordinateSpace":"window"}}),
            Some("TopLevel"),
        )
        .unwrap();
        assert_eq!(point.app.as_deref(), Some("Point"));
        assert_eq!(point.space, PointSpace::Window);

        let wrapper = parse(
            json!({"app":"Wrapper","point":{"x":1,"y":2}}),
            Some("TopLevel"),
        )
        .unwrap();
        assert_eq!(wrapper.app.as_deref(), Some("Wrapper"));

        let top = parse(json!({"point":{"x":1,"y":2}}), Some("TopLevel")).unwrap();
        assert_eq!(top.app.as_deref(), Some("TopLevel"));
        assert_eq!(top.space, PointSpace::Screen);
    }

    fn token() -> String {
        SinceToken::new("com.apple.Safari", &crate::SnapshotId("s7".into()), 3)
            .as_str()
            .to_owned()
    }

    #[test]
    fn the_legacy_space_key_is_read_and_an_empty_app_is_absent() {
        let point = parse(
            json!({"x":1,"y":2,"space":"screenshot","app":"Safari","observation":token()}),
            None,
        )
        .unwrap();
        assert_eq!(point.space, PointSpace::Screenshot);
        let bare = parse(json!({"x":1,"y":2,"app":""}), Some("")).unwrap();
        assert_eq!(bare.app, None);
    }

    #[test]
    fn window_relative_points_require_an_app_and_malformed_points_are_refused() {
        assert!(
            parse(json!({"x":1,"y":2,"coordinateSpace":"window"}), None)
                .unwrap_err()
                .contains("requires app")
        );
        assert!(
            parse(json!({"x":1,"y":2,"coordinateSpace":"pixels"}), None)
                .unwrap_err()
                .contains("screen, window, or screenshot")
        );
        assert!(
            parse(json!({"point":{"x":"1","y":2}}), None)
                .unwrap_err()
                .contains("numeric")
        );
        assert!(parse(json!({"point":5}), None).is_err());
    }

    #[test]
    fn a_screenshot_point_is_bound_to_its_observation_from_the_point_or_its_wrapper() {
        let on_point = parse(
            json!({"point":{"x":1,"y":2,"coordinateSpace":"screenshot","observation":token()}}),
            Some("Safari"),
        )
        .unwrap();
        assert_eq!(on_point.observation.unwrap().as_str(), token());
        let on_wrapper = parse(
            json!({"app":"Safari","coordinateSpace":"screenshot","observation":token(),
                   "point":{"x":1,"y":2}}),
            None,
        )
        .unwrap();
        assert_eq!(on_wrapper.observation.unwrap().as_str(), token());
    }

    #[test]
    fn unbound_screenshot_points_and_misplaced_observations_are_refused() {
        assert_eq!(
            parse(
                json!({"x":1,"y":2,"coordinateSpace":"screenshot","app":"Safari"}),
                None
            )
            .unwrap_err(),
            UNBOUND_SCREENSHOT_POINT
        );
        assert!(
            parse(
                json!({"x":1,"y":2,"coordinateSpace":"window","app":"Safari","observation":token()}),
                None
            )
            .unwrap_err()
            .contains("not measured on an image")
        );
        assert!(
            parse(
                json!({"x":1,"y":2,"coordinateSpace":"screenshot","app":"Safari","observation":"s7"}),
                None
            )
            .unwrap_err()
            .contains("since token")
        );
    }

    #[test]
    fn screenshot_pixels_scale_per_axis_and_pixels_outside_the_image_are_refused() {
        let geometry = ScreenshotGeometry {
            width: 1280,
            height: 720,
            frame: Rect {
                x: 100.0,
                y: 50.0,
                width: 1600.0,
                height: 1000.0,
            },
        };
        assert_eq!(geometry.to_screen((640.0, 360.0)).unwrap(), (900.0, 550.0));
        assert_eq!(geometry.to_screen((0.0, 0.0)).unwrap(), (100.0, 50.0));
        for outside in [(1280.0, 10.0), (10.0, 720.0), (-1.0, 10.0), (f64::NAN, 1.0)] {
            assert!(geometry.to_screen(outside).is_err(), "{outside:?}");
        }
    }

    #[test]
    fn screenshot_space_is_recognized_on_the_point_or_its_wrapper() {
        assert!(targets_screenshot_space(
            &json!({"app":"A","coordinateSpace":"screenshot","point":{"x":1,"y":2}})
        ));
        assert!(targets_screenshot_space(
            &json!({"point":{"x":1,"y":2,"space":"screenshot"}})
        ));
        assert!(!targets_screenshot_space(
            &json!({"x":1,"y":2,"coordinateSpace":"window","app":"A"})
        ));
        assert!(!targets_screenshot_space(
            &json!({"app":"A","name":"B","coordinateSpace":"screenshot"})
        ));
    }

    fn window(scroll: f64, focused: Option<bool>) -> Window {
        serde_json::from_value(json!({
            "title": "policy.hujson",
            "root": {"role": "AXWindow", "frame": {"x":0,"y":0,"width":800,"height":600},
                     "children": [{"role": "AXTextArea", "focused": focused,
                                   "frame": {"x":0,"y":scroll,"width":800,"height":9000}}]}
        }))
        .unwrap()
    }

    #[test]
    fn the_content_signature_sees_scrolling_and_ignores_focus() {
        assert_ne!(
            WindowContentSignature::of(&window(-1200.0, None)),
            WindowContentSignature::of(&window(-4000.0, None))
        );
        assert_eq!(
            WindowContentSignature::of(&window(-1200.0, Some(false))),
            WindowContentSignature::of(&window(-1200.0, Some(true)))
        );
        assert!(WindowContentSignature::of(&window(0.0, None)).is_some());
    }

    #[test]
    fn a_truncated_window_has_no_signature() {
        let mut cut = window(-1200.0, None);
        cut.root.children[0].truncation_reason = Some("node limit reached".into());
        assert!(WindowContentSignature::of(&cut).is_none());
        let mut cut_at_root = window(-1200.0, None);
        cut_at_root.root.truncation_reason = Some("depth limit reached".into());
        assert!(WindowContentSignature::of(&cut_at_root).is_none());
    }

    #[test]
    fn an_image_is_attributed_to_exactly_one_window_or_none() {
        let frame = Rect {
            x: 2.0,
            y: 1.0,
            width: 801.0,
            height: 600.0,
        };
        let one = [window(0.0, None)];
        assert!(window_depicted_by(&one, &frame).is_some());
        let two = [window(0.0, None), window(5.0, None)];
        assert!(window_depicted_by(&two, &frame).is_none());
        let far = Rect { x: 300.0, ..frame };
        assert!(window_depicted_by(&one, &far).is_none());
    }

    #[test]
    fn recorded_point_fallbacks_are_points() {
        assert!(pointer_target_is_point(
            &json!({"app":"com.apple.TextEdit","point":{"x":1,"y":2}})
        ));
        assert!(pointer_target_is_point(&json!({"x":1,"y":2})));
        assert!(!pointer_target_is_point(&json!({"app":"A","name":"B"})));
    }
}
