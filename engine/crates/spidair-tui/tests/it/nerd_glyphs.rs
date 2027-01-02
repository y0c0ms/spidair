//! Every Nerd Font glyph the TUI draws, by the name the font gives it. A code point and the name in its comment can disagree
//! without anything failing: the Plan tab drew `U+F0131` (an empty checkbox) under the comment `nf-md-clipboard_check`.

use std::fs;
use std::path::Path;

/// The code points the TUI's source writes as `\u{…}`, with the glyph name of `JetBrainsMonoNerdFont-Regular.ttf` (Nerd
/// Fonts names, `nf-` added). A new icon adds its row here, with the name read from the font's cmap, not from memory:
/// `python3 -c "from fontTools.ttLib import TTFont; print(TTFont('<font>.ttf').getBestCmap()[0xF09EE])"`.
const GLYPHS: &[(char, &str)] = &[
    ('\u{F036C}', "nf-md-microphone"),
    ('\u{F036D}', "nf-md-microphone_off"),
    ('\u{F04C5}', "nf-md-speedometer"),
    ('\u{F0581}', "nf-md-volume_off"),
    ('\u{E60B}', "nf-seti-less"),
    ('\u{E628}', "nf-seti-typescript"),
    ('\u{E6A8}', "nf-seti-yml"),
    ('\u{E702}', "nf-dev-git"),
    ('\u{E706}', "nf-dev-database"),
    ('\u{E724}', "nf-dev-go"),
    ('\u{E725}', "nf-dev-git_branch"),
    ('\u{E736}', "nf-dev-html5"),
    ('\u{E73C}', "nf-dev-python"),
    ('\u{E73E}', "nf-dev-markdown"),
    ('\u{E749}', "nf-dev-css3"),
    ('\u{E781}', "nf-dev-javascript_badge"),
    ('\u{E795}', "nf-dev-terminal"),
    ('\u{E7A8}', "nf-dev-rust"),
    ('\u{E7B0}', "nf-dev-docker"),
    ('\u{F002}', "nf-fa-search"),
    ('\u{F015}', "nf-fa-house"),
    ('\u{F06E}', "nf-fa-eye"),
    ('\u{F08D}', "nf-fa-thumbtack"),
    ('\u{F0A0}', "nf-fa-hdd_o"),
    ('\u{F105}', "nf-fa-angle_right"),
    ('\u{F120}', "nf-fa-terminal"),
    ('\u{F130}', "nf-fa-microphone"),
    ('\u{F141}', "nf-fa-ellipsis_h"),
    ('\u{F1D3}', "nf-fa-git"),
    ('\u{F1E6}', "nf-fa-plug"),
    ('\u{F004D}', "nf-md-arrow_left"),
    ('\u{F0054}', "nf-md-arrow_right"),
    ('\u{F0096}', "nf-md-flask_outline"),
    ('\u{F0128}', "nf-md-chart_bar"),
    ('\u{F0131}', "nf-md-checkbox_blank_outline"),
    ('\u{F0135}', "nf-md-checkbox_marked_outline"),
    ('\u{F013D}', "nf-md-chevron_double_left"),
    ('\u{F013E}', "nf-md-chevron_double_right"),
    ('\u{F0142}', "nf-md-chevron_right"),
    ('\u{F018D}', "nf-md-console"),
    ('\u{F0219}', "nf-md-file_document"),
    ('\u{F021A}', "nf-md-text_box"),
    ('\u{F021F}', "nf-md-file_image"),
    ('\u{F0224}', "nf-md-file_outline"),
    ('\u{F024B}', "nf-md-folder"),
    ('\u{F0256}', "nf-md-folder_outline"),
    ('\u{F02A2}', "nf-md-git"),
    ('\u{F033E}', "nf-md-lock"),
    ('\u{F0349}', "nf-md-magnify"),
    ('\u{F03EB}', "nf-md-pencil"),
    ('\u{F0450}', "nf-md-refresh"),
    ('\u{F048B}', "nf-md-server"),
    ('\u{F0493}', "nf-md-cog"),
    ('\u{F059F}', "nf-md-web"),
    ('\u{F05B5}', "nf-md-account_hard_hat"),
    ('\u{F062C}', "nf-md-source_branch"),
    ('\u{F06A9}', "nf-md-robot"),
    ('\u{F0708}', "nf-md-react"),
    ('\u{F0770}', "nf-md-folder_open"),
    ('\u{F09EE}', "nf-md-file_document_outline"),
    ('\u{F0A1D}', "nf-md-view_dashboard_outline"),
    ('\u{F0A89}', "nf-md-account_child"),
    ('\u{F0A8B}', "nf-md-account_supervisor"),
    ('\u{F0CE3}', "nf-md-account_tie"),
    ('\u{F1049}', "nf-md-graph"),
    ('\u{F107B}', "nf-md-file_cog"),
    ('\u{F11D7}', "nf-md-note_text_outline"),
    ('\u{F11EA}', "nf-md-spider"),
    ('\u{F147D}', "nf-md-waveform"),
];

/// Whether `code` is in a private-use area, where the Nerd Font glyphs are.
fn private_use(code: u32) -> bool {
    (0xE000..=0xF8FF).contains(&code) || (0xF0000..=0xFFFFD).contains(&code)
}

/// The private-use code points a source line writes as `\u{…}`.
fn escapes(line: &str) -> Vec<u32> {
    line.split("\\u{")
        .skip(1)
        .filter_map(|rest| u32::from_str_radix(rest.split('}').next()?, 16).ok())
        .filter(|code| private_use(*code))
        .collect()
}

/// The glyph name in a line's comment (`// nf-md-robot …`), if it has one.
fn named(line: &str) -> Option<&str> {
    let (_, comment) = line.split_once("// nf-")?;
    let end = comment
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(comment.len());
    comment.get(..end)
}

/// What is wrong with the glyphs of `line`: a code point with no row in [`GLYPHS`], or a comment with another name.
fn problems(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    for code in escapes(line) {
        match GLYPHS.iter().find(|(known, _)| u32::from(*known) == code) {
            None => out.push(format!("U+{code:04X} has no row in GLYPHS")),
            Some((_, name)) => {
                if let Some(comment) = named(line).filter(|comment| name.strip_prefix("nf-") != Some(*comment)) {
                    out.push(format!("U+{code:04X} is {name}, the comment says nf-{comment}"));
                }
            }
        }
    }
    out
}

#[test]
fn every_nerd_font_glyph_is_the_one_its_name_says() {
    let krate = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned());
    let (mut folders, mut files) = (vec![Path::new(&krate).join("src")], Vec::new());
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).expect("a source folder").flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    let (mut wrong, mut seen) = (Vec::new(), 0);
    for file in files {
        let text = fs::read_to_string(&file).expect("a source file");
        for (at, line) in text.lines().enumerate() {
            seen += escapes(line).len();
            wrong.extend(
                problems(line)
                    .into_iter()
                    .map(|problem| format!("{}:{}: {problem}", file.display(), at + 1)),
            );
        }
    }
    assert!(seen > 50, "the scan reads the source: {seen} glyphs");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_glyph_under_another_glyphs_name_is_found() {
    let line = r#"(Current::Plan, IconMode::Nerd) => "\u{F0131}", // nf-md-clipboard_check"#;
    assert_eq!(
        problems(line),
        ["U+F0131 is nf-md-checkbox_blank_outline, the comment says nf-md-clipboard_check"]
    );
    assert_eq!(problems(r#""\u{F0000}""#), ["U+F0000 has no row in GLYPHS"]);
}
