#![forbid(unsafe_code)]

mod capacity;
mod cgroup;
mod config;
mod init;
mod pool;
mod private;
mod reaper;
mod report;
mod root;
mod run;
mod tree;
mod zram;

use clap::{Parser, Subcommand};
use std::{
    ffi::OsString,
    num::{NonZeroU32, NonZeroU64},
    process::ExitCode,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    version,
    about,
    after_help = "Examples:\n  ramshift doctor --fast --json\n  ramshift run -- cargo test\n  ramshift run --pool=1 -- cargo check\n\nConfigure an optional absolute root and positive budget_bytes in $XDG_CONFIG_HOME/ramshift/config.toml (default: ~/.config/ramshift/config.toml)."
)]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Print a Bash hook for the current session. Enable with eval "$(ramshift init)".
    Init {
        /// Use only disposable scratch paths, leaving Cargo build directories in place.
        #[arg(long)]
        lite: bool,
    },
    /// Check arena readiness without creating directories or running a command.
    Doctor {
        /// Print a versioned, machine-readable admission report.
        #[arg(long)]
        json: bool,
        /// Check readiness using a live upper bound when it proves there is room.
        #[arg(long)]
        fast: bool,
        /// Required headroom in bytes.
        #[arg(long, default_value = "67108864")]
        reserve_bytes: NonZeroU64,
    },
    /// Run a command in the current directory with scratch and build outputs on tmpfs.
    Run(Options),
    /// Preview the current checkout's pooled slots, or remove them with --apply.
    Prune {
        /// Match the label passed to run. Omit for the default pool.
        #[arg(long, value_parser = run::name)]
        name: Option<String>,
        /// Delete only verified idle slots for this checkout and label.
        #[arg(long)]
        apply: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum CargoMode {
    /// Redirect Cargo's target directory, including final artifacts.
    Target,
    /// Keep final output in place and move intermediates to RAM (Cargo 1.91+).
    Build,
    /// Keep both Cargo directories in place, using RAM only for scratch files.
    Scratch,
}

#[derive(clap::Args)]
struct Options {
    /// Reuse up to this many private slots for this checkout and name.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=2))]
    pool: Option<u8>,
    /// Label the slot (letters, digits, underscores, dots, hyphens).
    #[arg(long, value_parser = run::name)]
    name: Option<String>,
    /// Set CARGO_NET_OFFLINE=true for the child.
    #[arg(long)]
    offline: bool,
    /// Inherit Cargo debug and incremental settings.
    #[arg(long)]
    full_debug: bool,
    /// Choose which Cargo files to place on tmpfs.
    #[arg(long, value_enum, default_value = "target")]
    cargo_mode: CargoMode,
    /// Time limit before terminating the child's process group.
    #[arg(long, default_value = "3600")]
    max_seconds: NonZeroU32,
    /// Required headroom in bytes.
    #[arg(long, default_value = "67108864")]
    reserve_bytes: NonZeroU64,
    /// Executable followed by its literal arguments.
    #[arg(last = true, required = true, num_args = 1.., value_name = "COMMAND")]
    argv: Vec<OsString>,
}

fn execute() -> Result<u8> {
    match Cli::parse().action {
        Action::Init { lite } => init::print(lite),
        Action::Doctor {
            json,
            fast,
            reserve_bytes,
        } => {
            let report = report::Report::inspect(reserve_bytes.get(), fast);
            report.print(json)?;
            Ok(u8::from(!report.ready))
        }
        Action::Run(opts) => run::run(opts),
        Action::Prune { name, apply } => run::prune(name, apply),
    }
}

fn main() -> ExitCode {
    match execute() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("ramshift: {error}");
            ExitCode::FAILURE
        }
    }
}
