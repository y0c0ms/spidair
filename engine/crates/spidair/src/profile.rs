//! The run profile, resolved once per launch (Node's `lib/profiles.mjs` `resolveProfileName`).
//!
//! The name comes from `--profile`, else `SPIDAIR_PROFILE` (empty is unset), else `interactive` (Node's
//! `resolveProfileName`). `auto` is never the default: when named, it is `headless` for a non-interactive run (print
//! mode, `--mode json` or `--mode rpc`) whose stdin is not a terminal, and `interactive` otherwise. `interactive` and
//! `headless` name themselves. Any other name is a launch error.

use std::io::IsTerminal;

use clap::{CommandFactory, error::ErrorKind};

use crate::args::{Args, Mode};
use crate::config::{Env, PROFILE_VAR};

/// The default profile: the full extension set, no headless defaults.
pub(crate) const INTERACTIVE: &str = "interactive";
/// The profile with no UI: `-p`, scripts, the benchmark and the children of a non-interactive parent.
pub(crate) const HEADLESS: &str = "headless";
/// Picks `headless` or `interactive` by the mode and the terminal, when named explicitly. Never a stored profile.
pub(crate) const AUTO: &str = "auto";

/// The names a launch accepts, in the order the error message lists them.
const NAMES: [&str; 3] = [INTERACTIVE, HEADLESS, AUTO];

/// True for a run that does not take its prompts from a terminal: print mode, or `--mode json` or `--mode rpc`.
pub(crate) fn non_interactive(args: &Args) -> bool {
    args.print_mode() || args.mode == Some(Mode::Rpc)
}

/// The profile of this launch: the flag over the environment over `interactive`, with an explicit `auto` resolved by
/// the mode and the terminal. `flag` and `env` are the raw values; an empty `env` counts as unset. Returns the
/// resolved name, or an error that names the valid values.
pub(crate) fn resolve(
    flag: Option<&str>,
    env: Option<&str>,
    non_interactive: bool,
    stdin_is_tty: bool,
) -> Result<&'static str, String> {
    let raw = flag.or(env.filter(|v| !v.is_empty())).unwrap_or(INTERACTIVE);
    match raw {
        HEADLESS => Ok(HEADLESS),
        AUTO if non_interactive && !stdin_is_tty => Ok(HEADLESS),
        INTERACTIVE | AUTO => Ok(INTERACTIVE),
        other => Err(format!("unknown profile \"{other}\": use {}", NAMES.join(", "))),
    }
}

/// The resolved profile of this launch, from the parsed arguments and the process environment.
pub(crate) fn resolve_launch(args: &Args, env: &Env) -> Result<&'static str, String> {
    let variable = env.get(PROFILE_VAR);
    resolve(
        args.profile_flag.as_deref(),
        variable.as_deref(),
        non_interactive(args),
        std::io::stdin().is_terminal(),
    )
}

