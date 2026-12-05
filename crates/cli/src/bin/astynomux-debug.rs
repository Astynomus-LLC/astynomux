#[path = "debug/demo.rs"]
mod demo;
#[path = "debug/session_demo.rs"]
mod session_demo;

use std::io::{self, Write};

use anyhow::{Context, Result, bail};
use astynomux_cli::{command, exit_with, supervise};
use astynomux_core::{Cell, ExitStatus, Pty, Size, Terminal};

const USAGE: &str = "Usage: astynomux-debug [--size COLSxROWS] [--] COMMAND [ARG ...]\n       astynomux-debug --demo\n       astynomux-debug --session-demo";

fn dump(t: &Terminal) -> io::Result<()> {
    let out = io::stdout();
    let mut out = out.lock();
    let (x, y) = t.cursor();
    let size = t.size();
    writeln!(
        out,
        "grid {}x{} cursor=({x},{y}) [zero-based]",
        size.cols(),
        size.rows()
    )?;
    let style = |c: &Cell| (c.fg, c.bg, c.flags);
    let default_style = style(&Cell::default());
    for y in 0..size.rows() {
        writeln!(out, "  {y}: {:?}", t.row_text(y).unwrap())?;
        let mut x = 0;
        while x < size.cols() {
            let start = x;
            let attr = style(t.cell(x, y).unwrap());
            x += 1;
            while x < size.cols() && style(t.cell(x, y).unwrap()) == attr {
                x += 1;
            }
            if attr != default_style {
                writeln!(
                    out,
                    "     cols {start}..{x}: fg={:?} bg={:?} {:?}",
                    attr.0, attr.1, attr.2
                )?;
            }
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn run() -> Result<ExitStatus> {
    let mut args = std::env::args_os().skip(1).peekable();
    let mut size = Size::default();
    loop {
        let last_argument = args.len() == 1;
        match args.peek().and_then(|s| s.to_str()) {
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(ExitStatus::with_exit_code(0));
            }
            Some("--demo") if last_argument => return demo::run().await,
            Some("--demo-child") if last_argument => return demo::child(),
            Some("--session-demo") if last_argument => return session_demo::run().await,
            Some("--session-child-left") if last_argument => return session_demo::child('L'),
            Some("--session-child-right") if last_argument => return session_demo::child('R'),
            Some("--size") => {
                args.next();
                let arg = args.next().context(USAGE)?;
                let (cols, rows) = arg
                    .to_str()
                    .and_then(|s| s.split_once('x'))
                    .context(USAGE)?;
                size = Size::new(cols.parse()?, rows.parse()?)?;
            }
            Some("--") => {
                args.next();
                break;
            }
            Some(s) if s.starts_with('-') => bail!("unknown option {s:?}\n{USAGE}"),
            _ => break,
        }
    }
    let pty = Pty::spawn(command(args).context(USAGE)?, size).await?;
    let status = supervise(&pty).await?;
    pty.with_terminal(dump)?;
    println!("exit: {status}");
    Ok(status)
}

fn main() {
    exit_with(run());
}
