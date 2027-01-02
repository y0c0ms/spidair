//! Wire format: decoding server messages and encoding viewer messages. Every message is a JSON text frame with
//! `"v":1` (the envelope). The session protocol is 2 (input and navigation); the server's `hello` may say any protocol
//! from 1 up (a newer daemon is accepted and reported; the caller decides what it can use). Unknown message types are
//! skipped; any other envelope version is an error.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::input::{Direction, KeyAction, MouseAction, MouseButton, ViewInput};
use crate::{CaptionPhase, Error, Frame, PauseReason, Result, ViewEvent};

/// The envelope version this client speaks.
const VERSION: u64 = 1;
/// The lowest protocol a server `hello` may carry: 1 (view and stop/resume). Higher protocols (2 adds input and
/// navigation, 3 adds the picker) are accepted and reported in [`ViewEvent::Hello`]; a protocol 0 is an error.
const MIN_PROTOCOL: u32 = 1;

/// A message the viewer sends to the server.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ViewCommand {
    /// Operator pressed stop: the server cancels the agent's command and refuses browser commands until resume.
    Stop,
    /// Operator resumed the agent.
    Resume,
    /// This viewer shows the browser's own window (protocol 4): no frames for it.
    Window,
    /// The operator used that window while the agent drove (protocol 4): the agent waits until resume.
    TakeOver,
    /// An input or navigation; `id` (when set) is echoed back in the server's `ack`.
    Input { input: ViewInput, id: Option<u64> },
    /// The panel's viewport: the size of the view in physical panel pixels and the device scale (1 or 2). The
    /// extension applies it at device scale 1, so CSS pixels equal physical pixels there.
    Viewport { width: u32, height: u32, scale: u32 },
    /// Pick mode: on, the page highlights the element under the pointer and the next click reports it
    /// ([`ViewEvent::Picked`]) instead of reaching the page; off, it ends.
    Pick { on: bool },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelloWire {
    protocol: u64,
    driving: bool,
    tab_id: Option<u64>,
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameWire {
    seq: u64,
    tab_id: u64,
    url: String,
    title: String,
    ts: u64,
    #[serde(deserialize_with = "crate::pixels::pixels")]
    width: u32,
    #[serde(deserialize_with = "crate::pixels::pixels")]
    height: u32,
    #[serde(default, deserialize_with = "crate::pixels::pixels_opt")]
    css_width: Option<u32>,
    #[serde(default, deserialize_with = "crate::pixels::pixels_opt")]
    css_height: Option<u32>,
    jpeg: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum PhaseWire {
    Start,
    End,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CaptionWire {
    tab_id: Option<u64>,
    phase: PhaseWire,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusWire {
    driving: bool,
    tab_id: Option<u64>,
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AckWire {
    id: u64,
    ok: bool,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PickedWire {
    tab_id: Option<u64>,
    /// The element's ref; absent or null on the wire is the empty string.
    #[serde(rename = "ref")]
    ref_: Option<String>,
    css: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NavWire {
    tab_id: Option<u64>,
    url: String,
    title: Option<String>,
    can_back: bool,
    can_forward: bool,
}

/// The envelope every viewer message shares: `{"v":1,"type":...}` followed by the message body.
#[derive(Serialize)]
struct Envelope<'a, T: Serialize> {
    v: u64,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(flatten)]
    body: T,
}

#[derive(Serialize)]
struct IdWire {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
}

#[derive(Serialize)]
struct MouseBody {
    action: &'static str,
    x: f64,
    y: f64,
    button: &'static str,
    #[serde(rename = "clickCount")]
    click_count: u32,
    modifiers: u32,
    #[serde(flatten)]
    id: IdWire,
}

#[derive(Serialize)]
struct WheelBody {
    x: f64,
    y: f64,
    #[serde(rename = "deltaX")]
    delta_x: f64,
    #[serde(rename = "deltaY")]
    delta_y: f64,
    modifiers: u32,
    #[serde(flatten)]
    id: IdWire,
}

#[derive(Serialize)]
struct KeyBody<'a> {
    action: &'static str,
    key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
    modifiers: u32,
    #[serde(flatten)]
    id: IdWire,
}

#[derive(Serialize)]
struct TextBody<'a> {
    text: &'a str,
    #[serde(flatten)]
    id: IdWire,
}

#[derive(Serialize)]
struct NavigateBody<'a> {
    url: &'a str,
    #[serde(flatten)]
    id: IdWire,
}

#[derive(Serialize)]
struct HistoryBody {
    direction: &'static str,
    #[serde(flatten)]
    id: IdWire,
}

#[derive(Serialize)]
struct ViewportBody {
    width: u32,
    height: u32,
    scale: u32,
}

#[derive(Serialize)]
struct PickBody {
    on: bool,
}

#[derive(Serialize)]
struct EmptyBody {
    #[serde(flatten)]
    id: IdWire,
}

/// Decodes one server text frame. `Ok(None)` means a well-formed message of an unknown type (skip it).
pub(crate) fn parse_server_text(text: &str) -> Result<Option<ViewEvent>> {
    let value: Value = serde_json::from_str(text)?;
    let version = value.get("v").and_then(Value::as_u64);
    if version != Some(VERSION) {
        return Err(Error::UnsupportedVersion(format!(
            "v={}",
            value.get("v").unwrap_or(&Value::Null)
        )));
    }
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Error::Malformed("message has no type".to_owned()))?;
    match kind.as_str() {
        "hello" => {
            let hello: HelloWire = serde_json::from_value(value)?;
            let protocol = u32::try_from(hello.protocol)
                .ok()
                .filter(|protocol| *protocol >= MIN_PROTOCOL)
                .ok_or_else(|| Error::UnsupportedVersion(format!("protocol {}", hello.protocol)))?;
            Ok(Some(ViewEvent::Hello {
                protocol,
                driving: hello.driving,
                tab_id: hello.tab_id,
                reason: parse_reason(hello.reason.as_deref())?,
            }))
        }
        "frame" => {
            let frame: FrameWire = serde_json::from_value(value)?;
            Ok(Some(ViewEvent::Frame(frame.into_frame()?)))
        }
        "caption" => {
            let caption: CaptionWire = serde_json::from_value(value)?;
            Ok(Some(ViewEvent::Caption {
                tab_id: caption.tab_id,
                phase: match caption.phase {
                    PhaseWire::Start => CaptionPhase::Start,
                    PhaseWire::End => CaptionPhase::End,
                },
                text: caption.text,
            }))
        }
        "status" => {
            let status: StatusWire = serde_json::from_value(value)?;
            Ok(Some(ViewEvent::Status {
                driving: status.driving,
                tab_id: status.tab_id,
                reason: parse_reason(status.reason.as_deref())?,
            }))
        }
        "ack" => {
            let ack: AckWire = serde_json::from_value(value)?;
            Ok(Some(ViewEvent::Ack {
                id: ack.id,
                ok: ack.ok,
                error: ack.error,
            }))
        }
        "picked" => {
            let picked: PickedWire = serde_json::from_value(value)?;
            Ok(Some(ViewEvent::Picked {
                tab_id: picked.tab_id,
                ref_: picked.ref_.unwrap_or_default(),
                css: picked.css,
            }))
        }
        "nav" => {
            let nav: NavWire = serde_json::from_value(value)?;
            Ok(Some(ViewEvent::Nav {
                tab_id: nav.tab_id,
                url: nav.url,
                title: nav.title,
                can_back: nav.can_back,
                can_forward: nav.can_forward,
            }))
        }
        _ => Ok(None),
    }
}

/// Maps the wire `reason` (`"stop"` or `"user"`, or absent) to a [`PauseReason`].
fn parse_reason(reason: Option<&str>) -> Result<Option<PauseReason>> {
    match reason {
        None => Ok(None),
        Some("stop") => Ok(Some(PauseReason::Stop)),
        Some("user") => Ok(Some(PauseReason::User)),
        Some(other) => Err(Error::Malformed(format!("unknown pause reason {other:?}"))),
    }
}

/// A message that is only its type.
fn plain(kind: &'static str) -> Result<String> {
    Ok(serde_json::to_string(&Envelope {
        v: VERSION,
        kind,
        body: EmptyBody {
            id: IdWire { id: None },
        },
    })?)
}

/// Encodes a viewer message as its exact wire text, e.g. `{"v":1,"type":"stop"}`.
pub(crate) fn command_text(command: &ViewCommand) -> Result<String> {
    let text = match command {
        ViewCommand::Stop => plain("stop")?,
        ViewCommand::Resume => plain("resume")?,
        ViewCommand::Window => plain("window")?,
        ViewCommand::TakeOver => plain("takeover")?,
        ViewCommand::Input { input, id } => input_text(input, *id)?,
        ViewCommand::Viewport { width, height, scale } => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "viewport",
            body: ViewportBody {
                width: *width,
                height: *height,
                scale: *scale,
            },
        })?,
        ViewCommand::Pick { on } => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "pick",
            body: PickBody { on: *on },
        })?,
    };
    Ok(text)
}

