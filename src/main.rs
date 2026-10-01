//! The commands of telos-system-core.
//!
//! `catalog` prints the system catalog and exits; it starts nothing and calls no model. `view
//! <name>` prints one view the catalog declares, one HTML document, the same way. `serve` builds
//! the system from the configuration file and starts the front; its records go to stdout, and
//! once the front is bound it writes `ready` as the first of them. A configuration that does not
//! build ends the command with exit code 2. `inspect` reports what each step read and what the
//! agent read, from a file of the records. `tools` is the knowledge tools' server over stdio,
//! which the agent tool starts; its stdout is the agent tool's pipe.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clap::{Parser, Subcommand};

use telos_system_core::composition::build_system;
use telos_system_core::telemetry::Recorder;
use telos_system_core::{inspect, knowledge, registry, server, views};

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
    /// Print one view the catalog declares: one HTML document.
    View { name: String },
    /// The knowledge tools over stdio: each line to the socket, each reply back.
    Tools {
        #[arg(long)]
        socket: PathBuf,
    },
    /// Build the system and start the front. The records go to stdout.
    Serve {
        #[arg(long)]
        config: PathBuf,
        /// Where the agent works.
        #[arg(long)]
        workspace_dir: PathBuf,
        /// The system's own state: the store and the briefs.
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        environment_url: String,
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
        /// A file of the records, or a directory that holds `records.jsonl`.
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

/// The catalog command's one output. `serve` prints nothing: its stdout is the records.
#[allow(clippy::disallowed_macros)]
fn print_catalog() {
    println!(
        "{}",
        serde_json::to_string_pretty(&registry::catalog()).unwrap()
    );
}

/// The view command's one output.
#[allow(clippy::disallowed_macros)]
fn print_view(document: &str) {
    print!("{document}");
}

fn refuse(message: String) -> ExitCode {
    eprintln!("telos-system-core: {message}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Commands::Catalog => {
            print_catalog();
            ExitCode::SUCCESS
        }
        Commands::View { name } => match views::document(&name) {
            Some(document) => {
                print_view(document);
                ExitCode::SUCCESS
            }
            None => refuse(format!("there is no view {name:?}")),
        },
        Commands::Tools { socket } => match knowledge::relay(&socket) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => refuse(format!("tools --socket {}: {error}", socket.display())),
        },
        Commands::Serve {
            config,
            workspace_dir,
            data_dir,
            environment_url,
            host,
            port,
            agent_sandbox,
        } => {
            if !workspace_dir.is_dir() {
                return refuse(format!(
                    "--workspace-dir {} is not a directory",
                    workspace_dir.display()
                ));
            }
            if let Err(error) = std::fs::create_dir_all(&data_dir) {
                return refuse(format!("--data-dir {}: {error}", data_dir.display()));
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
                &workspace_dir,
                &data_dir,
                &environment_url,
                &agent_sandbox,
                Recorder::stdout(),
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
