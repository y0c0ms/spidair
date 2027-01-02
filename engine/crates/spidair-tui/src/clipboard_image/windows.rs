//! The Windows clipboard's image formats, read through `clipboard-win`. Its calls wrap the Win32 clipboard, so this crate
//! keeps forbidding `unsafe`. `read_windows` in the parent module decides which format to read.

use std::fmt::Display;
use std::io;
use std::path::PathBuf;

use clipboard_win::{formats, get_clipboard, is_format_avail, register_format};

use super::WinFormat;

/// The bytes a clipboard format holds: `Ok(None)` when the clipboard does not offer it, or the `PNG` format is not
/// registered.
pub(super) fn read_format(format: WinFormat) -> io::Result<Option<Vec<u8>>> {
    let id = match format {
        WinFormat::Png => match register_format("PNG") {
            Some(id) => id.get(),
            None => return Ok(None),
        },
        WinFormat::DibV5 => formats::CF_DIBV5,
        WinFormat::Dib => formats::CF_DIB,
    };
    if !is_format_avail(id) {
        return Ok(None);
    }
    get_clipboard(formats::RawData(id)).map(Some).map_err(clipboard_error)
}

/// The text on the clipboard, its CRLF line ends read as LF (the prompt keeps LF); `Ok(None)` when it holds none.
pub(super) fn read_text() -> io::Result<Option<String>> {
    if !is_format_avail(formats::CF_UNICODETEXT) {
        return Ok(None);
    }
    let text: String = get_clipboard(formats::Unicode).map_err(clipboard_error)?;
    let text = text.replace("\r\n", "\n");
    Ok((!text.is_empty()).then_some(text))
}

/// The paths of the files copied in Explorer (`CF_HDROP`); empty when the clipboard holds none.
pub(super) fn read_files() -> io::Result<Vec<PathBuf>> {
    if !is_format_avail(formats::CF_HDROP) {
        return Ok(Vec::new());
    }
    let names: Vec<String> = get_clipboard(formats::FileList).map_err(clipboard_error)?;
    Ok(names.into_iter().map(PathBuf::from).collect())
}

fn clipboard_error(err: impl Display) -> io::Error {
    io::Error::other(format!("the Windows clipboard could not be read: {err}"))
}

#[cfg(test)]
mod tests {
    use clipboard_win::{formats, set_clipboard};

    use crate::clipboard_image::{read, read_files};

    /// Puts a 2x2 24-bit DIB on the real clipboard and reads it back through `read`, as a PNG. Opt-in with
    /// `SPIDAIR_LIVE_CLIPBOARD=1`: it replaces what the clipboard holds, and CI has no desktop.
    #[test]
    fn the_real_clipboard_gives_back_a_dib_as_png() {
        if std::env::var("SPIDAIR_LIVE_CLIPBOARD").as_deref() != Ok("1") {
            return;
        }
        // Bottom-up rows, each padded to 8 bytes: the bottom row is blue and white, the top row red and green.
        let mut dib = vec![0u8; 40];
        dib[0] = 40;
        dib[4] = 2;
        dib[8] = 2;
        dib[14] = 24;
        dib.extend([255, 0, 0, 255, 255, 255, 0, 0, 0, 0, 255, 0, 255, 0, 0, 0]);
        set_clipboard(formats::RawData(formats::CF_DIB), dib).expect("the clipboard takes the DIB");

        let image = read().expect("the clipboard reads").expect("it holds the image");
        assert_eq!(image.mime, "image/png");
        let rgba = image::load_from_memory(&image.bytes).expect("a PNG").to_rgba8();
        assert_eq!((rgba.width(), rgba.height()), (2, 2));
        assert_eq!(
            rgba.into_raw(),
            [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]
        );
    }

    /// Puts a file on the real clipboard as Explorer's copy (`CF_HDROP`) and reads its path back through `read_files`.
    /// Opt-in with `SPIDAIR_LIVE_CLIPBOARD=1`, as the DIB test: it replaces what the clipboard holds.
    #[test]
    fn the_real_clipboard_gives_back_the_files_copied() {
        if std::env::var("SPIDAIR_LIVE_CLIPBOARD").as_deref() != Ok("1") {
            return;
        }
        let path = std::env::temp_dir().join("spidair-hdrop-probe.png");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nprobe").expect("the probe is written");
        let name = path.display().to_string();
        {
            let _clip = clipboard_win::Clipboard::new_attempts(10).expect("the clipboard opens");
            clipboard_win::empty().expect("the clipboard is emptied");
            clipboard_win::raw::set_file_list(&[name.as_str()]).expect("the clipboard takes the file list");
        }
        assert_eq!(read_files().expect("the clipboard reads"), vec![path.clone()]);
        std::fs::remove_file(path).ok();
    }
}
