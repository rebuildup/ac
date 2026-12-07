// The CLI's daemon/IPC/job paths are unix-only in Phase 1 (ADR-0006);
// on other targets they stay compiled as the Phase 2 seam, so
// unreachable-code lints are suppressed there.
#![cfg_attr(not(unix), allow(dead_code))]

// mimalloc returns freed pages to the OS eagerly; glibc's per-thread
// arenas keep ~55MB of dirty analysis pages mapped after each worker
// exits, so consecutive `source.analyze` runs accumulate daemon RSS
// on Linux (#409). The daemon and CLI share this binary, so the
// allocator covers both.
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod analysis;
mod auth;
mod browser_auth;
mod cli;
mod clipboard;
mod competition;
mod daemon;
mod doctor;
mod execution;
mod ipc;
mod output;
mod source_analysis;
#[cfg(unix)]
mod tui;
mod workspace;

pub(crate) use competition::{
    casegen, contest, dropbox, judge_profile, problem_target, samples, system_cases,
};
#[cfg(unix)]
pub(crate) use competition::problem;
pub(crate) use execution::auto_prepare;
#[cfg(any(unix, test))]
pub(crate) use execution::testrun;
#[cfg(unix)]
pub(crate) use execution::{analyze_run, evalrun};
pub(crate) use ipc::{client, proto};
#[cfg(unix)]
pub(crate) use ipc::fixture;
pub(crate) use output::bound_display;

fn main() -> std::process::ExitCode {
    cli::run()
}
