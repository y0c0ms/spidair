//! Letters as the speech service gets them: plain ASCII. A curly apostrophe becomes a straight one ("don’t") and an
//! accented Latin letter its base letter ("café"); dropped, they left "don t" and a cafe without its last letter.

/// Each base letter with its accented forms, lower case.
const FORMS: [(&str, &str); 22] = [
    ("a", "àáâãäåāăą"),
    ("ae", "æ"),
    ("c", "çćĉċč"),
    ("d", "ďđð"),
    ("e", "èéêëēĕėęě"),
    ("g", "ĝğġģ"),
    ("i", "ìíîïĩīĭįı"),
    ("k", "ķ"),
    ("l", "ĺļľł"),
    ("n", "ñńņň"),
    ("o", "òóôõöøōŏő"),
    ("oe", "œ"),
    ("r", "ŕŗř"),
    ("s", "śŝşšș"),
    ("ss", "ß"),
    ("t", "ţťț"),
    ("th", "þ"),
    ("u", "ùúûüũūŭůűų"),
    ("w", "ŵ"),
    ("y", "ýÿŷ"),
    ("z", "źżž"),
    ("'", "’‘ʼ"),
];

/// `text` with the letters above in plain ASCII; everything else stays.
pub(crate) fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else if !('\u{300}'..='\u{36f}').contains(&c) {
            // (A combining accent is dropped: its letter came before it.)
            push_folded(&mut out, c);
        }
    }
    out
}

fn push_folded(out: &mut String, c: char) {
    let lower = c.to_lowercase().next().unwrap_or(c);
    match FORMS.iter().find(|(_, forms)| forms.contains(lower)) {
        Some((base, _)) if c.is_uppercase() => out.push_str(&base.to_ascii_uppercase()),
        Some((base, _)) => out.push_str(base),
        None => out.push(c),
    }
}

#[cfg(test)]
mod tests {
    use super::fold;

    #[test]
    fn accents_and_curly_apostrophes_become_plain_letters() {
        assert_eq!(
            fold("It’s José’s café, Ægir, STRAßE, Łódź"),
            "It's Jose's cafe, AEgir, STRAssE, Lodz"
        );
        assert_eq!(fold("cafe\u{301} 中 → “x”"), "cafe 中 → “x”");
    }
}
