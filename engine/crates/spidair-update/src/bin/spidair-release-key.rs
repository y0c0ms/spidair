//! `spidair-release-key`: the offline release signing key tool.
//!
//! Used once per key, and then by the release workflow:
//!
//! ```text
//! spidair-release-key generate --private-out ~/spidair-release-key.seed   # once, offline
//! spidair-release-key public --key-file ~/spidair-release-key.seed        # the hex compiled into the engine
//! spidair-release-key sign --key-env SPIDAIR_RELEASE_KEY --in SHA384SUMS --out SHA384SUMS.mldsa
//! spidair-release-key verify --in SHA384SUMS --sig SHA384SUMS.mldsa        # with the embedded key
//! ```
//!
//! The private seed is printed by none of these: `generate` writes it to the file given (which must not exist yet, and
//! is created readable by its owner only on Unix) and prints the public key, which is not a secret. The seed goes into
//! the release workflow's secret and the offline backup, and nowhere else.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use spidair_update::ReleaseTrust;
use spidair_update::release_key;

#[derive(Debug, Parser)]
#[command(
    name = "spidair-release-key",
    about = "Generate, inspect and use the spidair release signing key (ML-DSA-65)"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate a new key pair: the private seed to a new file, the public key to stdout.
    Generate {
        /// Where the private seed (hex) is written; it must not exist yet.
        #[arg(long, value_name = "PATH")]
        private_out: PathBuf,
    },
    /// Print the public key (hex) of a private seed.
    Public {
        #[command(flatten)]
        key: KeySource,
    },
    /// Sign the checksum manifest (`SHA384SUMS`): writes `SHA384SUMS.mldsa`, the hex signature.
    Sign {
        #[command(flatten)]
        key: KeySource,
        /// The file to sign (the exact bytes the updater will verify).
        #[arg(long = "in", value_name = "PATH")]
        input: PathBuf,
        /// Where the signature (hex) is written.
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
    },
    /// Verify a signature with the release key compiled into this binary (the check the workflow runs after signing).
    Verify {
        /// The signed file.
        #[arg(long = "in", value_name = "PATH")]
        input: PathBuf,
        /// The signature file (hex).
        #[arg(long, value_name = "PATH")]
        sig: PathBuf,
    },
}

#[derive(Debug, clap::Args)]
struct KeySource {
    /// Read the private seed (hex) from this environment variable (the workflow's secret).
    #[arg(long, value_name = "VAR", conflicts_with = "key_file")]
    key_env: Option<String>,
    /// Read the private seed (hex) from this file.
    #[arg(long, value_name = "PATH", conflicts_with = "key_env")]
    key_file: Option<PathBuf>,
}

impl KeySource {
    fn read(&self) -> Result<String, String> {
        match (&self.key_env, &self.key_file) {
            (Some(var), _) => std::env::var(var).map_err(|_| format!("{var} is not set")),
            (None, Some(path)) => fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display())),
            (None, None) => Err("pass --key-env or --key-file".to_owned()),
        }
        .map(|text| text.trim().to_owned())
    }
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("spidair-release-key: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    match args.command {
        Command::Generate { private_out } => generate(&private_out),
        Command::Public { key } => {
            let seed = key.read()?;
            println!("{}", release_key::public_key(&seed).map_err(|e| e.to_string())?);
            Ok(())
        }
        Command::Sign { key, input, out } => {
            let seed = key.read()?;
            let message = fs::read(&input).map_err(|e| format!("{}: {e}", input.display()))?;
            let signature = release_key::sign(&seed, &message).map_err(|e| e.to_string())?;
            fs::write(&out, format!("{signature}\n")).map_err(|e| format!("{}: {e}", out.display()))?;
            println!(
                "signed {} bytes of {} -> {}",
                message.len(),
                input.display(),
                out.display()
            );
            Ok(())
        }
        Command::Verify { input, sig } => {
            let message = fs::read(&input).map_err(|e| format!("{}: {e}", input.display()))?;
            let signature = fs::read_to_string(&sig).map_err(|e| format!("{}: {e}", sig.display()))?;
            let trust = ReleaseTrust::embedded().map_err(|e| e.to_string())?;
            trust.verify_sums(&message, &signature).map_err(|e| e.to_string())?;
            println!("ok: {} is signed by the spidair release key", input.display());
            Ok(())
        }
    }
}

fn generate(path: &std::path::Path) -> Result<(), String> {
    let (seed, public) = release_key::generate().map_err(|e| e.to_string())?;
    write_private(path, &seed)?;
    println!("public key (compile into the engine, key.rs):\n{public}");
    println!(
        "private seed written to {} (owner-readable only): put it in the release workflow secret and the offline backup, then delete the file",
        path.display()
    );
    Ok(())
}

/// Creates `path` (never overwriting) and writes the seed, readable by its owner only on Unix.
fn write_private(path: &std::path::Path, seed: &str) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(seed.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .map_err(|e| format!("{}: {e}", path.display()))
}
