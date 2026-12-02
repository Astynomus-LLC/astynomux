//! Single-child command plumbing shared by the two local executables.

use std::ffi::OsString;

use anyhow::{Result, anyhow};
use astynomux_core::{CommandBuilder, ExitStatus, Pty, Signal};

/// Preserve argv (including non-UTF-8 Unix arguments); never invoke a shell implicitly.
pub fn command(mut argv: impl Iterator<Item = OsString>) -> Result<CommandBuilder> {
    let program = argv.next().ok_or_else(|| anyhow!("missing command"))?;
    let mut cmd = CommandBuilder::new(program);
    cmd.args(argv);
    Ok(cmd)
}

/// The CLI owns one PTY. Host interrupt/termination goes to its child; ordinary
/// completion waits for the reader as well, so the final grid can be inspected.
pub async fn supervise(pty: &Pty) -> Result<ExitStatus> {
    #[cfg(unix)]
    let (mut interrupt, mut terminate) = {
        use tokio::signal::unix::{SignalKind, signal};
        (
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        )
    };
    let wait = pty.wait();
    tokio::pin!(wait);
    loop {
        #[cfg(unix)]
        let signal = tokio::select! {
            result = &mut wait => return result,
            _ = interrupt.recv() => Signal::Interrupt,
            _ = terminate.recv() => Signal::Terminate,
        };
        #[cfg(windows)]
        let signal = tokio::select! {
            result = &mut wait => return result,
            result = tokio::signal::ctrl_c() => { result?; Signal::Interrupt },
        };
        pty.signal(signal).await?;
    }
}

pub fn exit_with(result: Result<ExitStatus>) -> ! {
    match result {
        Ok(status) => {
            if let Some(signal) = status.signal() {
                eprintln!("child terminated by {signal}");
            }
            std::process::exit(status.exit_code() as i32);
        }
        Err(error) => {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
    }
}

/// Enable VT processing in a Windows *child* which emits escape sequences.
/// A ConPTY console handle is not a transparent byte pipe.
#[cfg(windows)]
pub fn enable_vt_output() -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, SetConsoleMode,
    };
    let stdout = std::io::stdout();
    let handle = stdout.as_raw_handle();
    let mut mode = 0;
    // SAFETY: stdout owns the live console handle; mode is writable for the call.
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0
        || unsafe {
            SetConsoleMode(
                handle,
                mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            )
        } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
