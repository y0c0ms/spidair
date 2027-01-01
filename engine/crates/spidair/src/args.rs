//! Command line arguments (the subset of Pi's `cli/args.js` the engine supports so far).

use std::path::PathBuf;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum, error::ErrorKind};

use semver::Version;
use spidair_budget::{parse_cost, parse_tokens};

use crate::ext_port::PortArgs;

/// `--max-tokens` and `--session-max-tokens`: `500k`, `2M`, `1.5M`.
fn token_count(text: &str) -> Result<u64, String> {
    parse_tokens(text).map_err(|e| e.to_string())
}

/// `--max-cost` and `--session-max-cost`: `$1.50` or `1.5`.
fn dollars(text: &str) -> Result<f64, String> {
    parse_cost(text).map_err(|e| e.to_string())
}

/// Output mode: text and json for print mode; rpc serves JSON-lines commands on stdin (Pi's `--mode rpc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub(crate) enum Mode {
    /// The answer as text.
    #[default]
    Text,
    /// Every agent event as one JSON line.
    Json,
    /// Commands on stdin, responses and events on stdout, one JSON object per line.
    Rpc,
}

/// Flags the subagent runner passes to its child process (`docs/engine/subagents.md`, "Child contract").
#[derive(Debug, Clone, Copy, Default, clap::Args)]
pub(crate) struct ChildFlags {
    /// Accepted for Pi compatibility; the engine loads no skills, so this changes nothing.
    #[arg(long)]
    pub(crate) no_skills: bool,
    /// Do not load project context files (AGENTS.md, CLAUDE.md).
    #[arg(long)]
    pub(crate) no_context_files: bool,
}

/// Budget flags. The run flags limit each prompt, the session flags all prompts together. Each one overrides the
/// matching `budget` settings field; a flag that is not given keeps the setting.
#[derive(Debug, Clone, Default, clap::Args)]
pub(crate) struct BudgetFlags {
    /// Most model turns (requests) per run.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub(crate) max_turns: Option<u32>,
    /// Most tokens per run: input, output and cache writes (`500k`, `2M`).
    #[arg(long, value_name = "N", value_parser = token_count)]
    pub(crate) max_tokens: Option<u64>,
    /// Most dollars per run (`$1.50`).
    #[arg(long, value_name = "USD", value_parser = dollars)]
    pub(crate) max_cost: Option<f64>,
    /// Most model turns over the whole session.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub(crate) session_max_turns: Option<u32>,
    /// Most tokens over the whole session (`500k`, `2M`).
    #[arg(long, value_name = "N", value_parser = token_count)]
    pub(crate) session_max_tokens: Option<u64>,
    /// Most dollars over the whole session (`$1.50`).
    #[arg(long, value_name = "USD", value_parser = dollars)]
    pub(crate) session_max_cost: Option<f64>,
}

