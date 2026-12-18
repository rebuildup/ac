// Single-file sampling timer for scripts/bench/run.sh (issue #409).
//
// Runs a command N times and prints one wall-clock millisecond sample
// per invocation, so the caller can compute P50/P95/max without shell
// timestamp portability problems. Child stdout is discarded; stderr is
// inherited for diagnostics. Compile with:
//   rustc --edition 2021 -O scripts/bench/sample.rs -o <out>
//
// Usage: sample [--n N] [--warmup W] -- <cmd> [args...]

use std::process::{Command, Stdio};
use std::time::Instant;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut n = 30usize;
    let mut warmup = 1usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--n" => {
                n = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(n);
                i += 2;
            }
            "--warmup" => {
                warmup = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(warmup);
                i += 2;
            }
            "--" => {
                args.drain(..=i);
                break;
            }
            other => {
                eprintln!("sample: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    if args.is_empty() || n == 0 {
        eprintln!("sample: usage: sample [--n N] [--warmup W] -- <cmd> [args...]");
        std::process::exit(2);
    }

    let run = |capture_stdout: bool| -> Option<f64> {
        let start = Instant::now();
        let status = Command::new(&args[0])
            .args(&args[1..])
            .stdin(Stdio::null())
            .stdout(if capture_stdout {
                Stdio::null()
            } else {
                Stdio::inherit()
            })
            .stderr(Stdio::inherit())
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        Some(start.elapsed().as_secs_f64() * 1000.0)
    };

    for _ in 0..warmup {
        if run(true).is_none() {
            eprintln!("sample: warmup invocation failed");
            std::process::exit(1);
        }
    }
    let mut failures = 0usize;
    for _ in 0..n {
        match run(true) {
            Some(ms) => println!("{ms:.3}"),
            None => failures += 1,
        }
    }
    if failures > 0 {
        eprintln!("sample: {failures}/{n} invocations failed");
        std::process::exit(1);
    }
}
