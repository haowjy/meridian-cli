use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod daemon;
#[cfg(unix)]
mod holder;
#[cfg(unix)]
mod launch;
#[cfg(unix)]
mod platform;
#[cfg(unix)]
mod run;
#[cfg(unix)]
mod state;
#[cfg(unix)]
mod wire;

#[derive(Parser)]
#[command(
    name = "meridian-next",
    version,
    about = "Run Claude agents through the Meridian daemon"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start a background agent, wait for a report, or inspect a spawn.
    Spawn(Spawn),
    #[command(hide = true)]
    Daemon {
        #[arg(long)]
        home: Option<PathBuf>,
    },
}

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
struct Spawn {
    #[arg(short, long, required = true)]
    agent: Option<String>,
    #[arg(short, long, required = true)]
    prompt: Option<String>,
    #[arg(short, long)]
    model: Option<String>,
    #[arg(long)]
    desc: Option<String>,
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    op: Option<SpawnOp>,
}

#[derive(Subcommand)]
enum SpawnOp {
    /// Wait until the named prompts finish; print their reports.
    Wait {
        handles: Vec<String>,
        #[arg(long, default_value_t = 7200)]
        timeout: u64,
        #[arg(long)]
        json: bool,
    },
    /// Show a spawn's status, intent state and native session.
    Show {
        handle: String,
        #[arg(long)]
        json: bool,
    },
}

#[cfg(unix)]
fn main() {
    let cli = Cli::parse();
    if let Err(err) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| {
            let result = runtime.block_on(client::main(cli.command));
            // Shutdown has already drained owned writes, not blocking read-side jobs.
            runtime.shutdown_background();
            result
        })
    {
        eprintln!("{err:#}");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() {
    Cli::parse();
    eprintln!("meridian-next is not supported on Windows yet");
    std::process::exit(1);
}

#[cfg(unix)]
fn crash(name: &str) {
    #[cfg(feature = "crash-points")]
    if std::env::var_os("MERIDIAN_NEXT_CRASH_POINT").as_deref() == Some(std::ffi::OsStr::new(name))
    {
        std::process::abort();
    }
    #[cfg(not(feature = "crash-points"))]
    let _ = name;
}
