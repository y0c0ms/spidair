//! The page the OAuth callback servers answer the browser with: the provider logins ([`crate::oauth`],
//! [`crate::google_oauth`]) and the MCP server login ([`crate::mcp_auth`]) all render it here, so a sign-in ends on
//! the same page however it was made. It is Pi's (`utils/oauth-page.js`, with the spidair spider in place of Pi's
//! logo) and pi-mcp-adapter's `mcp-callback-server.ts` page in one: dark, centred, the app named in the tab, and
//! nothing loaded from the network — the logo sits in [the template](oauth_page.html), which `include_str!` puts in
//! the binary.

/// The app the page names in its browser tabs.
const APP: &str = "spidair";

/// The page with the logo in it, read at build time.
const TEMPLATE: &str = include_str!("oauth_page.html");

/// The page with `heading` in the tab (`spidair — <heading>`) and on it, `message` as its text and `details` under it
/// (all escaped): what an authorization server said goes there.
pub(crate) fn page(heading: &str, message: &str, details: Option<&str>) -> String {
    let details = details.map_or_else(String::new, |d| format!("<div class=\"details\">{}</div>", escape(d)));
    TEMPLATE
        .replace("{{TITLE}}", &escape(&format!("{APP} — {heading}")))
        .replace("{{HEADING}}", &escape(heading))
        .replace("{{MESSAGE}}", &escape(message))
        .replace("{{DETAILS}}", &details)
}

/// The page of a finished MCP sign-in (pi-mcp-adapter's `htmlSuccess`).
pub(crate) fn success() -> String {
    page(
        "Authorization Successful",
        &format!("You can close this window and return to {APP}."),
        None,
    )
}

/// The page of a sign-in the authorization server refused: `error` (its `error_description` when it sent one) is
/// shown as it came, escaped.
pub(crate) fn failure(error: &str) -> String {
    page(
        "Authorization Failed",
        &format!("Something went wrong during authorization. You can close this window and try again from {APP}."),
        Some(error),
    )
}

/// The page of a request that is not the redirect the login waits for.
pub(crate) fn not_found() -> String {
    page(
        "Not Found",
        &format!("This is not the sign-in redirect {APP} is waiting for."),
        None,
    )
}

/// An HTTP/1.1 response carrying `body` as UTF-8 HTML; the connection closes with it.
pub(crate) fn response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The HTML characters of `text` replaced, for wherever it goes in the template.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::{failure, not_found, page, response, success};

    #[test]
    fn a_response_is_html_in_utf8_and_counts_its_body() {
        let html = "abc";
        let text = response("200 OK", html);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert!(text.contains("Content-Type: text/html; charset=utf-8\r\n"), "{text}");
        assert!(text.contains("Content-Length: 3\r\n"), "{text}");
        assert!(text.ends_with("\r\n\r\nabc"), "{text}");
        // The length counts bytes, not characters (the em dash of a title is three of them).
        let unicode = response("200 OK", "spidair — ok");
        assert!(unicode.contains("Content-Length: 14\r\n"), "{unicode}");
    }

    #[test]
    fn the_success_page_names_spidair_and_carries_the_logo() {
        let html = success();
        assert!(html.starts_with("<!doctype html>"), "{html}");
        assert!(
            html.contains("<title>spidair — Authorization Successful</title>"),
            "{html}"
        );
        assert!(html.contains("<h1>Authorization Successful</h1>"), "{html}");
        assert!(
            html.contains("You can close this window and return to spidair."),
            "{html}"
        );
        assert!(html.contains("data-spidair=\"oauth-logo\""), "the spider is on it");
        assert!(!html.contains("{{"), "every placeholder is filled");
    }

    #[test]
    fn the_failure_page_shows_the_error_the_server_sent() {
        let html = failure("access_denied: the user said no");
        assert!(html.contains("<title>spidair — Authorization Failed</title>"), "{html}");
        assert!(html.contains("<h1>Authorization Failed</h1>"), "{html}");
        assert!(
            html.contains("<div class=\"details\">access_denied: the user said no</div>"),
            "{html}"
        );
    }

    #[test]
    fn the_error_text_is_escaped() {
        let html = failure("<script>alert('x' & \"y\")</script>");
        assert!(
            html.contains("&lt;script&gt;alert(&#39;x&#39; &amp; &quot;y&quot;)&lt;/script&gt;"),
            "{html}"
        );
        assert!(!html.contains("<script>alert"), "nothing of it is markup");
        // The heading and message are escaped too, not just the details.
        let other = page("<b>", "<i>", None);
        assert!(other.contains("<title>spidair — &lt;b&gt;</title>"), "{other}");
        assert!(
            other.contains("<h1>&lt;b&gt;</h1>") && other.contains("<p>&lt;i&gt;</p>"),
            "{other}"
        );
    }

    #[test]
    fn the_pages_load_nothing_from_the_network() {
        for html in [success(), failure("boom"), not_found()] {
            assert!(!html.contains("<script"), "no script runs");
            assert!(!html.contains("src=") && !html.contains("href="), "no fetched resource");
            assert!(!html.contains("@import") && !html.contains("url("), "no fetched style");
        }
    }

    #[test]
    fn the_404_page_says_what_the_request_was_not() {
        let html = not_found();
        assert!(html.contains("<title>spidair — Not Found</title>"), "{html}");
        assert!(html.contains("<h1>Not Found</h1>"), "{html}");
        assert!(
            html.contains("not the sign-in redirect spidair is waiting for"),
            "{html}"
        );
        assert!(
            html.contains("data-spidair=\"oauth-logo\""),
            "the same look as the other pages"
        );
    }
}
