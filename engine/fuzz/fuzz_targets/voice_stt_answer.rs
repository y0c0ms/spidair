#![no_main]
// Speech-to-text answer (design 6.1, VM-20): any bytes of an answer body go through the parser; the result is a transcript
// or an error value, never a panic.
use libfuzzer_sys::fuzz_target;
use spidair_voice_io::stt::parse_text;

fuzz_target!(|data: &[u8]| {
    let _ = parse_text(data);
});
