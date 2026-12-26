//! The images of a request through the Anthropic provider, against the testkit's mock, which refuses the bodies the API
//! refuses (its request shape): a request with one image over the many-image side is sent with that image scaled, and
//! the others byte for byte.

#![expect(
    clippy::unwrap_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use serde_json::Value;
use spidair_provider::{Auth, provider_for};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{AssistantEvent, ContentBlock, Model, Secret, StreamRequest, UserMessage};

use crate::common::{collect, model};

const ANTHROPIC: &str = "anthropic-messages";

/// A `w x h` PNG in one shade, base64.
fn png(w: u32, h: u32, shade: u8) -> String {
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb([shade, 90, 160])))
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    spidair_image::to_base64(&out)
}

/// A request with one user turn per image: the text, then the image.
fn request(url: &str, images: &[String]) -> StreamRequest {
    let mut req = StreamRequest::new(model(ANTHROPIC, url));
    req.messages = images
        .iter()
        .map(|data| {
            UserMessage::new(vec![
                ContentBlock::text("look"),
                ContentBlock::image(data.clone(), "image/png"),
            ])
            .into()
        })
        .collect();
    req
}

/// The image data of each user turn in the request body the mock got, in order.
fn sent_images(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|turn| turn["content"].as_array()?.iter().find(|b| b["type"] == "image"))
        .map(|block| block["source"]["data"].as_str().unwrap().to_owned())
        .collect()
}

/// The size of a base64 image.
fn size(data: &str) -> (u32, u32) {
    spidair_image::dimensions(&spidair_image::from_base64(data).unwrap()).unwrap()
}

/// Twenty images of 100 px and one of 2500 x 800 px, the big one fifth.
fn twenty_one_images() -> Vec<String> {
    let mut images: Vec<String> = (0..20).map(|i| png(100, 100, i)).collect();
    images.insert(5, png(2500, 800, 9));
    images
}

fn provider_for_mock(mock: &MockAnthropic) -> std::sync::Arc<dyn spidair_types::Provider> {
    let model: Model = model(ANTHROPIC, &mock.base_url());
    provider_for(&model, Auth::ApiKey(Secret("test-key".into()))).unwrap()
}

#[tokio::test]
async fn a_request_with_21_images_is_accepted_with_only_the_large_one_scaled() {
    let mock = MockAnthropic::start(vec![Reply::Text("ok".into())]).await;
    let images = twenty_one_images();
    let events = collect(provider_for_mock(&mock).as_ref(), request(&mock.base_url(), &images)).await;
    assert!(
        matches!(events.last(), Some(AssistantEvent::Done { .. })),
        "the mock refused the request: {events:?}"
    );
    let sent = sent_images(&mock.requests()[0]);
    assert_eq!(
        size(&sent[5]),
        (2000, 640),
        "the 2500 px image is scaled to 2000 px wide"
    );
    assert_eq!(sent.len(), 21, "every image is sent");
    for (i, (was, now)) in images.iter().zip(&sent).enumerate() {
        if i != 5 {
            assert_eq!(was, now, "image {i} is within the limits: sent byte for byte");
        }
    }
}

#[tokio::test]
async fn the_same_request_is_sent_as_the_same_bytes_every_time() {
    let mock = MockAnthropic::start(vec![Reply::Text("ok".into()), Reply::Text("ok".into())]).await;
    let images = twenty_one_images();
    let provider = provider_for_mock(&mock);
    collect(provider.as_ref(), request(&mock.base_url(), &images)).await;
    collect(provider.as_ref(), request(&mock.base_url(), &images)).await;
    let bodies = mock.requests();
    assert_eq!(sent_images(&bodies[0]), sent_images(&bodies[1]));
    assert_eq!(bodies[0]["messages"], bodies[1]["messages"]);
}

#[tokio::test]
async fn a_request_with_20_images_and_a_2500_px_image_is_sent_unchanged() {
    let mock = MockAnthropic::start(vec![Reply::Text("ok".into())]).await;
    let images: Vec<String> = (0..19).map(|i| png(100, 100, i)).chain([png(2500, 800, 9)]).collect();
    let events = collect(provider_for_mock(&mock).as_ref(), request(&mock.base_url(), &images)).await;
    assert!(matches!(events.last(), Some(AssistantEvent::Done { .. })), "{events:?}");
    assert_eq!(sent_images(&mock.requests()[0]), images);
}
