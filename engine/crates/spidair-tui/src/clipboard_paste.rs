//! What Ctrl+V pastes from the clipboard: its files, else its image, else its text (see [`Contents`]). The app holds a
//! [`ClipboardReader`]: the system one reads through [`clipboard_image`], a test holds a fake. A file copied in
//! Explorer is attached when it is an image and inserted as a quoted path otherwise (see [`file_actions`]).

use std::io;
use std::path::{Path, PathBuf};

use crate::clipboard_image::{self, ClipboardImage};

/// What the clipboard holds for Ctrl+V.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contents {
    /// Files copied in Explorer (`CF_HDROP`), in the order they were copied. Windows only.
    Files(Vec<PathBuf>),
    /// An image (see [`clipboard_image::read`]).
    Image(ClipboardImage),
    /// Text that is not empty (see [`clipboard_image::read_text`]).
    Text(String),
    /// None of these.
    Nothing,
}

/// The clipboard Ctrl+V reads. The app holds one; the tests hold a fake.
pub trait ClipboardReader {
    /// What the clipboard holds.
    ///
    /// # Errors
    /// The clipboard cannot be read: no reader on this system, or a reader that is not installed.
    fn contents(&self) -> io::Result<Contents>;
}

/// The system clipboard (see the module documentation for the order it is read in).
pub struct SystemClipboardReader;

impl ClipboardReader for SystemClipboardReader {
    fn contents(&self) -> io::Result<Contents> {
        let files = clipboard_image::read_files()?;
        if !files.is_empty() {
            return Ok(Contents::Files(files));
        }
        match clipboard_image::read() {
            Ok(Some(image)) => return Ok(Contents::Image(image)),
            Ok(None) => {}
            // A failing image reader does not hide text on the clipboard; its error is kept for when there is no text.
            Err(image_error) => {
                return match clipboard_image::read_text() {
                    Ok(Some(text)) => Ok(Contents::Text(text)),
                    _ => Err(image_error),
                };
            }
        }
        Ok(clipboard_image::read_text()?.map_or(Contents::Nothing, Contents::Text))
    }
}

/// What one file copied in Explorer becomes in the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    /// An image, attached: the file and the MIME type its extension gives.
    Image {
        /// The image file.
        path: PathBuf,
        /// Its MIME type, from its extension.
        mime: &'static str,
    },
    /// Any other file, inserted as its path in double quotes.
    Quoted(String),
}

/// The action for each file copied in Explorer, in order: an image (by its extension) is attached, any other file is
/// inserted as its quoted path. Windows file names cannot hold a double quote, so the quotes always pair up.
pub fn file_actions(paths: &[PathBuf]) -> Vec<FileAction> {
    paths
        .iter()
        .map(|path| match image_mime(path) {
            Some(mime) => FileAction::Image {
                path: path.clone(),
                mime,
            },
            None => FileAction::Quoted(format!("\"{}\"", path.display())),
        })
        .collect()
}

/// The MIME type of an image file by its extension, the types [`clipboard_image::save`] writes; `None` for any other
/// file.
pub(crate) fn image_mime(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explorer_copy_attaches_the_images_and_quotes_the_other_files_in_order() {
        let paths = [
            r"C:\Users\me\Pictures\shot.PNG",
            r"C:\work\my notes.txt",
            r"D:\photos\cat.jpeg",
            r"C:\data\archive.zip",
        ]
        .map(PathBuf::from);
        assert_eq!(
            file_actions(&paths),
            vec![
                FileAction::Image {
                    path: paths[0].clone(),
                    mime: "image/png",
                },
                FileAction::Quoted(r#""C:\work\my notes.txt""#.to_owned()),
                FileAction::Image {
                    path: paths[2].clone(),
                    mime: "image/jpeg",
                },
                FileAction::Quoted(r#""C:\data\archive.zip""#.to_owned()),
            ]
        );
    }

    #[test]
    fn a_file_without_a_saved_image_type_is_quoted() {
        let paths = [r"C:\bin\tool", r"C:\pics\scan.bmp", r"C:\pics\anim.WEBP"].map(PathBuf::from);
        assert_eq!(
            file_actions(&paths),
            vec![
                FileAction::Quoted(r#""C:\bin\tool""#.to_owned()),
                FileAction::Quoted(r#""C:\pics\scan.bmp""#.to_owned()),
                FileAction::Image {
                    path: paths[2].clone(),
                    mime: "image/webp",
                },
            ]
        );
    }

    #[test]
    fn no_files_no_actions() {
        assert_eq!(file_actions(&[]), Vec::<FileAction>::new());
    }
}
