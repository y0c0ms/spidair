//! Guards for the spidair engine, run around tool calls.
//!
//! - [`check`] takes a Pi tool call (`bash`, `read`, `grep`, `edit`, ...) before it runs and returns a
//!   [`Verdict`]: allow it, or block it with a rule id and a short reason for the model. It blocks commands that
//!   destroy work or data (`git reset --hard`, `git push --force`, `rm -rf` outside the working directory,
//!   `find -delete`, device writes) also when they are wrapped (`sudo`, `bash -c`, `xargs`, `python -c`), and
//!   calls that would show secrets (`.env` and key files, `~/.ssh`, environment dumps).
//! - [`Redactor`]: secret redaction of text before it is shown or sent to a model.
//! - [`SentMessages`]: the conversation as sent to the provider; sent messages are never redacted again.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod command;
mod encodings;
mod gitleaks;
pub mod learned;
mod pem;
pub mod redact;
mod sent;
mod settings;

pub use command::{
    Context, NamedPath, RuleClass, Verdict, check, check_noting, named_paths, referenced_dirs, rule_class,
    takes_everything,
};
pub use gitleaks::rules_compiled;
pub use redact::Redactor;
pub use sent::SentMessages;
pub use settings::{GuardSettings, Mode, may_loosen};
