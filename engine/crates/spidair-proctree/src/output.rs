//! The text that a program printed. A program prints bytes, and which text they are is not said anywhere: UTF-8 on Unix. On
//! Windows it is UTF-8 for the programs that ask their console (see `utf8_console`), and one of the two code pages of
//! the system for the others: `icacls` and `robocopy` take the OEM one (850 in western Europe), Python and `attrib` the ANSI one
//! (1252), whatever the console says.

/// The text of a program's output. What is not UTF-8 is read in the code pages of the system on Windows, and shown as `U+FFFD`
/// elsewhere.
pub fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        #[cfg(windows)]
        Err(_) => pages::decode(bytes, &pages::System),
        #[cfg(not(windows))]
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// [`decode`] for output that goes on: the first bytes of a character whose rest was not read yet are left out.
pub fn decode_so_far(bytes: &[u8]) -> String {
    let unfinished = (1..=bytes.len().min(3)).find(|back| {
        let needed = match bytes[bytes.len() - back] {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 0,
        };
        needed > *back
    });
    decode(&bytes[..bytes.len() - unfinished.unwrap_or(0)])
}

/// Text in a code page of the system. Which of the two it is shows in what comes out: `ação` read in the wrong one has signs or
/// capitals in the middle of the word.
#[cfg(any(windows, test))]
mod pages {
    use std::cmp::Ordering;

    /// The two code pages of a system.
    pub(super) trait Pages {
        /// The bytes read in the ANSI code page (Windows programs).
        fn ansi(&self, bytes: &[u8]) -> String;
        /// The bytes read in the OEM code page (console programs).
        fn oem(&self, bytes: &[u8]) -> String;
        /// A character is one byte in both.
        fn single_byte(&self) -> bool;
    }

    /// This system's.
    #[cfg(windows)]
    pub(super) struct System;

    #[cfg(windows)]
    impl Pages for System {
        fn ansi(&self, bytes: &[u8]) -> String {
            crate::win::ansi_text(bytes)
        }
        fn oem(&self, bytes: &[u8]) -> String {
            crate::win::oem_text(bytes)
        }
        fn single_byte(&self) -> bool {
            crate::win::single_byte_pages()
        }
    }

    /// Reads each line by itself: the programs of one command may print in different ways.
    pub(super) fn decode(bytes: &[u8], pages: &dyn Pages) -> String {
        let lines: Vec<&[u8]> = bytes.split_inclusive(|b| *b == b'\n').collect();
        let foreign = |line: &&[u8]| std::str::from_utf8(line).is_err();
        // A line that could be either (`10 €`, `É`) is read as the clear ones are, and as ANSI when there is none.
        let (ansi, oem) = lines
            .iter()
            .filter(|line| foreign(line))
            .map(|line| (oddness(&pages.ansi(line)), oddness(&pages.oem(line))))
            .fold((0, 0), |sum, line| (sum.0 + line.0, sum.1 + line.1));
        let oem_output = oem < ansi;
        let mut text = String::with_capacity(bytes.len() + bytes.len() / 8);
        for line in lines {
            if !foreign(&line) {
                text.push_str(&String::from_utf8_lossy(line));
                continue;
            }
            let oem = match oddness(&pages.oem(line)).cmp(&oddness(&pages.ansi(line))) {
                Ordering::Less => true,
                Ordering::Equal => oem_output,
                Ordering::Greater => false,
            };
            text.push_str(&foreign_line(line, oem, pages));
        }
        text
    }

    /// A line that is not UTF-8, read in the OEM or the ANSI page.
    fn foreign_line(line: &[u8], oem: bool, pages: &dyn Pages) -> String {
        let read = |bytes: &[u8]| if oem { pages.oem(bytes) } else { pages.ansi(bytes) };
        if !pages.single_byte() {
            return read(line);
        }
        // UTF-8 beside the other bytes stays what it is (a program that prints the name of a file it was given).
        line.utf8_chunks()
            .map(|part| [part.valid(), &read(part.invalid())].concat())
            .collect()
    }

