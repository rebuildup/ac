mod daemon;

use clap::{Parser, Subcommand};
use std::process::{Command, ExitCode};

#[derive(Parser)]
#[command(
    name = "ac",
    version,
    about = "AtCoder integrated competitive-programming environment (provisional name)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Report availability and versions of external tools this project relies on.
    Doctor,
    /// Run the on-demand management daemon (POSIX only in Phase 1).
    Daemon,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None | Some(Commands::Doctor) => {
            doctor();
            ExitCode::SUCCESS
        }
        Some(Commands::Daemon) => daemon::run(),
    }
}

fn doctor() {
    println!("ac {}", env!("CARGO_PKG_VERSION"));
    println!();
    for (label, argv) in [
        ("rustc", &["rustc", "--version"][..]),
        ("cargo", &["cargo", "--version"][..]),
        ("cargo-compete", &["cargo", "compete", "--version"][..]),
        ("worktrunk (wt)", &["wt", "--version"][..]),
        ("gh", &["gh", "--version"][..]),
        ("bun", &["bun", "--version"][..]),
        ("mise", &["mise", "--version"][..]),
    ] {
        match Command::new(argv[0]).args(&argv[1..]).output() {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                println!("{label:<20} {}", text.lines().next().unwrap_or("").trim());
            }
            _ => println!("{label:<20} not found"),
        }
    }
    println!();
    doctor_daemon();
}

/// Probes the daemon endpoint without spawning it (`SpawnPolicy::Never`
/// semantics via a plain connect): `doctor` reports state, it does not
/// start services.
#[cfg(unix)]
fn doctor_daemon() {
    use std::time::Duration;

    use ac_ipc::{ClientOptions, connect_unix};

    let paths = match ac_daemon::endpoint::EndpointPaths::for_current_user() {
        Ok(paths) => paths,
        Err(err) => {
            println!("daemon               endpoint unavailable: {err}");
            return;
        }
    };
    let options = ClientOptions {
        client_name: "ac".to_string(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        handshake_timeout: Duration::from_millis(500),
        ..ClientOptions::default()
    };
    let Ok(client) = connect_unix(&paths.socket, &options) else {
        println!("daemon               not running");
        return;
    };
    match client.call("ping", serde_json::Value::Null) {
        Ok(result) => println!(
            "daemon               running (v{}, pid {})",
            result["version"].as_str().unwrap_or("?"),
            result["pid"]
        ),
        Err(err) => println!("daemon               error: {err}"),
    }
    client.close();
}

#[cfg(not(unix))]
fn doctor_daemon() {
    println!("daemon               n/a (POSIX only in Phase 1)");
}