/// spidair: a coding agent.
///
/// Without a subcommand the words are the prompt, as before (`spidair fix the bug`). A prompt whose first word is
/// `ext`, `mcp` or `send` is read as that subcommand: start it with a flag instead (`spidair -p ext ...`).
#[derive(Debug, Parser)]
#[command(name = "spidair", version = crate::version_string(), about, args_conflicts_with_subcommands = true)]
#[expect(clippy::struct_excessive_bools, reason = "one bool per switch on the command line")]
pub(crate) struct Args {
    /// Answer the prompt (and piped stdin) and exit, instead of the interactive line mode.
    #[arg(short, long)]
    pub(crate) print: bool,
    /// Model as `provider/id` (or `id` with --provider).
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Provider of the model.
    #[arg(long)]
    pub(crate) provider: Option<String>,
    /// Thinking level: off, minimal, low, medium, high, xhigh, max.
    #[arg(long)]
    pub(crate) thinking: Option<spidair_types::ThinkingLevel>,
    /// Tool approval mode: ask, cached, write or yolo. Without it: `approval.mode` in settings.json, else yolo.
    #[arg(long, value_name = "MODE", value_parser = <spidair_approve::Mode as std::str::FromStr>::from_str)]
    pub(crate) approve: Option<spidair_approve::Mode>,
    /// Continue the most recent session of this directory.
    #[arg(short = 'c', long = "continue")]
    pub(crate) resume: bool,
    /// Open this session file (created when missing), or the session with this id or a unique id prefix of at least
    /// six characters, in this folder or any other. An unknown id is an error.
    #[arg(long, value_name = "PATH|ID", conflicts_with = "resume")]
    pub(crate) session: Option<PathBuf>,
    /// Open the session and exit: the write-ahead check a restart candidate runs (hidden; `restart_engine` starts it).
    #[arg(long, hide = true)]
    pub(crate) restart_preflight: bool,
    /// The launcher's hand-over file, from `SPIDAIR_LAUNCHER_HANDOVER` (set by `lib.rs` at start, not a flag): where a
    /// Windows restart is written (see `launcher`).
    #[arg(skip)]
    pub(crate) launcher_handover: Option<PathBuf>,
    /// Do not write a session file.
    #[arg(long, conflicts_with_all = ["resume", "session"])]
    pub(crate) no_session: bool,
    /// Output mode of print mode (json implies print mode); rpc takes its prompts from stdin.
    #[arg(long, value_enum)]
    pub(crate) mode: Option<Mode>,
    /// Replace the system prompt with this text (used by subagent runs).
    #[arg(long, allow_hyphen_values = true, conflicts_with = "append_system_prompt")]
    pub(crate) system_prompt: Option<String>,
    /// Add this text after the default system prompt.
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) append_system_prompt: Option<String>,
    /// Only these tools, comma-separated: built-in names, `job` (offered only when listed), `subagent` and
    /// `contact_supervisor` (offered by rpc mode at this depth). Unknown names are an error; all tools when absent.
    #[arg(long, value_delimiter = ',')]
    pub(crate) tools: Option<Vec<String>>,
    /// Flags of the subagent runner's child command.
    #[command(flatten)]
    pub(crate) child: ChildFlags,
    /// Start in plan mode: edits and writes are refused until the plan is approved (`planMode` in settings).
    #[arg(long)]
    pub(crate) plan: bool,
    /// The run profile: `interactive`, `headless` or `auto`. Without it: `SPIDAIR_PROFILE`, else `interactive`.
    #[arg(long = "profile", value_name = "NAME")]
    pub(crate) profile_flag: Option<String>,
    /// The resolved profile (`interactive` or `headless`), set by the launch from `profile_flag`, the environment and
    /// the mode (see `profile.rs`). Not a flag.
    #[arg(skip)]
    pub(crate) profile: Option<String>,
    /// Why the run stayed in this folder and not in the one its session records: a notice in the interactive mode, a line on
    /// stderr in the others. Set by `session_folder::enter`, not a flag.
    #[arg(skip)]
    pub(crate) folder_notice: Option<String>,
    /// The folder an imported session records, when the interactive start is to ask before the run moves there. Set by
    /// `session_folder::enter`, not a flag.
    #[arg(skip)]
    pub(crate) folder_question: Option<PathBuf>,
    /// Turn, token and cost budgets.
    #[command(flatten)]
    pub(crate) budget: BudgetFlags,
    /// Developer subcommands (no subcommand: the prompt below).
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
    /// The prompt.
    pub(crate) messages: Vec<String>,
}

