//! Ctrl+V and an empty paste paste what the clipboard holds (see `clipboard_paste`): an image becomes its file's
//! `[image #N]` marker, text is inserted as a bracketed paste is, and files copied in Explorer attach their images and
//! insert the other files as quoted paths. The clipboard is a fake reader, as the tools would answer it; the one test
//! that reads the real Windows clipboard is Windows-only and opt-in.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::io::{self, Cursor};
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand};
use spidair_tui::clipboard_image::ClipboardImage;
use spidair_tui::clipboard_paste::{ClipboardReader, Contents};
use spidair_tui::paste_file::{ATTACH_OPTION, PasteFileConfig};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-screenshot";

/// A clipboard that holds `contents`, whatever is asked of it.
struct Holds(Contents);

impl ClipboardReader for Holds {
    fn contents(&self) -> io::Result<Contents> {
        Ok(self.0.clone())
    }
}

/// A clipboard whose reader is not installed.
struct Broken;

impl ClipboardReader for Broken {
    fn contents(&self) -> io::Result<Contents> {
        Err(io::Error::other("wl-paste: not found"))
    }
}

fn app(reader: impl ClipboardReader + 'static) -> App {
    App::new(Theme::default()).with_clipboard_reader(Box::new(reader))
}

fn screenshot() -> ClipboardImage {
    ClipboardImage {
        bytes: PNG.to_vec(),
        mime: "image/png".into(),
    }
}

/// `lines` lines of text, `line 1` to `line n`, without a trailing newline.
fn text_lines(lines: usize) -> String {
    (1..=lines).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")
}

fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..24)
        .map(|y| {
            (0..100)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn ctrl_v(app: &mut App, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
        now,
    )
}

fn enter(app: &mut App, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now)
}

fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)), now);
    }
}

/// The path the prompt's text names after `prefix`: the file exists and holds the screenshot.
fn pasted_path(command: &AppCommand, prefix: &str) -> PathBuf {
    let AppCommand::Prompt(text) = command else {
        panic!("a prompt was sent: {command:?}")
    };
    let path = PathBuf::from(
        text.strip_prefix(prefix)
            .expect("the prompt starts with the typed text")
            .trim_start(),
    );
    assert!(path.is_absolute(), "the pasted text is a file path: {}", path.display());
    assert_eq!(std::fs::read(&path).expect("the image file exists"), PNG);
    path
}

#[test]
fn ctrl_v_with_an_image_puts_its_file_into_the_prompt_and_the_send_names_it() {
    let mut app = app(Holds(Contents::Image(screenshot())));
    let now = Instant::now();
    type_text(&mut app, "what is wrong here ", now);
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    let shown = screen(&mut app);
    assert!(shown.contains("[image #1]"), "the marker shows in the prompt: {shown}");
    assert!(
        !shown.contains("spidair-clipboard-"),
        "the file's path is behind the marker: {shown}"
    );
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    let path = pasted_path(&command, "what is wrong here ");
    std::fs::remove_file(path).ok();
}

#[test]
fn an_image_typed_straight_after_its_marker_keeps_its_path_a_word() {
    let mut app = app(Holds(Contents::Image(screenshot())));
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    type_text(&mut app, "what is this", now);
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    let AppCommand::Prompt(text) = &command else {
        panic!("a prompt was sent: {command:?}")
    };
    let (path, question) = text.split_once(' ').expect("the path and the question are two words");
    assert_eq!(
        question, "what is this",
        "the question is not glued to the path: {text}"
    );
    assert!(std::fs::read(path).expect("the image file exists") == PNG);
    std::fs::remove_file(path).ok();
}

#[test]
fn an_empty_paste_reads_the_clipboard_image_too() {
    let mut app = app(Holds(Contents::Image(screenshot())));
    let now = Instant::now();
    assert_eq!(app.handle_terminal(Event::Paste(String::new()), now), None);
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    let path = pasted_path(&command, "");
    std::fs::remove_file(path).ok();
}

