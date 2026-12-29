//! Unpacking a release archive into a version directory.
//!
//! Only the files the install needs are taken out of the archive, never a whole tree: the engine binary, and the PDF
//! helper (`spidair-pdf`) and the voice helper (`spidair-voice-io`) when the archive holds them (each runs from the engine's
//! directory).
//! The archive is verified, but a name-based extraction keeps a malformed archive (`..`, an absolute path, a symlink)
//! from writing anywhere else.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use crate::error::{Result, UpdateError};
use crate::layout::{binary_name, helper_binary_name, voice_helper_binary_name};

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

/// The files of a release archive that the updater takes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Engine,
    Helper,
    VoiceHelper,
}

impl Part {
    /// The file name the part has in the archive and in the version directory.
    fn file_name(self) -> &'static str {
        match self {
            Self::Engine => binary_name(),
            Self::Helper => helper_binary_name(),
            Self::VoiceHelper => voice_helper_binary_name(),
        }
    }

    /// The part an archive entry's path names, if any (only its file name is read, so a path in the archive never
    /// decides where the file goes).
    fn of_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?;
        [Self::Engine, Self::Helper, Self::VoiceHelper]
            .into_iter()
            .find(|part| name == part.file_name())
    }
}

/// Where each taken part was written.
#[derive(Debug, Default)]
struct Taken {
    engine: Option<PathBuf>,
    helper: Option<PathBuf>,
    voice_helper: Option<PathBuf>,
}

impl Taken {
    fn slot(&mut self, part: Part) -> &mut Option<PathBuf> {
        match part {
            Part::Engine => &mut self.engine,
            Part::Helper => &mut self.helper,
            Part::VoiceHelper => &mut self.voice_helper,
        }
    }
}

/// Writes the engine binary of `bytes` into `dest` (a directory that exists), and the helpers (PDF and voice) when the
/// archive holds them. Returns the engine's path.
pub(crate) fn unpack(bytes: &[u8], kind: Kind, dest: &Path) -> Result<PathBuf> {
    let mut taken = Taken::default();
    match kind {
        Kind::TarGz => unpack_tar(bytes, dest, &mut taken)?,
        Kind::Zip => unpack_zip(bytes, dest, &mut taken)?,
    }
    let engine = taken
        .engine
        .ok_or_else(|| UpdateError::Verify(format!("archive has no {}", Part::Engine.file_name())))?;
    #[cfg(unix)]
    {
        set_mode(&engine)?;
        if let Some(helper) = &taken.helper {
            set_mode(helper)?;
        }
        if let Some(helper) = &taken.voice_helper {
            set_mode(helper)?;
        }
    }
    Ok(engine)
}

fn unpack_tar(bytes: &[u8], dest: &Path, taken: &mut Taken) -> Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in archive
        .entries()
        .map_err(|e| UpdateError::Verify(format!("archive: {e}")))?
    {
        let mut entry = entry.map_err(|e| UpdateError::Verify(format!("archive entry: {e}")))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let part = Part::of_path(
            &entry
                .path()
                .map_err(|e| UpdateError::Verify(format!("archive entry: {e}")))?,
        );
        let Some(part) = part else { continue };
        take(part, &mut entry, dest, taken)?;
    }
    Ok(())
}

fn unpack_zip(bytes: &[u8], dest: &Path, taken: &mut Taken) -> Result<()> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| UpdateError::Verify(format!("archive: {e}")))?;
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .map_err(|e| UpdateError::Verify(format!("archive entry: {e}")))?;
        let Ok(name) = file.name() else { continue };
        let part = Part::of_path(Path::new(name.as_ref()));
        let Some(part) = part else { continue };
        // A directory entry with the same name is not the file: only the file is taken.
        if !file.is_file() {
            continue;
        }
        take(part, &mut file, dest, taken)?;
    }
    Ok(())
}

