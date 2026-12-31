//! Input and output commands of the interactive mode: `/export [path]`, `/share`, and the settings file the `/settings`
//! panel saves to.
//!
//! `/export` writes the session as a standalone HTML page, or as a copy of the session file when the path ends in
//! `.jsonl` (Pi's rule). The page is the conversation on screen (see `session_page`); the copy is the whole file. `/share` makes a
//! secret gist of that HTML with the GitHub CLI (`gh`), as Pi does without a Radius login, after it showed what goes out and the
//! user said yes; there is no share viewer URL here, only the gist's. The settings file reads and writes here are the
//! ones `/settings` (see `settings_rows`) uses.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use spidair_tui::app::UiRequest;
use spidair_tui::settings::pins;
use spidair_tui::widgets::Level;
use spidair_types::settings_file::{self, FileKind};
use tokio::sync::mpsc::UnboundedSender;

use crate::compact_host::{SharedSession, lock};
use crate::session_page::Page;

/// The settings file in the agent dir.
const SETTINGS_FILE: &str = "settings.json";

/// Shows `text` as a notice.
fn notify(ui: &UnboundedSender<UiRequest>, text: impl Into<String>, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

/// `/export [path]`: an empty path is the default name in the working dir.
pub(crate) fn export(ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>, path: &str) {
    match export_session(session, path) {
        Ok((written, note)) => notify(
            ui,
            format!("Session exported to: {}{note}", written.display()),
            Level::Info,
        ),
        Err(e) => notify(ui, format!("Failed to export session: {e}"), Level::Error),
    }
}

/// Writes the export and returns its path, and what the notice says about branches the user left. Errors are the messages the
/// notice shows.
fn export_session(session: Option<&SharedSession>, path: &str) -> Result<(PathBuf, String), String> {
    let (file, session) = saved(session)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let named = spidair_types::path::resolve(path, &cwd, &std::env::home_dir().unwrap_or_default());
    if named.extension().is_some_and(|e| e == "jsonl") {
        let out = named;
        refuse_own_file(&file, &out)?;
        std::fs::copy(&file, &out).map_err(|e| e.to_string())?;
        let left = lock(session).entries_off_path();
        return Ok((out, left_note(left, "the whole file, also with")));
    }
    let out = if path.is_empty() {
        let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("session");
        cwd.join(format!("spidair-session-{stem}.html"))
    } else {
        named
    };
    refuse_own_file(&file, &out)?;
    let page = Page::of(&lock(session));
    std::fs::write(&out, page.html()).map_err(|e| e.to_string())?;
    Ok((out, left_note(page.left_out, "without")))
}

/// ` (without 2 entries you went back from with /tree or /revert)`; empty when there are none.
fn left_note(left_out: usize, how: &str) -> String {
    if left_out == 0 {
        return String::new();
    }
    let entries = if left_out == 1 {
        "1 entry".to_owned()
    } else {
        format!("{left_out} entries")
    };
    format!(" ({how} {entries} you went back from with /tree or /revert)")
}

/// An export onto the session's own file, by whatever name (a link, a hard link), would empty it before it is read.
fn refuse_own_file(file: &Path, out: &Path) -> Result<(), String> {
    if same_file::is_same_file(file, out).unwrap_or(false) {
        return Err(format!(
            "{} is this session's own file: choose another name",
            out.display()
        ));
    }
    Ok(())
}

/// The session and its file, which must exist: an unsaved session has nothing to export.
fn saved(session: Option<&SharedSession>) -> Result<(PathBuf, &SharedSession), String> {
    let session = session.ok_or("this session is not saved, so there is nothing to export")?;
    let file = lock(session).path().to_path_buf();
    if !file.exists() {
        return Err("nothing to export yet - start a conversation first".into());
    }
    Ok((file, session))
}

/// `/share`: the conversation on screen as a secret gist, in the background. What goes out is shown first, as text, and then the
/// upload is asked for; the notice carries the gist's URL.
pub(crate) fn share(ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>) {
    share_with("gh", ui, session);
}

/// [`share`] with the GitHub CLI at `gh`.
fn share_with(gh: &str, ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>) {
    // Taken now: what is shown, asked about and uploaded is one page, whatever the session gets meanwhile.
    let page = match saved(session) {
        Ok((_, session)) => Page::of(&lock(session)),
        Err(e) => return notify(ui, format!("Failed to export session: {e}"), Level::Error),
    };
    let (ui, gh) = (ui.clone(), gh.to_owned());
    tokio::spawn(async move {
        match share_page(&gh, &ui, page).await {
            Ok(Some(url)) => notify(&ui, format!("Gist: {url}"), Level::Info),
            Ok(None) => notify(&ui, "Not shared: nothing was uploaded.", Level::Info),
            Err(e) => notify(&ui, format!("Failed to create gist: {e}"), Level::Error),
        }
    });
}

/// Shows `page`, asks, and uploads it on a yes. Returns the gist's URL, or `None` when the user did not say yes.
async fn share_page(gh: &str, ui: &UnboundedSender<UiRequest>, page: Page) -> Result<Option<String>, String> {
    let program = gh.to_owned();
    blocking(move || signed_in(&program)).await?;
    ui.send(UiRequest::Report {
        title: "What /share uploads (close it to be asked)".into(),
        lines: page.lines(),
    })
    .ok();
    let left = match left_note(page.left_out, "Not in it:") {
        note if note.is_empty() => note,
        note => format!("\n{}.", note.trim_matches([' ', '(', ')'])),
    };
    let message = format!(
        "It goes to GitHub as a secret gist: it is in no list, and anyone who has the link can read it.\nIn it: {}, and this session's id, start and folder.{left}",
        page.contents()
    );
    if !crate::cmd_rewind::confirm(ui, "Upload this conversation?", message).await {
        return Ok(None);
    }
    let gh = gh.to_owned();
    blocking(move || {
        // The page lives in a temp dir of its own until the gist is made.
        let dir = tempfile::Builder::new()
            .prefix("spidair-share-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let file = dir.path().join("session.html");
        std::fs::write(&file, page.html()).map_err(|e| e.to_string())?;
        gist(&gh, &file)
    })
    .await
    .map(Some)
}

/// Runs `work`, which waits for a program, off the async threads.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(work).await.map_err(|e| e.to_string())?
}

/// Whether the GitHub CLI is there and logged in; the error says what is missing.
fn signed_in(gh: &str) -> Result<(), String> {
    let status = Command::new(gh)
        .args(["auth", "status"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("GitHub CLI (gh) is not installed. Install it from https://cli.github.com/".into())
        }
        Err(e) => Err(e.to_string()),
        Ok(s) if !s.success() => Err("GitHub CLI is not logged in. Run 'gh auth login' first.".into()),
        Ok(_) => Ok(()),
    }
}

/// Creates a secret gist of `file` with `gh`; the URL it printed.
fn gist(gh: &str, file: &Path) -> Result<String, String> {
    let out = Command::new(gh)
        .args(["gist", "create", "--public=false"])
        .arg(file)
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() { "unknown error".into() } else { err });
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if url.is_empty() {
        return Err("gh printed no gist URL".into());
    }
    Ok(url)
}

