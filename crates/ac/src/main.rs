mod cli;
mod client;
mod clipboard;
mod contest;
mod daemon;
mod doctor;
mod output;
mod problem;
mod proto;
mod workspace;

fn main() -> std::process::ExitCode {
    cli::run()
}
