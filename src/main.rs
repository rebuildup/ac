//! Process entry point: parse args, dispatch, map errors to exit
//! codes. All behavior lives in `commands::*`.

mod activity;
mod atcoder;
mod bridge;
mod browser;
mod cache;
mod cli;
mod commands;
mod config;
mod error;
mod http;
mod json;
mod parse;
mod rating;
mod rustenv;
mod state;
mod tui;
mod ui;
mod workspace;

use clap::{CommandFactory, Parser};
use cli::{Cli, Command};
use error::Result;

fn main() {
    let cli = Cli::parse();
    let json = cli.json;
    let Some(command) = cli.command else {
        // Bare `atc`: the minimal TUI on a TTY, help otherwise.
        if tui::launchable(json) {
            exit_on(tui::run());
            return;
        }
        let mut cmd = Cli::command();
        let _ = cmd.print_help();
        return;
    };
    let result = match command {
        Command::Init { dir } => commands::init::run(dir, json),
        Command::Doctor => commands::doctor::run(json),
        Command::Login => commands::login::run(json),
        Command::Extension => commands::extension::run(json),
        Command::Logout => commands::logout::run(json),
        Command::Join { target } => commands::join::run(&target, json),
        Command::Get { problem } => commands::get::run(problem.as_deref(), json),
        Command::Env { command } => match command {
            cli::EnvCommand::Sync { contest, url } => {
                commands::env::sync(commands::env::SyncArgs { contest, url }, json)
            }
            cli::EnvCommand::Status => commands::env::status(json),
        },
        Command::Test {
            problem,
            case,
            timeout,
        } => commands::test::run(problem.as_deref(), case, timeout, json),
        Command::Submit { problem, language } => {
            commands::submit::run(problem.as_deref(), language.as_deref(), json)
        }
    };
    exit_on(result);
}

fn exit_on(result: Result<()>) {
    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(err.code());
    }
}

/// Shared result alias used across command modules.
pub type CmdResult<T = ()> = Result<T>;
