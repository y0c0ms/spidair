#![no_main]
// SSE decoders of the Anthropic and OpenAI streams, fed the bytes split at offsets taken from the input.
use libfuzzer_sys::fuzz_target;
use spidair_provider::fuzz::{Api, decode_sse};

fuzz_target!(|data: &[u8]| {
    let (api, rest) = match data.split_first() {
        Some((b, rest)) => (if b % 2 == 0 { Api::Anthropic } else { Api::OpenAi }, rest),
        None => return,
    };
    // Each leading byte cuts the stream: chunk boundaries land anywhere, including inside a UTF-8 character.
    let cut = rest.len().min(64);
    let mut chunks: Vec<&[u8]> = Vec::new();
    let mut start = 0;
    for b in &rest[..cut] {
        let end = (start + usize::from(*b) + 1).min(rest.len());
        if end > start {
            chunks.push(&rest[start..end]);
            start = end;
        }
    }
    chunks.push(&rest[start..]);
    let _ = decode_sse(api, &chunks);
});
