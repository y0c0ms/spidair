//! Images in the prompt. Ctrl+V saves a clipboard image to a file and puts its path in the prompt (the TUI does that);
//! here the message sends it: every word of the prompt that is the absolute path of an image file becomes an image block
//! beside the text, which keeps the path. A model without image input gets the text alone.

use std::io::Read;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use spidair_types::{ContentBlock, UserMessage};

/// The largest image file sent with a prompt (a larger one is left as its path).
const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// The image blocks of the prompt `typed` (as the operator wrote it, before any brief or skill text is added): one per
/// word that names an image file. Empty when the model takes no images.
pub(crate) fn image_blocks(typed: &str, takes_images: bool) -> Vec<ContentBlock> {
    if !takes_images {
        return Vec::new();
    }
    typed
        .split_whitespace()
        .filter_map(|word| image_file(Path::new(word)))
        .map(|(bytes, mime)| ContentBlock::image(STANDARD.encode(bytes), mime))
        .collect()
}

/// The message of `text` with its image blocks after the text (the text alone when there are none).
pub(crate) fn message(text: String, images: Vec<ContentBlock>) -> UserMessage {
    if images.is_empty() {
        return UserMessage::new(text);
    }
    let mut blocks = vec![ContentBlock::text(text)];
    blocks.extend(images);
    UserMessage::new(blocks)
}

/// The bytes and type of the image file at `path`: an absolute path to a file of at most [`MAX_IMAGE_BYTES`] whose first
/// bytes are a PNG, JPEG, GIF or WebP signature. `None` for anything else.
fn image_file(path: &Path) -> Option<(Vec<u8>, &'static str)> {
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    if std::fs::metadata(path).ok()?.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mut head = [0u8; 12];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    let mime = signature(&head)?;
    Some((std::fs::read(path).ok()?, mime))
}

/// The image type of a file's first bytes.
fn signature(head: &[u8; 12]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nIHDR-data";

    #[test]
    fn an_image_path_word_becomes_an_image_block_beside_the_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let png = dir.path().join("shot.png");
        std::fs::write(&png, PNG).expect("write");
        let typed = format!("what is wrong here {}", png.display());
        let images = image_blocks(&typed, true);
        assert_eq!(images.len(), 1);
        let message = message(typed.clone(), images);
        let spidair_types::UserContent::Blocks(blocks) = message.content else {
            panic!("the message has blocks")
        };
        assert_eq!(blocks[0], ContentBlock::text(typed), "the text keeps the path");
        assert_eq!(blocks[1], ContentBlock::image(STANDARD.encode(PNG), "image/png"));
    }

    #[test]
    fn a_model_without_image_input_gets_the_text_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let png = dir.path().join("shot.png");
        std::fs::write(&png, PNG).expect("write");
        assert_eq!(image_blocks(&png.display().to_string(), false).len(), 0);
    }

    #[test]
    fn a_relative_word_a_text_file_and_a_missing_file_are_not_images() {
        let dir = tempfile::tempdir().expect("tempdir");
        let text = dir.path().join("notes.png");
        std::fs::write(&text, b"not an image at all").expect("write");
        let typed = format!(
            "shot.png {} {}",
            text.display(),
            dir.path().join("missing.png").display()
        );
        assert_eq!(image_blocks(&typed, true).len(), 0);
    }

    #[test]
    fn no_image_means_the_plain_user_message() {
        let message = message("hello".into(), Vec::new());
        assert_eq!(message.content, UserMessage::new("hello").content);
    }
}
