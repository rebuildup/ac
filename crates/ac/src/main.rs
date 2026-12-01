// The CLI's daemon/IPC/job paths are unix-only in Phase 1 (ADR-0006);
// on other targets they stay compiled as the Phase 2 seam, so
// unreachable-code lints are suppressed there.
#![cfg_attr(not(unix), allow(dead_code))]
mod analysis;
#[cfg(unix)]
mod analyze_run;
mod auth;
mod bound_display;
mod casegen;
mod cli;
mod client;
mod clipboard;
mod contest;
mod daemon;
mod doctor;
mod dropbox;
#[cfg(unix)]
mod evalrun;
mod fixture;
mod judge_profile;
mod output;
mod problem;
mod proto;
mod samples;
mod source_analysis;
mod system_cases;
mod testrun;
#[cfg(unix)]
mod tui;
mod workspace;

fn main() -> std::process::ExitCode {
    cli::run()
}
