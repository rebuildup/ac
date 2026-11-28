use clap::{Parser, Subcommand};
use std::process::Command;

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
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        None | Some(Commands::Doctor) => doctor(),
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
}
