//! SKILL.md frontmatter: the `---` block at the top. `name`, `description` and `disable-model-invocation` are read as
//! YAML, as Pi's skill loader does (its `yaml` package). The `triggers` line is read as the Node skill-inject does.

use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::{Yaml, YamlLoader};

/// The fields Pi's skill loader reads from the frontmatter. A value of the wrong type reads as absent.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Fields {
    /// The `name` string, empty when absent.
    pub(crate) name: String,
    /// The `description` string, empty when absent.
    pub(crate) description: String,
    /// True only for `disable-model-invocation: true`.
    pub(crate) disable_model_invocation: bool,
}

/// The frontmatter block (without the fences) and the body after it. No block: the whole text is the body.
pub(crate) fn split(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) else {
        return (None, text);
    };
    let Some(end) = rest.find("\n---") else {
        return (None, text);
    };
    let front = rest[..end].strip_suffix('\r').unwrap_or(&rest[..end]);
    let mut body = &rest[end + 4..];
    body = body.strip_prefix('\r').unwrap_or(body);
    body = body.strip_prefix('\n').unwrap_or(body);
    (Some(front), body)
}

/// The longest frontmatter that is read; real ones are a few KB.
const MAX_FRONT: usize = 64 * 1024;
/// The deepest nesting that is read.
const MAX_DEPTH: usize = 32;

/// The YAML fields of a frontmatter block. None when the YAML is invalid or has more than one document (Pi skips the
/// skill then).
pub(crate) fn fields(front: &str) -> Option<Fields> {
    if !bounded(front) {
        return None;
    }
    let docs = YamlLoader::load_from_str(front).ok()?;
    if docs.len() > 1 {
        return None;
    }
    let Some(Yaml::Hash(map)) = docs.first() else {
        return Some(Fields::default());
    };
    let text = |key: &str| match map.get(&Yaml::String(key.to_string())) {
        Some(Yaml::String(s)) => s.clone(),
        _ => String::new(),
    };
    Some(Fields {
        name: text("name"),
        description: text("description"),
        disable_model_invocation: map.get(&Yaml::String("disable-model-invocation".into()))
            == Some(&Yaml::Boolean(true)),
    })
}

/// The `license` string of a frontmatter block, when it has one (skills of a shop source may name it there and carry no
/// licence file).
pub(crate) fn licence(front: &str) -> Option<String> {
    if !bounded(front) {
        return None;
    }
    let docs = YamlLoader::load_from_str(front).ok()?;
    let Some(Yaml::Hash(map)) = docs.first() else {
        return None;
    };
    match map.get(&Yaml::String("license".to_owned())) {
        Some(Yaml::String(s)) => Some(s.clone()),
        _ => None,
    }
}

/// Whether a tree may be built from `front`. A skill comes from a repository: an alias copies what it names (a few
/// hundred bytes can ask for gigabytes) and every level of nesting is a level of the stack, so neither is taken.
fn bounded(front: &str) -> bool {
    if front.len() > MAX_FRONT {
        return false;
    }
    let mut events = Parser::new_from_str(front);
    let mut depth = 0_usize;
    loop {
        match events.next_token().map(|(event, _)| event) {
            Ok(Event::SequenceStart(..) | Event::MappingStart(..)) if depth < MAX_DEPTH => depth += 1,
            Ok(Event::SequenceEnd | Event::MappingEnd) => depth = depth.saturating_sub(1),
            // Too deep, an alias, or no YAML at all.
            Ok(Event::SequenceStart(..) | Event::MappingStart(..) | Event::Alias(..)) | Err(_) => return false,
            Ok(Event::StreamEnd) => return true,
            Ok(_) => {}
        }
    }
}

