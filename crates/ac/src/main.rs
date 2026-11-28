mod cli;
mod client;
mod contest;
mod daemon;
mod doctor;
mod output;
mod proto;
mod workspace;

fn main() -> std::process::ExitCode {
    cli::run()
}
