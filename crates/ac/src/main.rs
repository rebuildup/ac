mod auth;
mod casegen;
mod cli;
mod client;
mod clipboard;
mod contest;
mod daemon;
mod doctor;
#[cfg(unix)]
mod evalrun;
mod fixture;
mod judge_profile;
mod output;
mod problem;
mod proto;
mod testrun;
mod workspace;

fn main() -> std::process::ExitCode {
    cli::run()
}