/// Encodes one input or navigation message. Optional fields are omitted when absent; modifiers are always sent.
#[expect(
    clippy::too_many_lines,
    reason = "one arm per message type; each arm is a plain struct literal"
)]
fn input_text(input: &ViewInput, id: Option<u64>) -> Result<String> {
    let id = IdWire { id };
    let text = match input {
        ViewInput::Mouse {
            action,
            x,
            y,
            button,
            click_count,
            modifiers,
        } => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "mouse",
            body: MouseBody {
                action: mouse_action_name(*action),
                x: *x,
                y: *y,
                button: mouse_button_name(*button),
                click_count: *click_count,
                modifiers: *modifiers,
                id,
            },
        })?,
        ViewInput::Wheel {
            x,
            y,
            delta_x,
            delta_y,
            modifiers,
        } => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "wheel",
            body: WheelBody {
                x: *x,
                y: *y,
                delta_x: *delta_x,
                delta_y: *delta_y,
                modifiers: *modifiers,
                id,
            },
        })?,
        ViewInput::Key {
            action,
            key,
            text,
            modifiers,
        } => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "key",
            body: KeyBody {
                action: key_action_name(*action),
                key,
                text: text.as_deref(),
                modifiers: *modifiers,
                id,
            },
        })?,
        ViewInput::Text(text) => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "text",
            body: TextBody { text, id },
        })?,
        ViewInput::Navigate(url) => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "navigate",
            body: NavigateBody { url, id },
        })?,
        ViewInput::History(direction) => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "history",
            body: HistoryBody {
                direction: match direction {
                    Direction::Back => "back",
                    Direction::Forward => "forward",
                },
                id,
            },
        })?,
        ViewInput::Reload => serde_json::to_string(&Envelope {
            v: VERSION,
            kind: "reload",
            body: EmptyBody { id },
        })?,
    };
    Ok(text)
}

