//! Behaviour of the view client against a fake server: parsing, latest-frame-wins, forward compatibility,
//! auth, version checks, and the exact stop/resume wire text.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::time::Duration;

use crate::common::{Out, accept_checked, bind, frame_json, spawn};
use futures::{SinkExt, StreamExt};
use spidair_browser_view::{
    CaptionPhase, Direction, Error, Frame, KeyAction, MouseAction, MouseButton, PauseReason, ViewClient, ViewEvent,
    ViewInput,
};
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

const TOKEN: &str = "tok-ABC_123.x~y";
const JPEG: [u8; 6] = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
const JPEG_B64: &str = "/9j/4AAQ";

async fn next(client: &mut ViewClient) -> ViewEvent {
    timeout(Duration::from_secs(5), client.next_event())
        .await
        .expect("event within 5s")
        .expect("no error")
        .expect("not closed")
}

#[tokio::test]
async fn parses_hello_frame_caption_status() {
    let server = spawn(
        TOKEN,
        vec![
            Out::Text(r#"{"v":1,"type":"hello","protocol":1,"driving":true,"tabId":7}"#.into()),
            Out::Text(frame_json(1, JPEG_B64)),
            Out::Text(r#"{"v":1,"type":"caption","tabId":7,"phase":"start","text":"Opening the page"}"#.into()),
            Out::Text(r#"{"v":1,"type":"status","driving":false,"tabId":null}"#.into()),
        ],
    )
    .await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");

    let mut events = Vec::new();
    for _ in 0..4 {
        events.push(next(&mut client).await);
    }
    assert!(events.contains(&ViewEvent::Hello {
        protocol: 1,
        driving: true,
        tab_id: Some(7),
        reason: None,
    }));
    assert!(events.contains(&ViewEvent::Caption {
        tab_id: Some(7),
        phase: CaptionPhase::Start,
        text: "Opening the page".into(),
    }));
    assert!(events.contains(&ViewEvent::Status {
        driving: false,
        tab_id: None,
        reason: None,
    }));
    let frame = events
        .iter()
        .find_map(|event| match event {
            ViewEvent::Frame(frame) => Some(frame.clone()),
            _ => None,
        })
        .expect("a frame");
    assert_eq!(
        frame,
        Frame {
            seq: 1,
            tab_id: 7,
            url: "https://example.test/".into(),
            title: "Example".into(),
            ts: 1_700_000_000_123,
            width: 640,
            height: 480,
            css_width: None,
            css_height: None,
            jpeg: JPEG.to_vec(),
        }
    );
    assert_eq!(client.dropped_frames(), 0);
}

#[tokio::test]
async fn slow_consumer_gets_latest_frame_and_drops_are_counted() {
    let mut script = vec![Out::Text(
        r#"{"v":1,"type":"hello","protocol":1,"driving":false,"tabId":null}"#.into(),
    )];
    script.extend((1..=50).map(|seq| Out::Text(frame_json(seq, JPEG_B64))));
    let server = spawn(TOKEN, script).await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert_eq!(
        next(&mut client).await,
        ViewEvent::Hello {
            protocol: 1,
            driving: false,
            tab_id: None,
            reason: None,
        }
    );

    // The reader keeps up with the server; wait until it has seen all 50 frames (49 overwritten unread).
    let deadline = Instant::now() + Duration::from_secs(5);
    while client.dropped_frames() < 49 {
        assert!(Instant::now() < deadline, "reader did not process 50 frames");
        sleep(Duration::from_millis(5)).await;
    }
    let ViewEvent::Frame(frame) = next(&mut client).await else {
        panic!("expected the latest frame")
    };
    assert_eq!(frame.seq, 50);
    assert_eq!(client.dropped_frames(), 49);
    // Nothing older is queued behind it.
    assert!(timeout(Duration::from_millis(100), client.next_event()).await.is_err());
}

#[tokio::test]
async fn unknown_message_types_are_ignored() {
    let server = spawn(
        TOKEN,
        vec![
            Out::Text(r#"{"v":1,"type":"telemetry-v9","whatever":[1,2,3]}"#.into()),
            Out::Text(r#"{"v":1,"type":"status","driving":true,"tabId":3}"#.into()),
        ],
    )
    .await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert_eq!(
        next(&mut client).await,
        ViewEvent::Status {
            driving: true,
            tab_id: Some(3),
            reason: None,
        }
    );
}

#[tokio::test]
async fn token_is_checked_by_the_server() {
    let server = spawn(TOKEN, vec![]).await;
    let result = ViewClient::connect(&server.url, "wrong-token").await;
    assert!(
        matches!(result, Err(Error::WebSocket(_))),
        "a bad token must fail the handshake"
    );
}

#[tokio::test]
async fn newer_protocol_is_accepted_and_reported() {
    let server = spawn(
        TOKEN,
        vec![Out::Text(
            r#"{"v":1,"type":"hello","protocol":3,"driving":false,"tabId":null}"#.into(),
        )],
    )
    .await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    match client.next_event().await.expect("protocol 3 decodes") {
        Some(ViewEvent::Hello { protocol, .. }) => assert_eq!(protocol, 3),
        other => panic!("expected hello, got {other:?}"),
    }
}

#[tokio::test]
async fn protocol_0_is_an_error() {
    let server = spawn(
        TOKEN,
        vec![Out::Text(
            r#"{"v":1,"type":"hello","protocol":0,"driving":false,"tabId":null}"#.into(),
        )],
    )
    .await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    let err = client.next_event().await.expect_err("protocol 0 must fail");
    assert!(matches!(err, Error::UnsupportedVersion(_)), "got {err:?}");
    assert!(
        matches!(client.next_event().await, Ok(None)),
        "the stream ends after an error"
    );
}

#[tokio::test]
async fn message_version_other_than_one_is_an_error() {
    let server = spawn(
        TOKEN,
        vec![Out::Text(
            r#"{"v":2,"type":"status","driving":false,"tabId":null}"#.into(),
        )],
    )
    .await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert!(matches!(client.next_event().await, Err(Error::UnsupportedVersion(_))));
}

#[tokio::test]
async fn bad_base64_and_bad_json_are_errors() {
    let server = spawn(TOKEN, vec![Out::Text(frame_json(1, "%%%not-base64"))]).await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert!(matches!(client.next_event().await, Err(Error::Base64(_))));

    let server = spawn(TOKEN, vec![Out::Text("{not json".into())]).await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert!(matches!(client.next_event().await, Err(Error::Json(_))));
}

#[tokio::test]
async fn clean_close_yields_none_and_commands_then_fail() {
    let server = spawn(TOKEN, vec![Out::Close]).await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert!(matches!(
        timeout(Duration::from_secs(5), client.next_event()).await,
        Ok(Ok(None))
    ));
    assert!(matches!(client.stop().await, Err(Error::Closed)));
}

#[tokio::test]
async fn stop_and_resume_send_the_exact_wire_text() {
    let mut server = spawn(TOKEN, vec![]).await;
    let client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    client.stop().await.expect("stop");
    client.resume().await.expect("resume");
    assert_eq!(
        server.commands.recv().await.as_deref(),
        Some(r#"{"v":1,"type":"stop"}"#)
    );
    assert_eq!(
        server.commands.recv().await.as_deref(),
        Some(r#"{"v":1,"type":"resume"}"#)
    );
}

#[tokio::test]
async fn a_frame_with_a_fractional_size_is_rounded_and_the_view_goes_on() {
    let server = spawn(
        TOKEN,
        vec![
            Out::Text(frame_json(1, JPEG_B64).replace(
                r#""width":640,"height":480"#,
                r#""width":1536.8,"height":864.4,"cssWidth":768.4"#,
            )),
            Out::Text(r#"{"v":1,"type":"status","driving":false,"tabId":null}"#.into()),
        ],
    )
    .await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    let mut frame = None;
    let mut status = false;
    for _ in 0..2 {
        match next(&mut client).await {
            ViewEvent::Frame(f) => frame = Some(f),
            ViewEvent::Status { .. } => status = true,
            other => panic!("{other:?}"),
        }
    }
    let frame = frame.expect("the frame");
    assert_eq!((frame.width, frame.height, frame.css_width), (1537, 864, Some(768)));
    assert!(status, "the view goes on after it");
}

#[tokio::test]
async fn commands_go_out_while_nobody_reads_a_full_event_queue() {
    let captions = (0..100)
        .map(|n| {
            Out::Text(format!(
                r#"{{"v":1,"type":"caption","tabId":7,"phase":"start","text":"step {n}"}}"#
            ))
        })
        .collect();
    let mut server = spawn(TOKEN, captions).await;
    let client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    // The captions arrive and fill the event queue; the viewer reads none of them.
    sleep(Duration::from_millis(300)).await;
    let stops = async {
        for _ in 0..10 {
            client.stop().await.expect("stop");
        }
    };
    timeout(Duration::from_secs(5), stops)
        .await
        .expect("the stops are not held up by the events");
    for _ in 0..10 {
        let sent = timeout(Duration::from_secs(5), server.commands.recv())
            .await
            .expect("sent");
        assert_eq!(sent.as_deref(), Some(r#"{"v":1,"type":"stop"}"#));
    }
}

#[tokio::test]
async fn a_viewer_of_the_browsers_window_says_so_and_takes_over() {
    let mut server = spawn(TOKEN, vec![]).await;
    let client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    client.watch_window().await.expect("window");
    client.take_over().await.expect("takeover");
    assert_eq!(
        server.commands.recv().await.as_deref(),
        Some(r#"{"v":1,"type":"window"}"#)
    );
    assert_eq!(
        server.commands.recv().await.as_deref(),
        Some(r#"{"v":1,"type":"takeover"}"#)
    );
}

#[tokio::test]
async fn non_loopback_urls_and_unsafe_tokens_are_refused_before_connecting() {
    for url in [
        "ws://example.com:80/view",
        "wss://127.0.0.1:1/view",
        "ws://127.0.0.1:1/view?x=1",
    ] {
        assert!(
            matches!(ViewClient::connect(url, TOKEN).await, Err(Error::BadUrl(_))),
            "{url}"
        );
    }
    assert!(matches!(
        ViewClient::connect("ws://127.0.0.1:1/view", "a&b").await,
        Err(Error::BadUrl(_))
    ));
    assert!(matches!(
        ViewClient::connect("ws://127.0.0.1:1/view", "").await,
        Err(Error::BadUrl(_))
    ));
}

#[tokio::test]
async fn dropping_the_client_closes_the_socket() {
    let server = spawn(TOKEN, vec![]).await;
    let client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    drop(client);
    timeout(Duration::from_secs(5), server.task)
        .await
        .expect("server sees the close")
        .expect("task ok");
}

/// The inputs the round-trip test sends, each with its id and the exact text the fake server must receive.
fn round_trip_inputs() -> Vec<(ViewInput, Option<u64>, &'static str)> {
    vec![
        (
            ViewInput::Mouse {
                action: MouseAction::Move,
                x: 10.5,
                y: 20.0,
                button: MouseButton::None,
                click_count: 0,
                modifiers: 0,
            },
            None,
            r#"{"v":1,"type":"mouse","action":"move","x":10.5,"y":20.0,"button":"none","clickCount":0,"modifiers":0}"#,
        ),
        (
            ViewInput::Mouse {
                action: MouseAction::Down,
                x: 10.5,
                y: 20.0,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: 2,
            },
            Some(1),
            r#"{"v":1,"type":"mouse","action":"down","x":10.5,"y":20.0,"button":"left","clickCount":1,"modifiers":2,"id":1}"#,
        ),
        (
            ViewInput::Wheel {
                x: 1.0,
                y: 2.5,
                delta_x: 0.0,
                delta_y: 120.0,
                modifiers: 0,
            },
            Some(2),
            r#"{"v":1,"type":"wheel","x":1.0,"y":2.5,"deltaX":0.0,"deltaY":120.0,"modifiers":0,"id":2}"#,
        ),
        (
            ViewInput::Key {
                action: KeyAction::Press,
                key: "Enter".into(),
                text: Some("\r".into()),
                modifiers: 0,
            },
            Some(3),
            r#"{"v":1,"type":"key","action":"press","key":"Enter","text":"\r","modifiers":0,"id":3}"#,
        ),
        (
            ViewInput::Key {
                action: KeyAction::Up,
                key: "Shift".into(),
                text: None,
                modifiers: 8,
            },
            None,
            r#"{"v":1,"type":"key","action":"up","key":"Shift","modifiers":8}"#,
        ),
        (
            ViewInput::Text("hi".into()),
            Some(4),
            r#"{"v":1,"type":"text","text":"hi","id":4}"#,
        ),
        (
            ViewInput::Navigate("https://example.test/a".into()),
            Some(5),
            r#"{"v":1,"type":"navigate","url":"https://example.test/a","id":5}"#,
        ),
        (
            ViewInput::History(Direction::Back),
            Some(6),
            r#"{"v":1,"type":"history","direction":"back","id":6}"#,
        ),
        (
            ViewInput::History(Direction::Forward),
            None,
            r#"{"v":1,"type":"history","direction":"forward"}"#,
        ),
    ]
}

/// The last input of the round trip: sent only after the client has read the `nav`, so the frame (which the
/// client reads from its latest-wins slot) cannot overtake the `nav` in the event order.
const RELOAD_TEXT: &str = r#"{"v":1,"type":"reload","id":99}"#;

/// The fake daemon of the round-trip test: hello (protocol 2, paused by the user), then one exact text check and an
/// ack per input with an id, then nav, then after the reload an ack and a frame with a CSS size. Returns every text
/// it received, in order.
async fn round_trip_server(listener: tokio::net::TcpListener, inputs: Vec<(String, Option<u64>)>) -> Vec<String> {
    let mut received = Vec::new();
    let Some(mut ws) = accept_checked(&listener, TOKEN).await else {
        return received;
    };
    let hello = r#"{"v":1,"type":"hello","protocol":2,"driving":false,"tabId":7,"reason":"user"}"#;
    if ws.send(Message::text(hello)).await.is_err() {
        return received;
    }
    for (expected, id) in inputs {
        let Some(Ok(Message::Text(text))) = ws.next().await else {
            return received;
        };
        received.push(text.to_string());
        assert_eq!(text.as_str(), expected, "exact input text");
        if let Some(id) = id {
            let ack = format!(r#"{{"v":1,"type":"ack","id":{id},"ok":true}}"#);
            if ws.send(Message::text(ack)).await.is_err() {
                return received;
            }
        }
    }
    let nav = r#"{"v":1,"type":"nav","tabId":7,"url":"https://example.test/a","title":"A","canBack":true,"canForward":false}"#;
    if ws.send(Message::text(nav)).await.is_err() {
        return received;
    }
    let Some(Ok(Message::Text(text))) = ws.next().await else {
        return received;
    };
    received.push(text.to_string());
    let frame = format!(
        r#"{{"v":1,"type":"frame","seq":3,"tabId":7,"url":"https://example.test/a","title":"A","ts":1700000000123,"width":640,"height":480,"cssWidth":800,"cssHeight":600,"jpeg":"{JPEG_B64}"}}"#
    );
    let _ = ws
        .send(Message::text(
            r#"{"v":1,"type":"ack","id":99,"ok":false,"error":"reload refused"}"#,
        ))
        .await;
    let _ = ws.send(Message::text(frame)).await;
    while let Some(Ok(_)) = ws.next().await {}
    received
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one conversation; splitting it would hide the event order"
)]
async fn inputs_navigation_and_acks_round_trip_in_order() {
    let (listener, url) = bind().await;
    let inputs = round_trip_inputs();
    let expected_texts: Vec<String> = inputs.iter().map(|(_, _, text)| (*text).to_owned()).collect();
    let mut expected_all = expected_texts.clone();
    expected_all.push(RELOAD_TEXT.to_owned());
    let server_side: Vec<(String, Option<u64>)> =
        inputs.iter().map(|(_, id, text)| ((*text).to_owned(), *id)).collect();
    let server = tokio::spawn(round_trip_server(listener, server_side));

    let mut client = ViewClient::connect(&url, TOKEN).await.expect("connect");
    assert_eq!(
        next(&mut client).await,
        ViewEvent::Hello {
            protocol: 2,
            driving: false,
            tab_id: Some(7),
            reason: Some(PauseReason::User),
        }
    );
    for (input, id, _) in inputs {
        client.send_input(input, id).await.expect("queued");
    }
    let mut events = Vec::new();
    for _ in 0..7 {
        events.push(next(&mut client).await);
    }
    assert_eq!(
        events,
        vec![
            ViewEvent::Ack {
                id: 1,
                ok: true,
                error: None
            },
            ViewEvent::Ack {
                id: 2,
                ok: true,
                error: None
            },
            ViewEvent::Ack {
                id: 3,
                ok: true,
                error: None
            },
            ViewEvent::Ack {
                id: 4,
                ok: true,
                error: None
            },
            ViewEvent::Ack {
                id: 5,
                ok: true,
                error: None
            },
            ViewEvent::Ack {
                id: 6,
                ok: true,
                error: None
            },
            ViewEvent::Nav {
                tab_id: Some(7),
                url: "https://example.test/a".into(),
                title: Some("A".into()),
                can_back: true,
                can_forward: false,
            },
        ]
    );
    client.send_input(ViewInput::Reload, Some(99)).await.expect("queued");
    assert_eq!(
        next(&mut client).await,
        ViewEvent::Ack {
            id: 99,
            ok: false,
            error: Some("reload refused".into()),
        }
    );
    let ViewEvent::Frame(frame) = next(&mut client).await else {
        panic!("expected the frame after the reload")
    };
    assert_eq!(
        frame,
        Frame {
            seq: 3,
            tab_id: 7,
            url: "https://example.test/a".into(),
            title: "A".into(),
            ts: 1_700_000_000_123,
            width: 640,
            height: 480,
            css_width: Some(800),
            css_height: Some(600),
            jpeg: JPEG.to_vec(),
        }
    );

    drop(client);
    let received = timeout(Duration::from_secs(5), server)
        .await
        .expect("server finishes")
        .expect("server task ok");
    assert_eq!(
        received, expected_all,
        "the server must receive each input's exact text, in order"
    );
}

#[tokio::test]
async fn send_input_refuses_non_finite_numbers() {
    let server = spawn(TOKEN, vec![]).await;
    let client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    let nan = ViewInput::Wheel {
        x: f64::NAN,
        y: 0.0,
        delta_x: 0.0,
        delta_y: 1.0,
        modifiers: 0,
    };
    assert!(matches!(
        client.send_input(nan, None).await,
        Err(Error::InvalidInput(_))
    ));
    let inf = ViewInput::Mouse {
        action: MouseAction::Move,
        x: 0.0,
        y: f64::INFINITY,
        button: MouseButton::None,
        click_count: 0,
        modifiers: 0,
    };
    assert!(matches!(
        client.send_input(inf, Some(1)).await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test]
async fn send_input_after_close_is_an_error() {
    let server = spawn(TOKEN, vec![Out::Close]).await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert!(matches!(
        timeout(Duration::from_secs(5), client.next_event()).await,
        Ok(Ok(None))
    ));
    assert!(matches!(
        client.send_input(ViewInput::Reload, None).await,
        Err(Error::Closed)
    ));
}

#[tokio::test]
async fn set_pick_sends_the_exact_wire_text_on_and_off() {
    let mut server = spawn(TOKEN, vec![]).await;
    let client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    client.set_pick(true).await.expect("queued");
    client.set_pick(false).await.expect("queued");
    assert_eq!(
        server.commands.recv().await.as_deref(),
        Some(r#"{"v":1,"type":"pick","on":true}"#)
    );
    assert_eq!(
        server.commands.recv().await.as_deref(),
        Some(r#"{"v":1,"type":"pick","on":false}"#)
    );
}

#[tokio::test]
async fn set_pick_after_close_is_an_error() {
    let server = spawn(TOKEN, vec![Out::Close]).await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert!(matches!(
        timeout(Duration::from_secs(5), client.next_event()).await,
        Ok(Ok(None))
    ));
    assert!(matches!(client.set_pick(true).await, Err(Error::Closed)));
}

#[tokio::test]
async fn picked_event_arrives_with_and_without_ref() {
    let picked = r##"{"v":1,"type":"picked","tabId":7,"ref":"e3","css":"#buy"}"##;
    let bare = r#"{"v":1,"type":"picked","tabId":null,"css":"a.more"}"#;
    let server = spawn(
        TOKEN,
        vec![Out::Text(picked.into()), Out::Text(bare.into()), Out::Close],
    )
    .await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert_eq!(
        timeout(Duration::from_secs(5), client.next_event())
            .await
            .expect("in time")
            .expect("ok"),
        Some(ViewEvent::Picked {
            tab_id: Some(7),
            ref_: "e3".into(),
            css: "#buy".into(),
        })
    );
    assert_eq!(
        timeout(Duration::from_secs(5), client.next_event())
            .await
            .expect("in time")
            .expect("ok"),
        Some(ViewEvent::Picked {
            tab_id: None,
            ref_: String::new(),
            css: "a.more".into(),
        })
    );
}

#[tokio::test]
async fn set_viewport_sends_the_exact_text_and_refuses_bad_sizes_without_sending() {
    let mut server = spawn(TOKEN, vec![]).await;
    let client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert!(matches!(
        client.set_viewport(15, 800, 1).await,
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        client.set_viewport(1280, 8193, 1).await,
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        client.set_viewport(1280, 800, 3).await,
        Err(Error::InvalidInput(_))
    ));
    client.set_viewport(1280, 800, 2).await.expect("queued");
    // The refused calls sent nothing: the first text the server gets is the valid viewport.
    assert_eq!(
        server.commands.recv().await.as_deref(),
        Some(r#"{"v":1,"type":"viewport","width":1280,"height":800,"scale":2}"#)
    );
}

#[tokio::test]
async fn set_viewport_after_close_is_an_error() {
    let server = spawn(TOKEN, vec![Out::Close]).await;
    let mut client = ViewClient::connect(&server.url, TOKEN).await.expect("connect");
    assert!(matches!(
        timeout(Duration::from_secs(5), client.next_event()).await,
        Ok(Ok(None))
    ));
    assert!(matches!(client.set_viewport(1280, 800, 1).await, Err(Error::Closed)));
}
