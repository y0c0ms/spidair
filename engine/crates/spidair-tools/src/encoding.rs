//! Text files that are not UTF-8: UTF-16 with its mark at the start (what `>` of Windows PowerShell 5.1 writes), and
//! Windows-1252 (a CSV of Excel). `read` shows their text and says what they are, because the other tools take UTF-8 only.

use std::io::{self, BufRead as _, BufReader, Read};

use encoding_rs::{CoderResult, Decoder, Encoding, UTF_16BE, UTF_16LE, WINDOWS_1252};

/// The two orders of UTF-16.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Utf16 {
    Little,
    Big,
}

impl Utf16 {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Little => "UTF-16 LE",
            Self::Big => "UTF-16 BE",
        }
    }

    fn encoding(self) -> &'static Encoding {
        match self {
            Self::Little => UTF_16LE,
            Self::Big => UTF_16BE,
        }
    }
}

/// The UTF-16 a file is in by the mark it starts with.
pub(crate) fn utf16_of(head: &[u8]) -> Option<Utf16> {
    match head {
        // The mark of UTF-32 starts with that of UTF-16.
        [0xff, 0xfe, 0, 0, ..] => None,
        [0xff, 0xfe, ..] => Some(Utf16::Little),
        [0xfe, 0xff, ..] => Some(Utf16::Big),
        _ => None,
    }
}

/// What the result of a `read` says about a file in the encoding `name`.
pub(crate) fn note(name: &str) -> String {
    format!(
        "\n\n[The file is {name}, not UTF-8. edit does not change it and write would make it UTF-8: use bash to keep the encoding.]"
    )
}

/// A UTF-16 file as UTF-8, without its mark.
pub(crate) struct Decoded<R> {
    file: BufReader<R>,
    decoder: Decoder,
    /// The decoder has given its last text and takes no more calls.
    done: bool,
}

impl<R: Read> Decoded<R> {
    pub(crate) fn new(file: R, kind: Utf16) -> Self {
        Self {
            file: BufReader::new(file),
            decoder: kind.encoding().new_decoder_with_bom_removal(),
            done: false,
        }
    }
}

impl<R: Read> Read for Decoded<R> {
    /// `into` has to have room for a character (4 bytes); less is no reader of text.
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        while !self.done {
            let raw = self.file.fill_buf()?;
            // At the end of the file the decoder may still hold the half of a character.
            let last = raw.is_empty();
            let (result, read, written, _) = self.decoder.decode_to_utf8(raw, into, last);
            self.file.consume(read);
            self.done = last && result == CoderResult::InputEmpty;
            if written > 0 {
                return Ok(written);
            }
            if result == CoderResult::OutputFull {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Ok(0)
    }
}

/// A line that is not UTF-8, read as Windows-1252; `None` for one that is. UTF-8 beside the other bytes stays what it is.
/// The five bytes that the code page does not have are `U+FFFD`.
pub(crate) fn from_code_page(line: &[u8]) -> Option<String> {
    if std::str::from_utf8(line).is_ok() {
        return None;
    }
    let mut text = String::with_capacity(line.len() + 8);
    for part in line.utf8_chunks() {
        text.push_str(part.valid());
        let (read, _) = WINDOWS_1252.decode_without_bom_handling(part.invalid());
        text.extend(read.chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str, order: fn(u16) -> [u8; 2]) -> Vec<u8> {
        "\u{feff}"
            .encode_utf16()
            .chain(text.encode_utf16())
            .flat_map(order)
            .collect()
    }

    /// All of `file`, read with a buffer of `room` bytes.
    fn in_pieces(mut file: impl Read, room: usize) -> Vec<u8> {
        let (mut out, mut buf) = (Vec::new(), vec![0; room]);
        while let n @ 1.. = file.read(&mut buf).unwrap() {
            out.extend_from_slice(&buf[..n]);
        }
        out
    }

    #[test]
    fn a_utf16_file_is_read_whole_however_it_comes() {
        // Characters of one to four bytes, at every place in the pieces that are read.
        let text = "a\u{e7}\u{20ac}\u{1f600}\r\n".repeat(3000);
        for (bytes, kind) in [
            (utf16(&text, u16::to_le_bytes), Utf16::Little),
            (utf16(&text, u16::to_be_bytes), Utf16::Big),
        ] {
            assert_eq!(utf16_of(&bytes), Some(kind));
            for room in [4, 5, 4096] {
                let file = Decoded::new(bytes.as_slice(), kind);
                assert!(
                    in_pieces(file, room) == text.as_bytes(),
                    "{kind:?} with room for {room}"
                );
            }
        }
    }

    #[test]
    fn a_file_cut_inside_a_character_ends_with_a_replacement() {
        let mut bytes = utf16("ab", u16::to_le_bytes);
        bytes.pop();
        let mut out = String::new();
        Decoded::new(bytes.as_slice(), Utf16::Little)
            .read_to_string(&mut out)
            .unwrap();
        assert_eq!(out, "a\u{fffd}");
    }

    #[test]
    fn a_buffer_without_room_for_a_character_is_refused() {
        let bytes = utf16("\u{20ac}", u16::to_le_bytes);
        let error = Decoded::new(bytes.as_slice(), Utf16::Little)
            .read(&mut [0; 2])
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn only_a_mark_makes_a_file_utf16() {
        assert_eq!(utf16_of(b"a\0b\0"), None);
        assert_eq!(utf16_of(b"\xff"), None);
        assert_eq!(utf16_of(b"\xff\xfe\0\0a\0\0\0"), None, "UTF-32");
        assert_eq!(utf16_of(b"\xff\xfe"), Some(Utf16::Little));
    }

    #[test]
    fn a_line_of_a_code_page_is_its_text() {
        assert_eq!(from_code_page("a\u{e7}\u{e3}o \u{20ac}".as_bytes()), None);
        assert_eq!(
            from_code_page(b"a\xe7\xe3o;10 \x80").as_deref(),
            Some("a\u{e7}\u{e3}o;10 \u{20ac}")
        );
        assert_eq!(
            from_code_page(b"\xc3\xa7 \xe7 \x81").as_deref(),
            Some("\u{e7} \u{e7} \u{fffd}")
        );
    }
}
