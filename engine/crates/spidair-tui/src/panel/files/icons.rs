//! The type icons of the Files tab's tree: one glyph per [`Kind`] in the three [`IconMode`]s, and the theme token
//! that colours the kind's family.
//!
//! Nerd mode draws the language's own glyph (the code points are the ones the Nerd Fonts cheat sheet gives for the
//! names in §4 of the review page); unicode and ascii fall back to one plain-file glyph for every file and one folder
//! glyph for every folder, each distinct from the path separator, the list bullet and the change marks, so a terminal
//! without the Nerd font never gets a letter abbreviation.

use std::path::Path;

use crate::prompt_frame::icons::IconMode;
use crate::theme::Token;

/// What a tree row is, decided from its name and (for an extensionless script) its shebang. The glyph and the colour
/// both come from this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A directory.
    Folder,
    /// `.rs`.
    Rust,
    /// `.go`.
    Go,
    /// `.ts`, `.tsx`.
    TypeScript,
    /// `.js`, `.mjs`, `.cjs`.
    JavaScript,
    /// `.jsx`.
    React,
    /// `.py`, or an extensionless script with a python shebang.
    Python,
    /// `.md`, `.mdx`.
    Markdown,
    /// `.json`, `.jsonc`.
    Json,
    /// `.toml`, `*.ini`, `.gitconfig`.
    Toml,
    /// `.yml`, `.yaml`.
    Yaml,
    /// `.html`, `.htm`.
    Html,
    /// `.css`, `.scss`.
    Css,
    /// `.sh`, `.bash`, `.zsh`, a `Makefile`, or a shell shebang.
    Shell,
    /// `Dockerfile`, `Containerfile`.
    Docker,
    /// `.sql`.
    Sql,
    /// `.gitignore`, `.gitattributes`.
    Git,
    /// `.png`, `.jpg`, `.gif`, `.svg`, `.webp`, `.pdf`.
    Image,
    /// `.lock`, `.sum`.
    Lock,
    /// Everything else.
    Plain,
}

/// The extension of `name`: the part after the last `.`, `None` for a name without one and for dotfiles (`.gitignore`
/// has no name before the dot, so it is not an extension).
pub fn extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then_some(ext)
}

/// The kind of a row, from its name first (extension, then the bare names `Dockerfile`, `Makefile`, `LICENSE`) and, for
/// an extensionless file with no bare-name match, from the script's shebang.
pub fn kind_of(name: &str, dir: bool, path: &Path) -> Kind {
    if dir {
        return Kind::Folder;
    }
    if let Some(kind) = classify(name) {
        return kind;
    }
    if extension(name).is_none()
        && let Some(kind) = kind_from_shebang(path)
    {
        return kind;
    }
    Kind::Plain
}

/// Extension then bare name; `None` when neither names a known kind (the caller may then try the shebang).
fn classify(name: &str) -> Option<Kind> {
    if let Some(ext) = extension(name) {
        return match ext {
            "rs" => Some(Kind::Rust),
            "go" => Some(Kind::Go),
            "ts" | "tsx" => Some(Kind::TypeScript),
            "js" | "mjs" | "cjs" => Some(Kind::JavaScript),
            "jsx" => Some(Kind::React),
            "py" => Some(Kind::Python),
            "md" | "mdx" => Some(Kind::Markdown),
            "json" | "jsonc" => Some(Kind::Json),
            "toml" | "ini" => Some(Kind::Toml),
            "yml" | "yaml" => Some(Kind::Yaml),
            "html" | "htm" => Some(Kind::Html),
            "css" | "scss" => Some(Kind::Css),
            "sh" | "bash" | "zsh" => Some(Kind::Shell),
            "sql" => Some(Kind::Sql),
            "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "pdf" => Some(Kind::Image),
            "lock" | "sum" => Some(Kind::Lock),
            _ => None,
        };
    }
    match name {
        "Dockerfile" | "Containerfile" => Some(Kind::Docker),
        "Makefile" => Some(Kind::Shell),
        "LICENSE" | "LICENCE" => Some(Kind::Plain),
        ".gitignore" | ".gitattributes" => Some(Kind::Git),
        ".gitconfig" => Some(Kind::Toml),
        _ => None,
    }
}

/// Bytes read of an extensionless file for its `#!` line. A disk image or a core dump has no line end to stop at.
const SHEBANG_MAX: u64 = 256;

