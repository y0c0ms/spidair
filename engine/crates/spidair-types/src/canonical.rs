//! The real path of a folder, without Windows' verbatim (`\\?\`) prefix when that prefix is only noise.
//!
//! `std::fs::canonicalize` returns `\\?\C:\dir` on Windows, and Node's `realpathSync` (which Pi uses, and whose keys
//! live in the shared stores) returns `C:\dir`. This keeps the two in step for the simple cases, as the `dunce` crate
//! does: the verbatim form stays when the path can only be spelled that way (a `/`, a reserved name, a character a DOS
//! path does not allow).

use std::io;
use std::path::{Path, PathBuf};

/// The canonical form of `path` (`std::fs::canonicalize`), with the verbatim prefix removed when it is safe to.
/// On Unix this is `std::fs::canonicalize` unchanged.
pub fn canonical_path(path: &Path) -> io::Result<PathBuf> {
    let real = std::fs::canonicalize(path)?;
    let Some(text) = real.to_str() else {
        return Ok(real);
    };
    Ok(match undo_verbatim(text) {
        Some(plain) => PathBuf::from(plain),
        None => real,
    })
}

/// The DOS spelling of a verbatim path, when it has one: `\\?\UNC\server\share` is `\\server\share`, and
/// `\\?\C:\dir` is `C:\dir`. `None` when the path is not verbatim, or when it must stay verbatim.
fn undo_verbatim(text: &str) -> Option<String> {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return (!rest.is_empty() && is_dos_tail(rest)).then(|| format!(r"\\{rest}"));
    }
    let rest = text.strip_prefix(r"\\?\")?;
    let bytes = rest.as_bytes();
    let drive = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    (drive && is_dos_tail(&rest[3..])).then(|| rest.to_string())
}

/// Whether the part after the prefix is a path a DOS-style name can spell: no `/`, no character DOS paths forbid,
/// and no component that Windows reads differently (a reserved device name, or a trailing dot or space).
fn is_dos_tail(tail: &str) -> bool {
    if tail.contains('/')
        || tail
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    tail.split('\\').filter(|part| !part.is_empty()).all(|part| {
        let stem = part.split('.').next().unwrap_or_default().to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit() && n != "0");
        !reserved && !part.ends_with('.') && !part.ends_with(' ')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_verbatim_path_loses_its_prefix() {
        assert_eq!(
            undo_verbatim(r"\\?\C:\Users\me\app").as_deref(),
            Some(r"C:\Users\me\app")
        );
        assert_eq!(undo_verbatim(r"\\?\d:\").as_deref(), Some(r"d:\"));
    }

    #[test]
    fn a_unc_verbatim_path_becomes_a_unc_path() {
        assert_eq!(
            undo_verbatim(r"\\?\UNC\server\share\dir").as_deref(),
            Some(r"\\server\share\dir")
        );
    }

    #[test]
    fn a_path_that_cannot_be_spelled_without_the_prefix_keeps_it() {
        assert_eq!(undo_verbatim(r"\\?\C:\a/b"), None, "a forward slash");
        assert_eq!(undo_verbatim(r"\\?\C:\a:b"), None, "a colon");
        assert_eq!(undo_verbatim(r"\\?\C:\a*b"), None, "a wildcard");
        assert_eq!(undo_verbatim(r"\\?\C:\NUL\x"), None, "a reserved device name");
        assert_eq!(
            undo_verbatim(r"\\?\C:\com1.txt"),
            None,
            "a reserved device name with an extension"
        );
        assert_eq!(undo_verbatim(r"\\?\C:\dir."), None, "a trailing dot");
        assert_eq!(undo_verbatim(r"\\?\UNC\server\sh:are"), None, "a colon in a UNC share");
        assert_eq!(undo_verbatim(r"\\?\UNC\"), None, "a UNC prefix with no server");
    }

    #[test]
    fn a_verbatim_path_that_is_not_a_drive_or_unc_keeps_the_prefix() {
        assert_eq!(undo_verbatim(r"\\?\server\share"), None, "no drive letter");
        assert_eq!(undo_verbatim(r"\\?\ab\c"), None, "no colon after the letter");
        assert_eq!(undo_verbatim(r"\\?\C:a"), None, "no backslash after the colon");
        assert_eq!(undo_verbatim(r"\\?\C:"), None, "a drive with no path");
    }

    #[test]
    fn only_com_and_lpt_names_one_to_nine_are_reserved() {
        assert_eq!(
            undo_verbatim(r"\\?\C:\com").as_deref(),
            Some(r"C:\com"),
            "COM with no number"
        );
        assert_eq!(
            undo_verbatim(r"\\?\C:\com0").as_deref(),
            Some(r"C:\com0"),
            "COM0 is no device"
        );
        assert_eq!(
            undo_verbatim(r"\\?\C:\LPT10").as_deref(),
            Some(r"C:\LPT10"),
            "LPT10 is no device"
        );
        assert_eq!(undo_verbatim(r"\\?\C:\lpt9"), None, "LPT9 is a device");
    }

    #[test]
    fn a_path_without_the_verbatim_prefix_is_left_alone() {
        assert_eq!(undo_verbatim(r"C:\Users\me"), None);
        assert_eq!(undo_verbatim("/home/me"), None);
        assert_eq!(undo_verbatim(r"\\server\share"), None);
    }

    #[test]
    fn the_real_path_of_an_existing_folder_has_no_verbatim_prefix() {
        let real = canonical_path(Path::new(".")).unwrap();
        assert!(!real.to_string_lossy().starts_with(r"\\?\"), "{}", real.display());
        assert!(canonical_path(Path::new("no/such/folder/for/canonical")).is_err());
    }
}
