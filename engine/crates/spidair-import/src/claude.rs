//! Claude Code: installed when `~/.claude/` exists or `claude` is on PATH. Its token and credentials files are
//! never opened; the only offer is a fresh sign-in here.

use crate::{Found, Harness, HarnessId, ImportError, Offer, Paths};

#[expect(clippy::unnecessary_wraps, reason = "same signature as the readers that can fail")]
pub(crate) fn read(paths: &Paths) -> Result<Found, ImportError> {
    let mut source: Vec<_> = paths.claude_dirs().into_iter().filter(|d| d.is_dir()).collect();
    if let Some(bin) = paths.on_path("claude") {
        source.push(bin);
    }
    if source.is_empty() {
        return Ok(Found::NotInstalled);
    }
    let offer = Offer::SignIn {
        provider: "anthropic".into(),
        label: "Sign in to Anthropic (Claude Pro/Max) in the browser".into(),
    };
    Ok(Found::Installed(Harness {
        id: HarnessId::ClaudeCode,
        rows: Vec::new(),
        offers: vec![offer],
        source,
    }))
}
