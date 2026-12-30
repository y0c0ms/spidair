//! Images in the prompt. Ctrl+V saves a clipboard image to a file and puts its path in the prompt (the TUI does that);
//! here the message sends it: every word of the prompt that is the absolute path of an image file becomes an image block
//! beside the text, which keeps the path. A model without image input gets the text alone.

use std::io::Read;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use spidair_image::Fit;
use spidair_types::{ContentBlock, UserContent, UserMessage};

/// The largest image file sent with a prompt (a larger one is left as its path).
const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// The image blocks of the prompt `typed` (as the operator wrote it, before any brief or skill text is added): one per
/// word that names an image file. Empty when the model takes no images.
pub(crate) fn image_blocks(typed: &str, takes_images: bool) -> Vec<ContentBlock> {
    if !takes_images {
        return Vec::new();
    }
    words(typed)
        .into_iter()
        .filter_map(|word| image_file(Path::new(word)))
        .map(|(bytes, mime)| ContentBlock::image(STANDARD.encode(bytes), mime))
        .collect()
}

/// The words of `typed`: what stands between two spaces, and what stands in double quotes as one word with its spaces
/// (a path the prompt's `@` list or a paste put there). A quoted word is not split again: its pieces would be other
/// paths (`/tmp/my` from `"/tmp/my shot.png"`).
fn words(typed: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for line in typed.lines() {
        // The quotes pair up within a line: every second piece was between two of them.
        for (i, piece) in line.split('"').enumerate() {
            if i % 2 == 0 {
                words.extend(piece.split_whitespace());
                continue;
            }
            if !piece.is_empty() {
                words.push(piece);
            }
        }
    }
    words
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

/// Puts `note` in front of the words of `message`.
pub(crate) fn put_in_front(message: &mut UserMessage, note: &str) {
    let text = match &mut message.content {
        UserContent::Text(text) => Some(text),
        UserContent::Blocks(blocks) => blocks.iter_mut().find_map(|block| match block {
            ContentBlock::Text(text) => Some(&mut text.text),
            _ => None,
        }),
    };
    if let Some(text) = text {
        *text = format!("{note}\n\n{text}");
    }
}

/// The bytes and type of the image file at `path`: an absolute path to a file of at most [`MAX_IMAGE_BYTES`] whose first
/// bytes are a PNG, JPEG, GIF or WebP signature. An image over the attach limits is scaled (PNG and JPEG); one that cannot
/// be scaled is `None`, and its path stays in the text.
fn image_file(path: &Path) -> Option<(Vec<u8>, &'static str)> {
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    if std::fs::metadata(path).ok()?.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mut head = [0u8; 12];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    let mime = spidair_image::kind(&head)?.mime();
    let bytes = std::fs::read(path).ok()?;
    match spidair_image::fit(&bytes, spidair_image::ATTACH) {
        Fit::Unchanged => Some((bytes, mime)),
        Fit::Scaled(scaled) => Some((scaled.bytes, scaled.kind.mime())),
        Fit::Unscalable => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_goes_in_front_of_the_words_with_and_without_an_image() {
        let image = ContentBlock::image("AAAA", "image/png");
        for images in [Vec::new(), vec![image]] {
            let blocks = images.len();
            let mut message = message("look at this".to_owned(), images);
            put_in_front(&mut message, "[a note]");
            assert_eq!(message.content.text(), "[a note]\n\nlook at this");
            assert_eq!(message.content.to_blocks().len(), blocks + 1, "the image stays");
        }
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nIHDR-data";
    const OTHER_PNG: &[u8] = b"\x89PNG\r\n\x1a\nIHDR-other";

    #[test]
    fn an_image_path_word_becomes_an_image_block_beside_the_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let png = dir.path().join("shot.png");
        std::fs::write(&png, PNG).expect("write");
        let typed = format!("what is wrong here {}", png.display());
        let images = image_blocks(&typed, true);
        assert_eq!(images.len(), 1);
        let message = message(typed.clone(), images);
        let UserContent::Blocks(blocks) = message.content else {
            panic!("the message has blocks")
        };
        assert_eq!(blocks[0], ContentBlock::text(typed), "the text keeps the path");
        assert_eq!(blocks[1], ContentBlock::image(STANDARD.encode(PNG), "image/png"));
    }

    #[test]
    fn a_quoted_path_with_spaces_is_an_image_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let png = dir.path().join("my shot.png");
        std::fs::write(&png, PNG).expect("write");
        let typed = format!("say \"hi\" and look at \"{}\" please", png.display());
        assert_eq!(image_blocks(&typed, true).len(), 1);
        let plain = dir.path().join("shot.png");
        std::fs::write(&plain, PNG).expect("write");
        assert_eq!(
            image_blocks(&format!("\"{}\"", plain.display()), true).len(),
            1,
            "not twice"
        );
    }

    #[test]
    fn a_quoted_path_with_spaces_at_the_start_is_one_image() {
        let dir = tempfile::tempdir().expect("tempdir");
        let png = dir.path().join("my shot.png");
        std::fs::write(&png, PNG).expect("write");
        // The first whitespace piece of the quoted path is itself an existing absolute image: a word splitter that
        // also yields the pieces would attach this one too, so the count proves the quoting is kept.
        std::fs::write(dir.path().join("my"), OTHER_PNG).expect("write");
        // The first quoted piece is the first word: its index in the split is odd and it holds a space.
        let images = image_blocks(&format!("\"{}\"", png.display()), true);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0], ContentBlock::image(STANDARD.encode(PNG), "image/png"));
        assert_eq!(image_blocks(&format!("\"said\" \"{}\"", png.display()), true).len(), 1);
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
        // An image that exists, named relative to the working directory.
        let here = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("tempdir");
        std::fs::write(here.path().join("shot.png"), PNG).expect("write");
        let relative = Path::new(here.path().file_name().expect("name")).join("shot.png");
        assert!(relative.is_file(), "the relative word names a file");
        let typed = format!(
            "{} {} {}",
            relative.display(),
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
