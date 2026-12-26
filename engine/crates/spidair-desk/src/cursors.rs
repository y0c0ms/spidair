//! The hidden display's own mouse pointers. Nobody sees them there: the terminal shows the pointer. So each shape is one
//! pixel whose colour is its number, and the display tells which shape the browser chose by reading that pixel. (Chromium
//! gives its pointers no name.)

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::types::POINTERS;

/// The size the pictures are listed under.
const SIZE: u32 = 24;
/// The mark of a picture in a pointer file.
const IMAGE: u32 = 0xfffd_0002;

/// Writes the pointers to `dir` and returns the directory that programs search.
pub(crate) fn write(dir: &Path) -> io::Result<PathBuf> {
    let themes = dir.join("pointers");
    // Every theme name a program asks for is missing here, and it then takes the one called `default`.
    let files = themes.join("default").join("cursors");
    fs::create_dir_all(&files)?;
    for (number, name) in (1_u32..).zip(POINTERS) {
        fs::write(files.join(name), file(number))?;
    }
    Ok(themes)
}

/// The name of the shape whose picture starts with `pixel`.
pub(crate) fn name_of(pixel: u32) -> Option<&'static str> {
    let number = usize::try_from(pixel & 0x00ff_ffff).ok()?;
    POINTERS.get(number.checked_sub(1)?).copied()
}

/// A pointer file (the `Xcursor` format) with one picture of one pixel.
fn file(number: u32) -> Vec<u8> {
    const HEAD: u32 = 16;
    const VERSION: u32 = 0x1_0000;
    const PICTURE_AT: u32 = 28;
    const PICTURE_HEAD: u32 = 36;
    let mut out = b"Xcur".to_vec();
    let table = [HEAD, VERSION, 1, IMAGE, SIZE, PICTURE_AT];
    // Its head, kind, listed size, version, width, height, hot spot and delay; then the pixel, opaque.
    let picture = [PICTURE_HEAD, IMAGE, SIZE, 1, 1, 1, 0, 0, 0, 0xff00_0000 + number];
    for word in table.into_iter().chain(picture) {
        out.extend(word.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_shape_has_a_file_whose_pixel_gives_its_name_back() {
        let dir = tempfile::tempdir().unwrap();
        let themes = write(dir.path()).unwrap();
        for name in POINTERS {
            let file = fs::read(themes.join("default/cursors").join(name)).unwrap();
            assert_eq!(file.len(), 28 + 36 + 4);
            let pixel = u32::from_le_bytes(file[file.len() - 4..].try_into().unwrap());
            assert_eq!(name_of(pixel), Some(*name));
        }
        assert_eq!(name_of(0), None, "an invisible pointer");
        assert_eq!(name_of(0xffff_ffff), None);
    }
}
