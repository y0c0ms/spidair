//! Input and output commands of the interactive mode: `/export [path]`, `/share`, and the settings file the `/settings`
//! panel saves to.
//!
//! `/export` writes the session as a standalone HTML page, or as a copy of the session file when the path ends in
//! `.jsonl` (Pi's rule). `/share` makes a secret gist of that HTML with the GitHub CLI (`gh`), as Pi does without a
//! Radius login; there is no share viewer URL here, only the gist's. The settings file reads and writes here are the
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
        Ok(written) => notify(ui, format!("Session exported to: {}", written.display()), Level::Info),
        Err(e) => notify(ui, format!("Failed to export session: {e}"), Level::Error),
    }
}

/// Writes the export and returns its path. Errors are the messages the notice shows.
fn export_session(session: Option<&SharedSession>, path: &str) -> Result<PathBuf, String> {
    let file = session_file(session)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    if Path::new(path).extension().is_some_and(|e| e == "jsonl") {
        let out = cwd.join(path);
        refuse_own_file(&file, &out)?;
        std::fs::copy(&file, &out).map_err(|e| e.to_string())?;
        return Ok(out);
    }
    let out = if path.is_empty() {
        let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("session");
        cwd.join(format!("spidair-session-{stem}.html"))
    } else {
        cwd.join(path)
    };
    refuse_own_file(&file, &out)?;
    std::fs::write(&out, session_html(&file)?).map_err(|e| e.to_string())?;
    Ok(out)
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

/// The session's file, which must exist: an unsaved session has nothing to export.
fn session_file(session: Option<&SharedSession>) -> Result<PathBuf, String> {
    let session = session.ok_or("this session is not saved, so there is nothing to export")?;
    let file = lock(session).path().to_path_buf();
    if !file.exists() {
        return Err("nothing to export yet - start a conversation first".into());
    }
    Ok(file)
}

/// `/share`: the session's HTML as a secret gist, made in the background; the notice carries the gist's URL.
pub(crate) fn share(ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>) {
    share_with("gh", ui, session);
}

/// [`share`] with the GitHub CLI at `gh`.
fn share_with(gh: &str, ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>) {
    // The page lives in a temp dir of its own until the gist is made (the dir is removed when `dir` drops).
    let page = session_file(session)
        .and_then(|file| session_html(&file))
        .and_then(|html| {
            let dir = tempfile::Builder::new()
                .prefix("spidair-share-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let file = dir.path().join("session.html");
            std::fs::write(&file, html).map_err(|e| e.to_string())?;
            Ok((dir, file))
        });
    let (dir, file) = match page {
        Ok(page) => page,
        Err(e) => return notify(ui, format!("Failed to export session: {e}"), Level::Error),
    };
    let (ui, gh) = (ui.clone(), gh.to_owned());
    tokio::task::spawn_blocking(move || {
        let result = gist(&gh, &file);
        drop(dir);
        match result {
            Ok(url) => notify(&ui, format!("Gist: {url}"), Level::Info),
            Err(e) => notify(&ui, format!("Failed to create gist: {e}"), Level::Error),
        }
    });
}

/// Creates a secret gist of `file` with `gh`; the URL it printed.
fn gist(gh: &str, file: &Path) -> Result<String, String> {
    let status = Command::new(gh)
        .args(["auth", "status"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("GitHub CLI (gh) is not installed. Install it from https://cli.github.com/".into());
        }
        Err(e) => return Err(e.to_string()),
        Ok(s) if !s.success() => return Err("GitHub CLI is not logged in. Run 'gh auth login' first.".into()),
        Ok(_) => {}
    }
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

/// The session file as a standalone HTML page: the header, then every message in order.
fn session_html(file: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let mut header = String::new();
    let mut body = String::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        // A line that does not parse is skipped, as the session reader skips it.
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match entry.get("type").and_then(Value::as_str) {
            Some("session") => header = header_rows(&entry),
            Some("message") => {
                if let Some(message) = entry.get("message") {
                    body.push_str(&message_html(message));
                }
            }
            _ => {}
        }
    }
    Ok(page(&header, &body))
}

/// The header's rows (id, timestamp, working dir) of the session's first line, as definition-list entries.
fn header_rows(entry: &Value) -> String {
    ["id", "timestamp", "cwd"]
        .iter()
        .filter_map(|key| {
            let value = entry.get(*key)?.as_str()?;
            Some(format!("<dt>{}</dt><dd>{}</dd>", escape(key), escape(value)))
        })
        .collect()
}

/// One message as a card: its role as the heading, its blocks below.
fn message_html(message: &Value) -> String {
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    let (class, label) = match role {
        "user" => ("user", "You"),
        "assistant" => ("assistant", "Assistant"),
        "toolResult" => ("tool", "Tool result"),
        "system" => ("system", "System"),
        "bashExecution" => ("tool", "Bash"),
        _ => ("other", role),
    };
    let error = if message.get("isError").and_then(Value::as_bool) == Some(true) {
        " error"
    } else {
        ""
    };
    let blocks = match message.get("content") {
        Some(Value::String(text)) => pre("text", text),
        Some(Value::Array(blocks)) => blocks.iter().map(block_html).collect(),
        _ => String::new(),
    };
    format!(
        "<section class=\"msg {class}{error}\"><h2>{}</h2>{blocks}</section>",
        escape(label)
    )
}

/// One content block: text, thinking (folded), a tool call (name and arguments) or anything else as JSON.
fn block_html(block: &Value) -> String {
    let text = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or_default();
    match block.get("type").and_then(Value::as_str) {
        Some("text") => pre("text", text("text")),
        Some("thinking") => format!(
            "<details class=\"thinking\"><summary>Thinking</summary>{}</details>",
            pre("text", text("thinking"))
        ),
        Some("toolCall") => {
            let args = block.get("arguments").map(Value::to_string).unwrap_or_default();
            format!(
                "<div class=\"call\"><code>{}</code>{}</div>",
                escape(text("name")),
                pre("args", &args)
            )
        }
        Some("image") => "<p class=\"note\">[image]</p>".into(),
        _ => pre("args", &block.to_string()),
    }
}

/// Escaped text in a `<pre>` with the given class.
fn pre(class: &str, text: &str) -> String {
    format!("<pre class=\"{class}\">{}</pre>", escape(text))
}

/// Escapes the characters that matter in HTML text and attribute values.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The page around the header and the messages. Inline style only: the file needs no other file.
fn page(header: &str, body: &str) -> String {
    const STYLE: &str = "body{margin:0;background:#1e1e24;color:#e6e6e6;font:15px/1.5 system-ui,sans-serif}\
main{max-width:880px;margin:0 auto;padding:24px}\
dl{display:grid;grid-template-columns:max-content 1fr;gap:2px 12px;color:#9a9aa6;font-size:13px}\
dd{margin:0;overflow-wrap:anywhere}\
.msg{background:#2a2a33;border-radius:8px;padding:12px 16px;margin:14px 0}\
.msg.user{border-left:3px solid #6aa9ff}.msg.assistant{border-left:3px solid #7bd88f}\
.msg.tool{border-left:3px solid #d6b26a}.msg.error{border-left:3px solid #ff6b6b}\
h2{font-size:13px;margin:0 0 6px;color:#9a9aa6;text-transform:uppercase;letter-spacing:.04em}\
pre{white-space:pre-wrap;overflow-wrap:anywhere;margin:6px 0;font:13px/1.45 ui-monospace,monospace}\
pre.args{color:#b8b8c4}.call code{color:#d6b26a}.thinking summary{color:#9a9aa6;cursor:pointer}\
.note{color:#9a9aa6}";
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>spidair session</title><style>{STYLE}</style></head>\
<body><main><h1>spidair session</h1><dl>{header}</dl>{body}</main></body></html>\n"
    )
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
        let file = lock(&session).path().to_path_buf();
        // The text is in no style rule of the page, so finding it means the message is there.
        let line =
            r#"{"type":"message","id":"1","message":{"role":"user","content":"share-token-7h3q","timestamp":1}}"#;
        std::fs::write(file, format!("{line}\n")).unwrap();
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

    /// A `gh` stand-in: `auth status` exits with `auth`; `gist create` prints a URL when it is given the file.
    #[cfg(unix)]
    #[cfg(unix)]
    fn fake_gh(dir: &Path, auth: i32) -> PathBuf {
        let path = dir.join("gh");
        let script = format!(
            "#!/bin/sh\n\
if [ \"$1 $2\" = \"auth status\" ]; then exit {auth}; fi\n\
if [ \"$1 $2 $3\" = \"gist create --public=false\" ] && grep -q share-token-7h3q \"$4\"; then echo https://gist.example/abc; exit 0; fi\n\
exit 2\n"
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[cfg(unix)]
    #[tokio::test]
    async fn share_makes_a_secret_gist_of_the_page_and_reports_its_url() {
        let dir = tempfile::tempdir().unwrap();
        let session = saved_session(dir.path());
        let gh = fake_gh(dir.path(), 0);
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        share_with(gh.to_str().unwrap(), &ui, Some(&session));
        assert_eq!(next_notice(&mut rx).await, "Gist: https://gist.example/abc");
    }

    #[cfg(unix)]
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
    fn the_html_page_contains_every_message_escaped_and_no_outside_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let lines = [
            r#"{"type":"session","version":3,"id":"abc","timestamp":"2026-01-01T00:00:00Z","cwd":"/work/<x>"}"#,
            r#"{"type":"message","id":"1","message":{"role":"user","content":"hello <b>there</b> & \"you\"","timestamp":1}}"#,
            r#"{"type":"message","id":"2","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Hi back"},{"type":"toolCall","id":"t","name":"read","arguments":{"path":"a.rs"}}],"timestamp":2}}"#,
            r#"{"type":"message","id":"3","message":{"role":"toolResult","toolCallId":"t","toolName":"read","content":[{"type":"text","text":"fn main() {}"}],"isError":true,"timestamp":3}}"#,
            "not json at all",
            r#"{"type":"model_change","id":"4"}"#,
        ];
        std::fs::write(&file, lines.join("\n")).unwrap();
        let html = session_html(&file).unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(
            html.contains("hello &lt;b&gt;there&lt;/b&gt; &amp; &quot;you&quot;"),
            "{html}"
        );
        assert!(html.contains("Hi back"));
        assert!(html.contains("<summary>Thinking</summary>"));
        assert!(html.contains("<code>read</code>"));
        assert!(html.contains("a.rs"));
        assert!(html.contains("fn main() {}"), "the tool result's text: {html}");
        assert!(html.contains("msg tool error"), "an error result is marked");
        assert!(html.contains("/work/&lt;x&gt;"), "the header is escaped");
        assert!(!html.contains("<script"), "no script");
        assert!(!html.contains("src="), "no outside file is referenced");
        assert!(!html.contains("model_change"));
    }

    #[test]
    fn export_writes_the_page_and_the_copy_into_the_working_dir() {
        let dir = tempfile::tempdir().unwrap();
        let session = saved_session(dir.path());
        let file = lock(&session).path().to_path_buf();
        let page = export_session(Some(&session), "unit-export.html").unwrap();
        assert_eq!(page.file_name().unwrap(), "unit-export.html");
        let written = std::fs::read_to_string(&page).unwrap();
        assert!(
            written.contains("<pre class=\"text\">share-token-7h3q</pre>"),
            "{written}"
        );
        let copy = export_session(Some(&session), "unit-copy.jsonl").unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&file).unwrap());
        std::fs::remove_file(page).ok();
        std::fs::remove_file(copy).ok();
    }

    #[test]
    fn an_unsaved_session_has_nothing_to_export() {
        assert!(
            session_file(unsaved_session().as_ref())
                .unwrap_err()
                .contains("not saved")
        );
    }

    #[test]
    fn a_missing_session_file_says_to_start_a_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let session: SharedSession = std::sync::Arc::new(std::sync::Mutex::new(
            spidair_session::Session::create(dir.path(), dir.path()).unwrap(),
        ));
        std::fs::remove_file(lock(&session).path()).ok();
        let err = session_file(Some(&session)).unwrap_err();
        assert!(err.contains("start a conversation"), "{err}");
    }
}
