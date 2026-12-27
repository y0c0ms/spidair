//! `SyncTeX` for the PDF tab: the `.synctex.gz` a LaTeX run writes next to the PDF names the `.tex` source, and a passage of the
//! PDF's text is found in that source to give its lines (`main.tex:212–218`).
//!
//! The match is by text, not by the position `SyncTeX` records: a passage is found where its first and last words are on a
//! source line. LaTeX macros, hyphenation and ligatures can keep a passage from matching; then no source reference is given.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;

use crate::highlight::normalize;

/// The most of a `.tex` source the match reads, in bytes.
const MAX_SOURCE_BYTES: u64 = 8 * 1024 * 1024;
/// The most of an unpacked `SyncTeX` file that is read: the input that names the source is at its start, and a small
/// file can unpack to any size.
const MAX_SYNCTEX_BYTES: u64 = 8 * 1024 * 1024;
/// How many characters at the start and at the end of a quote are searched for in the source.
const EDGE_CHARS: usize = 40;

/// The `.synctex.gz` of `pdf` (`thesis.pdf` → `thesis.synctex.gz`), when it is there.
#[must_use]
pub fn sidecar_path(pdf: &Path) -> Option<PathBuf> {
    let path = pdf.with_extension("synctex.gz");
    path.is_file().then_some(path)
}

/// The start of the text of a gzipped `SyncTeX` file. Bytes that are not UTF-8 (a path in an old encoding) are replaced.
pub fn read_text(gz: &Path) -> Result<String, String> {
    let file = fs::File::open(gz).map_err(|e| format!("cannot open {}: {e}", gz.display()))?;
    let mut bytes = Vec::new();
    GzDecoder::new(file)
        .take(MAX_SYNCTEX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", gz.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The `.tex` source the `SyncTeX` text names first, resolved against the folder of the PDF. A `SyncTeX` `Input:` line is
/// `Input:<id>:<path>`; only inputs that end in `.tex` count.
#[must_use]
pub fn tex_source(synctex: &str, pdf_dir: &Path) -> Option<PathBuf> {
    let path = synctex
        .lines()
        .filter_map(|line| line.strip_prefix("Input:"))
        .filter_map(|rest| rest.split_once(':').map(|(_, path)| path.trim()))
        .find(|path| {
            Path::new(path)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("tex"))
        })?;
    let path = Path::new(path);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        pdf_dir.join(path)
    })
}

/// The source lines (1-based, first and last) where the quote's first and last words stand, in `source`. The source is
/// searched as one normalized text, so a passage wrapped over source lines is found too.
#[must_use]
pub fn source_lines(source: &str, quote: &str) -> Option<(u32, u32)> {
    let chars: Vec<char> = quote.chars().collect();
    let head = normalize(&chars[..chars.len().min(EDGE_CHARS)].iter().collect::<String>());
    let tail = normalize(
        &chars[chars.len().saturating_sub(EDGE_CHARS)..]
            .iter()
            .collect::<String>(),
    );
    if head.is_empty() {
        return None;
    }
    let mut joined = String::new();
    let mut starts = Vec::new();
    for line in source.lines() {
        starts.push(joined.len());
        joined.push_str(&normalize(line));
        joined.push(' ');
    }
    let line_of = |pos: usize| starts.partition_point(|&s| s <= pos).saturating_sub(1);
    let at = joined.find(&head)?;
    let first = line_of(at);
    let last = joined[at..]
        .find(&tail)
        .map_or(first, |off| line_of(at + off + tail.len().saturating_sub(1)))
        .max(first);
    Some((u32::try_from(first + 1).ok()?, u32::try_from(last + 1).ok()?))
}

