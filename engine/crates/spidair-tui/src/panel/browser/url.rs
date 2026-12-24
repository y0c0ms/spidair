//! The browser's URL bar: [`normalize`] turns what the operator typed into a URL the view may open, and [`UrlLine`] is
//! the editable line in the header. Pure: no terminal, no view.

use crate::panel::settings::DEFAULT_SEARCH_URL;

/// Turns typed text into the URL to navigate to. Text with an `http://` or `https://` scheme is kept, and so is
/// `about:blank`. Host-like text (a dot, `localhost`, `host:port`, an IP) gets `https://`. Anything else (a bare word, or
/// text with whitespace) becomes a search: `search_url` with its `{query}` replaced by the percent-encoded text (see
/// [`search_template`] for the fallback). Any other scheme is an error, which is the line's message.
pub(super) fn normalize(input: &str, search_url: &str) -> Result<String, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err("type a URL".to_owned());
    }
    if text.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".to_owned());
    }
    if let Some(scheme) = scheme_of(text) {
        let web = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
        let has_slashes = text.get(scheme.len()..).is_some_and(|rest| rest.starts_with("://"));
        return if web && has_slashes && !text.chars().any(char::is_whitespace) {
            Ok(text.to_owned())
        } else if web && has_slashes {
            Err("a URL has no spaces".to_owned())
        } else {
            Err("only http, https and about:blank can be opened".to_owned())
        };
    }
    if !text.chars().any(char::is_whitespace) && host_like(text) {
        return Ok(format!("https://{text}"));
    }
    Ok(search_template(search_url).replace("{query}", &percent_encode(text)))
}

/// The search URL template to use: `template` when it is an `http(s)` URL with a `{query}` placeholder, else
/// [`DEFAULT_SEARCH_URL`].
pub(super) fn search_template(template: &str) -> &str {
    let lower = template.trim_start().to_ascii_lowercase();
    let web = lower.starts_with("http://") || lower.starts_with("https://");
    if web && template.contains("{query}") {
        template.trim()
    } else {
        DEFAULT_SEARCH_URL
    }
}

/// Whether scheme-less `text` (no whitespace) reads as an address: its host (before the first `/`, `?` or `#`, without
/// userinfo and port) is `localhost`, a bracketed IPv6 address, or has a dot between non-empty labels (a domain, an IPv4
/// address). A bare word is not.
fn host_like(text: &str) -> bool {
    let authority = text.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit_once('@').map_or(authority, |(_, rest)| rest);
    let host = if authority.starts_with('[') {
        return authority.contains(']');
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        host
    } else {
        authority
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // A port makes a bare word an address too (`devbox:8080`).
    if authority.len() != host.len() && !host.is_empty() && !host.contains('.') {
        return true;
    }
    host.contains('.') && host.split('.').all(|label| !label.is_empty())
}

/// `text` percent-encoded as a URL query value: every UTF-8 byte but the unreserved ones (`A-Z a-z 0-9 - . _ ~`) as
/// `%XX`.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            for nibble in [byte >> 4, byte & 0xF] {
                out.push(
                    char::from_digit(u32::from(nibble), 16)
                        .unwrap_or('0')
                        .to_ascii_uppercase(),
                );
            }
        }
    }
    out
}

/// The scheme of `text` when it has one. `host:port` (`localhost:3000`, `example.com:8080`) is not a scheme: the part
/// after the colon is a port. Anything else before a colon (`javascript:`, `mailto:`, `about:`) is.
fn scheme_of(text: &str) -> Option<&str> {
    let (head, rest) = text.split_once(':')?;
    let mut chars = head.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return None;
    }
    let port_like = rest.starts_with(|c: char| c.is_ascii_digit()) && !rest.starts_with("//");
    if port_like {
        return None;
    }
    Some(head)
}

/// The editable URL line: its text, the cursor (a character index), and the message of the last refused entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlLine {
    chars: Vec<char>,
    cursor: usize,
    error: Option<String>,
}

impl UrlLine {
    /// A line with `url` as its text and the cursor at the end.
    pub fn new(url: &str) -> Self {
        let chars: Vec<char> = url.chars().collect();
        let cursor = chars.len();
        Self {
            chars,
            cursor,
            error: None,
        }
    }

