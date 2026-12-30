//! Review finding 4: a stdin line that is not readable text (or a read error) is an `error` event with the kind
//! `stdin_error`, and the helper exits non-zero. It used to end the loop as if the TUI had closed stdin: exit 0, silently.

use super::{Rig, WAIT};
use serde_json::json;

#[test]
fn f4_stdin_not_utf8_is_an_error_event_and_a_nonzero_exit() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = Rig::start(dir.path());
    rig.send_raw(&[0xff, 0xfe, b'{', b'}']);
    let error = rig.wait_for("error", WAIT);
    assert!(
        error.as_ref().is_some_and(|e| e["kind"] == json!("stdin_error")),
        "stdin that is not UTF-8 text must be an error event of kind stdin_error: {error:?}\nstderr:\n{}",
        Rig::stderr(dir.path())
    );
    let code = rig.exit_code(WAIT);
    assert!(
        code.is_some_and(|c| c != 0),
        "a broken stdin must make the helper exit non-zero, not 0 as if the TUI had closed it: {code:?}"
    );
}
