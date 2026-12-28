//! Session file names and ids as Pi writes them: `<ISO time, ':' and '.' as '-'>Z_<uuid v7>.jsonl`, the header id
//! equal to the uuid in the name. Files from before (v4 ids, nanosecond names) still list and open.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use spidair_session::Session;
use spidair_types::ids::parse_iso_timestamp;
use spidair_types::{Message, UserMessage};

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// The single `.jsonl` file in `dir`.
fn only_session_file(dir: &Path) -> String {
    let names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| Path::new(n).extension().is_some_and(|e| e == "jsonl"))
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    names.into_iter().next().unwrap()
}

/// The timestamp stem of a Pi name `2026-11-28T18-20-30-270Z`, back to ISO and unix ms.
fn name_ms(name: &str) -> u64 {
    let stem = &name[..24];
    let iso = format!("{}:{}:{}.{}Z", &stem[..13], &stem[14..16], &stem[17..19], &stem[20..23]);
    parse_iso_timestamp(&iso).unwrap()
}

#[test]
fn new_session_file_name_and_header_id_match_pi() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let before = now_ms();
    let mut session = Session::create(&dir, &dir).unwrap();
    session.append_message(Message::User(UserMessage::new("hi"))).unwrap();
    let after = now_ms();

    let name = only_session_file(&dir);
    let shape = Regex::new(
        r"^\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-\d{3}Z_[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.jsonl$",
    )
    .unwrap();
    assert!(shape.is_match(&name), "{name}");
    assert_eq!(name.len(), 24 + 1 + 36 + 6, "{name}");
    assert_eq!(&name[10..11], "T");

    // The header id is the uuid of the file name, and it is a v7 uuid.
    let uuid = &name[25..61];
    assert_eq!(session.id(), uuid);
    assert_eq!(session.path().file_name().unwrap().to_string_lossy(), name);

    // The name's time is the header's time (same instant), inside this test's wall-clock window.
    let at = name_ms(&name);
    assert!(before <= at && at <= after, "name time {at} outside {before}..={after}");

    // The id's own 48-bit time is the same clock, not from another era.
    let id_ms = u64::from_str_radix(&uuid.replace('-', "")[..12], 16).unwrap();
    assert!(
        before <= id_ms && id_ms <= after + 1,
        "id time {id_ms} outside {before}..={after}"
    );

    // Reopening gives the same session.
    let reopened = Session::open(&dir.join(&name)).unwrap();
    assert_eq!(reopened.id(), uuid);
}

#[test]
fn sessions_created_in_a_row_have_ordered_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let s = Session::create(&dir.join(ids.len().to_string()), &dir).unwrap();
        ids.push(s.id().to_owned());
    }
    // Lowercase hex: string order is creation order, even within one millisecond.
    assert!(ids[0] < ids[1] && ids[1] < ids[2], "{ids:?}");
    assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 3);
}

#[test]
fn old_session_files_still_list_and_open() {
    // A file from before the Pi naming: v4 id and a nanosecond timestamp in the name.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let id = "5b1f0c2e-9a7d-4c3b-8e21-0f6a9d7c4b10";
    let name = format!("2026-11-24T00-19-49-632169197Z_{id}.jsonl");
    let header = format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"timestamp\":\"2026-11-24T00:19:49.632169197Z\",\"cwd\":\"/tmp\"}}"
    );
    let entry = "{\"type\":\"message\",\"id\":\"a1b2c3d4\",\"parentId\":null,\"timestamp\":\"2026-11-24T00:19:50.000Z\",\"message\":{\"role\":\"user\",\"content\":\"old\",\"timestamp\":1}}";
    let body = format!("{header}\n{entry}\n");
    fs::write(dir.join(&name), &body).unwrap();

    let listed = Session::list(&dir).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].header.id, id);
    assert_eq!(listed[0].path.file_name().unwrap().to_string_lossy(), name);

    let session = Session::open(&dir.join(&name)).unwrap();
    assert_eq!(session.id(), id);
    assert_eq!(session.len(), 1);
    // Opening does not rewrite the file.
    assert_eq!(fs::read_to_string(dir.join(&name)).unwrap(), body);
}

// The flush fails when its file name is taken by a directory: `create_new` refuses it on every OS. (A read-only
// directory would do the same, but root ignores mode bits, so it cannot force the failure everywhere.)
#[test]
fn a_failed_first_write_leaves_no_entry_behind() {
    let dir = crate::common::temp_dir().join("flush-failure");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("session.jsonl");
    let mut session = Session::create_at(&path, &dir).unwrap();
    let len = session.len();
    let leaf = session.leaf_id().map(str::to_owned);
    // The first user message's flush creates `session.jsonl`; a directory of that name makes it fail.
    fs::create_dir(&path).unwrap();
    let failed = session.append_message(Message::User(UserMessage::new("lost")));
    assert!(failed.is_err(), "the flush onto a directory fails");
    assert_eq!(session.len(), len, "a failed write adds no entry");
    assert_eq!(
        session.leaf_id().map(str::to_owned),
        leaf,
        "a failed write moves no leaf"
    );
    fs::remove_dir(&path).unwrap();
    session.append_message(Message::User(UserMessage::new("kept"))).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("lost"), "the failed entry was not written");
    assert_eq!(text.matches("kept").count(), 1, "the retried entry is written once");
}