/// Writes the entry `reader` as `part` into `dest`. A second entry of the same part is refused.
fn take(part: Part, reader: &mut impl Read, dest: &Path, taken: &mut Taken) -> Result<()> {
    let slot = taken.slot(part);
    if slot.is_some() {
        return Err(UpdateError::Verify(format!(
            "archive holds more than one {}",
            part.file_name()
        )));
    }
    let path = dest.join(part.file_name());
    write_entry(reader, &path)?;
    *slot = Some(path);
    Ok(())
}

fn write_entry(reader: &mut impl Read, dest_file: &Path) -> Result<()> {
    let mut out = fs::File::create(dest_file)?;
    std::io::copy(reader, &mut out)?;
    out.flush()?;
    Ok(())
}

/// Gives an unpacked binary its executable bit (Windows takes executability from the `.exe` name, not from a mode).
#[cfg(unix)]
pub(crate) fn set_mode(path: &Path) -> Result<()> {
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

    /// A `.tar.gz` holding the given files at its root.
    fn tar_gz_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, body) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, name, *body).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    fn tar_of(name: &str, body: &[u8]) -> Vec<u8> {
        tar_gz_of(&[(name, body)])
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in files {
            writer.start_file(*name, options).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap().into_inner()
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
        assert!(
            !dir.path().join(helper_binary_name()).exists(),
            "no helper in the archive, none written"
        );
    }

    /// The voice helper of a release archive is taken out beside the engine, with the PDF helper or without it (the
    /// engine starts it from its own directory when voice turns on).
    #[test]
    fn takes_the_engine_and_the_voice_helper_from_a_tarball() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = tar_gz_of(&[
            (binary_name(), b"engine"),
            (helper_binary_name(), b"pdf helper"),
            (voice_helper_binary_name(), b"voice helper"),
        ]);
        unpack(&bytes, Kind::TarGz, dir.path()).unwrap();
        assert_eq!(
            fs::read(dir.path().join(voice_helper_binary_name())).unwrap(),
            b"voice helper"
        );
        assert_eq!(fs::read(dir.path().join(helper_binary_name())).unwrap(), b"pdf helper");
    }

    #[test]
    fn a_tarball_with_two_voice_helpers_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = tar_gz_of(&[
            (binary_name(), b"engine"),
            (voice_helper_binary_name(), b"one"),
            (voice_helper_binary_name(), b"two"),
        ]);
        let error = unpack(&bytes, Kind::TarGz, dir.path()).expect_err("two voice helpers are refused");
        assert!(error.to_string().contains("more than one spidair-voice-io"), "{error}");
    }

    #[test]
    fn takes_the_engine_and_the_helper_from_a_tarball() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = tar_gz_of(&[(binary_name(), b"engine"), (helper_binary_name(), b"helper")]);
        let path = unpack(&bytes, Kind::TarGz, dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"engine");
        assert_eq!(fs::read(dir.path().join(helper_binary_name())).unwrap(), b"helper");
        #[cfg(unix)]
        assert!(
            fs::metadata(dir.path().join(helper_binary_name()))
                .unwrap()
                .permissions()
                .mode()
                & 0o111
                != 0
        );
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
    fn a_tarball_with_two_helpers_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = tar_gz_of(&[
            (binary_name(), b"engine"),
            (helper_binary_name(), b"one"),
            (helper_binary_name(), b"two"),
        ]);
        let error = unpack(&bytes, Kind::TarGz, dir.path()).err().unwrap().to_string();
        assert!(error.contains("more than one spidair-pdf"), "{error}");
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
        let bytes = zip_of(&[(binary_name(), b"windows binary")]);
        let path = unpack(&bytes, Kind::Zip, dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"windows binary");
    }

    #[test]
    fn takes_the_engine_and_the_helper_from_a_zip() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = zip_of(&[
            (binary_name(), b"windows engine"),
            (helper_binary_name(), b"windows helper"),
        ]);
        let path = unpack(&bytes, Kind::Zip, dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"windows engine");
        assert_eq!(
            fs::read(dir.path().join(helper_binary_name())).unwrap(),
            b"windows helper"
        );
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