/// The boot animation's switch: the environment's `SPIDAIR_BOOT` (`0`, `off`, `false` or `no` turn it off, any other
/// value on) overrides the `tui.bootAnimation` setting; with neither, the animation is on.
pub(crate) fn boot_enabled(setting: Option<bool>, env: Option<&str>) -> bool {
    match env {
        Some(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
        None => setting.unwrap_or(true),
    }
}

/// Whether the boot animation runs, decided at the interactive host's startup: `tui.bootAnimation` from the settings
/// file in `agent_dir` (missing, unreadable or not a boolean: the default), with `SPIDAIR_BOOT` overriding it (see
/// [`boot_enabled`]). The TUI's own terminal checks (a tty, the size, `NO_COLOR`) still apply on top.
pub(crate) fn boot_animation_on(agent_dir: &Path, env: Option<&str>) -> bool {
    let setting = read_settings(&agent_dir.join(SETTINGS_FILE))
        .ok()
        .as_ref()
        .and_then(boot_setting);
    boot_enabled(setting, env)
}

/// Whether `panel.browserTab` is on in the settings file of `agent_dir`.
pub(crate) fn browser_tab_on(agent_dir: &Path) -> bool {
    read_settings(&agent_dir.join(SETTINGS_FILE))
        .is_ok_and(|settings| settings.pointer("/panel/browserTab").and_then(Value::as_bool) == Some(true))
}

/// The settings file of `agent_dir`, read as a JSON object; a missing file is an empty object.
pub(crate) fn read_settings(file: &Path) -> Result<Value, String> {
    Ok(Value::Object(settings_file::read_object(file)?))
}

/// `tui.bootAnimation` as saved (`None` when absent or not a boolean).
fn boot_setting(value: &Value) -> Option<bool> {
    value.pointer("/tui/bootAnimation").and_then(Value::as_bool)
}

/// Saves one setting: sets `path` to `value` in the agent dir's settings.json (the other keys are kept as
/// the file has them now). A file that is not a JSON object is left alone with the error.
pub(crate) fn save_setting(agent_dir: &Path, path: &[String], value: Value) -> Result<(), String> {
    save_setting_in(&agent_dir.join(SETTINGS_FILE), path, value)
}

/// Saves the pinned folders a view changed from `before` to `after`, on top of the ones the settings hold now.
pub(crate) fn save_pins(agent_dir: &Path, before: &[String], after: &Value) -> Result<(), String> {
    let file = agent_dir.join(SETTINGS_FILE);
    settings_file::change_object(&file, FileKind::Settings, |settings| {
        let [section, key] = pins::PINS_KEY;
        let files = settings_file::object_at(settings, section);
        let after = pins::pins_in(Some(after));
        let now = pins::pins_in(files.get(key));
        files.insert(key.to_owned(), json!(pins::merged(before, &after, &now)));
        Ok(())
    })
}

/// Saves one setting in `file` (a settings file: the agent dir's settings.json, or the user's user-settings.json).
pub(crate) fn save_setting_in(file: &Path, path: &[String], value: Value) -> Result<(), String> {
    settings_file::change_object(file, FileKind::Settings, |settings| {
        settings_file::set_path(settings, path, value);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn unsaved_session() -> Option<SharedSession> {
        None
    }

    /// A saved session (its file written with one message) in a temp dir: the dir too, which must outlive the test.
    fn saved_session(dir: &Path) -> SharedSession {
        let session: SharedSession = std::sync::Arc::new(std::sync::Mutex::new(
            spidair_session::Session::create(dir, dir).unwrap(),
        ));
        // The text is in no style rule of the page, so finding it means the message is there.
        lock(&session)
            .append_message(spidair_types::Message::User(spidair_types::UserMessage::new(
                "share-token-7h3q",
            )))
            .unwrap();
        session
    }

    /// The text of the next notice on `rx`.
    async fn next_notice(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> String {
        let request = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
            .await
            .expect("no notice")
            .expect("the channel closed");
        match request {
            UiRequest::Notify { text, .. } => text,
            other => panic!("expected a notice, got {other:?}"),
        }
    }

    #[test]
    fn an_export_onto_the_sessions_own_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let session = saved_session(dir.path());
        let file = lock(&session).path().to_path_buf();
        let before = std::fs::read(&file).unwrap();
        let (hard, page) = (dir.path().join("hard.jsonl"), dir.path().join("page.html"));
        std::fs::hard_link(&file, &hard).unwrap();
        std::fs::hard_link(&file, &page).unwrap();
        for out in [&file, &hard, &page] {
            let refused = export_session(Some(&session), out.to_str().unwrap()).unwrap_err();
            assert!(refused.contains("own file"), "{refused}");
            assert_eq!(std::fs::read(&file).unwrap(), before, "{}", out.display());
        }
        let other = dir.path().join("other.jsonl");
        export_session(Some(&session), other.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::read(other).unwrap(), before);
    }

    /// A `gh` stand-in: `auth status` exits with `auth`; `gist create` keeps the file it is given beside itself and prints a URL.
    #[cfg(unix)]
    fn fake_gh(dir: &Path, auth: i32) -> PathBuf {
        let path = dir.join("gh");
        let script = format!(
            "#!/bin/sh\n\
if [ \"$1 $2\" = \"auth status\" ]; then exit {auth}; fi\n\
if [ \"$1 $2 $3\" = \"gist create --public=false\" ] && grep -q share-token-7h3q \"$4\"; then cp \"$4\" \"${{0%/*}}/uploaded.html\"; echo https://gist.example/abc; exit 0; fi\n\
exit 2\n"
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The next question on `rx`, which must come after the report of what goes out.
    #[cfg(unix)]
    async fn shown_then_asked(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>,
    ) -> (Vec<String>, String, tokio::sync::oneshot::Sender<bool>) {
        let mut next = async || {
            let next = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv());
            next.await.expect("no request").expect("the channel closed")
        };
        let UiRequest::Report { lines, .. } = next().await else {
            panic!("what goes out is shown first");
        };
        let UiRequest::ConfirmDefaultNo { message, reply, .. } = next().await else {
            panic!("then it is asked for");
        };
        (lines, message, reply)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn share_shows_the_page_and_uploads_it_only_on_a_yes() {
        let dir = tempfile::tempdir().unwrap();
        let session = saved_session(dir.path());
        let first = lock(&session).leaf_id().unwrap().to_owned();
        let user = |text: &str| spidair_types::Message::User(spidair_types::UserMessage::new(text));
        lock(&session).append_message(user("taken-back-text")).unwrap();
        lock(&session).branch(&first).unwrap();
        lock(&session).append_message(user("what stays")).unwrap();
        let gh = fake_gh(dir.path(), 0);
        let uploaded = dir.path().join("uploaded.html");
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();

        share_with(gh.to_str().unwrap(), &ui, Some(&session));
        let (lines, message, reply) = shown_then_asked(&mut rx).await;
        let shown = lines.join("\n");
        assert!(
            shown.contains("share-token-7h3q") && shown.contains("what stays"),
            "{shown}"
        );
        assert!(!shown.contains("taken-back-text"), "{shown}");
        assert!(message.contains("In it: 2 prompts"), "{message}");
        assert!(
            message.contains("Not in it: 1 entry you went back from with /tree or /revert."),
            "{message}"
        );
        assert!(!uploaded.exists(), "nothing goes out before the answer");
        reply.send(false).unwrap();
        assert_eq!(next_notice(&mut rx).await, "Not shared: nothing was uploaded.");
        assert!(!uploaded.exists());

        share_with(gh.to_str().unwrap(), &ui, Some(&session));
        let (_, _, reply) = shown_then_asked(&mut rx).await;
        // What the session gets after the page was shown is not in what goes out.
        lock(&session).append_message(user("written later")).unwrap();
        reply.send(true).unwrap();
        assert_eq!(next_notice(&mut rx).await, "Gist: https://gist.example/abc");
        let sent = std::fs::read_to_string(uploaded).unwrap();
        assert!(sent.contains("what stays"));
        assert!(!sent.contains("taken-back-text") && !sent.contains("written later"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn share_names_no_branch_when_none_was_left() {
        let dir = tempfile::tempdir().unwrap();
        let session = saved_session(dir.path());
        let gh = fake_gh(dir.path(), 0);
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        share_with(gh.to_str().unwrap(), &ui, Some(&session));
        let (_, message, reply) = shown_then_asked(&mut rx).await;
        assert!(message.ends_with("this session's id, start and folder."), "{message}");
        reply.send(false).unwrap();
        assert_eq!(next_notice(&mut rx).await, "Not shared: nothing was uploaded.");
        // A `gh` that is there and cannot run is not called missing: here it is a folder.
        share_with(dir.path().to_str().unwrap(), &ui, Some(&session));
        let refused = next_notice(&mut rx).await;
        assert!(refused.starts_with("Failed to create gist: "), "{refused}");
        assert!(!refused.contains("not installed"), "{refused}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn share_says_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let session = saved_session(dir.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let missing = dir.path().join("no-such-gh");
        share_with(missing.to_str().unwrap(), &ui, Some(&session));
        assert_eq!(
            next_notice(&mut rx).await,
            "Failed to create gist: GitHub CLI (gh) is not installed. Install it from https://cli.github.com/"
        );
        let gh = fake_gh(dir.path(), 1);
        share_with(gh.to_str().unwrap(), &ui, Some(&session));
        assert_eq!(
            next_notice(&mut rx).await,
            "Failed to create gist: GitHub CLI is not logged in. Run 'gh auth login' first."
        );
        share_with("unused", &ui, None);
        assert!(next_notice(&mut rx).await.contains("not saved"));
    }

    #[test]
    fn boot_env_overrides_the_setting_in_both_directions() {
        assert!(boot_enabled(None, None), "on by default");
        assert!(!boot_enabled(Some(false), None), "the setting turns it off");
        assert!(boot_enabled(Some(true), None));
        for off in ["0", "off", "FALSE", " no "] {
            assert!(!boot_enabled(Some(true), Some(off)), "{off:?} turns it off");
        }
        assert!(boot_enabled(Some(false), Some("1")), "any other value turns it on");
        assert!(boot_enabled(Some(false), Some("")), "an empty value is on");
    }

    #[test]
    fn the_host_reads_the_setting_and_env_overrides_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        assert!(
            boot_animation_on(dir.path(), None),
            "no settings file: the default runs the boot"
        );
        std::fs::write(&file, r#"{"tui":{"bootAnimation":false}}"#).unwrap();
        assert!(!boot_animation_on(dir.path(), None), "the setting false skips the boot");
        assert!(
            boot_animation_on(dir.path(), Some("1")),
            "SPIDAIR_BOOT on overrides the setting false"
        );
        std::fs::write(&file, r#"{"tui":{"bootAnimation":true}}"#).unwrap();
        assert!(boot_animation_on(dir.path(), None), "the setting true runs the boot");
        assert!(
            !boot_animation_on(dir.path(), Some("off")),
            "SPIDAIR_BOOT off overrides the setting true"
        );
        std::fs::write(&file, "[1, 2]").unwrap();
        assert!(
            boot_animation_on(dir.path(), None),
            "a settings file that is not an object: the default"
        );
    }

    #[test]
    fn settings_round_trip_through_the_file_and_keep_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        assert_eq!(read_settings(&file).unwrap(), json!({}), "a missing file is empty");
        std::fs::write(&file, r#"{"defaultModel":"m","tui":{"theme":"dark"},"extra":[1,2]}"#).unwrap();
        let path = ["tui".to_owned(), "bootAnimation".to_owned()];
        save_setting(dir.path(), &path, json!(false)).unwrap();
        let back = read_settings(&file).unwrap();
        assert_eq!(boot_setting(&back), Some(false));
        assert_eq!(back["tui"]["theme"], "dark");
        assert_eq!(back["extra"], json!([1, 2]));
        assert_eq!(back["defaultModel"], "m");
        assert!(std::fs::read_to_string(&file).unwrap().ends_with("}\n"));
    }

    #[test]
    fn pins_are_saved_on_top_of_what_another_session_saved() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SETTINGS_FILE);
        save_pins(dir.path(), &[], &json!("no list")).unwrap();
        std::fs::write(
            &file,
            r#"{"files":{"pins":["/a","/theirs"],"sort":"name"},"theme":"dark"}"#,
        )
        .unwrap();
        save_pins(dir.path(), &["/a".to_owned()], &json!(["/a", "/mine"])).unwrap();
        assert_eq!(
            read_settings(&file).unwrap(),
            json!({"files": {"pins": ["/a", "/mine", "/theirs"], "sort": "name"}, "theme": "dark"})
        );
        save_pins(dir.path(), &["/a".to_owned(), "/mine".to_owned()], &json!(["/mine"])).unwrap();
        assert_eq!(
            read_settings(&file).unwrap()["files"]["pins"],
            json!(["/mine", "/theirs"])
        );
    }

    #[test]
    fn save_setting_writes_one_key_and_reports_a_file_that_is_not_an_object() {
        let dir = tempfile::tempdir().unwrap();
        let path = ["defaultThinkingLevel".to_owned()];
        save_setting(dir.path(), &path, json!("high")).unwrap();
        assert_eq!(
            read_settings(&dir.path().join("settings.json")).unwrap()["defaultThinkingLevel"],
            "high"
        );
        std::fs::write(dir.path().join("settings.json"), "[1,2]").unwrap();
        let err = save_setting(dir.path(), &path, json!("low")).unwrap_err();
        assert!(err.contains("nothing was changed"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("settings.json")).unwrap(),
            "[1,2]"
        );
    }

    #[test]
    fn a_settings_file_that_is_not_an_object_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "[1,2]").unwrap();
        assert!(read_settings(&file).is_err());
        std::fs::write(&file, "{ broken").unwrap();
        assert!(read_settings(&file).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ broken");
    }

    #[test]
    fn a_file_with_a_bom_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "\u{feff}{\"tui\":{\"bootAnimation\":false}}").unwrap();
        assert_eq!(boot_setting(&read_settings(&file).unwrap()), Some(false));
    }

    #[test]
    fn export_writes_the_page_and_the_copy_into_the_working_dir() {
        let dir = tempfile::tempdir().unwrap();
        let session = saved_session(dir.path());
        let file = lock(&session).path().to_path_buf();
        let first = lock(&session).leaf_id().unwrap().to_owned();
        let user = |text: &str| spidair_types::Message::User(spidair_types::UserMessage::new(text));
        let (page, note) = export_session(Some(&session), "unit-export.html").unwrap();
        assert_eq!(note, "", "no branch was left");
        assert!(std::fs::read_to_string(&page).unwrap().contains("share-token-7h3q"));
        lock(&session).append_message(user("taken-back-text")).unwrap();
        lock(&session).branch(&first).unwrap();
        lock(&session).append_message(user("what stays")).unwrap();
        let (page, note) = export_session(Some(&session), "unit-export.html").unwrap();
        assert_eq!(note, " (without 1 entry you went back from with /tree or /revert)");
        assert!(!std::fs::read_to_string(&page).unwrap().contains("taken-back-text"));
        assert_eq!(page.file_name().unwrap(), "unit-export.html");
        let written = std::fs::read_to_string(&page).unwrap();
        assert!(
            written.contains("<pre class=\"text\">share-token-7h3q</pre>"),
            "{written}"
        );
        // The home folder and a name with spaces.
        let home = tempfile::tempdir_in(std::env::home_dir().unwrap()).unwrap();
        let named = format!("~/{}/out ção.html", home.path().file_name().unwrap().display());
        let (page, _) = export_session(Some(&session), &named).unwrap();
        assert_eq!(page, home.path().join("out ção.html"));
        assert!(page.is_file());
        let (copy, note) = export_session(Some(&session), "unit-copy.jsonl").unwrap();
        assert_eq!(
            note,
            " (the whole file, also with 1 entry you went back from with /tree or /revert)"
        );
        assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&file).unwrap());
        std::fs::remove_file(page).ok();
        std::fs::remove_file(copy).ok();
    }

    #[test]
    fn an_unsaved_session_has_nothing_to_export() {
        assert!(saved(unsaved_session().as_ref()).unwrap_err().contains("not saved"));
    }

    #[test]
    fn a_missing_session_file_says_to_start_a_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let session: SharedSession = std::sync::Arc::new(std::sync::Mutex::new(
            spidair_session::Session::create(dir.path(), dir.path()).unwrap(),
        ));
        std::fs::remove_file(lock(&session).path()).ok();
        let err = saved(Some(&session)).unwrap_err();
        assert!(err.contains("start a conversation"), "{err}");
    }
}
