#![no_main]
// Session JSONL: one entry per line through serde, then a whole file through Session::open (index scan included).
use libfuzzer_sys::fuzz_target;
use spidair_session::Entry;
use spidair_session::Session;

fuzz_target!(|data: &[u8]| {
    for line in data.split(|b| *b == b'\n') {
        let _ = serde_json::from_slice::<Entry>(line);
    }
    let dir = std::env::temp_dir().join(format!("fz-session-{}", std::process::id()));
    if std::fs::create_dir_all(&dir).is_ok() {
        let path = dir.join("session.jsonl");
        if std::fs::write(&path, data).is_ok() {
            let _ = Session::open(&path);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
});
