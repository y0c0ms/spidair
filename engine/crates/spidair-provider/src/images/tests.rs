use std::io::Cursor;

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use spidair_types::{Model, ToolResultMessage, UserMessage};

use super::*;

/// A `w x h` PNG in one colour, base64.
fn png(w: u32, h: u32, shade: u8) -> String {
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb([shade, 120, 200])))
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    spidair_image::to_base64(&out)
}

/// The size of a base64 image.
fn size(data: &str) -> (u32, u32) {
    spidair_image::dimensions(&spidair_image::from_base64(data).unwrap()).unwrap()
}

/// A request of `api` whose user turns carry `images` (one turn each, after a text block).
fn request(api: &str, images: Vec<String>) -> StreamRequest {
    let mut req = StreamRequest::new(Model {
        api: api.into(),
        ..Model::default()
    });
    req.messages = images
        .into_iter()
        .map(|data| UserMessage::new(vec![ContentBlock::text("look"), ContentBlock::image(data, "image/png")]).into())
        .collect();
    req
}

/// The image data of each user turn's image block, in order.
fn image_data(req: &StreamRequest) -> Vec<String> {
    req.messages
        .iter()
        .filter_map(|m| match m {
            Message::User(UserMessage {
                content: UserContent::Blocks(blocks),
                ..
            }) => blocks.iter().find_map(|b| match b {
                ContentBlock::Image(i) => Some(i.data.clone()),
                _ => None,
            }),
            _ => None,
        })
        .collect()
}

/// Twenty small images, and `big` as the image after them.
fn with_big_image_among(count: usize, big: String) -> Vec<String> {
    let mut images: Vec<String> = (0..count - 1)
        .map(|i| png(100, 100, u8::try_from(i).unwrap()))
        .collect();
    images.insert(5, big);
    images
}

#[test]
fn the_anthropic_table_takes_8000_px_and_2000_px_for_many_images() {
    assert_eq!(
        wire_limits("anthropic-messages"),
        WireLimits {
            max_side: 8000,
            many: Some((20, 2000)),
            max_base64: 5_000_000,
        }
    );
    assert_eq!(
        wire_limits("openai-completions").many,
        None,
        "only the guard is known for OpenAI"
    );
    assert_eq!(wire_limits("google-generative-ai").max_side, 8000);
}

#[test]
fn a_request_with_21_images_scales_the_one_over_2000_px_and_no_other() {
    let before = with_big_image_among(21, png(2500, 800, 9));
    let mut req = request("anthropic-messages", before.clone());
    req = fit_request(req);
    let after = image_data(&req);
    assert_eq!(size(&after[5]), (2000, 640), "the 2500 px image fits 2000 px wide");
    for (i, (was, now)) in before.iter().zip(&after).enumerate() {
        if i != 5 {
            assert_eq!(was, now, "image {i} is accepted, so it is sent byte for byte");
        }
    }
}

#[test]
fn a_request_with_20_images_and_a_2500_px_image_is_unchanged() {
    let before = with_big_image_among(20, png(2500, 800, 9));
    let req = fit_request(request("anthropic-messages", before.clone()));
    assert_eq!(image_data(&req), before);
}

#[test]
fn a_wire_without_the_many_image_rule_keeps_a_2500_px_image_among_21() {
    let before = with_big_image_among(21, png(2500, 800, 9));
    let req = fit_request(request("openai-completions", before.clone()));
    assert_eq!(image_data(&req), before);
}

#[test]
fn an_image_over_8000_px_is_scaled_on_every_wire() {
    let req = fit_request(request("openai-responses", vec![png(8100, 10, 3)]));
    assert_eq!(size(&image_data(&req)[0]), (8000, 10), "9.88 px high rounds to 10");
}

#[test]
fn a_tool_result_image_counts_towards_the_many_image_limit() {
    let mut req = request("anthropic-messages", (0..20).map(|i| png(100, 100, i)).collect());
    let result = ToolResultMessage {
        tool_call_id: "t1".into(),
        tool_name: "read".into(),
        content: vec![ContentBlock::image(png(2500, 800, 1), "image/png")],
        ..ToolResultMessage::default()
    };
    req.messages.push(result.into());
    let req = fit_request(req);
    let Message::ToolResult(result) = req.messages.last().unwrap() else {
        panic!("the tool result is last")
    };
    let ContentBlock::Image(image) = &result.content[0] else {
        panic!("the image stays an image")
    };
    assert_eq!(size(&image.data), (2000, 640));
}

#[test]
fn an_image_that_cannot_be_scaled_becomes_a_note_and_the_request_goes_on() {
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&3000u16.to_le_bytes());
    gif.extend_from_slice(&1000u16.to_le_bytes());
    gif.extend_from_slice(&[0; 3]);
    let images = with_big_image_among(21, spidair_image::to_base64(&gif));
    let req = fit_request(request("anthropic-messages", images));
    let Message::User(UserMessage {
        content: UserContent::Blocks(blocks),
        ..
    }) = &req.messages[5]
    else {
        panic!("a user turn with blocks")
    };
    assert_eq!(blocks[1], ContentBlock::text(OMITTED));
    assert_eq!(blocks[0], ContentBlock::text("look"), "the text of the turn is kept");
}

#[test]
fn fitting_the_same_request_twice_gives_the_same_images() {
    let images = with_big_image_among(21, png(2500, 800, 9));
    let first = fit_request(request("anthropic-messages", images.clone()));
    let second = fit_request(request("anthropic-messages", images));
    assert_eq!(image_data(&first), image_data(&second));
}

#[test]
fn turns_without_an_image_do_not_count_towards_the_many_image_limit() {
    let before = vec![png(2500, 800, 9)];
    let mut req = request("anthropic-messages", before.clone());
    req.messages.extend((0..30).map(|_| UserMessage::new("go on").into()));
    assert_eq!(
        image_data(&fit_request(req)),
        before,
        "one image, in a long conversation"
    );
}

#[test]
fn every_image_of_one_turn_counts_towards_the_many_image_limit() {
    let images = with_big_image_among(21, png(2500, 800, 9));
    let mut req = request("anthropic-messages", Vec::new());
    let blocks: Vec<ContentBlock> = images
        .into_iter()
        .map(|data| ContentBlock::image(data, "image/png"))
        .collect();
    req.messages.push(UserMessage::new(blocks).into());
    let req = fit_request(req);
    let Message::User(UserMessage {
        content: UserContent::Blocks(blocks),
        ..
    }) = &req.messages[0]
    else {
        panic!("a user turn with blocks")
    };
    let ContentBlock::Image(image) = &blocks[5] else {
        panic!("the image stays an image")
    };
    assert_eq!(size(&image.data), (2000, 640));
}

/// Every way an image enters a session fits it to `spidair_image::ATTACH` (a paste, `@file`, the read tool, MCP, rpc). Those
/// limits are within what a request with many images takes, so the 21st image leaves the ones sent before as they were, and
/// with them the cached prompt (#102).
#[test]
fn the_21st_image_leaves_the_attached_ones_before_it_as_they_were_sent() {
    let attached = |shade| {
        let (data, _) = spidair_image::fit_base64(&png(2600, 90, shade), "image/png").unwrap();
        data
    };
    let images: Vec<String> = (0..21).map(attached).collect();
    let twenty = image_data(&fit_request(request("anthropic-messages", images[..20].to_vec())));
    let more = image_data(&fit_request(request("anthropic-messages", images.clone())));
    assert_eq!(size(&images[0]).0, 2000, "scaled as it was attached");
    assert_eq!(more[..20], twenty[..]);
    assert_eq!(more, images, "sent as attached");
}
