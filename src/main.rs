//! The commands of telos-system-core.
//!
//! `catalog` prints the system catalog and exits; it starts nothing and calls no model.
//! `serve` builds the system from the configuration file and starts the front; once the front
//! is bound it writes `ready` as the first record. A configuration that does not build ends the
//! command with exit code 2. `inspect` reports what each step read and what the agent read.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clap::{Parser, Subcommand};

use telos_system_core::composition::build_system;
use telos_system_core::{inspect, registry, server};

#[derive(Parser)]
#[command(
    name = "telos-system-core",
    about = "One declarative prompt in; Truth from information, work from Truth."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Print the system catalog.
    Catalog,
    /// Build the system and start the front.
    Serve {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        telemetry_dir: PathBuf,
        #[arg(long)]
        workspace_dir: PathBuf,
        #[arg(long)]
        environment_url: String,
        /// The key of every record.
        #[arg(long)]
        key: String,
        /// The commit of this code.
        #[arg(long)]
        commit: String,
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8090)]
        port: u16,
        /// `container`: the container is the sandbox; the tools run with no sandbox of their own.
        #[arg(long, default_value = "local", value_parser = ["local", "container"])]
        agent_sandbox: String,
    },
    /// Report what each step read and what the agent read.
    Inspect {
        /// A telemetry directory or a records file.
        path: PathBuf,
        /// With --step: one pass.
        #[arg(long = "pass")]
        pass: Option<i64>,
        /// With --pass: print the step's exact prompts and replies.
        #[arg(long)]
        step: Option<String>,
        /// List every read of every agent action.
        #[arg(long)]
        reads: bool,
        /// Print the summary as JSON.
        #[arg(long)]
        json: bool,
    },
}

fn refuse(message: String) -> ExitCode {
    eprintln!("telos-system-core: {message}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Commands::Catalog => {
            println!(
                "{}",
                serde_json::to_string_pretty(&registry::catalog()).unwrap()
            );
            ExitCode::SUCCESS
        }
        Commands::Serve {
            config,
            telemetry_dir,
            workspace_dir,
            environment_url,
            key,
            commit,
            host,
            port,
            agent_sandbox,
        } => {
            if !telemetry_dir.is_dir() {
                return refuse(format!(
                    "--telemetry-dir {} is not a directory",
                    telemetry_dir.display()
                ));
            }
            let empty = std::fs::read_dir(&workspace_dir)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
            if !empty {
                return refuse(format!(
                    "--workspace-dir {} must be an empty directory",
                    workspace_dir.display()
                ));
            }
            let configuration = match std::fs::read_to_string(&config)
                .map_err(|e| e.to_string())
                .and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string()))
            {
                Ok(configuration) => configuration,
                Err(error) => return refuse(format!("--config {}: {error}", config.display())),
            };
            let system = match build_system(
                configuration,
                &telemetry_dir,
                &workspace_dir,
                &environment_url,
                &key,
                &commit,
                &agent_sandbox,
            ) {
                Ok(system) => Arc::new(system),
                Err(error) => return refuse(format!("the configuration does not build: {error}")),
            };
            let stop = Arc::new(AtomicBool::new(false));
            for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
                let _ = signal_hook::flag::register(signal, stop.clone());
            }
            let ready = system.clone();
            let served =
                server::serve(system.clone(), &format!("{host}:{port}"), stop, move || {
                    ready.recorder.ready()
                });
            system.close();
            match served {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => refuse(format!("the front did not start: {error}")),
            }
        }
        Commands::Inspect {
            path,
            pass,
            step,
            reads,
            json,
        } => inspect::command(&path, pass, step.as_deref(), reads, json),
    }
}