/// The interpreter of an extensionless script's `#!` line, mapped to its language. Reads only the first line, at most
/// [`SHEBANG_MAX`] bytes of it, and only of a regular file: opening a pipe waits for a writer, and the folder it sits in
/// would never be listed.
fn kind_from_shebang(path: &Path) -> Option<Kind> {
    use std::io::{BufRead, BufReader, Read};

    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut line = Vec::new();
    BufReader::new(file.take(SHEBANG_MAX))
        .read_until(b'\n', &mut line)
        .ok()?;
    let line = String::from_utf8_lossy(&line);
    let shebang = line.trim().strip_prefix("#!")?.trim();
    let interp = shebang.split_whitespace().next().unwrap_or_default();
    let lang = if interp.ends_with("env") {
        shebang.split_whitespace().nth(1).unwrap_or_default()
    } else {
        interp
    };
    let lang = Path::new(lang).file_name().and_then(|n| n.to_str()).unwrap_or(lang);
    match lang {
        l if l.contains("python") => Some(Kind::Python),
        "node" | "nodejs" => Some(Kind::JavaScript),
        "bash" | "sh" | "zsh" | "dash" | "fish" => Some(Kind::Shell),
        _ => None,
    }
}

/// The type glyph of `kind` in `mode`. Folders are [`Kind::Folder`]: use [`folder_glyph`] so the open/closed look can
/// differ in nerd mode.
pub fn glyph(kind: Kind, mode: IconMode) -> &'static str {
    match mode {
        IconMode::Nerd => nerd(kind),
        IconMode::Unicode => FALLBACK_FILE_UNICODE,
        IconMode::Ascii => FALLBACK_FILE_ASCII,
    }
}

/// The folder glyph of `mode`, open or closed. Only nerd mode has the two folder glyphs; unicode and ascii draw one
/// folder glyph for both.
pub fn folder_glyph(mode: IconMode, open: bool) -> &'static str {
    match mode {
        IconMode::Nerd if open => "\u{F0770}", // nf-md-folder_open
        IconMode::Nerd => "\u{F024B}",         // nf-md-folder
        IconMode::Unicode => FALLBACK_FOLDER_UNICODE,
        IconMode::Ascii => FALLBACK_FOLDER_ASCII,
    }
}

/// The one-cell folder and file glyphs of the unicode tier. Both are in the console repertoire; neither is `/` (the path
/// separator the folder used to take) nor `·` (the bullet every file took).
const FALLBACK_FOLDER_UNICODE: &str = "▄";
const FALLBACK_FILE_UNICODE: &str = "¶";

/// The one-cell folder and file glyphs of the ascii tier: `d` for a folder as `ls -l` writes it, `.` for a file, so the
/// change marks `+ - ~` in the column before them stay the only signs.
const FALLBACK_FOLDER_ASCII: &str = "d";
const FALLBACK_FILE_ASCII: &str = ".";

/// The fold chevron of an open or closed folder.
#[must_use]
pub fn chevron(open: bool, mode: IconMode) -> &'static str {
    let g = crate::prompt_frame::icons::glyphs(mode);
    if open { g.open } else { g.closed }
}

/// The theme token of a kind's family colour (folders accent, Rust amber, Go cyan, the web family blue, Python and the
/// runtime green, data purple, images magenta, markdown and git muted, everything else dim).
#[must_use]
pub fn token(kind: Kind) -> Token {
    match kind {
        Kind::Folder => Token::Accent,
        Kind::Rust => Token::Warning,
        Kind::Go => Token::SyntaxVariable,
        Kind::TypeScript | Kind::JavaScript | Kind::React | Kind::Html | Kind::Css => Token::SyntaxKeyword,
        Kind::Python | Kind::Shell | Kind::Docker => Token::Success,
        Kind::Json | Kind::Toml | Kind::Yaml | Kind::Sql => Token::SyntaxNumber,
        Kind::Image | Kind::Lock => Token::SyntaxType,
        Kind::Markdown | Kind::Git => Token::Muted,
        Kind::Plain => Token::Dim,
    }
}

/// Nerd Font glyphs; each code point is the one the Nerd Fonts cheat sheet gives for the name in the comment. The test
/// `nerd_codepoints_match_the_cheat_sheet` pins them, exactly as the side-panel view icons are pinned.
fn nerd(kind: Kind) -> &'static str {
    match kind {
        Kind::Folder => "\u{F024B}",    // nf-md-folder
        Kind::Rust => "\u{E7A8}",       // nf-dev-rust
        Kind::Go => "\u{E724}",         // nf-dev-go
        Kind::TypeScript => "\u{E628}", // nf-seti-typescript
        Kind::JavaScript => "\u{E781}", // nf-dev-javascript_badge
        Kind::React => "\u{F0708}",     // nf-md-react
        Kind::Python => "\u{E73C}",     // nf-dev-python
        Kind::Markdown => "\u{E73E}",   // nf-dev-markdown
        Kind::Json => "\u{E60B}",       // nf-seti-less (it draws { }, what a JSON file wants)
        Kind::Toml => "\u{F107B}",      // nf-md-file_cog
        Kind::Yaml => "\u{E6A8}",       // nf-seti-yml
        Kind::Html => "\u{E736}",       // nf-dev-html5
        Kind::Css => "\u{E749}",        // nf-dev-css3
        Kind::Shell => "\u{E795}",      // nf-dev-terminal
        Kind::Docker => "\u{E7B0}",     // nf-dev-docker
        Kind::Sql => "\u{E706}",        // nf-dev-database
        Kind::Git => "\u{E702}",        // nf-dev-git
        Kind::Image => "\u{F021F}",     // nf-md-file_image
        Kind::Lock => "\u{F033E}",      // nf-md-lock
        Kind::Plain => "\u{F0224}",     // nf-md-file_outline
    }
}

