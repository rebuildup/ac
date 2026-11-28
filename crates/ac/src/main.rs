mod cli;
mod client;
mod daemon;
mod doctor;
mod output;
mod proto;

fn main() -> std::process::ExitCode {
    cli::run()
}
