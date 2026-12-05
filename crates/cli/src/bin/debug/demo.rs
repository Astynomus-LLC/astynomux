use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use astynomux_core::{Color, CommandBuilder, ExitStatus, Flags, NamedColor, Pty, Size, Terminal};
use terminal_size::{Height, Width, terminal_size_of};

const TEXT: &str = "abcdefghij";

/// A real executable on the slave end. Probe stdout, not the parent's grid.
pub(super) fn child() -> Result<ExitStatus> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "demo child requires a PTY"
    );
    #[cfg(windows)]
    astynomux_cli::enable_vt_output()?;
    let mut out = io::stdout().lock();
    write!(out, "\x1b[1;31m{TEXT}\x1b[0m")?;
    out.flush()?;
    let mut line = String::new();
    ensure!(
        io::stdin().read_line(&mut line)? > 0,
        "no resize acknowledgement"
    );
    let (Width(cols), Height(rows)) =
        terminal_size_of(io::stdout()).context("could not query slave terminal size")?;
    write!(out, "\x1b[4;1H{cols}x{rows}")?;
    out.flush()?;
    Ok(ExitStatus::with_exit_code(37))
}

fn red_bold(t: &Terminal, col: u16, row: u16) -> bool {
    t.cell(col, row)
        .is_some_and(|c| c.fg == Color::Named(NamedColor::Red) && c.flags.contains(Flags::BOLD))
}

async fn observe() -> Result<()> {
    let mut cmd = CommandBuilder::new(std::env::current_exe()?);
    cmd.arg("--demo-child");
    let pty = Pty::spawn(cmd, Size::new(12, 5)?).await?;
    let mut output = pty.subscribe();
    while !pty.with_terminal(|t| t.row_text(0).as_deref() == Some(TEXT)) {
        output.changed().await?;
    }
    println!("before resize:");
    pty.with_terminal(|t| -> Result<()> {
        super::dump(t)?;
        ensure!(
            t.cursor() == (10, 0) && red_bold(t, 9, 0),
            "incorrect initial cells/cursor"
        );
        Ok(())
    })?;
    pty.resize(Size::new(6, 5)?).await?;
    println!("after resize, before releasing child:");
    pty.with_terminal(|t| -> Result<()> {
        super::dump(t)?;
        ensure!(
            t.row_text(0).as_deref() == Some("abcdef")
                && t.row_text(1).as_deref() == Some("ghij")
                && t.cursor() == (4, 1)
                && red_bold(t, 3, 1),
            "reflow lost text, style or cursor"
        );
        Ok(())
    })?;
    pty.write(b"\r").await?;
    let status = pty.wait().await?;
    let size_read_by_child = pty
        .with_terminal(|t| t.row_text(3))
        .context("missing probe row")?;
    println!("child read its terminal size: {size_read_by_child:?}\nexit: {status}");
    ensure!(
        size_read_by_child == "6x5" && status.exit_code() == 37 && status.signal().is_none(),
        "incorrect slave size or child status"
    );
    Ok(())
}

pub(super) async fn run() -> Result<ExitStatus> {
    tokio::time::timeout(Duration::from_secs(10), observe())
        .await
        .context("live resize demo timed out")??;
    Ok(ExitStatus::with_exit_code(0))
}