/// Every file kind (folders are [`Kind::Folder`]).
pub const FILES: [Kind; 20] = [
    Kind::Rust,
    Kind::Go,
    Kind::TypeScript,
    Kind::JavaScript,
    Kind::React,
    Kind::Python,
    Kind::Markdown,
    Kind::Json,
    Kind::Toml,
    Kind::Yaml,
    Kind::Html,
    Kind::Css,
    Kind::Shell,
    Kind::Docker,
    Kind::Sql,
    Kind::Git,
    Kind::Image,
    Kind::Lock,
    Kind::Plain,
    Kind::Folder,
];

/// The glyphs of the Files tab's own chrome: the roots row, the search field, the path separator and the overflow.
/// Each comes in the three tiers; the ascii one is ASCII only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chrome {
    /// The session folder's root.
    Session,
    /// The repository root.
    Repo,
    /// A worktree (and the worktrees' group).
    Worktree,
    /// The home folder.
    Home,
    /// A filesystem root or drive.
    Filesystem,
    /// A pinned folder.
    Pin,
    /// A root an extension added: the plug.
    Plug,
    /// The view root Shift+Enter set: the eye.
    View,
    /// The `…` button of the roots row that holds the roots which do not fit.
    Overflow,
    /// The search field's mark.
    Search,
    /// The breadcrumb's separator.
    Separator,
}

