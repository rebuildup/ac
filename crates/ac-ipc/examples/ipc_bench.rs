//! IPC round-trip benchmark for the performance contract
//! (docs/requirements/quality-acceptance.md §2.1, issue #409).
//!
//! Connects to an already-running daemon and measures per-call
//! wall-clock latency of one IPC method, printing one millisecond
//! sample per line. Percentiles are computed by the caller.
//!
//! Usage:
//!   `ipc_bench` --socket <path> --method <name> [--params <json>]
//!             [--n <count>] [--warmup <count>]
//!
//! The socket path comes from `ac_daemon::endpoint::EndpointPaths`
//! (`$XDG_RUNTIME_DIR/ac/ac.sock` or `~/.local/state/ac/ac.sock`).

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
use ac_ipc::{ClientOptions, connect_unix};
use serde_json::Value;

fn usage() -> ! {
    eprintln!(
        "usage: ipc_bench --socket <path> --method <name> [--params <json>] [--n <count>] [--warmup <count>]"
    );
    std::process::exit(2);
}

fn main() -> ExitCode {
    let mut socket: Option<PathBuf> = None;
    let mut method = String::from("session.list");
    let mut params = Value::Null;
    let mut n = 100usize;
    let mut warmup = 5usize;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => socket = args.next().map(PathBuf::from),
            "--method" => {
                method = args.next().unwrap_or_else(|| usage());
            }
            "--params" => {
                let text = args.next().unwrap_or_else(|| usage());
                params = serde_json::from_str(&text).unwrap_or_else(|err| {
                    eprintln!("ipc_bench: invalid --params JSON: {err}");
                    usage();
                });
            }
            "--n" => {
                n = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage());
            }
            "--warmup" => {
                warmup = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage());
            }
            other => {
                eprintln!("ipc_bench: unknown argument {other}");
                usage();
            }
        }
    }
    let socket = socket.unwrap_or_else(|| {
        eprintln!("ipc_bench: --socket is required");
        usage();
    });
    if n == 0 {
        usage();
    }

    bench(&socket, &method, &params, n, warmup)
}

#[cfg(unix)]
fn bench(socket: &Path, method: &str, params: &Value, n: usize, warmup: usize) -> ExitCode {
    let options = ClientOptions {
        client_name: "ac-ipc-bench".to_string(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        ..ClientOptions::default()
    };
    let client = match connect_unix(socket, &options) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("ipc_bench: connect failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    for _ in 0..warmup {
        if client.call(method, params.clone()).is_err() {
            eprintln!("ipc_bench: warmup call failed");
            return ExitCode::FAILURE;
        }
    }

    for _ in 0..n {
        let start = Instant::now();
        match client.call(method, params.clone()) {
            Ok(_) => println!("{:.3}", start.elapsed().as_secs_f64() * 1000.0),
            Err(err) => {
                eprintln!("ipc_bench: call failed: {err}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

#[cfg(not(unix))]
fn bench(_socket: &Path, _method: &str, _params: &Value, _n: usize, _warmup: usize) -> ExitCode {
    eprintln!("ipc_bench: unix sockets only");
    ExitCode::FAILURE
}