#[test]
fn a_branch_of_one_handle_stays_put_when_another_handle_appends() {
    let dir = crate::common::temp_dir().join("branch-stays");
    let mut a = Session::create(&dir, &dir).unwrap();
    let first = a.append_message(Message::User(UserMessage::new("one"))).unwrap();
    a.append_message(Message::User(UserMessage::new("two"))).unwrap();
    let mut b = Session::open(a.path()).unwrap();
    a.branch(&first).unwrap();
    b.append_message(Message::User(UserMessage::new("three"))).unwrap();
    let four = a.append_message(Message::User(UserMessage::new("four"))).unwrap();
    assert_eq!(a.entry(&four).unwrap().parent_id(), Some(first.as_str()));
}

/// The other way round: the handle at the end stays on its own messages when the other goes back and writes a branch.
#[test]
fn another_handles_branch_does_not_take_over_this_handles_next_entry() {
    let dir = crate::common::temp_dir().join("branch-of-another");
    let mut a = Session::create(&dir, &dir).unwrap();
    let first = a.append_message(Message::User(UserMessage::new("one"))).unwrap();
    let mine = a.append_message(Message::User(UserMessage::new("two"))).unwrap();
    let mut b = Session::open(a.path()).unwrap();
    b.branch(&first).unwrap();
    b.append_message(Message::User(UserMessage::new("elsewhere"))).unwrap();
    let next = a.append_message(Message::User(UserMessage::new("three"))).unwrap();
    assert_eq!(a.entry(&next).unwrap().parent_id(), Some(mine.as_str()));
}

/// Two panes are started on one new file: the second cannot make it. That is not a wait, so it is told as a loss.
#[test]
fn a_new_session_whose_file_another_made_is_lost_and_a_removed_folder_is_made_again() {
    let dir = crate::common::temp_dir().join("first-write");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("shared.jsonl");
    let mut a = Session::create_at(&path, &dir).unwrap();
    let mut b = Session::create_at(&path, &dir).unwrap();
    a.append_message(Message::User(UserMessage::new("from a"))).unwrap();
    assert!(b.append_message(Message::User(UserMessage::new("from b"))).is_err());
    assert!(b.is_lost());

    let gone = dir.join("removed");
    let mut c = Session::create_at(&gone.join("s.jsonl"), &dir).unwrap();
    let _ = fs::remove_dir_all(&gone);
    c.append_message(Message::User(UserMessage::new("kept"))).unwrap();
    assert!(gone.join("s.jsonl").is_file());
}

#[test]
fn garbage_and_unknown_lines_another_handle_appended_are_counted_here() {
    use std::io::Write;

    let dir = crate::common::temp_dir().join("absorb-counts");
    let mut a = Session::create(&dir, &dir).unwrap();
    a.append_message(Message::User(UserMessage::new("one"))).unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(a.path()).unwrap();
    file.write_all(b"not json\n{\"foo\":1}\nnot json either\n").unwrap();
    drop(file);
    a.append_message(Message::User(UserMessage::new("two"))).unwrap();
    assert_eq!(a.garbage_lines(), 2);
    assert_eq!(a.unknown_lines(), 1);
}

/// The permission bits of the file at `path`.
#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// An import that is brought up to date replaces its copy: the next open reads the new conversation, also when an index of
/// the old one was written.
#[test]
fn a_replaced_session_file_opens_with_the_new_conversation() {
    let dir = crate::common::temp_dir().join("replace");
    let mut old = Session::create(&dir, &dir).unwrap();
    // Over the size from which an open writes an index beside the file.
    old.append_message(Message::User(UserMessage::new("old ".repeat(300_000))))
        .unwrap();
    let path = old.path().to_path_buf();
    drop(old);
    // The user made the session private: neither the index beside it nor the new file is open to others.
    #[cfg(unix)]
    fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    drop(Session::open(&path).unwrap());
    #[cfg(unix)]
    assert_eq!(mode(&PathBuf::from(format!("{}.idx", path.display()))), 0o600);
    let mut fresh = Session::create(&dir.join("fresh"), &dir).unwrap();
    for text in ["new one", "new two"] {
        fresh.append_message(Message::User(UserMessage::new(text))).unwrap();
    }
    let bytes = fs::read(fresh.path()).unwrap();

    let claim = spidair_session::claim(&path).unwrap().expect("nobody has it open");
    spidair_session::replace_session_file(&claim, &path, &bytes).unwrap();
    drop(claim);

    assert_eq!(fs::read(&path).unwrap(), bytes);
    #[cfg(unix)]
    assert_eq!(mode(&path), 0o600);
    let texts: Vec<String> = Session::open(&path)
        .unwrap()
        .user_messages()
        .unwrap()
        .into_iter()
        .map(|user| user.text)
        .collect();
    assert_eq!(texts, ["new two", "new one"], "most recent first");
}
