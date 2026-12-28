//! A session saved before the image limits, with an oversized screenshot in its history, resumes and sends: the request
//! its resumed history makes is one the Anthropic mock (which refuses what the API refuses) accepts.

#![expect(
    clippy::unwrap_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::io::Cursor;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use spidair_provider::{Auth, provider_for};
use spidair_session::Session;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{
    AssistantEvent, AssistantMessage, CancelToken, ContentBlock, InputModality, Message, Model, Secret, StopReason,
    StreamRequest, UserMessage,
};

/// A `w x h` PNG, base64.
fn png(w: u32, h: u32, shade: u8) -> String {
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb([shade, 60, 200])))
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    STANDARD.encode(out)
}

#[tokio::test]
async fn a_resumed_session_with_an_oversized_screenshot_in_its_history_sends() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut session = Session::create_at(&path, dir.path()).unwrap();
    // Twenty-one screenshots, the fifth one 2500 px wide: the history of the session that failed on every later prompt.
    for i in 0..21 {
        let width = if i == 5 { 2500 } else { 200 };
        let shot = ContentBlock::image(png(width, 800, u8::try_from(i).unwrap()), "image/png");
        let turn = UserMessage::new(vec![ContentBlock::text(format!("screen {i}")), shot]);
        session.append_message(Message::User(turn)).unwrap();
        let seen = AssistantMessage {
            content: vec![ContentBlock::text("seen")],
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        };
        session.append_message(Message::Assistant(seen)).unwrap();
    }
    drop(session);

    let resumed = Session::open(&path).unwrap();
    let mut messages = resumed.build_context().unwrap().messages;
    messages.push(UserMessage::new("hi").into());
    let images = messages
        .iter()
        .filter(|m| matches!(m, Message::User(u) if matches!(&u.content, spidair_types::UserContent::Blocks(b) if b.iter().any(|x| matches!(x, ContentBlock::Image(_))))))
        .count();
    assert_eq!(images, 21, "the resumed history keeps its screenshots");

    let mock = MockAnthropic::start(vec![Reply::Text("ok".into())]).await;
    let model = Model {
        id: "claude-test".into(),
        name: "claude-test".into(),
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        base_url: mock.base_url(),
        input: vec![InputModality::Text, InputModality::Image],
        context_window: 200_000,
        max_tokens: 8192,
        ..Model::default()
    };
    let provider = provider_for(&model, Auth::ApiKey(Secret("test-key".into()))).unwrap();
    let mut req = StreamRequest::new(model);
    req.messages = messages;
    let mut rx = provider.stream(req, CancelToken::new());
    let mut last = None;
    while let Some(event) = rx.recv().await {
        last = Some(event);
    }
    assert!(
        matches!(last, Some(AssistantEvent::Done { .. })),
        "the resumed session's prompt was refused: {last:?}"
    );
    assert_eq!(mock.request_count(), 1);
}