    /// How unlike text this is: 0 for words of a western language with the usual punctuation.
    fn oddness(text: &str) -> usize {
        let chars: Vec<char> = text.chars().collect();
        let at = |i: Option<usize>| i.and_then(|i| chars.get(i)).copied().unwrap_or(' ');
        (0..chars.len())
            .filter(|i| !chars[*i].is_ascii())
            .map(|i| odd(at(i.checked_sub(1)), chars[i], at(Some(i + 1))))
            .sum()
    }

    /// How odd `c` is between its neighbours.
    fn odd(before: char, c: char, after: char) -> usize {
        let word = |c: char| c.is_alphabetic();
        match c {
            // No program prints these.
            '\u{80}'..='\u{9f}' | '\u{fffd}' => 5,
            // Letters that the languages of these code pages hardly use, and that the common letters turn into.
            'þ' | 'ð' | 'Þ' | 'Ð' | 'ı' | 'ƒ' => 2,
            _ if word(c) && c == before && c == after => 3,
            _ if c.is_uppercase() && before.is_lowercase() => 3,
            _ if c.is_lowercase() && !before.is_lowercase() && after.is_uppercase() => 3,
            _ if word(c) => 0,
            '‚' | '„' | 'ˆ' | '‡' | '†' | '‰' | '‹' | '¤' | '¦' | '¢' | '¨' | '¸' | '¬' => 3,
            // A space that does not break stands between two things.
            '\u{a0}' => {
                if before.is_whitespace() || after.is_whitespace() {
                    3
                } else {
                    usize::from(word(before) && word(after))
                }
            }
            '’' => 0,
            _ if word(before) && word(after) => 3,
            '“' | '‘' | '«' | '¡' | '¿' => usize::from(word(before)),
            '”' | '»' | '…' | '™' | '®' | 'ª' | 'º' | '°' => {
                usize::from(word(after) || before.is_whitespace())
            }
            _ => usize::from(word(before) || word(after)),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const CP850: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{ad}±‗¾¶§÷¸°¨·¹³²■\u{a0}";
        const CP1252: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ\u{a0}¡¢£¤¥¦§¨©ª«¬\u{ad}®¯°±²³´µ¶·¸¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖ×ØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõö÷øùúûüýþÿ";

        /// A Windows of western Europe.
        struct West;

        fn from_table(bytes: &[u8], table: &str) -> String {
            let read = |b: &u8| match b.checked_sub(0x80) {
                Some(high) => table.chars().nth(usize::from(high)).unwrap(),
                None => char::from(*b),
            };
            bytes.iter().map(read).collect()
        }

        fn to_table(text: &str, table: &str) -> Vec<u8> {
            let write = |c: char| match table.chars().position(|t| t == c) {
                Some(high) => 0x80 + u8::try_from(high).unwrap(),
                None => u8::try_from(c).unwrap(),
            };
            text.chars().map(write).collect()
        }

        impl Pages for West {
            fn ansi(&self, bytes: &[u8]) -> String {
                from_table(bytes, CP1252)
            }
            fn oem(&self, bytes: &[u8]) -> String {
                from_table(bytes, CP850)
            }
            fn single_byte(&self) -> bool {
                true
            }
        }

        /// A Windows of Japan: one code page for both, two bytes a character.
        struct East;

        impl Pages for East {
            fn ansi(&self, bytes: &[u8]) -> String {
                format!("<{}>", bytes.len())
            }
            fn oem(&self, bytes: &[u8]) -> String {
                self.ansi(bytes)
            }
            fn single_byte(&self) -> bool {
                false
            }
        }

        const LINES: [&str; 26] = [
            "olá ção",
            "ação",
            "AÇÃO",
            "Não é possível localizar o ficheiro especificado.",
            "O sistema não conseguiu localizar o caminho especificado.",
            "Acesso negado: C:\\Users\\João\\Área de Trabalho\\relatório.txt",
            "água, órgão, às três, à noite, há muito",
            "é",
            "PORTUGUÊS: ÁÉÍÓÚ ÂÊÔ ÀÇÃÕ",
            "Opções: ações, põe, lições",
            "n.º 5, 2.ª edição",
            "20 °C",
            "É",
            "Ça va? Où êtes-vous? Le fichier spécifié est introuvable.",
            "à côté",
            "Größe überprüfen: Fußgänger, Öl, Äpfel",
            "Zugriff verweigert für Müller",
            "¿Dónde está el archivo? ¡Mañana!",
            "El sistema no puede encontrar el archivo especificado: año, niño",
            "Skråningen på øen, æble",
            "Gå till Åre, smörgås",
            "Città è già più",
            "«ação»",
            "x² ± 3",
            "  Diretório de C:\\Programação\r",
            "coração",
        ];

        #[test]
        fn a_line_is_read_in_the_page_it_was_printed_in() {
            for line in LINES {
                assert_eq!(decode(&to_table(line, CP1252), &West), line, "ANSI");
            }
            // `É` alone and `x²` are text in both pages (`xý`).
            let clear = |line: &&&str| !["É", "x² ± 3"].contains(*line);
            for line in LINES.iter().filter(clear) {
                assert_eq!(decode(&to_table(line, CP850), &West), *line, "OEM");
            }
        }

        #[test]
        fn what_only_one_page_has_is_read() {
            assert_eq!(decode(b"10 \x80", &West), "10 €");
            assert_eq!(decode(b"\x93a\xe7\xe3o\x94 \x96 it\x92s\x85", &West), "“ação” – it’s…");
            let tree = "├───Ficheiros\r\n│   └───Música\r\n";
            assert_eq!(decode(&to_table(tree, CP850), &West), tree);
        }

        /// `É` is a word in one page and undefined in the other, a lone `à` is an ellipsis in the other one.
        #[test]
        fn a_line_that_could_be_both_follows_the_others() {
            let text = "ação\nÓ\n";
            for page in [CP850, CP1252] {
                assert_eq!(decode(&to_table(text, page), &West), text);
            }
        }

        #[test]
        fn each_line_has_its_own_page_and_utf8_stays() {
            let mut bytes = to_table("ação\n", CP850);
            bytes.extend(to_table("ação\n", CP1252));
            bytes.extend("ação €\n".bytes());
            bytes.extend("ficheiro ação: ".bytes());
            bytes.extend(to_table("não existe", CP1252));
            assert_eq!(decode(&bytes, &West), "ação\nação\nação €\nficheiro ação: não existe");
        }

        #[test]
        fn a_page_of_two_bytes_reads_the_line_as_a_whole() {
            assert_eq!(decode(b"ab\n\x83\x65\x83\x58 \xc3\xa7\n", &East), "ab\n<8>");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_cut_by_the_read_waits_for_its_rest() {
        let text = "ação €😀";
        let bytes = text.as_bytes();
        for end in 0..=bytes.len() {
            let so_far = decode_so_far(&bytes[..end]);
            assert!(text.starts_with(&so_far), "{end}: {so_far:?}");
            assert!(
                end - so_far.len() < 4,
                "{end}: only the last character waits: {so_far:?}"
            );
        }
        assert_eq!(decode_so_far(bytes), text);
        for whole in ["é", "€", "a"] {
            assert_eq!(decode_so_far(whole.as_bytes()), whole, "nothing is missing");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn what_is_no_text_is_shown_as_such() {
        assert_eq!(decode(b"a\xe7\xe3o"), "a\u{fffd}\u{fffd}o");
        assert_eq!(decode_so_far(b"\x80\x80"), "\u{fffd}\u{fffd}");
    }

    /// The code pages of a western Windows: OEM 850 (or 437), ANSI 1252.
    #[cfg(windows)]
    #[test]
    fn the_code_pages_of_the_system_are_read() {
        assert_eq!(decode(b"\x82 bom\r\n"), "é bom\r\n", "OEM");
        assert_eq!(decode(b"a\xe7\xe3o \x80\r\n"), "ação €\r\n", "ANSI");
    }
}
