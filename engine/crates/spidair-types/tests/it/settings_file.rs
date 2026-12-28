//! The one writer of settings files: what it keeps, what it refuses, and that writers at the same time lose nothing.

#![expect(clippy::unwrap_used, reason = "the helpers of these tests")]

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use spidair_types::settings_file::{
    ChangeError, FileKind, change_object, change_text, read_object, set_path, write_whole,
};

const KINDS: [FileKind; 3] = [FileKind::Settings, FileKind::Secret, FileKind::Document];

fn set(path: &Path, kind: FileKind, key: &str, value: Value) -> Result<(), ChangeError> {
    change_object(path, kind, |object| {
        object.insert(key.to_owned(), value);
        Ok(())
    })
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_missing_file_is_made_with_its_folder_and_the_others_keys_stay() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a/b/settings.json");
    assert_eq!(read_object(&file).unwrap().len(), 0);
    set(&file, FileKind::Settings, "theme", json!("dark")).unwrap();
    set(&file, FileKind::Settings, "files", json!({"pins": ["/x"]})).unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "{\n  \"files\": {\n    \"pins\": [\n      \"/x\"\n    ]\n  },\n  \"theme\": \"dark\"\n}\n"
    );
    assert_eq!(read_object(&file).unwrap()["theme"], "dark");
}

#[test]
fn the_byte_order_mark_and_the_line_ends_stay() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mcp.json");
    fs::write(&file, "\u{feff}{\r\n\"a\": 1}\r\n").unwrap();
    set(&file, FileKind::Settings, "b", json!(2)).unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "\u{feff}{\r\n  \"a\": 1,\r\n  \"b\": 2\r\n}\r\n"
    );
}

#[test]
fn a_change_of_nothing_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    change_object(&file, FileKind::Settings, |_| Ok::<_, ChangeError>(())).unwrap();
    assert!(!file.exists(), "no file is made for nothing");
    fs::write(&file, "{\"a\":1}").unwrap();
    set(&file, FileKind::Settings, "a", json!(1)).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "{\"a\":1}", "not even its form");
}

#[test]
fn a_refused_change_leaves_the_file_and_gives_the_lock_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    fs::write(&file, "{\"a\":1}").unwrap();
    let refused: Result<(), String> = change_object(&file, FileKind::Settings, |object| {
        object.clear();
        Err("at least one must stay".to_owned())
    });
    assert_eq!(refused.unwrap_err(), "at least one must stay");
    assert_eq!(fs::read_to_string(&file).unwrap(), "{\"a\":1}");
    set(&file, FileKind::Settings, "b", json!(2)).unwrap();
    assert_eq!(names(dir.path()), ["settings.json", "settings.json.wlock"]);
}

#[test]
fn a_file_that_is_no_json_object_is_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    for (text, line) in [("[1]", ""), ("{\n\"key\": \"secret", " (line 2)"), ("", " (line 1)")] {
        fs::write(&file, text).unwrap();
        let expected = format!("{} is not a JSON object{line}; nothing was changed", file.display());
        assert_eq!(
            set(&file, FileKind::Settings, "a", json!(1)).unwrap_err().to_string(),
            expected
        );
        assert_eq!(read_object(&file).unwrap_err().to_string(), expected);
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }
    fs::write(&file, b"{\"a\": \"\xff\"}").unwrap();
    let unreadable = set(&file, FileKind::Settings, "a", json!(1)).unwrap_err().to_string();
    assert!(
        unreadable.starts_with(&format!("cannot read {}: ", file.display())),
        "{unreadable}"
    );
    assert_eq!(fs::read(&file).unwrap(), b"{\"a\": \"\xff\"}");
}

#[test]
fn a_write_that_fails_says_so_and_leaves_no_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let taken = dir.path().join("taken");
    fs::create_dir(&taken).unwrap();
    assert!(write_whole(&taken, "x", FileKind::Settings).is_err());
    assert_eq!(names(dir.path()), ["taken"]);
    let file = dir.path().join("file");
    fs::write(&file, "").unwrap();
    let below = file.join("settings.json");
    let refused = set(&below, FileKind::Settings, "a", json!(1)).unwrap_err().to_string();
    assert!(
        refused.starts_with(&format!("cannot write {}: ", below.display())),
        "{refused}"
    );
}