/// The triggers: every non-empty quoted string on the `triggers:` line, for example `triggers: ["kubectl", "deploy"]`.
pub(crate) fn triggers(front: &str) -> Vec<String> {
    let Some(line) = front.lines().find(|l| l.starts_with("triggers:")) else {
        return Vec::new();
    };
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let q = bytes[i];
        let closing = (q == b'"' || q == b'\'')
            .then(|| bytes[i + 1..].iter().position(|&b| b == q))
            .flatten();
        match closing {
            Some(len) if len > 0 => {
                out.push(line[i + 1..i + 1 + len].to_string());
                i += len + 2;
            }
            _ => i += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    /// Both would take the process down: nine lines of aliases ask for a billion nodes, deep nesting for the stack.
    #[test]
    fn frontmatter_that_would_use_up_memory_or_the_stack_is_refused() {
        let mut bomb = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for n in 1..9 {
            let of = format!("*a{}", n - 1);
            writeln!(bomb, "a{n}: &a{n} [{}]", [of.as_str(); 10].join(", ")).expect("to a string");
        }
        assert_eq!(fields(&bomb), None);
        assert_eq!(fields(&format!("{}x", "- ".repeat(20_000))), None);
        assert_eq!(fields(&format!("description: {}", "x".repeat(MAX_FRONT))), None);
        // 64 KB to the byte is still read (the numbers are written out: a test by the constant would move with it).
        assert!(fields(&format!("description: {}", "x".repeat(65_536 - 13))).is_some());
        assert_eq!(fields(&format!("description: {}", "x".repeat(65_537 - 13))), None);
        let nested = |depth: usize| format!("{}x", "- ".repeat(depth));
        assert!(fields(&nested(MAX_DEPTH)).is_some());
        assert_eq!(fields(&nested(MAX_DEPTH + 1)), None);
        assert!(fields("a: [b, {c: d}]\ndescription: e").is_some());
    }

    use super::*;

    #[test]
    fn splits_frontmatter_and_body_like_the_node_regex() {
        assert_eq!(split("---\nname: a\n---\nBody\n"), (Some("name: a"), "Body\n"));
        assert_eq!(split("---\r\nname: a\r\n---\r\nBody"), (Some("name: a"), "Body"));
        assert_eq!(split("no frontmatter\n"), (None, "no frontmatter\n"));
        assert_eq!(split("---\nunclosed\n"), (None, "---\nunclosed\n"));
        assert_eq!(split("---\n---\nx"), (None, "---\n---\nx"));
    }

    #[test]
    fn reads_yaml_fields_with_pi_types() {
        let front = "name: \"cluster\"\ndescription: 'Reach: nodes'\ndisable-model-invocation: true";
        assert_eq!(
            fields(front),
            Some(Fields {
                name: "cluster".into(),
                description: "Reach: nodes".into(),
                disable_model_invocation: true,
            })
        );
        // Not strings: absent, as Pi's `typeof === "string"` checks read them.
        let typed = fields("name: 42\ndescription: 7\ndisable-model-invocation: yes").expect("yaml");
        assert_eq!(typed, Fields::default());
        // Folded and block scalars are YAML, not a single line.
        let folded = fields("description: >\n  Reach the\n  cluster nodes.\n").expect("yaml");
        assert_eq!(folded.description, "Reach the cluster nodes.\n");
        assert_eq!(fields("just text").expect("yaml"), Fields::default());
        assert!(fields("name: [unclosed").is_none());
        assert!(fields("a: 1\n---\nb: 2").is_none());
    }

    #[test]
    fn reads_triggers_in_both_quote_styles() {
        assert_eq!(
            triggers("triggers: [\"kubectl\", 'k3s api', \"\"]"),
            vec!["kubectl", "k3s api"]
        );
        assert_eq!(triggers("name: x"), Vec::<String>::new());
        assert_eq!(triggers("triggers: [\"a\"]\ntriggers: [\"b\"]"), vec!["a"]);
        assert_eq!(triggers("triggers: [\"unclosed]"), Vec::<String>::new());
    }
}
