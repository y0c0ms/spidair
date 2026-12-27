#![no_main]
// Voice protocol (design 4.2): every line of the input through the command and the event decoders. A line the helper
// cannot read is an error value, never a panic.
use libfuzzer_sys::fuzz_target;
use spidair_voice_io::protocol::{decode_command, decode_event};

fuzz_target!(|data: &[u8]| {
    for line in data.split(|b| *b == b'\n') {
        let text = String::from_utf8_lossy(line);
        let _ = decode_command(&text);
        let _ = decode_event(&text);
    }
});
