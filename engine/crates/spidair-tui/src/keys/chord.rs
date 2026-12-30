//! Key ids in Pi's grammar (`ctrl+shift+p`, `alt+enter`, `pageUp`, `f5`) and the match of a terminal key event against
//! one. Modifiers come first, in the order Pi's schema lists them; the base key is last.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The modifiers a key id can name, in the order of Pi's key-id schema.
const MODIFIERS: &[(&str, KeyModifiers)] = &[
    ("ctrl", KeyModifiers::CONTROL),
    ("shift", KeyModifiers::SHIFT),
    ("alt", KeyModifiers::ALT),
    ("super", KeyModifiers::SUPER),
];

/// The named base keys of the grammar; `esc` and `return` are Pi's aliases.
const NAMED: &[(&str, KeyCode)] = &[
    ("escape", KeyCode::Esc),
    ("esc", KeyCode::Esc),
    ("enter", KeyCode::Enter),
    ("return", KeyCode::Enter),
    ("tab", KeyCode::Tab),
    ("space", KeyCode::Char(' ')),
    ("backspace", KeyCode::Backspace),
    ("delete", KeyCode::Delete),
    ("insert", KeyCode::Insert),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("pageUp", KeyCode::PageUp),
    ("pageDown", KeyCode::PageDown),
    ("up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("right", KeyCode::Right),
];

/// Punctuation keys a key id may name (Pi's `Key` list); letters and digits are always allowed.
const PUNCTUATION: &str = "`-=[]\\;',./";

/// One key and its modifiers, as a key id names them. Letters are lowercase with Shift set when the terminal reported
/// an uppercase letter, so `ctrl+P` and `shift+ctrl+p` are the same chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    code: KeyCode,
    mods: KeyModifiers,
}

impl Chord {
    /// The key id this chord is, in the grammar's spelling: the modifiers in schema order, then the base key. `None`
    /// for a key the grammar does not name.
    pub fn id(self) -> Option<String> {
        let mut parts: Vec<&str> = MODIFIERS
            .iter()
            .filter(|(_, modifier)| self.mods.contains(*modifier))
            .map(|(name, _)| *name)
            .collect();
        let base = match self.code {
            KeyCode::Char(c) => c.to_string(),
            KeyCode::F(n) => format!("f{n}"),
            code => NAMED.iter().find(|(_, named)| *named == code)?.0.to_owned(),
        };
        parts.push(&base);
        Some(parts.join("+"))
    }

    /// Parses a key id such as `ctrl+o` or `shift+ctrl+p`. `None` for an unknown modifier, a repeated modifier, an
    /// unknown base key or an empty id.
    pub fn parse(id: &str) -> Option<Self> {
        let mut parts: Vec<&str> = id.split('+').collect();
        let base = parts.pop()?;
        let mut mods = KeyModifiers::NONE;
        for part in parts {
            let (_, modifier) = MODIFIERS.iter().find(|(name, _)| *name == part)?;
            if mods.contains(*modifier) {
                return None;
            }
            mods |= *modifier;
        }
        Some(Self {
            code: base_key(base)?,
            mods,
        })
    }

    /// The chord a terminal key event is. Terminals report `BackTab` for Shift+Tab and an uppercase letter for a
    /// shifted letter; both become the lowercase key with Shift, as the grammar spells them.
    pub fn of(key: KeyEvent) -> Self {
        let mut mods =
            key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::SUPER);
        let code = match key.code {
            KeyCode::Char(c) if c.is_ascii_uppercase() => {
                mods |= KeyModifiers::SHIFT;
                KeyCode::Char(c.to_ascii_lowercase())
            }
            KeyCode::BackTab => {
                mods |= KeyModifiers::SHIFT;
                KeyCode::Tab
            }
            code => code,
        };
        Self { code, mods }
    }
}

