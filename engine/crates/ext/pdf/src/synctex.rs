//! `SyncTeX` for the PDF tab: the `.synctex.gz` a LaTeX run writes next to the PDF names the `.tex` source, and a passage of the
//! PDF's text is found in that source to give its lines (`main.tex:212–218`).
//!
//! A quote's reference is matched by text, not by the position `SyncTeX` records: a passage is found where its first and
//! last words are on a source line. LaTeX macros, hyphenation and ligatures can keep a passage from matching; then no source reference is given.

use spidair_tui::tex_build::source_dir_of;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};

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
    let tex = tex_source(&synctex, &source_dir_of(pdf)?)?;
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

/// The most of a `SyncTeX` file read for its positions: a thesis unpacks to tens of megabytes.
const MAX_POSITION_BYTES: u64 = 64 * 1024 * 1024;
/// How far in points a click may be from a line of text and still mean it.
const NEAR: f32 = 20.0;
/// How many source lines on a line without a position of its own may be.
const LINES_ON: u32 = 20;

/// One position `SyncTeX` recorded: in points from the page's top left, and the source line it was set from.
#[derive(Debug, Clone, Copy)]
struct Position {
    /// The page, from 0.
    page: usize,
    input: u32,
    line: u32,
    x: f32,
    y: f32,
    /// A point among characters; glue and boxes also carry the line that ended a paragraph.
    text: bool,
}

/// Calls `take` with every position in `gz`, and returns the `.tex` inputs under `pdf_dir` by their number.
fn positions(gz: &Path, pdf_dir: &Path, mut take: impl FnMut(Position)) -> Option<BTreeMap<u32, PathBuf>> {
    let file = fs::File::open(gz).ok()?;
    let lines = BufReader::new(GzDecoder::new(file).take(MAX_POSITION_BYTES)).split(b'\n');
    let mut inputs = BTreeMap::new();
    let (mut unit, mut magnification, mut x_offset, mut y_offset) = (1.0_f64, 1000.0_f64, 0.0_f64, 0.0_f64);
    let (mut page, mut last_y) = (None, 0_i64);
    for line in lines {
        let line = String::from_utf8_lossy(&line.ok()?).into_owned();
        if let Some((number, path)) = line.strip_prefix("Input:").and_then(|rest| rest.split_once(':')) {
            // A file outside the document's folder is a package's, and none is reached through `..`.
            let path: PathBuf = pdf_dir.join(path.trim()).components().collect();
            let tex = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex"));
            let inside = path.starts_with(pdf_dir) && !path.components().any(|c| c == Component::ParentDir);
            if let (true, true, Ok(number)) = (tex, inside, number.parse()) {
                inputs.insert(number, path);
            }
            continue;
        }
        let header = |name: &str| line.strip_prefix(name).and_then(|v| v.parse::<f64>().ok());
        if let Some(value) = header("Unit:") {
            unit = value;
        } else if let Some(value) = header("Magnification:") {
            magnification = value;
        } else if let Some(value) = header("X Offset:") {
            x_offset = value;
        } else if let Some(value) = header("Y Offset:") {
            y_offset = value;
        }
        let Some(kind) = line.chars().next() else {
            continue;
        };
        let rest = &line[kind.len_utf8()..];
        if kind == '{' {
            page = rest.parse::<usize>().ok().and_then(|p| p.checked_sub(1));
            continue;
        }
        let mut fields = rest.split(':');
        let (Some(source), Some(at)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Some((input, source_line)), Some((x, y))) = (source.split_once(','), at.split_once(',')) else {
            continue;
        };
        // `=` repeats the height of the record before.
        let y = if y == "=" { Some(last_y) } else { y.parse().ok() };
        let Some(y) = y else {
            continue;
        };
        last_y = y;
        if !matches!(kind, 'x' | 'g' | '$' | 'h' | 'v') {
            continue;
        }
        let source_line = source_line.split(',').next().unwrap_or_default();
        let (Some(page), Ok(input), Ok(source_line), Ok(x)) =
            (page, input.parse(), source_line.parse(), x.parse::<i64>())
        else {
            continue;
        };
        // Scaled points to PDF points.
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            reason = "a place on a page"
        )]
        let points = |v: i64, offset: f64| ((v as f64 * unit + offset) * magnification / 1000.0 / 65_781.76) as f32;
        take(Position {
            page,
            input,
            line: source_line,
            x: points(x, x_offset),
            y: points(y, y_offset),
            text: kind == 'x',
        });
    }
    Some(inputs)
}

