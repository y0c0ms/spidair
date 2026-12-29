//! The fixed language set: each grammar with its own highlight query, and the colour of each capture name. One
//! config per grammar, compiled on first use (or by [`warm`]) and kept for the process.

use std::sync::OnceLock;

use ratatui::style::Color;
use tree_sitter::{Language, Query};

use crate::theme::{Theme, Token};

/// A grammar as the compiled query and the colour of each of its captures (`None`: the default foreground).
pub(super) struct Config {
    pub(super) language: Language,
    pub(super) query: Query,
    /// The colour of capture `i` of `query`.
    pub(super) colours: Vec<Option<Color>>,
    /// The parser may not see a character outside ASCII: the scanner of the bash grammar reads behind the end of a table for one with
    /// a high number (`{` in front of an icon), which ends the program.
    pub(super) ascii_only: bool,
}

struct Grammar {
    /// Fence info words that name it (lower case first); matched without regard to case.
    names: &'static [&'static str],
    language: fn() -> Language,
    highlights: &'static str,
}

const GRAMMARS: [Grammar; 7] = [
    Grammar {
        names: &["rust", "rs"],
        language: || tree_sitter_rust::LANGUAGE.into(),
        highlights: tree_sitter_rust::HIGHLIGHTS_QUERY,
    },
    Grammar {
        names: &["typescript", "ts"],
        language: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        highlights: tree_sitter_typescript::HIGHLIGHTS_QUERY,
    },
    Grammar {
        names: &["python", "py"],
        language: || tree_sitter_python::LANGUAGE.into(),
        highlights: tree_sitter_python::HIGHLIGHTS_QUERY,
    },
    Grammar {
        names: &["json"],
        language: || tree_sitter_json::LANGUAGE.into(),
        highlights: tree_sitter_json::HIGHLIGHTS_QUERY,
    },
    Grammar {
        names: &["bash", "sh", "shell", "zsh"],
        language: || tree_sitter_bash::LANGUAGE.into(),
        highlights: tree_sitter_bash::HIGHLIGHT_QUERY,
    },
    Grammar {
        names: &["diff", "patch"],
        language: || tree_sitter_diff::LANGUAGE.into(),
        highlights: tree_sitter_diff::HIGHLIGHTS_QUERY,
    },
    Grammar {
        names: &["markdown", "md"],
        language: || tree_sitter_md::LANGUAGE.into(),
        highlights: tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
    },
];

/// Base16 eighties (dark): the palette the code colours were taken from.
const GREY: Color = Color::Rgb(0x74, 0x73, 0x69);
const RED: Color = Color::Rgb(0xf2, 0x77, 0x7a);
const ORANGE: Color = Color::Rgb(0xf9, 0x91, 0x57);
const YELLOW: Color = Color::Rgb(0xff, 0xcc, 0x66);
const GREEN: Color = Color::Rgb(0x99, 0xcc, 0x99);
const CYAN: Color = Color::Rgb(0x66, 0xcc, 0xcc);
const BLUE: Color = Color::Rgb(0x66, 0x99, 0xcc);
const PURPLE: Color = Color::Rgb(0xcc, 0x99, 0xcc);

/// What the palette above becomes in a theme: itself in a dark one, the theme's own syntax colours in a light one, where
/// the pastel colours are too pale to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shades(Option<[(Color, Color); 8]>);

impl Shades {
    pub(crate) fn new(theme: &Theme) -> Self {
        Self(theme.light.then(|| {
            [
                (GREY, Token::SyntaxComment),
                (RED, Token::Error),
                (ORANGE, Token::SyntaxNumber),
                (YELLOW, Token::SyntaxType),
                (GREEN, Token::SyntaxString),
                (CYAN, Token::SyntaxVariable),
                (BLUE, Token::SyntaxFunction),
                (PURPLE, Token::SyntaxKeyword),
            ]
            .map(|(dark, token)| (dark, theme.color(token)))
        }))
    }

    /// The colour `colour` (one of the palette) is drawn in.
    pub(crate) fn of(&self, colour: Color) -> Color {
        let light = self.0.iter().flatten().find(|(dark, _)| *dark == colour);
        light.map_or(colour, |(_, light)| *light)
    }
}

/// The colour of a capture by its name (`function.method`, `string.escape`): the first matching prefix wins. Names
/// with no colour (variables, punctuation, operators) keep the default foreground.
pub(super) fn colour(capture: &str) -> Option<Color> {
    const PREFIXES: &[(&str, Color)] = &[
        ("comment", GREY),
        ("string.special.key", BLUE),
        ("string", GREEN),
        ("escape", ORANGE),
        ("keyword", PURPLE),
        ("include", PURPLE),
        ("conditional", PURPLE),
        ("repeat", PURPLE),
        ("exception", PURPLE),
        ("function", BLUE),
        ("type", YELLOW),
        ("constructor", YELLOW),
        ("module", YELLOW),
        ("namespace", YELLOW),
        ("constant", ORANGE),
        ("number", ORANGE),
        ("float", ORANGE),
        ("boolean", ORANGE),
        ("attribute", RED),
        ("label", RED),
        ("property", CYAN),
        ("text.title", YELLOW),
        ("text.uri", CYAN),
        ("text.reference", CYAN),
        ("text.literal", GREEN),
    ];
    PREFIXES
        .iter()
        .find(|(prefix, _)| capture.starts_with(prefix))
        .map(|(_, c)| *c)
}

static CONFIGS: [OnceLock<Option<Config>>; GRAMMARS.len()] = [const { OnceLock::new() }; GRAMMARS.len()];

fn load(grammar: &Grammar) -> Option<Config> {
    let language = (grammar.language)();
    let query = Query::new(&language, grammar.highlights).ok()?;
    let colours = query.capture_names().iter().map(|name| colour(name)).collect();
    Some(Config {
        language,
        query,
        colours,
        ascii_only: grammar.names.contains(&"bash"),
    })
}

/// The grammar for a fence info word (`rust`, `rs`, `TS`). `None`: no grammar of that name, or its query did not
/// compile (then the block shows plain).
pub(super) fn find(lang: &str) -> Option<&'static Config> {
    let index = GRAMMARS
        .iter()
        .position(|g| g.names.iter().any(|n| n.eq_ignore_ascii_case(lang)))?;
    CONFIGS[index].get_or_init(|| load(&GRAMMARS[index])).as_ref()
}

/// Compiles every grammar's query now (called from a helper thread when the UI starts).
pub(super) fn warm() {
    for grammar in &GRAMMARS {
        find(grammar.names[0]);
    }
}
