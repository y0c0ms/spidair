//! Asking Gemini for repositories that solve a problem, and parsing its list.

/// A repository Gemini suggested.
#[derive(Debug, Clone, PartialEq)]
pub struct Repo {
    /// Repository name (`owner/name`).
    pub name: String,
    /// Repository URL.
    pub url: String,
    /// One line on why it fits.
    pub line: String,
}

/// The prompt asking Gemini for repositories that solve `problem`.
pub fn repos_prompt(problem: &str) -> String {
    format!(
        "List up to 8 GitHub repositories that solve this problem: {}\n\
         Prefer actively maintained projects with permissive licences (MIT, Apache-2.0, BSD).\n\
         Answer with one repository per line and nothing else, exactly in this format:\n\
         owner/repo | https://github.com/owner/repo | one line on what it does",
        problem.trim()
    )
}

/// The repositories listed in a Gemini `answer`: one per line with a `github.com/<owner>/<repo>` URL, in order, without
/// duplicates. Markdown bullets, bold, links and dashes instead of pipes are tolerated.
pub fn parse_repos(answer: &str) -> Vec<Repo> {
    let mut repos: Vec<Repo> = Vec::new();
    for line in answer.lines() {
        let Some((owner, repo)) = github_repo(line) else {
            continue;
        };
        let name = format!("{owner}/{repo}");
        if repos.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) {
            continue;
        }
        repos.push(Repo {
            url: format!("https://github.com/{name}"),
            line: description(line, &name),
            name,
        });
    }
    repos
}

/// GitHub paths that are not repositories.
const NOT_OWNERS: [&str; 10] = [
    "orgs",
    "topics",
    "search",
    "features",
    "marketplace",
    "sponsors",
    "settings",
    "collections",
    "trending",
    "apps",
];

/// The first `github.com/<owner>/<repo>` in `line`.
fn github_repo(line: &str) -> Option<(String, String)> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    line.match_indices("github.com/").find_map(|(i, m)| {
        let mut parts = line[i + m.len()..].split('/');
        let owner: String = parts.next()?.chars().take_while(|&c| is_name(c)).collect();
        let repo: String = parts.next()?.chars().take_while(|&c| is_name(c)).collect();
        let repo = repo.trim_end_matches('.').trim_end_matches(".git").to_owned();
        let ok = !owner.is_empty() && !repo.is_empty() && !NOT_OWNERS.contains(&owner.to_lowercase().as_str());
        ok.then_some((owner, repo))
    })
}

/// The description in `line`: the text after the last GitHub URL, else the text before it, without bullet, name,
/// markdown marks and separators.
fn description(line: &str, name: &str) -> String {
    let plain = line.replace("](", " ").replace(['[', ']', '*', '`'], "");
    let words: Vec<&str> = plain.split_whitespace().collect();
    let last_url = words.iter().rposition(|w| w.contains("github.com/")).unwrap_or(0);
    let after = &words[last_url + 1..];
    let kept = if after.is_empty() { &words[..last_url] } else { after };
    let kept: Vec<&str> = kept
        .iter()
        .copied()
        .filter(|w| !w.contains("github.com/"))
        .filter(|w| {
            !w.trim_matches(|c: char| !c.is_alphanumeric())
                .eq_ignore_ascii_case(name)
        })
        .collect();
    let joined = kept.join(" ");
    let seps = |c: char| c.is_whitespace() || matches!(c, '|' | '-' | '–' | '—' | ':' | '•' | '+');
    let trimmed = joined.trim_matches(seps);
    let unnumbered = trimmed.trim_start_matches(|c: char| c.is_ascii_digit());
    let unnumbered = if unnumbered.len() < trimmed.len() {
        unnumbered.trim_start_matches(['.', ')'])
    } else {
        unnumbered
    };
    unnumbered.trim_matches(seps).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(answer: &str) -> Vec<(String, String)> {
        parse_repos(answer).into_iter().map(|r| (r.name, r.line)).collect()
    }

    #[test]
    fn prompt_states_the_format_and_problem() {
        let p = repos_prompt("  parse TOML in Rust ");
        assert!(p.contains("solve this problem: parse TOML in Rust\n"));
        assert!(p.contains("owner/repo | https://github.com/owner/repo | one line"));
        assert!(p.contains("up to 8"));
        assert!(p.contains("MIT"));
    }

    #[test]
    fn strict_format() {
        let a = "toml-rs/toml | https://github.com/toml-rs/toml | TOML parser and serializer\n\
                 BurntSushi/ripgrep | https://github.com/BurntSushi/ripgrep | fast grep";
        let repos = parse_repos(a);
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].name, "toml-rs/toml");
        assert_eq!(repos[0].url, "https://github.com/toml-rs/toml");
        assert_eq!(repos[0].line, "TOML parser and serializer");
        assert_eq!(repos[1].line, "fast grep");
    }

    #[test]
    fn markdown_bullets_bold_links_and_dashes() {
        let a = "Here are some options:\n\n\
                 * **toml-rs/toml** - [https://github.com/toml-rs/toml](https://github.com/toml-rs/toml) - TOML for serde\n\
                 1. **[ratatui](https://github.com/ratatui/ratatui)** — terminal UIs (MIT)\n\
                 - `tokio-rs/tokio`: https://github.com/tokio-rs/tokio.git: async runtime\n\
                 • crossterm-rs/crossterm – https://github.com/crossterm-rs/crossterm – terminal control.";
        assert_eq!(
            names(a),
            vec![
                ("toml-rs/toml".into(), "TOML for serde".into()),
                ("ratatui/ratatui".into(), "terminal UIs (MIT)".into()),
                ("tokio-rs/tokio".into(), "async runtime".into()),
                ("crossterm-rs/crossterm".into(), "terminal control.".into()),
            ]
        );
    }

    #[test]
    fn keeps_only_repo_urls_and_dedups() {
        let a = "https://github.com/topics/rust | topic page\n\
                 https://github.com/onlyowner\n\
                 see https://gitlab.com/a/b | not github\n\
                 a/b | https://github.com/a/b | first\n\
                 A/B | https://github.com/A/B/tree/main | again\n\
                 no url at all\n\
                 https://github.com/orgs/x/repo then https://github.com/c/d | second";
        assert_eq!(
            names(a),
            vec![("a/b".into(), "first".into()), ("c/d".into(), "second".into())]
        );
        let repos = parse_repos("1. **toml**: TOML parser (https://github.com/toml-rs/toml)");
        assert_eq!(repos[0].line, "toml: TOML parser");
        assert_eq!(parse_repos(""), Vec::new());
    }
}
