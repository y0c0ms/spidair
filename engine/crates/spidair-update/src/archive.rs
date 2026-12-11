//! Unpacking a release archive into a version directory.
//!
//! Only the engine binary is taken out of the archive, never a whole tree: the archive is verified, but a name-based
//! extraction keeps a malformed archive (`..`, an absolute path, a symlink) from writing anywhere else.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use crate::error::{Result, UpdateError};
use crate::layout::binary_name;

/// The archive formats the release workflow produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `spidair-<version>-<target>.tar.gz` (Linux).
    TarGz,
    /// `spidair-<version>-<target>.zip` (Windows).
    Zip,
}

impl Kind {
    /// The format an asset name says.
    pub(crate) fn of_name(name: &str) -> Result<Self> {
        // Lowercased first: an asset name from the server is not case-checked here.
        let lower = name.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        if bytes.ends_with(b".tar.gz") {
            Ok(Self::TarGz)
        } else if bytes.ends_with(b".zip") {
            Ok(Self::Zip)
        } else {
            Err(UpdateError::Refused(format!(
                "{name} is neither a .tar.gz nor a .zip archive"
            )))
        }
    }
}

/// Writes the engine binary of `bytes` into `dest` (a directory that exists), returning its path.
pub(crate) fn unpack(bytes: &[u8], kind: Kind, dest: &Path) -> Result<PathBuf> {
    let name = binary_name();
    let path = dest.join(name);
    match kind {
        Kind::TarGz => unpack_tar(bytes, &path)?,
        Kind::Zip => unpack_zip(bytes, &path)?,
    }
    #[cfg(unix)]
    set_mode(&path)?;
    Ok(path)
}

fn unpack_tar(bytes: &[u8], dest_file: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    let mut found = false;
    for entry in archive
        .entries()
        .map_err(|e| UpdateError::Verify(format!("archive: {e}")))?
    {
        let mut entry = entry.map_err(|e| UpdateError::Verify(format!("archive entry: {e}")))?;
        if !entry.header().entry_type().is_file()
            || !is_engine(
                &entry
                    .path()
                    .map_err(|e| UpdateError::Verify(format!("archive entry: {e}")))?,
            )
        {
            continue;
        }
        if found {
            return Err(UpdateError::Verify(
                "archive holds more than one spidair binary".to_owned(),
            ));
        }
        write_entry(&mut entry, dest_file)?;
        found = true;
    }
    if !found {
        return Err(UpdateError::Verify(format!(
            "archive has no {name}",
            name = binary_name()
        )));
    }
    Ok(())
}

fn unpack_zip(bytes: &[u8], dest_file: &Path) -> Result<()> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| UpdateError::Verify(format!("archive: {e}")))?;
    let mut found = false;
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .map_err(|e| UpdateError::Verify(format!("archive entry: {e}")))?;
        let Ok(name) = file.name() else { continue };
        if !file.is_file() || !is_engine(Path::new(name.as_ref())) {
            continue;
        }
        if found {
            return Err(UpdateError::Verify(
                "archive holds more than one spidair binary".to_owned(),
            ));
        }
        write_entry(&mut file, dest_file)?;
        found = true;
    }
    if !found {
        return Err(UpdateError::Verify(format!(
            "archive has no {name}",
            name = binary_name()
        )));
    }
    Ok(())
}

/// Whether an archive entry's path names the engine binary (`spidair` or `spidair.exe`, in any directory: only its
/// file name is read, so a path in the archive never decides where the file goes).
fn is_engine(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == binary_name())
}

fn write_entry(reader: &mut impl Read, dest_file: &Path) -> Result<()> {
    let mut out = fs::File::create(dest_file)?;
    std::io::copy(reader, &mut out)?;
    out.flush()?;
    Ok(())
}

/// Gives the unpacked binary its executable bit (Windows takes executability from the `.exe` name, not from a mode).
#[cfg(unix)]
fn set_mode(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    fn tar_of(name: &str, body: &[u8]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, body).unwrap();
        let tar = builder.into_inner().unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn takes_the_engine_binary_from_a_tarball() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = tar_of(binary_name(), b"#!/bin/sh\necho engine\n");
        let path = unpack(&bytes, Kind::TarGz, dir.path()).unwrap();
        assert_eq!(path, dir.path().join(binary_name()));
        assert_eq!(fs::read(&path).unwrap(), b"#!/bin/sh\necho engine\n");
        #[cfg(unix)]
        assert!(fs::metadata(&path).unwrap().permissions().mode() & 0o111 != 0);
    }

    #[test]
    fn takes_the_engine_binary_from_a_tarball_with_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = tar_of(&format!("spidair-0.1.1/{}", binary_name()), b"binary");
        unpack(&bytes, Kind::TarGz, dir.path()).unwrap();
        assert!(dir.path().join(binary_name()).is_file());
    }

    #[test]
    fn a_tarball_without_the_engine_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = tar_of("README.md", b"not the engine");
        let error = unpack(&bytes, Kind::TarGz, dir.path()).err().unwrap().to_string();
        assert!(error.contains("no spidair"), "{error}");
    }

    #[test]
    fn links_and_other_special_entries_are_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_cksum();
        builder.append_data(&mut header, binary_name(), &b""[..]).unwrap();
        let tar = builder.into_inner().unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        let bytes = encoder.finish().unwrap();
        let error = unpack(&bytes, Kind::TarGz, dir.path()).err().unwrap().to_string();
        assert!(error.contains("no spidair"), "{error}");
    }

    #[test]
    fn the_archive_kind_follows_the_name() {
        assert_eq!(Kind::of_name("a.tar.gz").unwrap(), Kind::TarGz);
        assert_eq!(Kind::of_name("a.zip").unwrap(), Kind::Zip);
        assert!(Kind::of_name("a.deb").is_err());
    }

    #[test]
    fn takes_the_engine_binary_from_a_zip() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file(binary_name(), options).unwrap();
        writer.write_all(b"windows binary").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let path = unpack(&bytes, Kind::Zip, dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"windows binary");
    }

    #[test]
    fn a_zip_directory_named_like_the_engine_is_not_taken_as_it() {
        // A directory entry has the engine's name but is not a file: only the real file may be unpacked, or the
        // directory would be written and the file after it refused as "more than one spidair binary".
        let dir = tempfile::tempdir().unwrap();
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        writer.add_directory(format!("{}/", binary_name()), options).unwrap();
        writer.start_file(binary_name(), options).unwrap();
        writer.write_all(b"the engine").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let path = unpack(&bytes, Kind::Zip, dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"the engine");
    }
}
