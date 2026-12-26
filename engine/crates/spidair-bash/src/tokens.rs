//! The check of the parser's own tokens. The scanner of the parser now and then takes characters in front of a token into it
//! (`-x2` for the descriptor of `-x2>f`), and it sees a keyword where the shell sees a part of a word (`{a,b}`, `[a`).

use tree_sitter::Node;

use crate::lexical::{Read, refuse, starts_word};

/// Tokens that are words of their own to the shell.
const WORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "select", "in", "while", "until", "do", "done", "case", "esac",
    "function", "{", "}", "[", "]", "[[", "]]", "!", "declare", "typeset", "export", "readonly", "local", "unset",
    "unsetenv",
];
/// The nodes in which they are that. Elsewhere they are signs of an expression.
const HOLDERS: &[&str] = &[
    "compound_statement",
    "if_statement",
    "elif_clause",
    "else_clause",
    "for_statement",
    "c_style_for_statement",
    "while_statement",
    "do_group",
    "case_statement",
    "function_definition",
    "negated_command",
    "test_command",
    "declaration_command",
    "unset_command",
];

/// Refuses a tree with a token that is not what its name says.
pub(crate) fn check(root: Node<'_>, text: &str) -> Read<()> {
    let mut open = vec![(root, "")];
    while let Some((node, parent)) = open.pop() {
        if node.child_count() == 0 && !node.is_named() {
            check_token(node, parent, text)?;
        }
        let mut cursor = node.walk();
        open.extend(node.children(&mut cursor).map(|child| (child, node.kind())));
    }
    Ok(())
}

fn check_token(node: Node<'_>, parent: &str, text: &str) -> Read<()> {
    let (start, end) = (node.start_byte(), node.end_byte());
    let kind = node.kind();
    // In a string the parser counts the blanks in front of a token to it.
    let own = text[start..end].trim_start_matches([' ', '\t', '\n']);
    // `-x$` in `-x$"..."` is read as the word it is (see `words`).
    let is_dollar = kind == "$" && own.ends_with('$') && matches!(parent, "command" | "concatenation");
    if own != kind && !is_dollar {
        return refuse("a sign of the shell that is not understood");
    }
    if !WORDS.contains(&kind) || !HOLDERS.contains(&parent) {
        return Ok(());
    }
    let after = text[end..].chars().next();
    if starts_word(&text[..start]) && after.is_none_or(|c| " \t\n;&|()`<>".contains(c)) {
        Ok(())
    } else {
        refuse("a word that only looks like one of the shell's")
    }
}
