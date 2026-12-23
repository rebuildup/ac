//! CLI definition: the single command system (design doc §4).

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// AtCoder-dedicated CLI for competitive programming.
#[derive(Debug, Parser)]
#[command(name = "ac", version, about, long_about = None)]
pub struct Cli {
    /// Emit machine-readable JSON instead of text.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// The eight M1 commands — one system, no aliases.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize an ac workspace in a directory.
    Init {
        /// Target directory (default: current directory).
        dir: Option<PathBuf>,
        /// Also write `mise.toml` pinning ac and `mise.local.toml`
        /// PowerShell bare-`ac` hooks, so a standard `mise install`
        /// delivers a working `ac`.
        #[arg(long)]
        mise: bool,
    },
    /// Diagnose the environment: binary path, PATH conflicts, tools,
    /// browser, project state.
    Doctor,
    /// Log in to `AtCoder` via the browser bridge extension.
    Login,
    /// Discard the stored `AtCoder` session.
    Logout,
    /// Prepare a contest or a single problem for work.
    Join {
        /// Contest id (`abc351`) or problem reference
        /// (`abc351_a`, task URL, or problem URL).
        target: String,
    },
    /// Re-fetch statement and cases for joined problems.
    Get {
        /// Problem to refresh (default: all joined problems).
        problem: Option<String>,
    },
    /// Build and run local test cases.
    Test {
        /// Problem to test (default: all joined problems).
        problem: Option<String>,
        /// Run only case N (1-based, in filename order).
        #[arg(long)]
        case: Option<usize>,
        /// Per-case timeout in seconds.
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },
    /// Submit a solution and wait for the judge result.
    Submit {
        /// Problem to submit (default: the only joined problem).
        problem: Option<String>,
        /// Language pattern matched against the submit form
        /// (default: `language` in `.ac/config.json`, else `rust`).
        #[arg(long)]
        language: Option<String>,
    },
}
