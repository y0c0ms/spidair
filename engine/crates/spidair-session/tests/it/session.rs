//! `Session::find` returns the file of the session id it is given (`src/session.rs`), when a directory holds several.

use spidair_session::Session;
use spidair_types::{Message, UserMessage};

#[test]
fn find_returns_the_file_of_the_id_given() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut first = Session::create(dir, dir).unwrap();
    first.append_message(Message::User(UserMessage::new("first"))).unwrap();
    let (path_a, id_a) = (first.path().to_path_buf(), first.id().to_owned());
    let mut second = Session::create(dir, dir).unwrap();
    second
        .append_message(Message::User(UserMessage::new("second")))
        .unwrap();
    let (path_b, id_b) = (second.path().to_path_buf(), second.id().to_owned());
    assert_ne!(path_a, path_b);
    assert_eq!(Session::find(dir, &id_b).unwrap(), Some(path_b));
    assert_eq!(Session::find(dir, &id_a).unwrap(), Some(path_a));
    assert_eq!(Session::find(dir, "no-such-session").unwrap(), None);
}