#[test]
fn an_empty_clipboard_and_a_missing_reader_say_so() {
    let now = Instant::now();
    let mut none = app(Holds(Contents::Nothing));
    assert_eq!(ctrl_v(&mut none, now), None);
    assert!(screen(&mut none).contains("Nothing on the clipboard to paste"));

    let mut broken = app(Broken);
    assert_eq!(ctrl_v(&mut broken, now), None);
    let shown = screen(&mut broken);
    assert!(shown.contains("Clipboard unavailable: wl-paste: not found"), "{shown}");
}

#[test]
fn clipboard_text_with_ctrl_v_is_in_the_prompt_and_nothing_is_submitted() {
    let mut app = app(Holds(Contents::Text("hello there".into())));
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    assert!(screen(&mut app).contains("hello there"), "the text is in the prompt");
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    assert_eq!(command, AppCommand::Prompt("hello there".into()));
}

#[test]
fn three_lines_of_clipboard_text_are_one_paste_as_a_bracketed_paste_is() {
    let dir = tempfile::tempdir().expect("a folder");
    let cfg = PasteFileConfig {
        ask: false,
        min_lines: 3,
        ..PasteFileConfig::default()
    };
    let mut app = App::new(Theme::default())
        .with_paste_file(cfg, Some(dir.path().to_owned()))
        .with_clipboard_reader(Box::new(Holds(Contents::Text("one\ntwo\nthree".into()))));
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    let AppCommand::Prompt(text) = command else {
        panic!("a prompt was sent")
    };
    let Some((path, _)) = text
        .strip_prefix("[Pasted text saved to ")
        .and_then(|rest| rest.split_once(": 3 lines,"))
    else {
        panic!("one reference for the three lines: {text}")
    };
    let path = PathBuf::from(path);
    assert_eq!(
        std::fs::read_to_string(&path).expect("the paste is saved"),
        "one\ntwo\nthree"
    );
    assert_eq!(text.matches("[Pasted text saved").count(), 1, "{text}");
}

#[test]
fn a_big_clipboard_text_is_offered_as_a_file_like_a_big_bracketed_paste() {
    let mut app = app(Holds(Contents::Text(text_lines(30))));
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    let shown = screen(&mut app);
    assert!(shown.contains("Pasted 30 lines"), "the attach dialog is open: {shown}");
    assert!(shown.contains(ATTACH_OPTION), "{shown}");
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), now);
    let shown = screen(&mut app);
    assert!(!shown.contains("[paste #"), "no paste marker in the prompt: {shown}");
    assert_eq!(
        app.editor_mut().text(),
        "",
        "Esc cancels the paste: nothing is inserted"
    );
}

#[test]
fn files_copied_in_explorer_that_are_not_images_are_inserted_as_quoted_paths() {
    let dir = tempfile::tempdir().expect("a folder");
    let notes = dir.path().join("my notes.txt");
    let data = dir.path().join("data.zip");
    let mut app = app(Holds(Contents::Files(vec![notes.clone(), data.clone()])));
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    let shown = screen(&mut app);
    // Each quoted path on its own: a long temp folder (Windows runners) wraps the two onto separate rows of the prompt.
    assert!(
        shown.contains(&format!("\"{}\"", notes.display())) && shown.contains(&format!("\"{}\"", data.display())),
        "the quoted paths are in the prompt: {shown}"
    );
    assert!(!shown.contains("[image #"), "{shown}");
}

#[test]
fn an_image_file_copied_in_explorer_is_attached_like_a_clipboard_image() {
    let dir = tempfile::tempdir().expect("a folder");
    let file = dir.path().join("shot.PNG");
    std::fs::write(&file, PNG).expect("the file is written");
    let mut app = app(Holds(Contents::Files(vec![file])));
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    assert!(screen(&mut app).contains("[image #1]"));
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    let path = pasted_path(&command, "");
    std::fs::remove_file(path).ok();
}

