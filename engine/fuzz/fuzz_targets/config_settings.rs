#![no_main]
// User settings and theme parsers: arbitrary bytes must parse or fail cleanly.
use libfuzzer_sys::fuzz_target;
use spidair_config::Settings;
use spidair_theme::Theme;

fuzz_target!(|data: &[u8]| {
    let _ = serde_json::from_slice::<Settings>(data);
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = Theme::from_json(text);
    }
});