/// The source file and line (from 1) of the text at `at` (points from the top left) of page `page` (from 0).
#[must_use]
pub fn source_at(gz: &Path, pdf_dir: &Path, page: usize, at: [f32; 2]) -> Option<(PathBuf, u32)> {
    let mut there = Vec::new();
    let inputs = positions(gz, pdf_dir, |p| {
        if p.page == page {
            there.push(p);
        }
    })?;
    there.retain(|p| inputs.contains_key(&p.input));
    // A line of text reaches about 10 points above its baseline and 3 below.
    let off = |p: &Position| (p.y - 10.0 - at[1]).max(at[1] - p.y - 3.0).max(0.0);
    let middle = |p: &Position| (p.y - 3.0 - at[1]).abs();
    let row = there
        .iter()
        .min_by(|a, b| off(a).total_cmp(&off(b)).then(middle(a).total_cmp(&middle(b))))
        .copied()?;
    if off(&row) > NEAR {
        return None;
    }
    // On that baseline: a point among characters before any other, the nearest one left of the click before one right.
    let across = |p: &Position| {
        if p.x <= at[0] {
            at[0] - p.x
        } else {
            p.x - at[0] + 1000.0
        }
    };
    let best = there
        .iter()
        .filter(|p| (p.y - row.y).abs() < 1.0)
        .min_by(|a, b| b.text.cmp(&a.text).then(across(a).total_cmp(&across(b))))?;
    Some((inputs.get(&best.input)?.clone(), best.line))
}

