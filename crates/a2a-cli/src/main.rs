//! a2a: command line interface for A2A Studio. Bootstrap skeleton.

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "A2A Studio",
    bin_name = "a2a",
    version,
    about = "A2A Studio command line interface"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the application name and version.
    Info,
}

fn info_line() -> String {
    format!("{} {}", a2a_core::APP_NAME, a2a_core::version())
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Info) | None => println!("{}", info_line()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_line_contains_app_name_and_version() {
        let line = info_line();
        assert!(line.contains(a2a_core::APP_NAME));
        assert!(line.contains(a2a_core::version()));
    }
}