#[test]
fn each_clipboard_image_gets_its_own_marker_and_the_send_names_both_files() {
    let mut app = app(Holds(Contents::Image(screenshot())));
    let now = Instant::now();
    ctrl_v(&mut app, now);
    type_text(&mut app, " and ", now);
    ctrl_v(&mut app, now);
    let shown = screen(&mut app);
    assert!(shown.contains("[image #1] and [image #2]"), "{shown}");
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    let AppCommand::Prompt(text) = &command else {
        panic!("a prompt was sent: {command:?}")
    };
    let paths: Vec<PathBuf> = text.split(" and ").map(PathBuf::from).collect();
    assert_eq!(paths.len(), 2, "{text}");
    for path in &paths {
        assert_eq!(std::fs::read(path).expect("the image file exists"), PNG);
        std::fs::remove_file(path).ok();
    }
}

#[test]
fn deleting_the_marker_drops_its_image_from_the_send() {
    let mut app = app(Holds(Contents::Image(screenshot())));
    let now = Instant::now();
    type_text(&mut app, "what is wrong here ", now);
    ctrl_v(&mut app, now);
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)), now);
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    let AppCommand::Prompt(text) = command else {
        panic!("a prompt was sent: {command:?}")
    };
    assert_eq!(text, "what is wrong here", "the image went with its marker");
}

/// The real clipboard: a PNG copied in Explorer (`CF_HDROP`) is attached by Ctrl+V. Windows only, and opt-in with
/// `SPIDAIR_LIVE_CLIPBOARD=1` because it replaces what the clipboard holds.
#[cfg(windows)]
#[test]
fn a_png_copied_in_explorer_is_attached_from_the_real_clipboard() {
    if std::env::var("SPIDAIR_LIVE_CLIPBOARD").as_deref() != Ok("1") {
        return;
    }
    let file = std::env::temp_dir().join("spidair-explorer-probe.png");
    std::fs::write(&file, PNG).expect("the probe is written");
    {
        let _clip = clipboard_win::Clipboard::new_attempts(10).expect("the clipboard opens");
        clipboard_win::empty().expect("the clipboard is emptied");
        clipboard_win::raw::set_file_list(&[file.display().to_string()]).expect("the clipboard takes the file");
    }
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    assert!(screen(&mut app).contains("[image #1]"));
    let command = enter(&mut app, now).expect("Enter sends the prompt");
    let path = pasted_path(&command, "");
    std::fs::remove_file(path).ok();
    std::fs::remove_file(file).ok();
}

/// A PNG of `w x h` pixels, one colour.
fn wide_png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(w, h, image::Rgb([200, 80, 40])))
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode");
    out
}

#[test]
fn a_3000_by_1000_png_pasted_is_stored_at_2000_by_667_and_its_marker_says_so() {
    let big = ClipboardImage {
        bytes: wide_png(3000, 1000),
        mime: "image/png".into(),
    };
    let mut app = app(Holds(Contents::Image(big.clone())));
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    let shown = screen(&mut app);
    assert!(shown.contains("[image #1: image/png,"), "{shown}");
    assert!(shown.contains("scaled 3000x1000 → 2000x667]"), "{shown}");
    let AppCommand::Prompt(text) = enter(&mut app, now).expect("Enter sends the prompt") else {
        panic!("a prompt was sent")
    };
    let path = PathBuf::from(text.trim());
    let stored = std::fs::read(&path).expect("the image file exists");
    assert_eq!(
        spidair_image::dimensions(&stored),
        Some((2000, 667)),
        "the stored file is the scaled image"
    );
    assert_ne!(stored, big.bytes);
    std::fs::remove_file(path).ok();
}

#[test]
fn an_image_within_the_limits_pasted_is_stored_as_it_was() {
    let small = ClipboardImage {
        bytes: wide_png(640, 480),
        mime: "image/png".into(),
    };
    let mut app = app(Holds(Contents::Image(small.clone())));
    let now = Instant::now();
    ctrl_v(&mut app, now);
    let shown = screen(&mut app);
    assert!(shown.contains("[image #1]"), "no note for an unscaled image: {shown}");
    let AppCommand::Prompt(text) = enter(&mut app, now).expect("Enter sends the prompt") else {
        panic!("a prompt was sent")
    };
    let path = PathBuf::from(text.trim());
    assert_eq!(std::fs::read(&path).expect("the image file exists"), small.bytes);
    std::fs::remove_file(path).ok();
}
