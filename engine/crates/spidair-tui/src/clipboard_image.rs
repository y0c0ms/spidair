//! An image on the system clipboard (Pi's `readClipboardImage`). Ctrl+V saves it to a file and the prompt gets an
//! `[image #N]` marker for that file; the host sends the image with the message (see `spidair::interactive`). Linux:
//! `wl-paste` under Wayland, `xclip` under X11. Windows: the registered `PNG` format, else a DIB converted to PNG
//! (`dib`), read through the Win32 clipboard (`windows`). macOS has no reader yet. The readers run through a function the
//! caller passes, so the tests answer as the tools would. The text and the Windows file list (`read_text`,
//! `read_files`) are read the same way.

use std::io;
#[cfg(not(windows))]
use std::io::Read;
use std::io::Write as _;
use std::path::PathBuf;
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(windows))]
use std::thread;
#[cfg(not(windows))]
use std::time::{Duration, Instant};

pub mod dib;
#[cfg(windows)]
mod windows;

/// How long a clipboard reader may run before it is killed.
#[cfg(not(windows))]
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// The image types read from the clipboard, most preferred first (Pi's order). Another `image/*` type is the fallback.
#[cfg(any(not(windows), test))]
const PREFERRED: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// An image read from the clipboard: its bytes and the type they are in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardImage {
    /// The image file's bytes.
    pub bytes: Vec<u8>,
    /// Its type, such as `image/png`.
    pub mime: String,
}

/// The display the clipboard is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(not(windows), test))]
enum Session {
    /// A Wayland session: `wl-paste`.
    Wayland,
    /// An X11 session: `xclip`.
    X11,
    /// No display: there is no clipboard to read.
    Headless,
}

/// The image on the Windows clipboard: `Ok(None)` when it holds none. Windows reads the Win32 clipboard (see
/// `read_windows`).
#[cfg(windows)]
pub fn read() -> io::Result<Option<ClipboardImage>> {
    read_windows(windows::read_format)
}

/// The text on the Windows clipboard (see [`windows::read_text`]).
///
/// # Errors
/// The Win32 clipboard cannot be read.
#[cfg(windows)]
pub fn read_text() -> io::Result<Option<String>> {
    windows::read_text()
}

/// The paths of the files copied on the Windows clipboard (see [`windows::read_files`]).
///
/// # Errors
/// The Win32 clipboard cannot be read.
#[cfg(windows)]
pub fn read_files() -> io::Result<Vec<PathBuf>> {
    windows::read_files()
}

/// The image on the clipboard: `Ok(None)` when it holds none.
///
/// # Errors
/// No reader for this platform or session, or a reader that is not installed.
#[cfg(not(windows))]
pub fn read() -> io::Result<Option<ClipboardImage>> {
    read_with(cfg!(target_os = "linux"), session(), run_read)
}

/// The text on the clipboard: `Ok(None)` when it holds none, or none that is UTF-8. Windows reads the Win32 clipboard
/// (`windows::read_text`); elsewhere the same readers as the image.
///
/// # Errors
/// As [`read`].
#[cfg(not(windows))]
pub fn read_text() -> io::Result<Option<String>> {
    read_text_with(cfg!(target_os = "linux"), session(), run_read)
}

/// The paths of the files copied on the clipboard (Explorer's copy, `CF_HDROP`); empty when it holds none. Only Windows
/// has file lists.
///
/// # Errors
/// Never on this platform.
#[cfg(not(windows))]
pub fn read_files() -> io::Result<Vec<PathBuf>> {
    Ok(Vec::new())
}

/// The display the clipboard is read from.
#[cfg(not(windows))]
fn session() -> Session {
    let env = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if env("WAYLAND_DISPLAY") || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland") {
        Session::Wayland
    } else if env("DISPLAY") {
        Session::X11
    } else {
        Session::Headless
    }
}

