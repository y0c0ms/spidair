//! Gives a Chrome on Windows the agent's extension. Chrome no longer takes `--load-extension`; it takes an extension over a line that
//! only the program that started it has ([`Wire`]). A company's rule that forbids it is answered there, and is written to the log.

#[cfg(windows)]
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;

#[cfg(windows)]
use spidair_desk::Wire;

/// The number of our one request.
const REQUEST: u64 = 1;

/// Whether `browser` needs the line: Edge still takes the flag.
pub(crate) fn needs_wire(browser: &Path) -> bool {
    !browser
        .file_stem()
        .is_some_and(|name| name.eq_ignore_ascii_case("msedge"))
}

/// Whether the browser is given a line: one that needs it, with the extension there, while the Browser tab is on. Without the
/// tab the browser is started as before it.
fn takes_the_wire(tab: bool, extension: &Path, browser: &Path) -> bool {
    tab && extension.is_dir() && needs_wire(browser)
}

/// Takes the flag for the extension off `args`: the browser would only complain about it.
pub(crate) fn without_flag(args: &mut Vec<String>) {
    args.retain(|arg| !arg.starts_with("--load-extension="));
}

/// The arguments of a browser that gets the agent's extension over a line of its own, and that line; as they are for one that
/// needs none.
#[cfg(windows)]
pub(crate) fn with_wire(
    mut args: Vec<String>,
    tab: bool,
    extension: &Path,
    browser: &Path,
) -> Result<(Vec<String>, Option<Wire>), String> {
    if !takes_the_wire(tab, extension, browser) {
        return Ok((args, None));
    }
    let wire = Wire::new().map_err(|e| format!("The browser's line could not be made: {e}"))?;
    without_flag(&mut args);
    args.extend(wire.args());
    Ok((args, Some(wire)))
}

/// The request to load the unpacked extension in `dir`. A zero byte ends each message.
fn request(dir: &Path) -> Vec<u8> {
    let message = serde_json::json!({
        "id": REQUEST,
        "method": "Extensions.loadUnpacked",
        "params": { "path": dir },
    });
    let mut bytes = message.to_string().into_bytes();
    bytes.push(0);
    bytes
}

/// What a message of the browser says about our request: `None` when it is about something else, the reason when it refused.
fn answer(message: &[u8]) -> Option<Result<(), String>> {
    let message: serde_json::Value = serde_json::from_slice(message).ok()?;
    (message.get("id")?.as_u64()? == REQUEST).then_some(())?;
    Some(match message.get("error") {
        Some(error) => Err(error
            .get("message")
            .and_then(|text| text.as_str())
            .unwrap_or("no reason")
            .to_owned()),
        None => Ok(()),
    })
}

/// Loads the extension over the line of a browser that was just started, and keeps the line: the browser ends without it.
#[cfg(windows)]
pub(crate) fn load(wire: Wire, extension: &Path, log: &Path) {
    let (mut to, from) = wire.connected();
    let (request, log) = (request(extension), log.to_owned());
    let talk = move || {
        if to.write_all(&request).is_err() {
            return;
        }
        for message in BufReader::new(from).split(0).map_while(Result::ok) {
            if let Some(Err(why)) = answer(&message)
                && let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(&log)
            {
                writeln!(log, "spidair: the browser does not take the agent's extension: {why}").ok();
            }
        }
        drop(to);
    };
    // Without the thread the browser ends, which its tab says.
    std::thread::Builder::new()
        .name("spidair-browser-wire".into())
        .spawn(talk)
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_gets_the_extension_over_the_line_and_edge_by_its_flag() {
        assert!(needs_wire(Path::new("/b/chrome.exe")) && !needs_wire(Path::new("/b/MSEdge.exe")));
        let mut args = vec!["--a".to_owned(), "--load-extension=/x".to_owned(), "--b".to_owned()];
        without_flag(&mut args);
        assert_eq!(args, ["--a", "--b"]);
    }

    #[test]
    fn without_the_browser_tab_no_browser_gets_a_line() {
        let extension = tempfile::tempdir().unwrap();
        let chrome = Path::new("/b/chrome.exe");
        assert!(takes_the_wire(true, extension.path(), chrome));
        assert!(!takes_the_wire(false, extension.path(), chrome));
        assert!(!takes_the_wire(true, Path::new("/none"), chrome));
        assert!(!takes_the_wire(true, extension.path(), Path::new("/b/msedge.exe")));
    }

    #[test]
    fn the_request_names_the_folder_and_ends_with_a_zero() {
        let request = request(Path::new("/some \"where\""));
        let (end, message) = request.split_last().unwrap();
        assert_eq!(*end, 0);
        let message: serde_json::Value = serde_json::from_slice(message).unwrap();
        assert_eq!(message["method"], "Extensions.loadUnpacked");
        assert_eq!(message["params"]["path"], "/some \"where\"");
    }

    #[test]
    fn a_refusal_gives_its_reason() {
        assert_eq!(answer(br#"{"id":1,"result":{"id":"abc"}}"#), Some(Ok(())));
        let refused = br#"{"id":1,"error":{"code":-32000,"message":"blocked by policy"}}"#;
        assert_eq!(answer(refused), Some(Err("blocked by policy".to_owned())));
        for other in [
            &br#"{"method":"Target.created"}"#[..],
            br#"{"id":2,"error":{}}"#,
            b"no json",
        ] {
            assert_eq!(answer(other), None);
        }
    }
}