/// The page (from 0) and place that show line `line` of `file`: of that line, else of the next one that has a place,
/// else of the last one before it.
#[must_use]
pub fn place_of(gz: &Path, pdf_dir: &Path, file: &Path, line: u32) -> Option<(usize, [f32; 2])> {
    let mut all = Vec::new();
    let inputs = positions(gz, pdf_dir, |p| all.push(p))?;
    let input = *inputs.iter().find(|(_, path)| path.as_path() == file)?.0;
    let rank = |p: &Position| {
        let on = p.line.checked_sub(line).filter(|&d| d <= LINES_ON);
        (on.unwrap_or(LINES_ON + line.saturating_sub(p.line)), !p.text)
    };
    let best = all.iter().filter(|p| p.input == input).min_by_key(|p| rank(p))?;
    Some((best.page, [best.x, best.y]))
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

    /// Positions as `pdflatex` writes them: a paragraph of `main.tex` (lines 4 and 6), a chapter's line, a class file.
    const POSITIONS: &str = "SyncTeX Version:1\nInput:1:/d/./main.tex\nInput:2:/usr/share/x/article.cls\n\
        Input:5:/d/./ch1.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n{1\n\
        x1,4:8799518,10300473\ng1,4:12198294,10300473\nx1,4:14260860,10300473\nk1,5:31409438,10300473:1142\n\
        g1,5:31409438,10300473\nx1,6:10911235,11086905\ng5,1:19069568,=\nx5,1:19360839,11086905\n\
        x2,9:8799518,30000000\n}1\n{2\nx1,8:8799518,6000000\n}2\n";

    fn gzipped(dir: &Path) -> PathBuf {
        let path = dir.join("main.synctex.gz");
        let mut gz = GzEncoder::new(fs::File::create(&path).expect("create"), Compression::default());
        gz.write_all(POSITIONS.as_bytes()).expect("write");
        gz.finish().expect("finish");
        path
    }

    #[test]
    fn a_place_on_the_page_names_the_source_line_set_there() {
        let dir = tempfile::tempdir().expect("dir");
        let gz = gzipped(dir.path());
        // 10300473 scaled points are 156.6 points; the glyphs stand just above.
        let at = |page, x, y| source_at(&gz, Path::new("/d"), page, [x, y]);
        let main = |line| Some((PathBuf::from("/d/main.tex"), line));
        assert_eq!(at(0, 150.0, 153.0), main(4));
        assert_eq!(
            at(0, 470.0, 153.0),
            main(4),
            "the right margin is not the paragraph's end"
        );
        assert_eq!(at(0, 170.0, 165.0), main(6));
        assert_eq!(at(0, 320.0, 165.0), Some((PathBuf::from("/d/ch1.tex"), 1)));
        assert_eq!(at(1, 150.0, 90.0), main(8));
        assert_eq!(at(0, 150.0, 600.0), None, "no text there");
        assert_eq!(at(0, 134.0, 453.0), None, "a package's file is no source");
    }

    #[test]
    fn a_source_line_names_its_page_and_place() {
        let dir = tempfile::tempdir().expect("dir");
        let gz = gzipped(dir.path());
        let place = |file: &str, line| {
            place_of(&gz, Path::new("/d"), Path::new(file), line).map(|(page, at)| (page, at[1].round()))
        };
        assert_eq!(place("/d/main.tex", 4), Some((0, 157.0)));
        assert_eq!(place("/d/main.tex", 7), Some((1, 91.0)), "the next line that is placed");
        assert_eq!(place("/d/main.tex", 99), Some((1, 91.0)), "else the last one before");
        assert_eq!(place("/d/ch1.tex", 1), Some((0, 169.0)));
        assert_eq!(place("/d/other.tex", 1), None);
    }

    /// A `SyncTeX` file whose numbers are points: `records` after one `Input:` of `main.tex`.
    fn in_points(dir: &Path, records: &str) -> PathBuf {
        let path = dir.join("points.synctex.gz");
        let mut gz = GzEncoder::new(fs::File::create(&path).expect("create"), Compression::default());
        let head = "Input:1:/d/main.tex\nMagnification:1000\nUnit:65781.76\nX Offset:0\nY Offset:0\n{1\n";
        gz.write_all(format!("{head}{records}}}1\n").as_bytes()).expect("write");
        gz.finish().expect("finish");
        path
    }

    fn line_at(gz: &Path, x: f32, y: f32) -> Option<u32> {
        source_at(gz, Path::new("/d"), 0, [x, y]).map(|(_, line)| line)
    }

    /// A line of text takes a click from 10 points above its baseline to 3 below, and 20 points more each way.
    #[test]
    fn a_click_means_a_line_only_near_it() {
        let dir = tempfile::tempdir().expect("dir");
        let gz = in_points(dir.path(), "x1,1:50,100\n");
        for (y, line) in [(69.0, None), (70.0, Some(1)), (123.0, Some(1)), (124.0, None)] {
            assert_eq!(line_at(&gz, 50.0, y), line, "{y}");
        }
    }

    #[test]
    fn of_two_lines_under_a_click_the_one_with_the_nearer_middle_is_meant() {
        let dir = tempfile::tempdir().expect("dir");
        let gz = in_points(dir.path(), "x1,1:50,100\nx1,2:50,110\n");
        assert_eq!(line_at(&gz, 50.0, 101.0), Some(1));
        assert_eq!(line_at(&gz, 50.0, 103.0), Some(2));
    }

    /// On one baseline the nearest record left of the click is meant, else the nearest right of it; a record one point
    /// off is on another baseline.
    #[test]
    fn along_a_line_the_record_left_of_the_click_is_meant() {
        let dir = tempfile::tempdir().expect("dir");
        let gz = in_points(dir.path(), "x1,4:60,100\nx1,3:40,100\nx1,9:49,101\n");
        for (x, line) in [(50.0, 3), (65.0, 4), (30.0, 3), (0.0, 3)] {
            assert_eq!(line_at(&gz, x, 97.0), Some(line), "{x}");
        }
        let gz = in_points(dir.path(), "x1,4:60,100\nx1,3:0,100\n");
        assert_eq!(line_at(&gz, 50.0, 97.0), Some(3));
    }

    #[test]
    fn a_line_without_a_place_takes_a_later_one_within_twenty_lines_else_an_earlier_one() {
        let dir = tempfile::tempdir().expect("dir");
        let place = |records: &str, line| {
            place_of(
                &in_points(dir.path(), records),
                Path::new("/d"),
                Path::new("/d/main.tex"),
                line,
            )
            .expect("placed")
            .1[1]
        };
        // Twenty lines on is still taken before one line back.
        assert!((place("x1,9:1,1\nx1,30:1,2\n", 10) - 2.0).abs() < 0.1);
        // Of the lines on, the nearest.
        assert!((place("x1,15:1,1\nx1,12:1,2\n", 10) - 2.0).abs() < 0.1);
        // Of one line, its characters before its boxes.
        assert!((place("h1,5:1,1\nx1,5:1,2\n", 5) - 2.0).abs() < 0.1);
    }

    #[test]
    fn a_place_follows_the_offsets_and_the_magnification() {
        let dir = tempfile::tempdir().expect("dir");
        let gz = in_points(
            dir.path(),
            "X Offset:657817.6\nY Offset:1315635.2\nMagnification:2000\nx1,1:5,7\n",
        );
        let (_, [x, y]) = place_of(&gz, Path::new("/d"), Path::new("/d/main.tex"), 1).expect("placed");
        assert!((x - 30.0).abs() < 0.1 && (y - 54.0).abs() < 0.1, "{x} {y}");
    }

    /// Only sources in the document's folder are placed, and a long document is read to its end.
    #[test]
    fn a_source_outside_the_folder_is_none_and_a_big_file_is_read_through() {
        let dir = tempfile::tempdir().expect("dir");
        let filler = "v\n".repeat(1024 * 1024);
        let gz = in_points(
            dir.path(),
            &format!("Input:2:/x/out.tex\nInput:3:/d/../x/up.tex\n{filler}x1,1:1,1\nx2,1:1,1\nx3,1:1,1\n"),
        );
        let placed = |file: &str| place_of(&gz, Path::new("/d"), Path::new(file), 1).is_some();
        assert!(placed("/d/main.tex"));
        assert!(!placed("/x/out.tex") && !placed("/d/../x/up.tex"));
    }
}
