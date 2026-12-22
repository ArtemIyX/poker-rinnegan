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

#[derive(Debug, clap::Args)]
struct AverageArguments {
    /// Start a new immutable averaging window (default disabled).
    #[arg(long, value_parser = ["disabled", "preflop-only", "postflop-only", "combined"])]
    average_mode: Option<String>,
    /// Absolute first sampled committed pass.
    #[arg(long)]
    average_first_pass: Option<u64>,
    /// Sample interval in committed passes.
    #[arg(long)]
    average_interval: Option<u64>,
    /// Total number of planned samples.
    #[arg(long)]
    average_count: Option<u64>,
    /// Absolute warmup end, defaulting to this invocation's warmup end.
    #[arg(long)]
    average_warmup_end: Option<u64>,
}

impl AverageArguments {
    fn schedule(
        self,
    ) -> Result<Option<rinnegan_trainer::averaging_window::AverageSchedule>, &'static str> {
        use rinnegan_trainer::{averaging_window::AverageSchedule, policy::AveragePolicyMode};
        let mode = match self.average_mode.as_deref() {
            None | Some("disabled") => {
                if self.average_first_pass.is_some()
                    || self.average_interval.is_some()
                    || self.average_count.is_some()
                    || self.average_warmup_end.is_some()
                {
                    return Err("averaging schedule requires an enabled average mode");
                }
                return Ok(None);
            }
            Some("preflop-only") => AveragePolicyMode::PreflopOnly,
            Some("postflop-only") => AveragePolicyMode::PostflopOnly,
            Some("combined") => AveragePolicyMode::Combined,
            _ => unreachable!("validated averaging mode"),
        };
        let (Some(first_boundary), Some(interval), Some(sample_count)) = (
            self.average_first_pass,
            self.average_interval,
            self.average_count,
        ) else {
            return Err("averaging requires first pass, interval and count");
        };
        Ok(Some(AverageSchedule {
            mode,
            first_boundary,
            interval,
            sample_count,
            warmup_end: self.average_warmup_end,
        }))
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check a sealed release bundle and its measured evidence.
    Verify {
        #[arg(long)]
        bundle: PathBuf,
    },
    /// Independently derive qualification claims and identify missing gates.
    Qualify {
        #[arg(long)]
        bundle: PathBuf,
        /// Detached independent review decision.
        #[arg(long)]
        review: Option<PathBuf>,
    },
    /// Resolve qualification identities and seal immutable evidence inventories.
    Evidence {
        #[command(subcommand)]
        command: EvidenceCommand,
    },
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
    /// Train the bounded serial micro R0 reference.
    Train {
        #[arg(long, value_name = "PATH")]
        config: PathBuf,
        /// Pause at a committed pass boundary without changing the schedule.
        #[arg(long)]
        until_pass: Option<u64>,
    },
    /// Train the bounded resident micro R0 or frozen R1 store.
    Resident {
        #[arg(long, value_name = "PATH")]
        config: PathBuf,
        /// End at this committed pass boundary (default: configured stop).
        #[arg(long)]
        until_pass: Option<u64>,
        /// Run the native resident lifecycle; schema 2 selects save and export policies.
        #[arg(long, conflicts_with_all = ["import_checkpoint", "measure_only", "payload_slots", "slots_per_shard", "prefix_nodes", "prefix_slots"])]
        checkpoint: bool,
        /// Stop after the next committed epoch when this file exists.
        #[arg(long, requires = "checkpoint")]
        stop_file: Option<PathBuf>,
        /// Read only a verified legacy micro checkpoint as initial state.
        #[arg(long, value_name = "PATH")]
        import_checkpoint: Option<PathBuf>,
        /// Import verified resident learning state into a fresh schema-2 run.
        #[arg(long, requires = "checkpoint", conflicts_with = "import_checkpoint")]
        import_run: Option<PathBuf>,
        /// Activate a verified targeted experiment at the imported boundary.
        #[arg(long, requires = "import_run")]
        targeted_fork: Option<PathBuf>,
        /// Omit endpoint reference expansion and policy export from the memory experiment.
        #[arg(long)]
        measure_only: bool,
        /// Override the resident payload slot capacity.
        #[arg(long)]
        payload_slots: Option<usize>,
        /// Override the fixed slot capacity of each configured shard.
        #[arg(long)]
        slots_per_shard: Option<usize>,
        /// Override the prefix node capacity.
        #[arg(long)]
        prefix_nodes: Option<usize>,
        /// Override the fixed prefix lookup table slots.
        #[arg(long)]
        prefix_slots: Option<usize>,
        /// Maximum per-epoch memory for diagnostic aggregate traces.
        #[arg(long, requires = "checkpoint")]
        numeric_trace_bytes: Option<usize>,
        /// Maximum per-epoch memory for ordered diagnostic opponent choices.
        #[arg(long, requires = "checkpoint")]
        choice_trace_bytes: Option<usize>,
        /// Worker and assignment-cache lifetime experiment.
        #[arg(long, requires = "checkpoint", value_parser = ["w0", "w1", "w2", "w3"])]
        worker_variant: Option<String>,
        /// Aggregate assignment-cache budget in bytes.
        #[arg(long, requires = "checkpoint")]
        aggregate_cache_bytes: Option<usize>,
        #[command(flatten)]
        averaging: AverageArguments,
    },
    /// Verify or extend a previously committed run.
    Resume {
        #[arg(long, value_name = "PATH")]
        run: PathBuf,
        #[arg(long)]
        additional_epochs: u64,
        /// Stop at the first complete epoch meeting this cumulative fork action count.
        #[arg(long)]
        target_action_work: Option<u64>,
        /// Check after each committed epoch and publish when this file exists.
        #[arg(long)]
        stop_file: Option<PathBuf>,
        /// Override physical workers for mutable R1 continuation.
        #[arg(long)]
        workers: Option<u32>,
        /// Override checkpoint cadence for this mutable local12 invocation.
        #[arg(long)]
        checkpoint_every_epochs: Option<u64>,
        /// Warmup epochs within additional-epochs, excluded from timed training.
        #[arg(long, default_value_t = 0)]
        warmup_epochs: u64,
        /// Record the logical digest at the warmup boundary.
        #[arg(long, requires = "warmup_epochs")]
        warmup_digest: bool,
        /// Select the worker and assignment-cache lifetime experiment.
        #[arg(long, value_parser = ["w0", "w1", "w2", "w3"])]
        worker_variant: Option<String>,
        /// Override aggregate assignment-cache bytes (zero bypasses the cache).
        #[arg(long)]
        aggregate_cache_bytes: Option<usize>,
        /// Maximum per-epoch memory for diagnostic aggregate traces.
        #[arg(long)]
        numeric_trace_bytes: Option<usize>,
        /// Maximum per-epoch memory for ordered diagnostic opponent choices.
        #[arg(long)]
        choice_trace_bytes: Option<usize>,
        #[command(flatten)]
        averaging: AverageArguments,
    },
    /// Freeze the eligible negative-regret quartile from a verified R1 warmup.
    PruneCalibrate {
        #[arg(long)]
        run: PathBuf,
    },
    /// Fork a verified f64 checkpoint into a new diagnostic compact-regret run.
    RegretConvert {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        config: PathBuf,
    },
    /// Replay admitted epoch aggregates from zero and stream exact action bits.
    RegretReplay {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        trace_directory: PathBuf,
        #[arg(long)]
        durable_pass: u64,
        #[arg(long)]
        output: PathBuf,
    },
    /// Export the current policy from a committed checkpoint.
    Export {
        #[arg(long, value_name = "PATH")]
        run: PathBuf,
        #[arg(long, default_value = "current-v1")]
        policy: String,
        #[arg(long, default_value = "f32")]
        encoding: String,
        #[arg(long)]
        output: Option<PathBuf>,
        /// Include canonical semantic-state digest for learning-variant comparisons.
        #[arg(long)]
        semantic_digest: bool,
    },
    /// Compare verified checkpoints by exact semantic decision keys.
    RegretDrift {
        #[arg(long)]
        reference: PathBuf,
        #[arg(long)]
        candidate: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        probes: Option<PathBuf>,
    },
    /// Evaluate one focal policy against five immutable opponents.
    PolicyEvaluate {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        opponent_config: PathBuf,
        #[arg(long)]
        focal: PathBuf,
        #[arg(long)]
        opponent: PathBuf,
        #[arg(long)]
        seed: u64,
        #[arg(long, default_value_t = 20_000)]
        blocks: u64,
        #[arg(long)]
        output: PathBuf,
        /// Collect independent reference-policy visits into a verified probe sidecar.
        #[arg(long)]
        probe_output: Option<PathBuf>,
        /// Stream action visits for paired first-divergence analysis.
        #[arg(long)]
        visit_output: Option<PathBuf>,
    },
    /// Play a hand using only the verified model and exported policy.
    Play {
        #[arg(long, value_name = "PATH")]
        config: PathBuf,
        #[arg(long, value_name = "PATH")]
        policy: PathBuf,
        #[arg(long, default_value_t = 29)]
        seed: u64,
        #[arg(long, default_value_t = 0)]
        deal_index: u64,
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
enum EvidenceCommand {
    /// Resolve frozen experiment identity without certifying host admission.
    Identity {
        #[arg(long)]
        config: PathBuf,
    },
    /// Compute an evidence file's exact length and BLAKE3 digest.
    Digest {
        #[arg(long)]
        file: PathBuf,
    },
    /// Seal a bundle from an external identity draft and immutable files.
    Seal {
        #[arg(long)]
        bundle: PathBuf,
        #[arg(long)]
        draft: PathBuf,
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

fn parse_worker_variant(value: &str) -> rinnegan_trainer::epoch::WorkerVariant {
    use rinnegan_trainer::epoch::WorkerVariant;
    match value {
        "w0" => WorkerVariant::W0,
        "w1" => WorkerVariant::W1,
        "w2" => WorkerVariant::W2,
        "w3" => WorkerVariant::W3,
        _ => unreachable!("validated worker variant"),
    }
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
        Command::Verify { bundle } => match rinnegan_cli::verify::verify(&bundle) {
            Ok(report) => write_report(&report),
            Err(error) => {
                eprintln!("EVIDENCE: {error}");
                ExitCode::from(3)
            }
        },
        Command::Qualify { bundle, review } => {
            match rinnegan_cli::qualify::qualify(&bundle, review.as_deref()) {
                Ok(report) => write_report(&report),
                Err(error) => {
                    eprintln!("EVIDENCE: {error}");
                    ExitCode::from(3)
                }
            }
        }
        Command::Evidence { command } => {
            use rinnegan_cli::evidence::{digest_file, seal};
            match command {
                EvidenceCommand::Identity { config } => {
                    match rinnegan_cli::config::release_identity_config(&config) {
                        Ok(spec) => write_report(
                            &serde_json::json!({"status":"identity-only", "admission":false, "run_spec":spec}),
                        ),
                        Err(error) => {
                            eprintln!("{}: {error}", error.code());
                            ExitCode::from(error.exit_code())
                        }
                    }
                }
                EvidenceCommand::Digest { file } => match digest_file(&file) {
                    Ok((bytes, blake3)) => {
                        write_report(&serde_json::json!({"bytes":bytes, "blake3":blake3}))
                    }
                    Err(error) => {
                        eprintln!("EVIDENCE: {error}");
                        ExitCode::from(3)
                    }
                },
                EvidenceCommand::Seal { bundle, draft } => match seal(&bundle, &draft) {
                    Ok(report) => write_report(&report),
                    Err(error) => {
                        eprintln!("EVIDENCE: {error}");
                        ExitCode::from(3)
                    }
                },
            }
        }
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
        Command::Train { config, until_pass } => {
            write_lifecycle(rinnegan_cli::training::train(&config, until_pass))
        }
        Command::Resident {
            config,
            until_pass,
            checkpoint,
            stop_file,
            import_checkpoint,
            import_run,
            targeted_fork,
            measure_only,
            payload_slots,
            slots_per_shard,
            prefix_nodes,
            prefix_slots,
            numeric_trace_bytes,
            choice_trace_bytes,
            worker_variant,
            aggregate_cache_bytes,
            averaging,
        } => {
            use rinnegan_cli::resident::{ResidentOptions, execute};
            let averaging = match averaging.schedule() {
                Ok(schedule) => schedule,
                Err(error) => {
                    eprintln!("CONFIG: {error}");
                    return ExitCode::from(2);
                }
            };
            let options = ResidentOptions {
                until_pass,
                checkpoint,
                stop_file,
                import_checkpoint,
                import_run,
                targeted_fork,
                measure_only,
                payload_slots,
                slots_per_shard,
                prefix_nodes,
                prefix_slots,
                numeric_trace_bytes,
                choice_trace_bytes,
                worker_variant: worker_variant.as_deref().map(parse_worker_variant),
                aggregate_cache_bytes,
                averaging,
            };
            match execute(&config, &options) {
                Ok(report) => write_report(&report),
                Err(error) => {
                    eprintln!("{}: {}", error.code(), error.receipt());
                    ExitCode::from(error.exit_code())
                }
            }
        }
        Command::Resume {
            run,
            additional_epochs,
            target_action_work,
            stop_file,
            workers,
            checkpoint_every_epochs,
            warmup_epochs,
            warmup_digest,
            worker_variant,
            aggregate_cache_bytes,
            numeric_trace_bytes,
            choice_trace_bytes,
            averaging,
        } => {
            let disable_averaging = averaging.average_mode.as_deref() == Some("disabled");
            let averaging = match averaging.schedule() {
                Ok(schedule) => schedule,
                Err(error) => {
                    eprintln!("CONFIG: {error}");
                    return ExitCode::from(2);
                }
            };
            let worker_variant = worker_variant.as_deref().map(parse_worker_variant);
            write_lifecycle(rinnegan_cli::training::resume_profiled_with_stop(
                &run,
                additional_epochs,
                workers,
                checkpoint_every_epochs,
                rinnegan_cli::training::ResumeProfile {
                    warmup_epochs,
                    warmup_digest,
                    worker_variant,
                    aggregate_cache_bytes,
                    numeric_trace_bytes,
                    choice_trace_bytes,
                    averaging,
                    disable_averaging,
                    target_action_work,
                },
                stop_file.as_deref(),
            ))
        }
        Command::RegretConvert { source, config } => {
            match rinnegan_cli::resident::convert(&source, &config) {
                Ok(report) => write_report(&report),
                Err(error) => {
                    eprintln!("{}: {}", error.code(), error.receipt());
                    ExitCode::from(error.exit_code())
                }
            }
        }
        Command::RegretReplay {
            config,
            trace_directory,
            durable_pass,
            output,
        } => {
            match rinnegan_cli::resident::replay(&config, &trace_directory, durable_pass, &output) {
                Ok(report) => write_report(&report),
                Err(error) => {
                    eprintln!("{}: {}", error.code(), error.receipt());
                    ExitCode::from(error.exit_code())
                }
            }
        }
        Command::Export {
            run,
            policy,
            encoding,
            output,
            semantic_digest,
        } => write_lifecycle(rinnegan_cli::training::export_with_semantic_digest(
            &run,
            &policy,
            &encoding,
            output.as_deref(),
            semantic_digest,
        )),
        Command::PruneCalibrate { run } => match rinnegan_cli::resident::prune_calibrate(&run) {
            Ok(report) => write_report(&report),
            Err(error) => {
                eprintln!("{}: {}", error.code(), error.receipt());
                ExitCode::from(error.exit_code())
            }
        },
        Command::RegretDrift {
            reference,
            candidate,
            output,
            probes,
        } => {
            match rinnegan_cli::resident::drift(&reference, &candidate, &output, probes.as_deref())
            {
                Ok(report) => write_report(&report),
                Err(error) => {
                    eprintln!("{}: {}", error.code(), error.receipt());
                    ExitCode::from(error.exit_code())
                }
            }
        }
        Command::PolicyEvaluate {
            config,
            opponent_config,
            focal,
            opponent,
            seed,
            blocks,
            output,
            probe_output,
            visit_output,
        } => {
            match rinnegan_cli::resident::evaluate(
                &config,
                &opponent_config,
                &focal,
                &opponent,
                seed,
                blocks,
                &output,
                probe_output.as_deref(),
                visit_output.as_deref(),
            ) {
                Ok(report) => write_report(&report),
                Err(error) => {
                    eprintln!("{}: {}", error.code(), error.receipt());
                    ExitCode::from(error.exit_code())
                }
            }
        }
        Command::Play {
            config,
            policy,
            seed,
            deal_index,
        } => write_lifecycle(rinnegan_cli::training::play(
            &config, &policy, seed, deal_index,
        )),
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

fn write_lifecycle(
    result: Result<serde_json::Value, rinnegan_cli::training::LifecycleError>,
) -> ExitCode {
    match result {
        Ok(report) => write_report(&report),
        Err(error) => {
            eprintln!("{}: {error}", error.code());
            ExitCode::from(error.exit_code())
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