#[cfg(unix)]
#[test]
fn a_symlink_stays_and_the_file_it_leads_to_is_written() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let (agent, dotfiles) = (dir.path().join("agent"), dir.path().join("dotfiles"));
    fs::create_dir(&agent).unwrap();
    fs::create_dir(&dotfiles).unwrap();
    let (link, second, real) = (
        agent.join("settings.json"),
        dotfiles.join("link.json"),
        dotfiles.join("real.json"),
    );
    symlink("../dotfiles/link.json", &link).unwrap();
    symlink(&real, &second).unwrap();
    // The first write finds no file at the end of the links, the second one does.
    for (key, count) in [("a", 1), ("b", 2)] {
        set(&link, FileKind::Settings, key, json!(count)).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(fs::symlink_metadata(&second).unwrap().is_symlink());
        assert!(fs::symlink_metadata(&real).unwrap().is_file());
        assert_eq!(read_object(&real).unwrap().len(), count);
    }
    write_whole(&link, "{}", FileKind::Settings).unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&real).unwrap(), "{}");
    assert_eq!(
        names(&agent),
        ["settings.json"],
        "the lock is beside the file that is written"
    );
}

#[cfg(unix)]
#[test]
fn a_loop_of_symlinks_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("settings.json");
    std::os::unix::fs::symlink("settings.json", &link).unwrap();
    let refused = set(&link, FileKind::Settings, "a", json!(1)).unwrap_err().to_string();
    assert_eq!(
        refused,
        format!("cannot write {}: too many symbolic links", link.display())
    );
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
}

#[cfg(unix)]
#[test]
fn the_permissions_are_what_the_kind_of_file_asks_for() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain");
    fs::write(&plain, "").unwrap();
    for (kind, made, kept) in [
        (FileKind::Settings, 0o600, 0o640),
        (FileKind::Secret, 0o600, 0o600),
        (FileKind::Document, mode(&plain), 0o640),
    ] {
        let file = dir.path().join(format!("{kind:?}.json"));
        set(&file, kind, "a", json!(1)).unwrap();
        assert_eq!(mode(&file), made, "{kind:?}: a new file");
        set_mode(&file, 0o640);
        set(&file, kind, "a", json!(2)).unwrap();
        assert_eq!(mode(&file), kept, "{kind:?}: a file that is there");
    }
}

/// The fault this module is for: every writer reads, adds its own key and writes. None may lose another's key.
#[test]
fn writers_at_the_same_time_lose_nothing() {
    const WRITERS: usize = 6;
    const KEYS: usize = 25;
    for kind in KINDS {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let add = |writer: usize, key: usize| set(&file, kind, &format!("{writer}-{key}"), json!(key)).unwrap();
        std::thread::scope(|scope| {
            for writer in 0..WRITERS {
                scope.spawn(move || (0..KEYS).for_each(|key| add(writer, key)));
            }
        });
        assert_eq!(read_object(&file).unwrap().len(), WRITERS * KEYS, "{kind:?}");
        let left = if cfg!(unix) && kind == FileKind::Document {
            vec!["settings.json"]
        } else {
            vec!["settings.json", "settings.json.wlock"]
        };
        assert_eq!(names(dir.path()), left, "{kind:?}");
    }
}

#[test]
fn the_text_form_gets_none_for_a_missing_file_and_can_leave_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.json");
    let seen = change_text(&file, FileKind::Document, |text| {
        Ok::<_, ChangeError>((None, text.map(str::to_owned)))
    });
    assert_eq!(seen.unwrap(), None);
    assert!(!file.exists());
    change_text(&file, FileKind::Document, |_| {
        Ok::<_, ChangeError>((Some("one".into()), ()))
    })
    .unwrap();
    let seen = change_text(&file, FileKind::Document, |text| {
        Ok::<_, ChangeError>((None, text.map(str::to_owned)))
    });
    assert_eq!(seen.unwrap().as_deref(), Some("one"));
}

#[test]
fn a_path_is_set_and_what_is_beside_it_stays() {
    let mut object = json!({"tui": {"a": 1}, "theme": "dark"}).as_object().unwrap().clone();
    set_path(&mut object, &["tui", "boot", "on"], json!(false));
    set_path(&mut object, &["theme", "name"], json!("light"));
    set_path(&mut object, &["level"], json!("high"));
    set_path::<&str>(&mut object, &[], json!("nothing"));
    assert_eq!(
        Value::Object(object),
        json!({"tui": {"a": 1, "boot": {"on": false}}, "theme": {"name": "light"}, "level": "high"})
    );
}

/// A file that is there and cannot be read is no empty object: a caller that took it for one would show the defaults as the
/// operator's settings.
#[test]
fn a_file_that_cannot_be_read_is_an_error_that_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, [b'{', 0xff, b'}']).unwrap();
    let error = read_object(&path).unwrap_err();
    assert!(matches!(error, ChangeError::Read { .. }), "{error:?}");
    let shown = error.to_string();
    assert!(shown.contains(&path.display().to_string()), "{shown}");
    assert_eq!(String::from(error), shown, "a caller with text errors says the same");
}
