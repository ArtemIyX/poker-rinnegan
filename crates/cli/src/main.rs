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
    }
}

fn write_report(report: &impl serde::Serialize) -> ExitCode {
    let payload = match serde_json::to_string_pretty(report) {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("INVARIANT: failed to serialize doctor report: {error}");
            return ExitCode::from(5);
        }
    };
    let mut stdout = io::stdout().lock();
    match writeln!(stdout, "{payload}").and_then(|()| stdout.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("IO: failed to write doctor report: {error}");
            ExitCode::from(4)
        }
    }
}