/// Subcommands of spidair.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Tooling for extensions.
    Ext {
        #[command(subcommand)]
        cmd: ExtCommand,
    },
    /// Tooling for MCP servers (`mcp.json` in the agent dir).
    Mcp {
        #[command(subcommand)]
        cmd: McpCommand,
    },
    /// Providers of the other harnesses (omp, Pi, Claude Code, `OpenCode`, Antigravity / Google Cloud).
    Providers {
        #[command(subcommand)]
        cmd: ProvidersCommand,
    },
    /// The browser view: build the `BrowserMCP` fork it needs.
    Browser {
        #[command(subcommand)]
        cmd: BrowserCommand,
    },
    /// Update spidair itself from a signed release (the terminal UI's `/update`), or roll one back.
    Update(UpdateArgs),
    /// Set up this spidair as the installed one, from the files beside it: no download, no script, no admin rights.
    ///
    /// Unpack the release archive, open a terminal in that folder and run `./spidair install` (Windows: `.\spidair.exe
    /// install`). It copies the programs to `~/.local/lib/spidair`, makes the `spidair` command in `~/.local/bin` and
    /// keeps the version before for `spidair update --rollback`. Settings, keys and sessions are not touched. From then on
    /// `spidair update` works. It does not check the files: compare the archive with `SHA384SUMS` of the release before
    /// you unpack it.
    #[command(verbatim_doc_comment)]
    Install,
    /// The choices of a picker command (`/model`, `/thinking`, `/swarm`) as JSON, for a client that shows them instead
    /// of the picker. `--list` names the commands that need a choice when sent bare.
    Choices(ChoicesArgs),
    /// Send a program's message (an alarm, a bridge, a script) to a session that runs in a terminal. It reaches the agent like
    /// a typed prompt, but it is not taken for the operator: it does not end away mode, and it cannot answer a question that is
    /// open. Exit 1: no such session runs (the running ones are listed).
    Send(SendArgs),
}

/// `spidair send`: the session, who sends, and the message.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct SendArgs {
    /// The session: its id (or the first six characters or more), its file, or its herdr pane (`w5:p3K`).
    #[arg(long, value_name = "SESSION|PANE")]
    pub(crate) to: String,
    /// The program's name, which the agent sees before the message.
    #[arg(long, value_name = "NAME", default_value = "script", value_parser = program_name)]
    pub(crate) from: String,
    /// The message; stdin when absent.
    #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
    pub(crate) text: Vec<String>,
}

/// A `--from` name: one short word, so it stays a label in front of the message.
fn program_name(text: &str) -> Result<String, String> {
    let word = text.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if word && (1..=32).contains(&text.len()) {
        Ok(text.to_owned())
    } else {
        Err("a name is 1 to 32 letters, digits, `-`, `_` or `.`".to_owned())
    }
}

/// `spidair choices`: the choices of one picker command, or the list of picker commands.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct ChoicesArgs {
    /// The command, with or without the slash (`/model`).
    #[arg(required_unless_present = "list", conflicts_with = "list")]
    pub(crate) command: Option<String>,
    /// The commands that need a choice when sent bare, and whether each one has native choices.
    #[arg(long)]
    pub(crate) list: bool,
    /// The session file whose model, thinking level and swarm mode the choices use (without it: the settings' model).
    #[arg(long, value_name = "FILE")]
    pub(crate) session: Option<PathBuf>,
}

/// `spidair update`: check, install, or roll back a release install under `~/.local/lib/spidair`.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct UpdateArgs {
    /// Report the running version and the newest stable release; change nothing.
    #[arg(long, conflicts_with_all = ["rollback", "to"])]
    pub(crate) check: bool,
    /// The release channel: only `stable` is published.
    #[arg(long, value_enum, default_value_t = UpdateChannel::Stable)]
    pub(crate) channel: UpdateChannel,
    /// Go back to the version that was active before the last update.
    #[arg(long, conflicts_with_all = ["check", "to"])]
    pub(crate) rollback: bool,
    /// Install this version (a downgrade too) instead of the newest.
    #[arg(long, value_name = "VERSION", value_parser = update_version)]
    pub(crate) to: Option<Version>,
    /// Install without asking (for scripts).
    #[arg(long)]
    pub(crate) yes: bool,
}

/// The release channel. Only stable releases are published, so `--channel stable` is the one value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum UpdateChannel {
    /// Non-draft, non-prerelease releases of `v<version>` tags.
    Stable,
}