    /// The text as typed.
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    /// The cursor, as a character index.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The message of the last refused entry, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Shows `message` until the next edit.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
    }

    /// Inserts `text` at the cursor. Control characters (a newline in a paste) are dropped.
    pub fn insert(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
        self.error = None;
    }

    /// Deletes the character before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
            self.error = None;
        }
    }

    /// Deletes the character under the cursor.
    pub fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
            self.error = None;
        }
    }

    /// Moves the cursor one character left.
    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    /// Moves the cursor one character right.
    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.chars.len());
    }

    /// Moves the cursor to the start.
    pub fn home(&mut self) {
        self.cursor = 0;
    }

    /// Moves the cursor to the end.
    pub fn end(&mut self) {
        self.cursor = self.chars.len();
    }

    /// Empties the line and puts the cursor at the start (Ctrl+U), as the prompt's own line does.
    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
        self.error = None;
    }

    /// The part of the text that fits `width` columns with the cursor on it, and the cursor's column in that part.
    pub fn visible(&self, width: usize) -> (String, usize) {
        if width == 0 {
            return (String::new(), 0);
        }
        // The window ends just after the cursor, so the cursor's column is always inside it.
        let start = (self.cursor + 1).saturating_sub(width);
        let end = (start + width).min(self.chars.len());
        (self.chars[start..end].iter().collect(), self.cursor - start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = DEFAULT_SEARCH_URL;

    fn go(text: &str) -> Result<String, String> {
        normalize(text, DEFAULT)
    }

    #[test]
    fn host_like_text_gets_https() {
        assert_eq!(go("example.com/shop").as_deref(), Ok("https://example.com/shop"));
        assert_eq!(go("  localhost:3000  ").as_deref(), Ok("https://localhost:3000"));
        assert_eq!(go("localhost").as_deref(), Ok("https://localhost"));
        assert_eq!(go("example.com:8080/x").as_deref(), Ok("https://example.com:8080/x"));
        assert_eq!(go("devbox:8080").as_deref(), Ok("https://devbox:8080"));
        assert_eq!(go("203.0.113.1").as_deref(), Ok("https://203.0.113.1"));
        assert_eq!(go("[::1]:8080/a").as_deref(), Ok("https://[::1]:8080/a"));
        assert_eq!(go("user@host.test/x").as_deref(), Ok("https://user@host.test/x"));
    }

    #[test]
    fn web_schemes_and_about_blank_are_kept() {
        assert_eq!(go("http://a.test/").as_deref(), Ok("http://a.test/"));
        assert_eq!(go("HTTPS://a.test").as_deref(), Ok("HTTPS://a.test"));
        assert_eq!(go("about:blank").as_deref(), Ok("about:blank"));
        assert_eq!(go("ABOUT:BLANK").as_deref(), Ok("about:blank"));
        assert_eq!(go("http://a b.test"), Err("a URL has no spaces".to_owned()));
    }

    #[test]
    fn other_schemes_are_refused() {
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,x",
            "mailto:a@b.test",
            "about:srcdoc",
            "http:example.com",
            "ftp://a.test",
        ] {
            assert_eq!(
                go(bad),
                Err("only http, https and about:blank can be opened".to_owned()),
                "{bad}"
            );
        }
        assert_eq!(go("   "), Err("type a URL".to_owned()));
    }

    #[test]
    fn a_bare_word_or_text_with_spaces_is_a_search() {
        assert_eq!(go("rust").as_deref(), Ok("https://duckduckgo.com/?q=rust"));
        assert_eq!(
            go("what is rust?").as_deref(),
            Ok("https://duckduckgo.com/?q=what%20is%20rust%3F")
        );
        assert_eq!(go("a b.test").as_deref(), Ok("https://duckduckgo.com/?q=a%20b.test"));
        assert_eq!(go("hello.").as_deref(), Ok("https://duckduckgo.com/?q=hello."));
        assert_eq!(
            go("margin:10px").as_deref(),
            Ok("https://duckduckgo.com/?q=margin%3A10px"),
            "what follows the colon is no port"
        );
    }

    #[test]
    fn search_encodes_utf8_and_uses_the_template() {
        assert_eq!(
            normalize("café ☕", "https://s.test/find/{query}/x").as_deref(),
            Ok("https://s.test/find/caf%C3%A9%20%E2%98%95/x")
        );
        assert_eq!(
            normalize("a&b=c", "http://s.test/?q={query}&safe=1").as_deref(),
            Ok("http://s.test/?q=a%26b%3Dc&safe=1")
        );
    }

    #[test]
    fn a_bad_template_falls_back_to_the_default() {
        for bad in [
            "",
            "https://s.test/?q=",
            "ftp://s.test/{query}",
            "javascript:{query}",
            "s.test/{query}",
        ] {
            assert_eq!(search_template(bad), DEFAULT, "{bad:?}");
            assert_eq!(normalize("x y", bad).as_deref(), Ok("https://duckduckgo.com/?q=x%20y"));
        }
        assert_eq!(search_template("HTTPS://s.test/{query}"), "HTTPS://s.test/{query}");
    }

    #[test]
    fn edit_line_inserts_deletes_and_moves() {
        let mut line = UrlLine::new("abc");
        assert_eq!(line.cursor(), 3);
        line.insert("d\n");
        assert_eq!(line.text(), "abcd", "control characters are dropped");
        line.left();
        line.left();
        line.backspace();
        assert_eq!((line.text().as_str(), line.cursor()), ("acd", 1));
        line.delete();
        assert_eq!(line.text(), "ad");
        line.home();
        line.delete();
        assert_eq!(line.text(), "d");
        line.end();
        line.right();
        assert_eq!(line.cursor(), 1, "the cursor stops at the end");
        line.backspace();
        line.backspace();
        assert_eq!(line.text(), "", "backspace at the start is a no-op");
    }

    #[test]
    fn the_end_key_goes_after_the_last_character_where_delete_does_nothing() {
        let mut line = UrlLine::new("a.test");
        line.home();
        line.end();
        assert_eq!(line.cursor(), 6);
        line.delete();
        assert_eq!((line.text().as_str(), line.cursor()), ("a.test", 6));
    }

    #[test]
    fn edit_clears_the_error() {
        let mut line = UrlLine::new("x");
        line.set_error("nope");
        assert_eq!(line.error(), Some("nope"));
        line.insert("y");
        assert_eq!(line.error(), None);
    }

    #[test]
    fn visible_keeps_the_cursor_on_screen() {
        let mut line = UrlLine::new("0123456789");
        assert_eq!(
            line.visible(4),
            ("789".to_owned(), 3),
            "the cursor at the end, in the blank after the text"
        );
        line.home();
        assert_eq!(line.visible(4), ("0123".to_owned(), 0));
        line.right();
        line.right();
        line.right();
        line.right();
        assert_eq!(line.visible(4), ("1234".to_owned(), 3));
        assert_eq!(line.visible(20), ("0123456789".to_owned(), 4));
        assert_eq!(line.visible(0), (String::new(), 0));
    }
}
