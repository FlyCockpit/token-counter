//! Binary entry point.
//!
//! Responsibilities, in order:
//!   1. Parse arguments (clap).
//!   2. Initialize logging.
//!   3. Dispatch to the chosen subcommand or bare TUI.
//!   4. Map any error to a process exit code and a clean stderr message.

use std::io::IsTerminal;

use clap::Parser;

use token_counter::cli::{Cli, Command};
use token_counter::exit::ExitCode;
use token_counter::{commands, exit, logging, output};

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    logging::init(cli.log_format, cli.verbose, cli.quiet);

    let code = match run(&cli).await {
        Ok(()) => ExitCode::Success,
        Err(err) if exit::is_broken_pipe(&err) => ExitCode::Success,
        Err(err) => {
            let _ = output::diagnostic(format!("error: {}", exit::message_for(&err)));
            exit::code_for(&err)
        }
    };

    let _ = output::flush_stdout();
    std::process::exit(code as i32);
}

async fn run(cli: &Cli) -> anyhow::Result<()> {
    match &cli.command {
        Some(Command::Hello(args)) => commands::hello::run(args),
        Some(Command::Config(args)) => commands::config::run(args),
        Some(Command::Completions(args)) => commands::completions::run(args),
        Some(Command::Serve(args)) => commands::serve::run(args).await,
        None if std::io::stdout().is_terminal() => token_counter::tui::run().await,
        None => anyhow::bail!(
            "bare `token-counter` requires an interactive terminal; use `serve` for non-interactive proxying"
        ),
    }
}
