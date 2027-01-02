//! The images of a request, fitted to the limits of its API. An API refuses the whole request for one image over its
//! side or byte limit, so one screenshot kept in an old session makes every later prompt fail. Only the images the API
//! would refuse are scaled: one it accepts is sent byte for byte, so the cached prefix stays the same. A scaled copy is
//! cached by the digest of the original, so a request built again gives the same bytes (`spidair_image` scales
//! deterministically).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};
use spidair_image::{Fit, Limits};
use spidair_types::{ContentBlock, ImageContent, Message, StreamRequest, UserContent};

/// The text that takes an image's place when it cannot be scaled to the limits.
const OMITTED: &str = "[Image omitted: it is larger than this model accepts and could not be scaled to fit.]";

/// The image limits of one API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WireLimits {
    /// The longest side the API takes.
    pub(crate) max_side: u32,
    /// A shorter longest side for a request with more images than the first field (the Anthropic rule for many images).
    pub(crate) many: Option<(usize, u32)>,
    /// The base64 length the API takes for one image.
    pub(crate) max_base64: usize,
}

/// The limits of `api` (a model's `api`). Anthropic's Messages API refuses an image over 8000 px, and over 2000 px in a
/// request with more than 20 images; 5 MB of base64 is the most it takes for one image. The `OpenAI`, Gemini and other
/// wires have no documented side limit this table knows, so only the 8000 px and 5 MB guard applies to them.
pub(crate) fn wire_limits(api: &str) -> WireLimits {
    match api {
        "anthropic-messages" => WireLimits {
            max_side: 8000,
            many: Some((20, 2000)),
            max_base64: 5_000_000,
        },
        _ => WireLimits {
            max_side: 8000,
            many: None,
            max_base64: 5_000_000,
        },
    }
}

/// Scaled copies by the digest of the original and the limits they were fitted to.
type Cache = HashMap<([u8; 32], u32, usize), ContentBlock>;

static SCALED: Mutex<Option<Cache>> = Mutex::new(None);

/// `req` with each image its API would refuse replaced by its scaled copy (or by a note when it cannot be scaled). The
/// other images, and the rest of the request, are not touched.
pub(crate) fn fit_request(mut req: StreamRequest) -> StreamRequest {
    let wire = wire_limits(&req.model.api);
    let images = req.messages.iter().map(image_count).sum::<usize>();
    let max_side = match wire.many {
        Some((many, side)) if images > many => side.min(wire.max_side),
        _ => wire.max_side,
    };
    let limits = Limits {
        max_side,
        max_base64: wire.max_base64,
    };
    for block in req.messages.iter_mut().flat_map(blocks_mut) {
        let replacement = match block {
            ContentBlock::Image(image) => replacement(image, limits),
            _ => None,
        };
        if let Some(replacement) = replacement {
            *block = replacement;
        }
    }
    req
}

/// The block that takes `image`'s place when the API would refuse it at `limits`; `None` when it accepts it.
fn replacement(image: &ImageContent, limits: Limits) -> Option<ContentBlock> {
    let bytes = spidair_image::from_base64(&image.data)?;
    if !spidair_image::exceeds(&bytes, limits) {
        return None;
    }
    let key: ([u8; 32], u32, usize) = (Sha256::digest(&bytes).into(), limits.max_side, limits.max_base64);
    let hit = cache().as_ref().and_then(|c| c.get(&key)).cloned();
    if hit.is_some() {
        return hit;
    }
    let fitted = match spidair_image::fit(&bytes, limits) {
        Fit::Scaled(scaled) => ContentBlock::image(spidair_image::to_base64(&scaled.bytes), scaled.kind.mime()),
        Fit::Unchanged | Fit::Unscalable => ContentBlock::text(OMITTED),
    };
    cache().get_or_insert_with(HashMap::new).insert(key, fitted.clone());
    Some(fitted)
}

/// The cache, locked. A poisoned lock still holds valid entries, so it is used as it is.
fn cache() -> std::sync::MutexGuard<'static, Option<Cache>> {
    SCALED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The image blocks of a message: a user message's and a tool result's.
fn image_count(message: &Message) -> usize {
    match message {
        Message::User(user) => match &user.content {
            UserContent::Blocks(blocks) => blocks.iter().filter(|b| matches!(b, ContentBlock::Image(_))).count(),
            UserContent::Text(_) => 0,
        },
        Message::ToolResult(result) => result
            .content
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image(_)))
            .count(),
        _ => 0,
    }
}

/// The content blocks of a user message or a tool result, for changing them.
fn blocks_mut(message: &mut Message) -> Vec<&mut ContentBlock> {
    match message {
        Message::User(user) => match &mut user.content {
            UserContent::Blocks(blocks) => blocks.iter_mut().collect(),
            UserContent::Text(_) => Vec::new(),
        },
        Message::ToolResult(result) => result.content.iter_mut().collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests;
