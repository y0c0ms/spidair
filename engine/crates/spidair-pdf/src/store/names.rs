//! Which annotations are this program's, and the name each of them goes by.

use std::collections::HashSet;

use lopdf::{Dictionary, Object, decode_text_string};

use crate::annot::NAME_PREFIX;

/// The `/NM` of one of this program's annotations, `None` for another program's.
pub(super) fn name_of(dict: &Dictionary) -> Option<String> {
    let name = decode_text_string(dict.get(b"NM").ok()?).ok()?;
    name.starts_with(NAME_PREFIX).then_some(name)
}

/// Whether the bytes of a `/NM` string name one of this program's annotations, in any text encoding a PDF has: another
/// reader may write the name back as UTF-16.
pub(super) fn is_ours(name: &[u8]) -> bool {
    let text = Object::string_literal(name.to_vec());
    decode_text_string(&text).is_ok_and(|name| name.starts_with(NAME_PREFIX))
}

/// Gives each annotation a name of its own. A tool that copies a page copies the names with it, and a mark is found by its
/// name alone: the second of a name gets a number. The annotations are asked in page order, so each gets the same name
/// every time the file is read.
#[derive(Default)]
pub(super) struct Names(HashSet<String>);

impl Names {
    pub(super) fn unique(&mut self, name: &str) -> String {
        let mut unique = name.to_owned();
        let mut number = 1;
        while !self.0.insert(unique.clone()) {
            number += 1;
            unique = format!("{name}-{number}");
        }
        unique
    }
}
