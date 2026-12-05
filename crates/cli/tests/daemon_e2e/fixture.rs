use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use terminal_size::{Height, Width, terminal_size_of};

#[cfg(unix)]
fn raw_input() -> Result<()> {
    use rustix::termios::{OptionalActions, tcgetattr, tcsetattr};
    let input = io::stdin();
    let mut attrs = tcgetattr(&input)?;
    attrs.make_raw();
    tcsetattr(&input, OptionalActions::Now, &attrs)?;
    Ok(())
}

#[cfg(windows)]
fn raw_input() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, SetConsoleMode,
    };
    astynomux_cli::enable_vt_output()?;
    let input = io::stdin();
    let handle = input.as_raw_handle();
    let mut mode = 0;
    // SAFETY: the standard input console handle remains open throughout.
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0
        || unsafe {
            SetConsoleMode(
                handle,
                (mode & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT))
                    | ENABLE_VIRTUAL_TERMINAL_INPUT,
            )
        } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn expect(input: &mut impl Read, byte: u8) -> Result<()> {
    let mut got = [0];
    input.read_exact(&mut got)?;
    ensure!(got == [byte], "expected input {byte:#x}, got {got:?}");
    Ok(())
}

// A cursor-position reply is a consumption barrier: preceding output reached
// the terminal before we publish readiness or let a new observer attach.
fn consumed(input: &mut impl Read, out: &mut impl Write) -> Result<()> {
    out.write_all(b"\x1b[6n")?;
    out.flush()?;
    let mut reply = [0; 32];
    for i in 0..reply.len() {
        input.read_exact(&mut reply[i..=i])?;
        if reply[i] == b'R' {
            ensure!(
                reply[..i].starts_with(b"\x1b["),
                "bad cursor reply {:?}",
                &reply[..=i]
            );
            return Ok(());
        }
    }
    anyhow::bail!("unterminated cursor reply: {reply:?}")
}

// A real slave-side program, invoked by `astynomux-cli create ... -- <test-exe>`.
// The ignored entry is a child executable selector, not a platform exclusion.
#[test]
#[ignore = "PTY child for the two-client daemon test"]
fn pane_program() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("ASTYNOMUX_TEST_ROOT").context("missing test root")?);
    let cwd = std::env::current_dir()?.canonicalize()?;
    ensure!(
        cwd.parent() == Some(root.join("data/worktrees").canonicalize()?.as_path()),
        "unexpected cwd {cwd:?}"
    );
    let name = cwd.file_name().unwrap().to_str().unwrap();
    let pid = std::process::id();
    fs::write("task.txt", format!("{name} pid={pid}\n"))?;
    fs::write("staged.txt", format!("staged by {name}\n"))?;
    let staged = std::process::Command::new("git")
        .args(["add", "--", "staged.txt"])
        .output()?;
    ensure!(
        staged.status.success(),
        "stage in {cwd:?}: {}",
        String::from_utf8_lossy(&staged.stderr)
    );

    raw_input()?;
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    write!(out, "\x1b[2J\x1b[3J\x1b[HREADY pid={pid}")?;
    consumed(&mut input, &mut out)?;
    // Atomic publication lets the test read our actual cwd/PID even for the
    // second task, which deliberately never receives an interactive client.
    fs::write(
        root.join(format!("{name}.tmp")),
        format!("{pid}\n{}", cwd.display()),
    )?;
    fs::rename(
        root.join(format!("{name}.tmp")),
        root.join(format!("{name}.ready")),
    )?;
    expect(&mut input, b'k')?; // no newline; cooked keyboard forwarding would stall
    let mut burst = String::from("\x1b[2J\x1b[3J\x1b[H");
    for n in 1..=12 {
        use std::fmt::Write;
        write!(burst, "L{n:02}\r\n")?;
    }
    write!(out, "{burst}RAW pid={pid} key=6b")?;
    out.flush()?;

    expect(&mut input, b's')?;
    let (Width(cols), Height(rows)) = terminal_size_of(io::stdout()).context("query slave size")?;
    write!(out, "\r\nSIZE {cols}x{rows}")?;
    out.flush()?;
    expect(&mut input, b'!')?;
    write!(out, "\r\nARMED")?;
    out.flush()?;
    // Only the test process can release this lock, after both CLI processes
    // are reaped and the resize observer has completed its detach handshake.
    File::open(root.join("gate"))?.lock()?;
    for n in 1..=6 {
        write!(out, "\r\nH{n:02}")?;
    }
    write!(out, "\r\nHEADLESS pid={pid}")?;
    consumed(&mut input, &mut out)?;
    fs::write(root.join("headless.tmp"), pid.to_string())?;
    fs::rename(root.join("headless.tmp"), root.join("headless.done"))?;
    expect(&mut input, b'z')?;
    write!(out, "\x1b[?1h\r\nLIVE pid={pid}")?;
    out.flush()?;
    for b in b"\x1bOA" {
        expect(&mut input, *b)?;
    }
    write!(out, "\r\nKEY application-up")?;
    out.flush()?;
    // Remain the live foreground process until the explicit kill command.
    let mut tail = [0];
    input.read_exact(&mut tail)?;
    anyhow::bail!("unexpected final input: {tail:?}")
}