/// The glyph of `which` in the tier `mode`.
#[must_use]
pub fn chrome(which: Chrome, mode: IconMode) -> &'static str {
    let (nerd, unicode, ascii) = match which {
        Chrome::Session => ("\u{f120}", "●", "*"),
        Chrome::Repo => ("\u{f1d3}", "⎇", "g"),
        Chrome::Worktree => ("\u{e725}", "⑂", "w"),
        Chrome::Home => ("\u{f015}", "⌂", "~"),
        Chrome::Filesystem => ("\u{f0a0}", "⊞", "#"),
        Chrome::Pin => ("\u{f08d}", "◆", "^"),
        Chrome::Plug => ("\u{f1e6}", "⌁", "+"),
        Chrome::View => ("\u{f06e}", "◎", "o"),
        Chrome::Overflow => ("\u{f141}", "…", "..."),
        Chrome::Search => ("\u{f002}", "⌕", "/"),
        Chrome::Separator => ("\u{f105}", "›", ">"),
    };
    match mode {
        IconMode::Nerd => nerd,
        IconMode::Unicode => unicode,
        IconMode::Ascii => ascii,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    /// A temp file named `name` holding `body`, for the shebang cases.
    fn write(name: &str, body: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("spidair-icons-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write");
        path
    }

    #[test]
    fn extension_then_bare_name_then_shebang() {
        let cases = [
            ("main.rs", Kind::Rust),
            ("lib.go", Kind::Go),
            ("app.ts", Kind::TypeScript),
            ("app.tsx", Kind::TypeScript),
            ("index.js", Kind::JavaScript),
            ("Button.jsx", Kind::React),
            ("script.py", Kind::Python),
            ("README.md", Kind::Markdown),
            ("data.json", Kind::Json),
            ("Cargo.toml", Kind::Toml),
            ("config.yaml", Kind::Yaml),
            ("page.html", Kind::Html),
            ("site.css", Kind::Css),
            ("run.sh", Kind::Shell),
            ("schema.sql", Kind::Sql),
            (".gitignore", Kind::Git),
            ("photo.png", Kind::Image),
            ("Cargo.lock", Kind::Lock),
            ("Dockerfile", Kind::Docker),
            ("Makefile", Kind::Shell),
            ("LICENSE", Kind::Plain),
            (".gitconfig", Kind::Toml),
            ("unknown.zzz", Kind::Plain),
        ];
        for (name, want) in cases {
            assert_eq!(kind_of(name, false, Path::new(name)), want, "{name}");
        }
        let python = write("run-python", "#!/usr/bin/env python3\n");
        assert_eq!(kind_of("run-python", false, &python), Kind::Python);
        let bash = write("run-sh", "#!/bin/bash\n");
        assert_eq!(kind_of("run-sh", false, &bash), Kind::Shell);
        let node = write("run-node", "#!/usr/bin/env node\n");
        assert_eq!(kind_of("run-node", false, &node), Kind::JavaScript);
        let plain = write("no-shebang", "just text\n");
        assert_eq!(kind_of("no-shebang", false, &plain), Kind::Plain);
        assert_eq!(kind_of("dir", true, Path::new("dir")), Kind::Folder);
        assert_eq!(extension("main.rs"), Some("rs"));
        assert_eq!(extension(".gitignore"), None);
        assert_eq!(extension("Dockerfile"), None);
    }

    #[test]
    fn every_kind_has_a_glyph_and_a_colour_in_every_mode() {
        for kind in FILES {
            for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
                assert_ne!(glyph(kind, mode), "", "{kind:?} {mode:?}");
                assert_ne!(folder_glyph(mode, true), "", "{mode:?}");
                assert_ne!(folder_glyph(mode, false), "", "{mode:?}");
            }
            let _ = token(kind);
        }
    }

    #[test]
    fn nerd_codepoints_match_the_cheat_sheet() {
        let files = [
            (Kind::Rust, "\u{E7A8}"),
            (Kind::Go, "\u{E724}"),
            (Kind::TypeScript, "\u{E628}"),
            (Kind::JavaScript, "\u{E781}"),
            (Kind::React, "\u{F0708}"),
            (Kind::Python, "\u{E73C}"),
            (Kind::Markdown, "\u{E73E}"),
            (Kind::Json, "\u{E60B}"),
            (Kind::Toml, "\u{F107B}"),
            (Kind::Yaml, "\u{E6A8}"),
            (Kind::Html, "\u{E736}"),
            (Kind::Css, "\u{E749}"),
            (Kind::Shell, "\u{E795}"),
            (Kind::Docker, "\u{E7B0}"),
            (Kind::Sql, "\u{E706}"),
            (Kind::Git, "\u{E702}"),
            (Kind::Image, "\u{F021F}"),
            (Kind::Lock, "\u{F033E}"),
            (Kind::Plain, "\u{F0224}"),
        ];
        for (kind, want) in files {
            assert_eq!(glyph(kind, IconMode::Nerd), want, "{kind:?}");
        }
        assert_eq!(folder_glyph(IconMode::Nerd, false), "\u{F024B}", "nf-md-folder");
        assert_eq!(folder_glyph(IconMode::Nerd, true), "\u{F0770}", "nf-md-folder_open");
    }

    #[test]
    fn unicode_and_ascii_fall_back_to_plain_file_and_folder_glyphs() {
        for kind in FILES {
            if kind == Kind::Folder {
                continue;
            }
            assert_eq!(glyph(kind, IconMode::Unicode), "¶", "{kind:?}");
            assert_eq!(glyph(kind, IconMode::Ascii), ".", "{kind:?}");
        }
        assert_eq!(folder_glyph(IconMode::Unicode, true), "▄");
        assert_eq!(folder_glyph(IconMode::Unicode, false), "▄");
        assert_eq!(folder_glyph(IconMode::Ascii, true), "d");
        assert_eq!(folder_glyph(IconMode::Ascii, false), "d");
    }

    #[test]
    fn the_unicode_fallbacks_are_console_characters() {
        for kind in FILES {
            let file = glyph(kind, IconMode::Unicode);
            assert!(
                spidair_testkit::repertoire::in_repertoire(file.chars().next().unwrap()),
                "{file:?}"
            );
        }
        for open in [true, false] {
            let folder = folder_glyph(IconMode::Unicode, open);
            assert!(
                spidair_testkit::repertoire::in_repertoire(folder.chars().next().unwrap()),
                "{folder:?}"
            );
        }
    }

    #[test]
    fn every_file_glyph_in_every_mode_advances_exactly_one_cell() {
        // A wide glyph is what clipped the Cargo.toml gear once: one code point, one cell, in every mode.
        for kind in FILES {
            for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
                let g = glyph(kind, mode);
                assert_eq!(g.width(), 1, "{kind:?} {mode:?} {g:?}");
                assert_eq!(g.chars().count(), 1, "{kind:?} {mode:?} is one code point");
            }
        }
    }

    #[test]
    fn every_folder_glyph_and_chevron_advances_exactly_one_cell() {
        for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
            for open in [true, false] {
                let g = folder_glyph(mode, open);
                assert_eq!(g.width(), 1, "{mode:?} folder open={open} {g:?}");
                assert_eq!(g.chars().count(), 1, "{mode:?} folder open={open} is one code point");
            }
        }
        for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
            for open in [true, false] {
                let glyph = chevron(open, mode);
                assert_eq!(glyph.width(), 1, "the fold chevron open={open} {glyph:?}");
                assert_eq!(
                    glyph.chars().count(),
                    1,
                    "the fold chevron open={open} is one code point"
                );
            }
        }
    }
}