fn mouse_action_name(action: MouseAction) -> &'static str {
    match action {
        MouseAction::Move => "move",
        MouseAction::Down => "down",
        MouseAction::Up => "up",
    }
}

fn mouse_button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Middle => "middle",
        MouseButton::Right => "right",
        MouseButton::None => "none",
    }
}

fn key_action_name(action: KeyAction) -> &'static str {
    match action {
        KeyAction::Press => "press",
        KeyAction::Down => "down",
        KeyAction::Up => "up",
    }
}

impl FrameWire {
    fn into_frame(self) -> Result<Frame> {
        let jpeg = base64::engine::general_purpose::STANDARD.decode(self.jpeg.as_bytes())?;
        Ok(Frame {
            seq: self.seq,
            tab_id: self.tab_id,
            url: self.url,
            title: self.title,
            ts: self.ts,
            width: self.width,
            height: self.height,
            css_width: self.css_width,
            css_height: self.css_height,
            jpeg,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(input: ViewInput, id: Option<u64>) -> String {
        command_text(&ViewCommand::Input { input, id }).expect("encodes")
    }

    #[test]
    fn stop_and_resume_text_is_unchanged() {
        assert_eq!(
            command_text(&ViewCommand::Stop).expect("encodes"),
            r#"{"v":1,"type":"stop"}"#
        );
        assert_eq!(
            command_text(&ViewCommand::Resume).expect("encodes"),
            r#"{"v":1,"type":"resume"}"#
        );
        assert_eq!(
            command_text(&ViewCommand::Window).expect("encodes"),
            r#"{"v":1,"type":"window"}"#
        );
        assert_eq!(
            command_text(&ViewCommand::TakeOver).expect("encodes"),
            r#"{"v":1,"type":"takeover"}"#
        );
    }

    #[test]
    fn viewport_text_is_exact() {
        assert_eq!(
            command_text(&ViewCommand::Viewport {
                width: 1280,
                height: 800,
                scale: 2,
            })
            .expect("encodes"),
            r#"{"v":1,"type":"viewport","width":1280,"height":800,"scale":2}"#
        );
    }

    #[test]
    fn pick_text_is_exact_for_on_and_off() {
        assert_eq!(
            command_text(&ViewCommand::Pick { on: true }).expect("encodes"),
            r#"{"v":1,"type":"pick","on":true}"#
        );
        assert_eq!(
            command_text(&ViewCommand::Pick { on: false }).expect("encodes"),
            r#"{"v":1,"type":"pick","on":false}"#
        );
    }

    #[test]
    fn picked_parses_with_and_without_ref_and_ignores_unknown_fields() {
        assert_eq!(
            parse_server_text(
                r#"{"v":1,"type":"picked","tabId":7,"ref":"e12","css":"main > button.buy","extra":[1,2]}"#
            )
            .expect("decodes"),
            Some(ViewEvent::Picked {
                tab_id: Some(7),
                ref_: "e12".into(),
                css: "main > button.buy".into(),
            })
        );
        assert_eq!(
            parse_server_text(r##"{"v":1,"type":"picked","tabId":null,"css":"#hero"}"##).expect("decodes"),
            Some(ViewEvent::Picked {
                tab_id: None,
                ref_: String::new(),
                css: "#hero".into(),
            })
        );
        assert_eq!(
            parse_server_text(r#"{"v":1,"type":"picked","ref":null,"css":"a"}"#).expect("decodes"),
            Some(ViewEvent::Picked {
                tab_id: None,
                ref_: String::new(),
                css: "a".into(),
            })
        );
        assert!(matches!(
            parse_server_text(r#"{"v":1,"type":"picked","ref":"e1"}"#),
            Err(Error::Json(_))
        ));
    }

    #[test]
    fn mouse_text_without_and_with_id() {
        let mouse = |action, button, click_count| ViewInput::Mouse {
            action,
            x: 10.5,
            y: 20.0,
            button,
            click_count,
            modifiers: 2,
        };
        assert_eq!(
            input(mouse(MouseAction::Move, MouseButton::None, 0), None),
            r#"{"v":1,"type":"mouse","action":"move","x":10.5,"y":20.0,"button":"none","clickCount":0,"modifiers":2}"#
        );
        assert_eq!(
            input(mouse(MouseAction::Down, MouseButton::Left, 1), Some(4)),
            r#"{"v":1,"type":"mouse","action":"down","x":10.5,"y":20.0,"button":"left","clickCount":1,"modifiers":2,"id":4}"#
        );
        assert_eq!(
            input(mouse(MouseAction::Up, MouseButton::Right, 2), None),
            r#"{"v":1,"type":"mouse","action":"up","x":10.5,"y":20.0,"button":"right","clickCount":2,"modifiers":2}"#
        );
        assert_eq!(
            input(mouse(MouseAction::Up, MouseButton::Middle, 1), Some(0)),
            r#"{"v":1,"type":"mouse","action":"up","x":10.5,"y":20.0,"button":"middle","clickCount":1,"modifiers":2,"id":0}"#
        );
    }

    #[test]
    fn wheel_text_without_and_with_id() {
        let wheel = |modifiers| ViewInput::Wheel {
            x: 1.0,
            y: 2.5,
            delta_x: -3.0,
            delta_y: 120.0,
            modifiers,
        };
        assert_eq!(
            input(wheel(0), None),
            r#"{"v":1,"type":"wheel","x":1.0,"y":2.5,"deltaX":-3.0,"deltaY":120.0,"modifiers":0}"#
        );
        assert_eq!(
            input(wheel(8), Some(12)),
            r#"{"v":1,"type":"wheel","x":1.0,"y":2.5,"deltaX":-3.0,"deltaY":120.0,"modifiers":8,"id":12}"#
        );
    }

    #[test]
    fn key_text_without_and_with_id_and_text() {
        let key = |text: Option<&str>| ViewInput::Key {
            action: KeyAction::Press,
            key: "Enter".into(),
            text: text.map(str::to_owned),
            modifiers: 0,
        };
        assert_eq!(
            input(key(None), None),
            r#"{"v":1,"type":"key","action":"press","key":"Enter","modifiers":0}"#
        );
        assert_eq!(
            input(key(Some("\r")), Some(5)),
            r#"{"v":1,"type":"key","action":"press","key":"Enter","text":"\r","modifiers":0,"id":5}"#
        );
        let up = ViewInput::Key {
            action: KeyAction::Up,
            key: "Shift".into(),
            text: None,
            modifiers: 8,
        };
        assert_eq!(
            input(up, None),
            r#"{"v":1,"type":"key","action":"up","key":"Shift","modifiers":8}"#
        );
        let down = ViewInput::Key {
            action: KeyAction::Down,
            key: "a".into(),
            text: None,
            modifiers: 0,
        };
        assert_eq!(
            input(down, Some(6)),
            r#"{"v":1,"type":"key","action":"down","key":"a","modifiers":0,"id":6}"#
        );
    }

    #[test]
    fn text_navigate_history_reload_without_and_with_id() {
        assert_eq!(
            input(ViewInput::Text("héllo \"q\"".into()), None),
            r#"{"v":1,"type":"text","text":"héllo \"q\""}"#
        );
        assert_eq!(
            input(ViewInput::Text(String::new()), Some(1)),
            r#"{"v":1,"type":"text","text":"","id":1}"#
        );
        assert_eq!(
            input(ViewInput::Navigate("https://example.test/a?b=1".into()), None),
            r#"{"v":1,"type":"navigate","url":"https://example.test/a?b=1"}"#
        );
        assert_eq!(
            input(ViewInput::Navigate("https://example.test/".into()), Some(2)),
            r#"{"v":1,"type":"navigate","url":"https://example.test/","id":2}"#
        );
        assert_eq!(
            input(ViewInput::History(Direction::Back), None),
            r#"{"v":1,"type":"history","direction":"back"}"#
        );
        assert_eq!(
            input(ViewInput::History(Direction::Forward), Some(3)),
            r#"{"v":1,"type":"history","direction":"forward","id":3}"#
        );
        assert_eq!(input(ViewInput::Reload, None), r#"{"v":1,"type":"reload"}"#);
        assert_eq!(input(ViewInput::Reload, Some(7)), r#"{"v":1,"type":"reload","id":7}"#);
    }

    #[test]
    fn hello_accepts_any_protocol_from_1_and_rejects_0() {
        for protocol in [1, 2, 3, 4, u32::MAX] {
            let text = format!(r#"{{"v":1,"type":"hello","protocol":{protocol},"driving":false,"tabId":null}}"#);
            assert_eq!(
                parse_server_text(&text).expect("decodes"),
                Some(ViewEvent::Hello {
                    protocol,
                    driving: false,
                    tab_id: None,
                    reason: None
                })
            );
        }
        let text = r#"{"v":1,"type":"hello","protocol":0,"driving":false,"tabId":null}"#;
        assert!(matches!(parse_server_text(text), Err(Error::UnsupportedVersion(_))));
        let text = r#"{"v":1,"type":"hello","protocol":4294967296,"driving":false,"tabId":null}"#;
        assert!(matches!(parse_server_text(text), Err(Error::UnsupportedVersion(_))));
    }

    #[test]
    fn envelope_other_than_1_is_rejected() {
        let text = r#"{"v":2,"type":"ack","id":1,"ok":true}"#;
        assert!(matches!(parse_server_text(text), Err(Error::UnsupportedVersion(_))));
    }

    #[test]
    fn hello_and_status_carry_the_pause_reason() {
        assert_eq!(
            parse_server_text(r#"{"v":1,"type":"hello","protocol":2,"driving":false,"tabId":7,"reason":"stop"}"#)
                .expect("decodes"),
            Some(ViewEvent::Hello {
                protocol: 2,
                driving: false,
                tab_id: Some(7),
                reason: Some(PauseReason::Stop)
            })
        );
        assert_eq!(
            parse_server_text(r#"{"v":1,"type":"status","driving":false,"tabId":null,"reason":"user"}"#)
                .expect("decodes"),
            Some(ViewEvent::Status {
                driving: false,
                tab_id: None,
                reason: Some(PauseReason::User)
            })
        );
        assert_eq!(
            parse_server_text(r#"{"v":1,"type":"status","driving":true,"tabId":3}"#).expect("decodes"),
            Some(ViewEvent::Status {
                driving: true,
                tab_id: Some(3),
                reason: None
            })
        );
        assert!(matches!(
            parse_server_text(r#"{"v":1,"type":"status","driving":false,"reason":"bored"}"#),
            Err(Error::Malformed(_))
        ));
    }

    #[test]
    fn ack_decodes_with_and_without_error() {
        assert_eq!(
            parse_server_text(r#"{"v":1,"type":"ack","id":9,"ok":true}"#).expect("decodes"),
            Some(ViewEvent::Ack {
                id: 9,
                ok: true,
                error: None
            })
        );
        assert_eq!(
            parse_server_text(r#"{"v":1,"type":"ack","id":10,"ok":false,"error":"no tab"}"#).expect("decodes"),
            Some(ViewEvent::Ack {
                id: 10,
                ok: false,
                error: Some("no tab".into())
            })
        );
    }

    #[test]
    fn nav_decodes_with_and_without_optional_fields() {
        assert_eq!(
            parse_server_text(
                r#"{"v":1,"type":"nav","tabId":7,"url":"https://example.test/","title":"Example","canBack":true,"canForward":false}"#
            )
            .expect("decodes"),
            Some(ViewEvent::Nav {
                tab_id: Some(7),
                url: "https://example.test/".into(),
                title: Some("Example".into()),
                can_back: true,
                can_forward: false
            })
        );
        assert_eq!(
            parse_server_text(r#"{"v":1,"type":"nav","url":"about:blank","canBack":false,"canForward":false}"#)
                .expect("decodes"),
            Some(ViewEvent::Nav {
                tab_id: None,
                url: "about:blank".into(),
                title: None,
                can_back: false,
                can_forward: false
            })
        );
    }

    #[test]
    fn frame_decodes_with_and_without_css_size() {
        let body = |extra: &str| {
            format!(
                r#"{{"v":1,"type":"frame","seq":1,"tabId":7,"url":"u","title":"t","ts":5,"width":640,"height":480,{extra}"jpeg":"/9j/4AAQ"}}"#
            )
        };
        let Some(ViewEvent::Frame(bare)) = parse_server_text(&body("")).expect("decodes") else {
            panic!("expected a frame")
        };
        assert_eq!((bare.css_width, bare.css_height), (None, None));
        let Some(ViewEvent::Frame(sized)) =
            parse_server_text(&body(r#""cssWidth":800,"cssHeight":600,"#)).expect("decodes")
        else {
            panic!("expected a frame")
        };
        assert_eq!((sized.css_width, sized.css_height), (Some(800), Some(600)));
        assert_eq!((sized.width, sized.height, sized.jpeg.len()), (640, 480, 6));
    }
}
