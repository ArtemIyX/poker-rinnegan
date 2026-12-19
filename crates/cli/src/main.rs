mod doctor;

use clap::{ArgGroup, Parser, Subcommand};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(name = "rinnegan", about = "Rinnegan poker trainer")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect build identity or preflight an experiment configuration.
    #[command(group(ArgGroup::new("doctor_action").required(true).args(["version", "config"])))]
    Doctor {
        /// Print embedded build identity.
        #[arg(long)]
        version: bool,
        /// Validate a profile and print its resolved manifest.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Build or verify reproducible card artifacts.
    Cards {
        #[command(subcommand)]
        command: CardsCommand,
    },
    /// Measure exact public betting trees for both production menus.
    Size {
        #[arg(long, value_name = "PATH")]
        config: PathBuf,
        /// Maximum visited states (including memo hits) per menu.
        #[arg(long, default_value_t = 100_000)]
        max_nodes: u64,
        /// Maximum elapsed seconds per menu.
        #[arg(long, default_value_t = 30)]
        max_seconds: u64,
        /// Maximum suffix memoization storage in bytes.
        #[arg(long, default_value_t = 16_777_216)]
        max_memo_bytes: usize,
    },
}

#[derive(Debug, Subcommand)]
enum CardsCommand {
    /// Fit models and publish a verified manifest.
    Build {
        #[arg(long, value_name = "PATH")]
        config: PathBuf,
        /// Override the config-relative manifest with an isolated manifest path.
        #[arg(long, value_name = "MANIFEST")]
        output: Option<PathBuf>,
    },
    /// Validate every component and repeat reference assignment diagnostics.
    Verify {
        #[arg(long, value_name = "PATH")]
        config: PathBuf,
        /// Verify an isolated manifest rather than the config-relative manifest.
        #[arg(long, value_name = "MANIFEST")]
        output: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let args = match Cli::try_parse() {
        Ok(args) => args,
        Err(error) => {
            if error.use_stderr() {
                eprintln!("CONFIG: {error}");
                return ExitCode::from(2);
            }
            return match error.print() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("IO: {error}");
                    ExitCode::from(4)
                }
            };
        }
    };

    match args.command {
        Command::Doctor { version, config } => {
            if version {
                write_report(&doctor::version())
            } else if let Some(path) = config {
                match rinnegan_cli::config::doctor_config(&path) {
                    Ok(report) => write_report(&report),
                    Err(error) => {
                        eprintln!("{}: {error}", error.code());
                        ExitCode::from(error.exit_code())
                    }
                }
            } else {
                // Clap requires exactly one doctor operation.
                eprintln!("INVARIANT: missing parsed doctor action");
                ExitCode::from(5)
            }
        }
        Command::Cards { command } => {
            use rinnegan_cli::cards::{self, CardsMode};
            let (path, output, mode) = match command {
                CardsCommand::Build { config, output } => (config, output, CardsMode::Build),
                CardsCommand::Verify { config, output } => (config, output, CardsMode::Verify),
            };
            match cards::run(&path, output.as_deref(), mode) {
                Ok(report) => write_report(&report),
                Err(error) => {
                    eprintln!("{}: {error}", error.code());
                    ExitCode::from(error.exit_code())
                }
            }
        }
        Command::Size {
            config,
            max_nodes,
            max_seconds,
            max_memo_bytes,
        } => {
            use rinnegan_cli::size::{SizeLimits, size_config};
            let limits = SizeLimits {
                max_nodes,
                max_seconds,
                max_memo_bytes,
            };
            match size_config(&config, limits) {
                Ok(report) => write_report(&report),
                Err(error) => {
                    eprintln!("{}: {error}", error.code());
                    ExitCode::from(error.exit_code())
                }
            }
        }
    }
}

fn write_report(report: &impl serde::Serialize) -> ExitCode {
    let payload = match serde_json::to_string_pretty(report) {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("INVARIANT: failed to serialize report: {error}");
            return ExitCode::from(5);
        }
    };
    let mut stdout = io::stdout().lock();
    match writeln!(stdout, "{payload}").and_then(|()| stdout.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("IO: failed to write report: {error}");
            ExitCode::from(4)
        }
    }
}