/// A clipboard format the Windows reader asks for, in the order `read_windows` prefers them.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WinFormat {
    /// The registered `PNG` format: the bytes are a PNG already.
    Png,
    /// `CF_DIBV5`: a bitmap with a version 5 header.
    DibV5,
    /// `CF_DIB`: a bitmap with a version 1 header.
    Dib,
}

/// The image on the Windows clipboard: the registered `PNG` format when it holds one (a browser's or Snipping Tool's copy,
/// already a PNG), else `CF_DIBV5` or `CF_DIB` converted to PNG. `run` gives a format's bytes, `Ok(None)` when the clipboard
/// does not offer it.
///
/// # Errors
/// The reader fails, or the DIB is one `dib::dib_to_png` does not read.
#[cfg(any(windows, test))]
fn read_windows(run: impl Fn(WinFormat) -> io::Result<Option<Vec<u8>>>) -> io::Result<Option<ClipboardImage>> {
    if let Some(bytes) = run(WinFormat::Png)?.filter(|bytes| !bytes.is_empty()) {
        return Ok(Some(ClipboardImage {
            bytes,
            mime: "image/png".to_owned(),
        }));
    }
    for format in [WinFormat::DibV5, WinFormat::Dib] {
        if let Some(dib) = run(format)?.filter(|dib| !dib.is_empty()) {
            return Ok(Some(ClipboardImage {
                bytes: dib::dib_to_png(&dib)?,
                mime: "image/png".to_owned(),
            }));
        }
    }
    Ok(None)
}

/// Pi's decision with the reader passed in: `run` gives a program's standard output (`Ok(None)` when it fails). Under
/// Wayland the X11 reader is not asked, so an empty Wayland clipboard never falls through to stale X11 contents.
#[cfg(any(not(windows), test))]
fn read_with(
    linux: bool,
    session: Session,
    run: impl Fn(&str, &[&str]) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<Option<ClipboardImage>> {
    if !linux {
        return Err(io::Error::other(
            "reading an image from the clipboard is only supported on Linux and Windows",
        ));
    }
    match session {
        Session::Wayland => wayland_image(&run),
        Session::X11 => x11_image(&run),
        Session::Headless => Err(io::Error::other("no Wayland or X11 display to read the clipboard from")),
    }
}

/// The text under Wayland: `wl-paste` reads the text type; under X11 `xclip` reads the selection's text. An empty
/// clipboard is no text, and text that is not UTF-8 is none too.
#[cfg(any(not(windows), test))]
fn read_text_with(
    linux: bool,
    session: Session,
    run: impl Fn(&str, &[&str]) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<Option<String>> {
    if !linux {
        return Err(io::Error::other(
            "reading text from the clipboard is only supported on Linux and Windows",
        ));
    }
    let bytes = match session {
        Session::Wayland => run("wl-paste", &["--no-newline", "--type", "text"])?,
        Session::X11 => run("xclip", &["-selection", "clipboard", "-o"])?,
        Session::Headless => return Err(io::Error::other("no Wayland or X11 display to read the clipboard from")),
    };
    Ok(bytes
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|text| !text.is_empty()))
}

/// The image under Wayland: `wl-paste` lists the types, then reads the chosen one.
#[cfg(any(not(windows), test))]
fn wayland_image(run: &impl Fn(&str, &[&str]) -> io::Result<Option<Vec<u8>>>) -> io::Result<Option<ClipboardImage>> {
    let Some(listing) = run("wl-paste", &["--list-types"])? else {
        return Ok(None);
    };
    let Some(kind) = preferred_type(&listing) else {
        return Ok(None);
    };
    let Some(bytes) = run("wl-paste", &["--type", kind.as_str(), "--no-newline"])? else {
        return Ok(None);
    };
    Ok(image(bytes, &kind))
}

/// The image under X11: `xclip` lists the targets, then reads the chosen one.
#[cfg(any(not(windows), test))]
fn x11_image(run: &impl Fn(&str, &[&str]) -> io::Result<Option<Vec<u8>>>) -> io::Result<Option<ClipboardImage>> {
    let Some(listing) = run("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"])? else {
        return Ok(None);
    };
    let Some(kind) = preferred_type(&listing) else {
        return Ok(None);
    };
    let Some(bytes) = run("xclip", &["-selection", "clipboard", "-t", kind.as_str(), "-o"])? else {
        return Ok(None);
    };
    Ok(image(bytes, &kind))
}

