//! The four approval modes and their names (`ask`, `cached`, `write`, `yolo`).

use std::fmt;
use std::str::FromStr;

/// How much runs without asking. `Ask` asks for everything but reads and read-only shell; `Cached` also runs what
/// was granted this session; `Write` also runs file edits, and what was granted this session; `Yolo` runs everything
/// (the guard still checks first). The default is the caller's choice (the spidair binary starts at `yolo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Ask before edits, mutating shell commands and other tools. Grants are not consulted.
    Ask,
    /// As `Ask`, but a key granted for this session runs without asking.
    Cached,
    /// Edits run; mutating shell commands and other tools ask unless granted this session.
    Write,
    /// Nothing asks.
    Yolo,
}

impl Mode {
    /// The name the user types (`/approve <name>`, `--approve <name>`, `"approval": {"mode": ...}`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Cached => "cached",
            Self::Write => "write",
            Self::Yolo => "yolo",
        }
    }

    /// All modes, least to most permissive.
    pub const ALL: [Self; 4] = [Self::Ask, Self::Cached, Self::Write, Self::Yolo];
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A name that is not one of the four modes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownMode(pub String);

impl fmt::Display for UnknownMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown approval mode `{}`: use ask, cached, write or yolo", self.0)
    }
}

impl std::error::Error for UnknownMode {}

impl FromStr for Mode {
    type Err = UnknownMode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|m| m.as_str() == s)
            .ok_or_else(|| UnknownMode(s.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for mode in Mode::ALL {
            assert_eq!(mode.to_string().parse::<Mode>(), Ok(mode));
        }
        assert_eq!("Yolo".parse::<Mode>(), Err(UnknownMode("Yolo".into())));
        assert!("always-ask".parse::<Mode>().is_err());
        assert!(
            UnknownMode("x".into())
                .to_string()
                .contains("use ask, cached, write or yolo")
        );
    }
}
