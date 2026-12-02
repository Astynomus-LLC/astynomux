use anyhow::{Context, Result};
use astynomux::{command, exit_with, supervise};
use astynomux_core::{ExitStatus, Pty, Size};

const USAGE: &str = "Usage: astynomuxd [--] COMMAND [ARG ...]\nOwn one local PTY until COMMAND exits. No listener or attachment protocol.";

#[tokio::main(flavor = "current_thread")]
async fn run() -> Result<ExitStatus> {
    let mut args = std::env::args_os().skip(1).peekable();
    match args.peek().and_then(|arg| arg.to_str()) {
        Some("--help" | "-h") => {
            println!("{USAGE}");
            return Ok(ExitStatus::with_exit_code(0));
        }
        Some("--") => {
            args.next();
        }
        _ => (),
    }
    let child = Pty::spawn(command(args).context(USAGE)?, Size::default()).await?;
    supervise(&child).await
}

fn main() {
    exit_with(run());
}
