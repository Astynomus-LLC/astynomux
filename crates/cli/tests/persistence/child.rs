//! Real PTY children selected by `--exact child::{editor,worker}`. File locks
//! let the parent release output *after* the last acknowledged layout change.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use serde_json::json;

#[test]
#[ignore = "editor process launched on a daemon PTY"]
fn editor() -> Result<()> {
    run()
}

#[test]
#[ignore = "worker process launched on a daemon PTY"]
fn worker() -> Result<()> {
    run()
}

fn run() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("ASTYNOMUX_TEST_ROOT").context("no sandbox")?);
    let pid = std::process::id();
    // Count actual executions independently of any status supplied by the daemon.
    let record = File::create_new(root.join("launches").join(pid.to_string()))?;
    #[cfg(windows)]
    astynomux_cli::enable_vt_output()?;
    let branch = Command::new("git")
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()?;
    ensure!(
        branch.status.success(),
        "{}",
        String::from_utf8_lossy(&branch.stderr)
    );
    // The lifetime lock also proves these original children release their handles
    // on daemon death, without testing a potentially recycled process ID.
    let alive = File::create(root.join(format!("alive-{pid}")))?;
    alive.lock()?;
    serde_json::to_writer(
        record,
        &json!({
            "cwd": std::env::current_dir()?.canonicalize()?,
            "branch": String::from_utf8(branch.stdout)?.trim(),
            "argv": std::env::args().collect::<Vec<_>>()
        }),
    )?;

    let mut out = io::stdout().lock();
    // No clear/reset on boot: stale history or modes on respawn remain visible.
    write!(out, "\r\n{pid} BOOT")?;
    out.flush()?;
    for phase in ["periodic", "shutdown"] {
        File::open(root.join(phase))?.lock_shared()?;
        write!(out, "\x1b[2J\x1b[3J\x1b[H")?;
        for row in 0..15 {
            write!(out, "L{row:02}\r\n")?;
        }
        write!(out, "\x1b[1;38;2;17;93;201m界e\u{301}\x1b[0m\r\n")?;
        write!(out, "\x1b[?1h\x1b[?2004h\x1b[?25l{phase} {pid}")?;
        out.flush()?;
    }
    // Stay in the foreground until explicitly killed (or the daemon dies).
    let mut byte = [0];
    let _ = io::stdin().read(&mut byte)?;
    Ok(())
}