/// A version for `--to`: `0.1.1` or `v0.1.1`.
fn update_version(text: &str) -> Result<Version, String> {
    Version::parse(text.trim().trim_start_matches('v')).map_err(|e| e.to_string())
}

/// Provider tooling.
#[derive(Debug, Subcommand)]
pub(crate) enum ProvidersCommand {
    /// Import the providers of other harnesses. Without --harness: one line per harness (what it holds, or "not
    /// installed"). With --harness: the plan, one `id  what` line each (Google: the routes and projects). With --yes:
    /// apply it to auth.json (under the lock) and models.json. Never prints a key. Exit 2: unknown harness.
    Import {
        /// omp, pi, claude, opencode or google.
        #[arg(long, value_name = "NAME")]
        harness: Option<String>,
        /// Apply the plan (all rows; Google: all routes found).
        #[arg(long, requires = "harness")]
        yes: bool,
        /// Only these row ids (Google: project ids, or the routes `subscription`, `vertex`, `core`), comma-separated.
        #[arg(long, value_delimiter = ',', requires = "harness")]
        only: Vec<String>,
        /// Replace a different key or entry that is already there (default: keep it).
        #[arg(long, requires = "harness")]
        replace: bool,
    },
}

/// Browser tooling.
#[derive(Debug, Subcommand)]
pub(crate) enum BrowserCommand {
    /// Clone the `BrowserMCP` fork at the pinned commit and build it (needs git and Node 24; no admin rights).
    Setup {
        /// Where the fork is checked out. Default: `~/src/dev/browsermcp-view` (`%USERPROFILE%\\src\\dev\\browsermcp-view`).
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// The clone URL. Default: `SPIDAIR_BROWSERMCP_REPO` (none is built in; a missing checkout needs one).
        #[arg(long, value_name = "URL")]
        repo: Option<String>,
    },
}

/// Extension tooling.
#[derive(Debug, Subcommand)]
pub(crate) enum ExtCommand {
    /// Convert a TypeScript extension into a Rust crate skeleton (runs the Node converter engine/tools/ext-port).
    Port(PortArgs),
    /// Convert a TypeScript extension into `<extensions dir>/<id>/`, list its TODO(port) lines by category and print
    /// the next steps. An npm name is not supported yet (exit 2).
    Install {
        /// The extension directory (must contain index.ts), or an npm package name.
        target: String,
        /// Print the prompt for an agent run that finishes the TODO(port) lines (starts no run).
        #[arg(long)]
        finish: bool,
    },
    /// Build the binary with the enabled user extensions linked in, and copy it next to this binary as `spidair-ext`.
    Build,
    /// List the extensions: id, version, state, source and whether they are on by default.
    List,
    /// Switch an extension on (writes the `nativeExtensions` key of settings.json).
    Enable {
        /// The extension id.
        id: String,
    },
    /// Switch an extension off (writes the `nativeExtensions` key of settings.json).
    Disable {
        /// The extension id.
        id: String,
    },
    /// Print an extension's settings, or set one key (`settings <id> <key> <value>`; the value is JSON when it
    /// parses, else a string). A set is written only when the whole object passes the extension's schema.
    Settings {
        /// The extension id.
        id: String,
        /// The settings key to set.
        #[arg(requires = "value")]
        key: Option<String>,
        /// The new value of the key.
        #[arg(allow_hyphen_values = true)]
        value: Option<String>,
    },
    /// Check the extension directories and the `nativeExtensions` config: prints one line per finding; exit 1 on errors.
    Doctor,
}

/// MCP server tooling. More subcommands go here.
#[derive(Debug, Subcommand)]
pub(crate) enum McpCommand {
    /// Log in to an OAuth HTTP server and store its token in the agent dir (`mcp-auth/<server>.json`).
    Auth {
        /// Server name, as in `mcp.json`.
        server: String,
    },
    /// List the tools of a server (or of every server) and rewrite its tool-list cache; prints the name and tool count.
    Refresh {
        /// Server name, as in `mcp.json`; every server when absent.
        server: Option<String>,
    },
}