/// Exits with a usage error (status 2) when the profile does not resolve; otherwise sets `args.profile`.
pub(crate) fn settle(args: &mut Args, env: &Env) {
    match resolve_launch(args, env) {
        Ok(name) => args.profile = Some(name.to_owned()),
        Err(message) => Args::command().error(ErrorKind::InvalidValue, message).exit(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("spidair").chain(args.iter().copied())).unwrap()
    }

    /// What an explicit `auto` gives: headless for a non-interactive run whose stdin is not a terminal.
    fn auto_for(non_interactive: bool, tty: bool) -> &'static str {
        if non_interactive && !tty { HEADLESS } else { INTERACTIVE }
    }

    /// The resolution of the command line `args`, with the variable `env` (None: unset) and the stdin terminal `tty`.
    fn run(args: &[&str], env: Option<&str>, tty: bool) -> Result<&'static str, String> {
        let parsed = parse(args);
        resolve(parsed.profile_flag.as_deref(), env, non_interactive(&parsed), tty)
    }

    /// Print mode, json mode, rpc mode, and a plain run with a prompt. Only the first three are non-interactive.
    const MODES: [(&[&str], bool); 4] = [
        (&["-p", "hi"], true),
        (&["--mode", "json"], true),
        (&["--mode", "rpc"], true),
        (&["hello"], false),
    ];

    /// The same command line with `--profile <name>` added.
    fn with_flag<'a>(mode: &[&'a str], name: &'a str) -> Vec<&'a str> {
        mode.iter().copied().chain(["--profile", name]).collect()
    }

    #[test]
    fn unset_and_empty_variable_resolve_to_interactive() {
        for tty in [true, false] {
            for (mode, _) in MODES {
                assert_eq!(run(mode, None, tty), Ok(INTERACTIVE), "unset, {mode:?}, tty {tty}");
                assert_eq!(run(mode, Some(""), tty), Ok(INTERACTIVE), "empty, {mode:?}, tty {tty}");
            }
        }
    }

    #[test]
    fn explicit_auto_is_headless_only_for_a_non_interactive_run_without_a_terminal() {
        for (mode, non_interactive) in MODES {
            for tty in [true, false] {
                let want = auto_for(non_interactive, tty);
                assert_eq!(
                    run(mode, Some("auto"), tty),
                    Ok(want),
                    "variable auto, {mode:?}, tty {tty}"
                );
                assert_eq!(
                    run(&with_flag(mode, "auto"), None, tty),
                    Ok(want),
                    "flag auto, {mode:?}, tty {tty}"
                );
            }
        }
    }

    #[test]
    fn explicit_names_hold_in_every_mode_and_terminal() {
        for (mode, _) in MODES {
            for tty in [true, false] {
                assert_eq!(
                    run(&with_flag(mode, "interactive"), None, tty),
                    Ok(INTERACTIVE),
                    "{mode:?}, tty {tty}"
                );
                assert_eq!(
                    run(&with_flag(mode, "headless"), None, tty),
                    Ok(HEADLESS),
                    "{mode:?}, tty {tty}"
                );
                assert_eq!(
                    run(mode, Some("interactive"), tty),
                    Ok(INTERACTIVE),
                    "{mode:?}, tty {tty}"
                );
                assert_eq!(run(mode, Some("headless"), tty), Ok(HEADLESS), "{mode:?}, tty {tty}");
            }
        }
    }

    #[test]
    fn the_flag_wins_over_the_variable() {
        assert_eq!(
            run(&["--profile", "interactive"], Some("headless"), false),
            Ok(INTERACTIVE)
        );
        assert_eq!(run(&["--profile", "headless"], Some("interactive"), true), Ok(HEADLESS));
        assert_eq!(run(&["--profile", "auto"], Some("headless"), true), Ok(INTERACTIVE));
        assert_eq!(
            run(&["-p", "hi", "--profile", "auto"], Some("interactive"), false),
            Ok(HEADLESS)
        );
        assert_eq!(
            run(&["--profile", "auto"], Some("bogus"), true),
            Ok(INTERACTIVE),
            "the flag ignores a bad variable"
        );
    }

    #[test]
    fn bad_names_are_errors_that_name_the_choices() {
        let want = |name: &str| format!(r#"unknown profile "{name}": use interactive, headless, auto"#);
        assert_eq!(run(&["--profile", "quiet"], None, true), Err(want("quiet")));
        assert_eq!(
            run(&["--profile", "quiet"], Some("headless"), false),
            Err(want("quiet"))
        );
        assert_eq!(run(&[], Some("quiet"), true), Err(want("quiet")));
        assert_eq!(run(&["-p", "x"], Some("subagent"), false), Err(want("subagent")));
        assert_eq!(
            run(&["--profile", ""], Some("headless"), false),
            Err(want("")),
            "an empty flag is a name, not unset"
        );
        assert_eq!(
            run(&["--profile", "Headless"], None, true),
            Err(want("Headless")),
            "names are exact"
        );
    }

    #[test]
    fn non_interactive_is_print_json_or_rpc() {
        assert!(non_interactive(&parse(&["-p", "hi"])));
        assert!(non_interactive(&parse(&["--print"])));
        assert!(non_interactive(&parse(&["--mode", "json"])));
        assert!(non_interactive(&parse(&["--mode", "rpc"])));
        assert!(!non_interactive(&parse(&["--model", "x"])));
        assert!(!non_interactive(&parse(&["--mode", "text"])));
        assert!(
            !non_interactive(&parse(&["--", "-p"])),
            "after -- the words are the prompt"
        );
    }
}
