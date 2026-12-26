//! CLI definition: the single command system (design doc §4).

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// AtCoder-dedicated CLI for competitive programming.
#[derive(Debug, Parser)]
#[command(name = "atc", version, about, long_about = None)]
pub struct Cli {
    /// Emit machine-readable JSON instead of text.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// The command system — one system, no aliases.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize an atc workspace in a directory.
    Init {
        /// Target directory (default: current directory).
        dir: Option<PathBuf>,
    },
    /// Diagnose the environment: binary path, PATH conflicts, tools,
    /// browser, project state.
    #[command(group(clap::ArgGroup::new("rust_action").args(["sync_rust", "inspect_rust", "apply_rust"])))]
    Doctor {
        /// Revalidate the official Rust environment for this workspace.
        #[arg(long)]
        sync_rust: bool,
        /// Official language list URL to use if announcement discovery fails.
        #[arg(long, requires = "sync_rust")]
        rust_language_list: Option<String>,
        /// Contest for Rust inspection, application, or the official rules cross-check.
        #[arg(long, requires = "rust_action")]
        rust_contest: Option<String>,
        /// Inspect changes to an existing contest's generated Rust environment.
        #[arg(long)]
        inspect_rust: bool,
        /// Apply a Rust update using the plan from --inspect-rust.
        #[arg(long, value_name = "PLAN")]
        apply_rust: Option<String>,
    },
    /// Log in to `AtCoder` via the browser bridge extension.
    Login {
        /// Display a private pairing URL for manual browser recovery.
        #[arg(long)]
        show_pairing_url: bool,
    },
    /// Export the bundled browser extension (no login required).
    Extension,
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
    /// Build and run local test cases, or prepare a build.
    Test {
        /// Problem to test (default: all joined problems).
        problem: Option<String>,
        /// Build one selected solution without running cases.
        #[arg(long, conflicts_with_all = ["case", "timeout", "list", "verbose"])]
        prepare: bool,
        /// Prebuild collection dependencies or fetch dependencies for a joined contest.
        #[arg(long, requires = "prepare")]
        dependencies_only: bool,
        /// Select case N (1-based, in natural filename order).
        #[arg(long)]
        case: Option<usize>,
        /// Show input, expected output, stdout and stderr for every run.
        #[arg(long, conflicts_with = "list")]
        verbose: bool,
        /// List case input and expected output without building or running.
        #[arg(long)]
        list: bool,
        /// Per-case timeout in seconds.
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },
    /// Submit a solution and wait for the judge result.
    Submit {
        /// Problem to submit (default: the only joined problem).
        problem: Option<String>,
        /// Language pattern matched against the submit form
        /// (default: `language` in `.atc/config.json`, else `rust`).
        #[arg(long)]
        language: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::Cli;

    /// One binary identity: the `[[bin]]` name in Cargo.toml, the
    /// clap command name, and the reported version must agree —
    /// release.yml packages `target/*/release/<bin>` under this name.
    #[test]
    fn bin_identity_matches_manifest() {
        let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
            .expect("read Cargo.toml");
        let doc = manifest
            .parse::<toml_edit::DocumentMut>()
            .expect("parse Cargo.toml");
        let bin = doc["bin"]
            .as_array_of_tables()
            .and_then(|bins| bins.iter().next())
            .and_then(|t| t["name"].as_str())
            .expect("[[bin]] name");
        let cmd = Cli::command();
        assert_eq!(bin, cmd.get_name());
        assert_eq!(cmd.get_version(), Some(env!("CARGO_PKG_VERSION")));
    }
}