impl Args {
    /// True for single-shot runs: `-p` or `--mode json`.
    pub(crate) fn print_mode(&self) -> bool {
        self.print || self.mode == Some(Mode::Json)
    }

    /// The checks clap cannot express: rpc mode takes no prompt argument and no `-p` (exit 2).
    pub(crate) fn check(&self) -> Result<(), clap::Error> {
        if self.mode == Some(Mode::Rpc) && (self.print || !self.messages.is_empty()) {
            let message = "--mode rpc takes no prompt and no -p: send prompts as commands on stdin";
            return Err(Self::command().error(ErrorKind::ArgumentConflict, message));
        }
        Ok(())
    }

    /// True when events are printed as JSON lines.
    pub(crate) fn json(&self) -> bool {
        self.mode == Some(Mode::Json)
    }

    /// The first prompt: piped stdin (trimmed, ignored when blank), then on the next line the prompt words (Pi's
    /// `buildInitialMessage` joins the two without a separator).
    pub(crate) fn initial_prompt(&self, stdin: Option<String>) -> Option<String> {
        let stdin = stdin.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let words = Some(self.messages.join(" ")).filter(|w| !w.is_empty());
        let parts: Vec<String> = stdin.into_iter().chain(words).collect();
        (!parts.is_empty()).then(|| parts.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("spidair").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn parses_pi_style_flags() {
        let a = parse(&["-p", "hi", "--model", "anthropic/claude", "--thinking", "high", "-c"]);
        assert!(a.print && a.resume && a.print_mode() && !a.json());
        assert_eq!(a.model.as_deref(), Some("anthropic/claude"));
        assert_eq!(a.thinking, Some(spidair_types::ThinkingLevel::High));
        assert_eq!(a.initial_prompt(Some(" ctx\n".into())).as_deref(), Some("ctx\nhi"));
        let a = parse(&["--mode", "json", "--no-session", "q"]);
        assert!(a.print_mode() && a.json() && a.no_session);
        assert_eq!(parse(&[]).initial_prompt(Some(" \n".into())), None);
        assert_eq!(parse(&["a", "b"]).initial_prompt(None).as_deref(), Some("a b"));
        assert!(Args::try_parse_from(["spidair", "-c", "--no-session"]).is_err());
        assert!(Args::try_parse_from(["spidair", "--thinking", "ultra"]).is_err());
        assert_eq!(
            parse(&["--approve", "write"]).approve,
            Some(spidair_approve::Mode::Write)
        );
        assert_eq!(parse(&[]).approve, None);
        let err = Args::try_parse_from(["spidair", "--approve", "always"])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unknown approval mode `always`") && err.contains("ask, cached, write or yolo"),
            "{err}"
        );
    }

    #[test]
    fn parses_profile_flag() {
        assert_eq!(parse(&[]).profile_flag, None);
        assert_eq!(
            parse(&["--profile", "headless"]).profile_flag.as_deref(),
            Some("headless")
        );
        assert_eq!(parse(&["--profile=auto"]).profile_flag.as_deref(), Some("auto"));
        // the resolved profile is not a flag
        assert!(Args::try_parse_from(["spidair", "--profile", "headless", "--profile-flag", "x"]).is_err());
        assert_eq!(
            parse(&["--profile", ""]).profile_flag.as_deref(),
            Some(""),
            "an empty name is rejected at launch"
        );
    }

    #[test]
    fn parses_the_update_subcommand() {
        let update = |args: &[&str]| match parse(args).command {
            Some(Command::Update(update)) => update,
            other => panic!("expected the update subcommand, got {other:?}"),
        };
        let plain = update(&["update"]);
        assert!(!plain.check && !plain.rollback && plain.to.is_none() && !plain.yes);
        assert_eq!(plain.channel, UpdateChannel::Stable);
        let check = update(&["update", "--check", "--channel", "stable"]);
        assert!(check.check);
        let rollback = update(&["update", "--rollback", "--yes"]);
        assert!(rollback.rollback && rollback.yes);
        let to = update(&["update", "--to", "v0.1.1"]);
        assert_eq!(to.to, Some(Version::new(0, 1, 1)));
        // The combinations that make no sense are refused at the parser.
        assert!(Args::try_parse_from(["spidair", "update", "--check", "--rollback"]).is_err());
        assert!(Args::try_parse_from(["spidair", "update", "--to", "0.1.1", "--check"]).is_err());
        assert!(Args::try_parse_from(["spidair", "update", "--channel", "beta"]).is_err());
        assert!(Args::try_parse_from(["spidair", "update", "--to", "latest"]).is_err());
    }

    #[test]
    fn parses_the_choices_subcommand() {
        let choices = |args: &[&str]| match parse(args).command {
            Some(Command::Choices(choices)) => choices,
            other => panic!("expected the choices subcommand, got {other:?}"),
        };
        let model = choices(&["choices", "/model", "--session", "s.jsonl"]);
        assert_eq!(model.command.as_deref(), Some("/model"));
        assert!(!model.list);
        assert_eq!(model.session, Some(PathBuf::from("s.jsonl")));
        assert!(choices(&["choices", "--list"]).list);
        // Either a command or the list, not both, and one of them.
        assert!(Args::try_parse_from(["spidair", "choices"]).is_err());
        assert!(Args::try_parse_from(["spidair", "choices", "/model", "--list"]).is_err());
    }

    #[test]
    fn parses_plan_and_budget_flags() {
        let a = parse(&[
            "--plan",
            "--max-turns",
            "3",
            "--max-tokens",
            "500k",
            "--max-cost",
            "$1.50",
        ]);
        assert!(a.plan);
        assert_eq!(a.budget.max_turns, Some(3));
        assert_eq!(a.budget.max_tokens, Some(500_000));
        assert_eq!(a.budget.max_cost, Some(1.5));
        let a = parse(&[
            "--session-max-turns",
            "9",
            "--session-max-tokens",
            "2M",
            "--session-max-cost",
            "2.25",
        ]);
        assert!(!a.plan);
        assert_eq!(a.budget.session_max_turns, Some(9));
        assert_eq!(a.budget.session_max_tokens, Some(2_000_000));
        assert_eq!(a.budget.session_max_cost, Some(2.25));
        assert_eq!(parse(&[]).budget.max_turns, None);
        // invalid values are usage errors (exit 2), not silent "no limit"
        for bad in [
            &["--max-turns", "0"][..],
            &["--max-tokens", "lots"],
            &["--max-cost", "-1"],
            &["--session-max-cost", "0"],
        ] {
            assert!(
                Args::try_parse_from(std::iter::once("spidair").chain(bad.iter().copied())).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn prompt_words_are_not_a_subcommand() {
        let a = parse(&["fix", "the", "bug"]);
        assert!(a.command.is_none());
        assert_eq!(a.messages, ["fix", "the", "bug"]);
        let a = parse(&["-p", "ext", "port", "now"]);
        assert!(a.command.is_none() && a.print);
        assert_eq!(a.messages, ["ext", "port", "now"]);
        assert_eq!(parse(&["port"]).messages, ["port"]);
    }

    fn ext_cmd(args: &[&str]) -> ExtCommand {
        match parse(args).command {
            Some(Command::Ext { cmd }) => cmd,
            other => panic!("expected ext: {other:?}"),
        }
    }

    #[test]
    fn parses_ext_list_enable_disable_doctor() {
        assert!(matches!(ext_cmd(&["ext", "list"]), ExtCommand::List));
        assert!(matches!(ext_cmd(&["ext", "doctor"]), ExtCommand::Doctor));
        assert!(Args::try_parse_from(["spidair", "ext", "list", "extra"]).is_err());
        assert!(matches!(ext_cmd(&["ext", "enable", "away"]), ExtCommand::Enable { id } if id == "away"));
        assert!(matches!(ext_cmd(&["ext", "disable", "away"]), ExtCommand::Disable { id } if id == "away"));
        assert!(Args::try_parse_from(["spidair", "ext", "enable"]).is_err());
        assert!(Args::try_parse_from(["spidair", "ext", "list", "extra"]).is_err());
    }

    #[test]
    fn parses_ext_settings_forms() {
        assert!(matches!(
            ext_cmd(&["ext", "settings", "loop-guard"]),
            ExtCommand::Settings { id, key: None, value: None } if id == "loop-guard"
        ));
        assert!(matches!(
            ext_cmd(&["ext", "settings", "loop-guard", "observeAt", "-1"]),
            ExtCommand::Settings { key: Some(k), value: Some(v), .. } if k == "observeAt" && v == "-1"
        ));
        // a value needs a key
        assert!(Args::try_parse_from(["spidair", "ext", "settings", "x", "--", "5"]).is_err());
    }

    #[test]
    fn parses_ext_build() {
        assert!(matches!(ext_cmd(&["ext", "build"]), ExtCommand::Build));
        assert!(Args::try_parse_from(["spidair", "ext", "build", "now"]).is_err());
    }

    #[test]
    fn parses_ext_install_forms() {
        assert!(matches!(
            ext_cmd(&["ext", "install", "exts/status-line"]),
            ExtCommand::Install { target, finish: false } if target == "exts/status-line"
        ));
        assert!(matches!(
            ext_cmd(&["ext", "install", "@scope/pkg", "--finish"]),
            ExtCommand::Install { target, finish: true } if target == "@scope/pkg"
        ));
        assert!(Args::try_parse_from(["spidair", "ext", "install"]).is_err());
        assert!(Args::try_parse_from(["spidair", "ext", "install", "d", "--out", "x"]).is_err());
    }

    #[test]
    fn parses_ext_port_subcommand() {
        let a = parse(&["ext", "port", "exts/foo", "--out", "crates/foo", "--scenarios", "sc"]);
        assert_eq!(a.messages, Vec::<String>::new());
        let Some(Command::Ext {
            cmd: ExtCommand::Port(p),
        }) = a.command
        else {
            panic!("expected ext port: {:?}", a.command);
        };
        assert_eq!(p.ext_dir, PathBuf::from("exts/foo"));
        assert_eq!(p.out, Some(PathBuf::from("crates/foo")));
        assert_eq!(p.scenarios, Some(PathBuf::from("sc")));
        let Some(Command::Ext {
            cmd: ExtCommand::Port(p),
        }) = parse(&["ext", "port", "d"]).command
        else {
            panic!("expected ext port");
        };
        assert!(p.out.is_none() && p.scenarios.is_none());
        // a prompt cannot be mixed into a subcommand
        assert!(Args::try_parse_from(["spidair", "ext", "port", "d", "extra"]).is_err());
        assert!(Args::try_parse_from(["spidair", "ext", "port"]).is_err());
    }

    #[test]
    fn a_message_names_its_session_and_its_program() {
        let from = |name: &str| Args::try_parse_from(["spidair", "send", "--to", "w1:p1", "--from", name, "a", "-b"]);
        let Some(Command::Send(message)) = from("gh-bridge_2.0").unwrap().command else {
            panic!("the send subcommand");
        };
        assert_eq!((message.to.as_str(), message.from.as_str()), ("w1:p1", "gh-bridge_2.0"));
        assert_eq!(message.text, ["a", "-b"]);
        for bad in ["", "two words", "a]", &"x".repeat(33)] {
            assert!(from(bad).is_err(), "{bad:?}");
        }
        assert!(from(&"x".repeat(32)).is_ok());
        assert!(
            Args::try_parse_from(["spidair", "send", "a", "report"]).is_err(),
            "a prompt that starts with the word is not sent to a session"
        );
    }
}