/// The image of `bytes` in type `kind`; nothing when the clipboard entry was empty.
#[cfg(any(not(windows), test))]
fn image(bytes: Vec<u8>, kind: &str) -> Option<ClipboardImage> {
    (!bytes.is_empty()).then(|| ClipboardImage {
        bytes,
        mime: base_type(kind),
    })
}

/// The type without its parameters, lowercase (`image/png;charset=x` is `image/png`).
#[cfg(any(not(windows), test))]
fn base_type(kind: &str) -> String {
    kind.split(';').next().unwrap_or(kind).trim().to_ascii_lowercase()
}

/// The clipboard's image type to read: the first of [`PREFERRED`] it offers, else any `image/*` type. `None` when it
/// offers no image.
#[cfg(any(not(windows), test))]
fn preferred_type(listing: &[u8]) -> Option<String> {
    let types: Vec<&str> = std::str::from_utf8(listing)
        .ok()?
        .lines()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    PREFERRED
        .iter()
        .find_map(|want| types.iter().find(|t| base_type(t) == *want))
        .or_else(|| types.iter().find(|t| base_type(t).starts_with("image/")))
        .map(|t| (*t).to_owned())
}

/// Runs a clipboard reader and returns its standard output. `Err` when it cannot be started (the tool is missing);
/// `Ok(None)` when it fails, or runs past [`READ_TIMEOUT`] and is killed.
#[cfg(not(windows))]
fn run_read(program: &str, args: &[&str]) -> io::Result<Option<Vec<u8>>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let Some(mut stdout) = child.stdout.take() else {
        return Ok(None);
    };
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    let succeeded = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() < READ_TIMEOUT => thread::sleep(Duration::from_millis(10)),
            _ => {
                child.kill().ok();
                child.wait().ok();
                break false;
            }
        }
    };
    let bytes = reader.join().ok().and_then(Result::ok);
    Ok(bytes.filter(|_| succeeded))
}

/// The number of the next image file this process saves (`spidair-clipboard-<pid>-<n>`).
static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

/// Writes `image` to a new file in the temporary folder, named `spidair-clipboard-<pid>-<n>-<random>` with this process's
/// next number, readable by this user alone, and returns its path.
///
/// # Errors
/// The type is not one the prompt can send, or the file could not be written.
pub fn save(image: &ClipboardImage) -> io::Result<PathBuf> {
    let extension = match image.mime.as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        other => return Err(io::Error::other(format!("no file type for {other}"))),
    };
    let n = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    private_file(
        &format!("spidair-clipboard-{}-{n}-", std::process::id()),
        extension,
        &image.bytes,
    )
}