/// The base key of a key id: a named key, `f1`..`f12`, a letter, a digit or one of [`PUNCTUATION`].
fn base_key(base: &str) -> Option<KeyCode> {
    if let Some((_, code)) = NAMED.iter().find(|(name, _)| *name == base) {
        return Some(*code);
    }
    if let Some(n) = base.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        return (1..=12).contains(&n).then_some(KeyCode::F(n));
    }
    let mut chars = base.chars();
    let c = chars.next().filter(|_| chars.next().is_none())?;
    (c.is_ascii_lowercase() || c.is_ascii_digit() || PUNCTUATION.contains(c)).then_some(KeyCode::Char(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(code: KeyCode, mods: KeyModifiers) -> Chord {
        Chord { code, mods }
    }

    #[test]
    fn a_function_key_has_its_id() {
        for id in ["f8", "ctrl+f12"] {
            assert_eq!(Chord::parse(id).and_then(Chord::id).as_deref(), Some(id));
        }
    }

    #[test]
    fn parses_modifiers_and_base_keys() {
        assert_eq!(
            Chord::parse("ctrl+o"),
            Some(chord(KeyCode::Char('o'), KeyModifiers::CONTROL))
        );
        assert_eq!(
            Chord::parse("shift+ctrl+p"),
            Some(chord(KeyCode::Char('p'), KeyModifiers::CONTROL | KeyModifiers::SHIFT))
        );
        assert_eq!(
            Chord::parse("alt+enter"),
            Some(chord(KeyCode::Enter, KeyModifiers::ALT))
        );
        assert_eq!(Chord::parse("escape"), Some(chord(KeyCode::Esc, KeyModifiers::NONE)));
        assert_eq!(Chord::parse("esc"), Some(chord(KeyCode::Esc, KeyModifiers::NONE)));
        assert_eq!(
            Chord::parse("ctrl+pageUp"),
            Some(chord(KeyCode::PageUp, KeyModifiers::CONTROL))
        );
        assert_eq!(Chord::parse("f5"), Some(chord(KeyCode::F(5), KeyModifiers::NONE)));
        assert_eq!(
            Chord::parse("ctrl+-"),
            Some(chord(KeyCode::Char('-'), KeyModifiers::CONTROL))
        );
        assert_eq!(
            Chord::parse("space"),
            Some(chord(KeyCode::Char(' '), KeyModifiers::NONE))
        );
    }

    #[test]
    fn rejects_what_the_grammar_does_not_name() {
        for bad in [
            "",
            "ctrl+",
            "+",
            "hyper+o",
            "ctrl+ctrl+o",
            "ctrl+O",
            "f13",
            "f0",
            "fx",
            "ctrl+oo",
            "meta+a",
            "ctrl+é",
        ] {
            assert_eq!(Chord::parse(bad), None, "{bad:?} must not parse");
        }
    }

    #[test]
    fn events_match_the_ids_they_are_typed_as() {
        let event = |code, mods| Chord::of(KeyEvent::new(code, mods));
        assert_eq!(
            event(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Chord::parse("ctrl+c").unwrap()
        );
        // A shifted letter arrives uppercase, with or without the Shift flag.
        let shifted = Chord::parse("shift+ctrl+p").unwrap();
        assert_eq!(
            event(KeyCode::Char('P'), KeyModifiers::CONTROL | KeyModifiers::SHIFT),
            shifted
        );
        assert_eq!(event(KeyCode::Char('P'), KeyModifiers::CONTROL), shifted);
        assert_eq!(
            event(KeyCode::BackTab, KeyModifiers::SHIFT),
            Chord::parse("shift+tab").unwrap()
        );
        assert_eq!(
            event(KeyCode::BackTab, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
            Chord::parse("ctrl+shift+tab").unwrap()
        );
        assert_eq!(
            event(KeyCode::BackTab, KeyModifiers::NONE),
            Chord::parse("shift+tab").unwrap(),
            "a terminal that leaves the Shift flag out"
        );
        assert_ne!(
            event(KeyCode::Char('c'), KeyModifiers::NONE),
            Chord::parse("ctrl+c").unwrap()
        );
    }
}