/// The source reference of a quote, `main.tex:212–218` (one line: `main.tex:212`), when the PDF has a `SyncTeX` file, the
/// file names a readable `.tex` source, and the quote is found in it.
#[must_use]
pub fn reference_for(pdf: &Path, quote: &str) -> Option<String> {
    let gz = sidecar_path(pdf)?;
    let synctex = read_text(&gz).ok()?;
    let tex = tex_source(&synctex, pdf.parent()?)?;
    let meta = fs::metadata(&tex).ok()?;
    if meta.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let source = fs::read_to_string(&tex).ok()?;
    let (first, last) = source_lines(&source, quote)?;
    let name = tex.file_name()?.to_string_lossy().into_owned();
    Some(if first == last {
        format!("{name}:{first}")
    } else {
        format!("{name}:{first}–{last}")
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    const SYNCTEX: &str =
        "SyncTeX Version:1\nInput:1:/home/me/thesis/main.tex\nInput:2:/usr/share/texmf/x.sty\nMagnification:1000\n";
    const TEX: &str =
        "\\section{Results}\nEnergy per request falls\nwith batching on every node.\n\nThe 16 GB node is cheapest.\n";

    #[test]
    fn the_source_is_the_first_tex_input_and_is_resolved_against_the_pdf_folder() {
        assert_eq!(
            tex_source(SYNCTEX, Path::new("/elsewhere")),
            Some(PathBuf::from("/home/me/thesis/main.tex"))
        );
        let relative = "Input:1:chapters/a.tex\n";
        assert_eq!(
            tex_source(relative, Path::new("/d")),
            Some(PathBuf::from("/d/chapters/a.tex"))
        );
        assert_eq!(tex_source("Input:1:/x/fig.pdf\n", Path::new("/d")), None);
        let two = "Input:1:/x/main.tex\nInput:2:/x/chapter.tex\n";
        assert_eq!(tex_source(two, Path::new("/d")), Some(PathBuf::from("/x/main.tex")));
    }

    #[test]
    fn a_passage_is_found_on_the_source_lines_it_is_written_on() {
        assert_eq!(
            source_lines(TEX, "Energy per request falls with batching on every node."),
            Some((2, 3))
        );
        assert_eq!(source_lines(TEX, "The 16 GB node is cheapest."), Some((5, 5)));
        assert_eq!(source_lines(TEX, "text that is not in the source"), None);
    }

    #[test]
    fn the_synctex_file_is_read_through_its_gzip() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let gz = dir.path().join("thesis.synctex.gz");
        let file = fs::File::create(&gz).expect("created");
        let mut enc = GzEncoder::new(file, Compression::default());
        enc.write_all(SYNCTEX.as_bytes()).expect("written");
        enc.finish().expect("finished");
        assert_eq!(read_text(&gz).expect("read"), SYNCTEX);
    }

    #[test]
    fn a_synctex_file_is_read_only_so_far_and_in_any_encoding() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let gz = dir.path().join("big.synctex.gz");
        let file = fs::File::create(&gz).expect("created");
        let mut enc = GzEncoder::new(file, Compression::default());
        let filler = vec![b'\n'; 1024 * 1024];
        // A Latin-1 path, then 2 MB before the source is named, then more than is read.
        enc.write_all(b"Input:1:/x/caf\xe9.sty\n").expect("written");
        for _ in 0..2 {
            enc.write_all(&filler).expect("written");
        }
        enc.write_all(b"Input:2:/x/main.tex\n").expect("written");
        for _ in 0..10 {
            enc.write_all(&filler).expect("written");
        }
        enc.finish().expect("finished");
        let text = read_text(&gz).expect("read");
        assert!(text.len() < 9 * 1024 * 1024, "{} bytes", text.len());
        assert_eq!(tex_source(&text, Path::new("/d")), Some(PathBuf::from("/x/main.tex")));
    }

    #[test]
    fn a_pdf_without_a_synctex_file_has_no_source_reference() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = dir.path().join("thesis.pdf");
        // The source is there and holds the quote: only the SyncTeX file is missing.
        fs::write(
            dir.path().join("thesis.tex"),
            "\\section{Results}\nEnergy per request falls\n",
        )
        .expect("written");
        assert_eq!(reference_for(&pdf, "Energy per request"), None);
        let file = fs::File::create(dir.path().join("thesis.synctex.gz")).expect("created");
        let mut enc = GzEncoder::new(file, Compression::default());
        enc.write_all(b"SyncTeX Version:1\nInput:1:thesis.tex\n")
            .expect("written");
        enc.finish().expect("finished");
        assert_eq!(
            reference_for(&pdf, "Energy per request"),
            Some("thesis.tex:2".to_owned())
        );
    }
}