/// A new file `<prefix><random>.<extension>` in the temporary folder holding `bytes`, and its path. It is created anew
/// (a link planted under a name is never written through) and on Unix only this user can read it. It is left there: a
/// prompt that was sent names it.
pub(crate) fn private_file(prefix: &str, extension: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let suffix = format!(".{extension}");
    let mut file = tempfile::Builder::new().prefix(prefix).suffix(&suffix).tempfile()?;
    file.write_all(bytes)?;
    Ok(file.into_temp_path().keep()?)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// The calls a fake clipboard got, in order.
    type Calls = RefCell<Vec<String>>;

    /// A fake clipboard: the listing for `--list-types` / `TARGETS`, the data for a type; every call is recorded.
    fn fake<'a>(
        calls: &'a Calls,
        listing: Option<&'static [u8]>,
        data: Option<&'static [u8]>,
    ) -> impl Fn(&str, &[&str]) -> io::Result<Option<Vec<u8>>> + 'a {
        move |program, args| {
            calls.borrow_mut().push(format!("{program} {}", args.join(" ")));
            let listed = args.iter().any(|a| *a == "--list-types" || *a == "TARGETS");
            let answer = if listed { listing } else { data };
            Ok(answer.map(<[u8]>::to_vec))
        }
    }

    #[test]
    fn under_wayland_the_preferred_image_type_is_read_with_wl_paste() {
        let calls = Calls::default();
        let run = fake(&calls, Some(b"text/plain\nimage/jpeg\nimage/png\n"), Some(b"PNGDATA"));
        let image = read_with(true, Session::Wayland, run).expect("a reader ran");
        assert_eq!(
            image,
            Some(ClipboardImage {
                bytes: b"PNGDATA".to_vec(),
                mime: "image/png".into(),
            })
        );
        assert_eq!(
            calls.borrow().as_slice(),
            ["wl-paste --list-types", "wl-paste --type image/png --no-newline"]
        );
    }

    #[test]
    fn an_empty_wayland_clipboard_is_no_image_and_never_asks_x11() {
        let calls = Calls::default();
        let run = fake(&calls, None, None);
        assert_eq!(read_with(true, Session::Wayland, run).expect("a reader ran"), None);
        assert_eq!(
            calls.borrow().as_slice(),
            ["wl-paste --list-types"],
            "no xclip after a Wayland answer"
        );
    }

    #[test]
    fn a_clipboard_with_no_image_type_is_no_image() {
        let calls = Calls::default();
        let run = fake(&calls, Some(b"text/plain\nUTF8_STRING\n"), Some(b"text"));
        assert_eq!(read_with(true, Session::Wayland, run).expect("a reader ran"), None);
        assert_eq!(calls.borrow().len(), 1, "only the listing was read");
    }

    #[test]
    fn under_x11_the_image_is_read_with_xclip() {
        let calls = Calls::default();
        let run = fake(&calls, Some(b"TARGETS\nimage/gif\n"), Some(b"GIF89a"));
        let image = read_with(true, Session::X11, run).expect("a reader ran");
        assert_eq!(image.map(|i| i.mime), Some("image/gif".to_owned()));
        assert_eq!(
            calls.borrow().as_slice(),
            [
                "xclip -selection clipboard -t TARGETS -o",
                "xclip -selection clipboard -t image/gif -o"
            ]
        );
    }

    #[test]
    fn a_missing_reader_is_an_error_that_names_the_problem() {
        let run = |_: &str, _: &[&str]| Err(io::Error::new(io::ErrorKind::NotFound, "wl-paste: not found"));
        let err = read_with(true, Session::Wayland, run).expect_err("the reader is missing");
        assert!(err.to_string().contains("wl-paste"), "{err}");
    }

    #[test]
    fn no_display_and_other_platforms_have_no_reader() {
        let never = |_: &str, _: &[&str]| -> io::Result<Option<Vec<u8>>> { panic!("no reader may run") };
        assert!(read_with(true, Session::Headless, never).is_err(), "no display");
        assert!(read_with(false, Session::Wayland, never).is_err(), "not Linux");
    }

    #[test]
    fn a_type_parameter_does_not_hide_the_image_and_the_saved_file_keeps_the_bytes() {
        assert_eq!(
            preferred_type(b"image/png;charset=binary"),
            Some("image/png;charset=binary".to_owned())
        );
        let image = ClipboardImage {
            bytes: b"\x89PNG\r\n\x1a\nrest".to_vec(),
            mime: "image/png".into(),
        };
        let path = save(&image).expect("saved");
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(std::fs::read(&path).expect("read back"), image.bytes);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn under_wayland_the_text_is_read_with_wl_paste_without_a_newline() {
        let calls = Calls::default();
        let run = fake(&calls, None, Some(b"hello\nthere"));
        let text = read_text_with(true, Session::Wayland, run).expect("a reader ran");
        assert_eq!(text.as_deref(), Some("hello\nthere"));
        assert_eq!(calls.borrow().as_slice(), ["wl-paste --no-newline --type text"]);
    }

    #[test]
    fn under_x11_the_text_is_read_with_xclip_and_empty_or_non_utf8_is_no_text() {
        let calls = Calls::default();
        let run = fake(&calls, None, Some(b"typed text"));
        assert_eq!(
            read_text_with(true, Session::X11, run)
                .expect("a reader ran")
                .as_deref(),
            Some("typed text")
        );
        assert_eq!(calls.borrow().as_slice(), ["xclip -selection clipboard -o"]);

        let empty = fake(&calls, None, Some(b""));
        assert_eq!(read_text_with(true, Session::X11, empty).expect("a reader ran"), None);
        let binary = fake(&calls, None, Some(b"\xff\xfe"));
        assert_eq!(read_text_with(true, Session::X11, binary).expect("a reader ran"), None);
    }

    #[test]
    fn no_display_has_no_text_reader() {
        let never = |_: &str, _: &[&str]| -> io::Result<Option<Vec<u8>>> { panic!("no reader may run") };
        assert!(read_text_with(true, Session::Headless, never).is_err(), "no display");
        assert!(read_text_with(false, Session::Wayland, never).is_err(), "not Linux");
    }

    /// The formats a fake Windows clipboard was asked for, in order.
    type Asked = RefCell<Vec<WinFormat>>;

    /// A fake Windows clipboard holding `held` (each format with its bytes); a format it does not hold is `Ok(None)`.
    fn fake_windows<'a>(
        asked: &'a Asked,
        held: &'a [(WinFormat, Vec<u8>)],
    ) -> impl Fn(WinFormat) -> io::Result<Option<Vec<u8>>> + 'a {
        move |format| {
            asked.borrow_mut().push(format);
            Ok(held
                .iter()
                .find(|(held_format, _)| *held_format == format)
                .map(|(_, bytes)| bytes.clone()))
        }
    }

    /// A 1x1 24-bit bottom-up DIB of one red pixel.
    fn red_dib() -> Vec<u8> {
        let mut dib = vec![0u8; 40];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 1;
        dib[14] = 24;
        dib.extend([0, 0, 255, 0]);
        dib
    }

    #[test]
    fn windows_the_png_format_is_the_image_as_it_is_and_no_dib_is_asked() {
        let asked = Asked::default();
        let png = b"\x89PNG\r\n\x1a\nwin".to_vec();
        let held = [(WinFormat::Png, png.clone()), (WinFormat::Dib, red_dib())];
        let image = read_windows(fake_windows(&asked, &held)).expect("the reader ran");
        assert_eq!(
            image,
            Some(ClipboardImage {
                bytes: png,
                mime: "image/png".into(),
            })
        );
        assert_eq!(asked.borrow().as_slice(), [WinFormat::Png]);
    }

    #[test]
    fn windows_dib_v5_is_converted_before_the_plain_dib() {
        let asked = Asked::default();
        let held = [(WinFormat::DibV5, red_dib()), (WinFormat::Dib, b"not a dib".to_vec())];
        let image = read_windows(fake_windows(&asked, &held))
            .expect("the reader ran")
            .expect("an image");
        assert_eq!(image.bytes, dib::dib_to_png(&red_dib()).expect("a DIB"));
        assert_eq!(image.mime, "image/png");
        assert_eq!(asked.borrow().as_slice(), [WinFormat::Png, WinFormat::DibV5]);
    }

    #[test]
    fn windows_the_plain_dib_is_used_when_nothing_else_is_held() {
        let asked = Asked::default();
        let held = [(WinFormat::Dib, red_dib())];
        let image = read_windows(fake_windows(&asked, &held))
            .expect("the reader ran")
            .expect("an image");
        assert_eq!(image.bytes, dib::dib_to_png(&red_dib()).expect("a DIB"));
        assert_eq!(
            asked.borrow().as_slice(),
            [WinFormat::Png, WinFormat::DibV5, WinFormat::Dib]
        );
    }

    #[test]
    fn windows_an_empty_png_format_is_no_png() {
        let asked = Asked::default();
        let held = [(WinFormat::Png, Vec::new()), (WinFormat::DibV5, red_dib())];
        let image = read_windows(fake_windows(&asked, &held))
            .expect("the reader ran")
            .expect("an image");
        assert_eq!(image.bytes, dib::dib_to_png(&red_dib()).expect("a DIB"));
    }

    #[test]
    fn windows_a_clipboard_with_no_image_format_is_no_image() {
        let asked = Asked::default();
        assert_eq!(read_windows(fake_windows(&asked, &[])).expect("the reader ran"), None);
        assert_eq!(asked.borrow().len(), 3, "every image format was asked");
    }

    #[test]
    fn windows_a_dib_it_does_not_read_is_an_error_not_no_image() {
        let asked = Asked::default();
        let held = [(WinFormat::DibV5, vec![0u8; 40])];
        assert!(read_windows(fake_windows(&asked, &held)).is_err());
    }

    #[test]
    fn windows_a_failing_reader_is_an_error() {
        let err = read_windows(|_| Err(io::Error::other("the clipboard is held by another program")))
            .expect_err("the reader failed");
        assert!(err.to_string().contains("held by another program"), "{err}");
    }

    #[test]
    fn saved_images_are_named_by_process_and_a_rising_number() {
        let image = ClipboardImage {
            bytes: b"\x89PNG\r\n\x1a\nnumbered".to_vec(),
            mime: "image/png".into(),
        };
        let number = |path: &PathBuf| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
            let rest = name
                .strip_prefix(&format!("spidair-clipboard-{}-", std::process::id()))
                .unwrap_or_else(|| panic!("named for this process: {name}"));
            let (number, _random) = rest
                .split_once('-')
                .unwrap_or_else(|| panic!("a random part follows: {name}"));
            assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"), "{name}");
            number.parse::<u64>().unwrap_or_else(|_| panic!("numbered: {name}"))
        };
        let first = save(&image).expect("saved");
        let second = save(&image).expect("saved");
        assert!(number(&second) > number(&first), "{first:?} then {second:?}");
        std::fs::remove_file(&first).ok();
        std::fs::remove_file(&second).ok();
    }

    /// A pasted screenshot is for this user alone, under a name nobody can guess and put a link on.
    #[test]
    fn a_saved_image_is_a_private_file_with_a_random_name() {
        let image = ClipboardImage {
            mime: "image/png".into(),
            bytes: vec![1, 2, 3],
        };
        let (first, second) = (save(&image).unwrap(), save(&image).unwrap());
        let viewed = crate::panel::image::write_temp_file(b"x", "png").unwrap();
        for path in [&first, &second, &viewed] {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{}", path.display());
            }
            let name = path.file_name().unwrap().to_str().unwrap();
            let pid = std::process::id().to_string();
            assert!(name.contains(&pid), "{name}");
            assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"), "{name}");
            let random = name.trim_end_matches(".png").rsplit('-').next().unwrap();
            assert!(random.len() >= 6, "{name}");
        }
        assert_eq!(std::fs::read(&first).unwrap(), [1, 2, 3]);
        assert_eq!(std::fs::read(&viewed).unwrap(), b"x");
        assert_ne!(first, second);
        for path in [first, second, viewed] {
            std::fs::remove_file(path).ok();
        }
    }
}
