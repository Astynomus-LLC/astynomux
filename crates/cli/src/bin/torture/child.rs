use std::io::{self, BufRead, IsTerminal, Read, Write};

use anyhow::{Context, Result, ensure};
use terminal_size::{Height, Width, terminal_size_of};

use super::workload::{BURSTS, QUARTERS, REPEATS, paste_text, point, witness};

pub(super) const ON: &[u8] = b"\x1b[?1000h\x1b[?1006h\x1b[?2004h";
pub(super) const OFF: &[u8] = b"\x1b[?1000l\x1b[?1006l\x1b[?2004l";
pub(super) const MARKER_ROW: u16 = 11;

#[cfg(unix)]
fn raw_console() -> Result<()> {
    use rustix::termios::{OptionalActions, tcgetattr, tcsetattr};
    let input = io::stdin();
    let mut attrs = tcgetattr(&input)?;
    attrs.make_raw();
    tcsetattr(&input, OptionalActions::Now, &attrs)?;
    Ok(())
}

#[cfg(windows)]
fn raw_console() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, SetConsoleMode,
    };
    astynomux_cli::enable_vt_output()?;
    let input = io::stdin();
    let handle = input.as_raw_handle();
    let mut mode = 0;
    // SAFETY: input owns this console handle; mode is valid for the call.
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    mode &= !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT);
    mode |= ENABLE_VIRTUAL_TERMINAL_INPUT;
    if unsafe { SetConsoleMode(handle, mode) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn marker(out: &mut impl Write, label: &str) -> Result<()> {
    write!(out, "\x1b[{};1H\x1b[2K{label}", MARKER_ROW + 1)?;
    Ok(out.flush()?)
}

fn gate(input: &mut impl Read, expected: u8) -> Result<()> {
    let mut byte = [0];
    input.read_exact(&mut byte)?;
    ensure!(
        byte[0] == expected,
        "expected ack {expected}, got {}",
        byte[0]
    );
    Ok(())
}

fn receive(input: &mut impl BufRead, seed: u64, on: bool) -> Result<usize> {
    // Independent wire oracle: do not call either encoder in the recipient.
    let text = paste_text(seed, on);
    let (x, y) = point(seed);
    let expected = if on {
        format!(
            "\x1b[200~{text}\x1b[201~\x1b[<2;{};{}M\x1b[<2;{};{}m!",
            x + 1,
            y + 1,
            x + 1,
            y + 1
        )
    } else {
        format!("{text}!")
    };
    let mut got = Vec::new();
    input.take(4096).read_until(b'!', &mut got)?;
    if got != expected.as_bytes() {
        let offset = got
            .iter()
            .zip(expected.bytes())
            .take_while(|(a, b)| **a == *b)
            .count();
        anyhow::bail!(
            "input on={on}: byte {offset} got {:?}, expected {:?} (len {})",
            got.get(offset),
            expected.as_bytes().get(offset),
            got.len()
        );
    }
    Ok(got.len())
}

pub(super) fn run(seed: u64) -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "child requires a PTY"
    );
    raw_console()?;
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    out.write_all(b"\x1b[2J\x1b[Hprimary\x1b[2;1Hretained")?;
    marker(&mut out, "primary ready")?;
    gate(&mut input, b'g')?;
    out.write_all(b"\x1b[?1049h\x1b[2J\x1b[Halternate\x1b[2;1Htemporary")?;
    marker(&mut out, "alternate ready")?;
    gate(&mut input, b'g')?;
    out.write_all(b"\x1b[?1049l")?;
    marker(&mut out, "primary restored")?;
    gate(&mut input, b'g')?;

    out.write_all(ON)?;
    marker(&mut out, "input on")?;
    let n = receive(&mut input, seed, true)?;
    out.write_all(OFF)?;
    marker(&mut out, &format!("input off: received {n}"))?;
    let n = receive(&mut input, seed, false)?;
    marker(&mut out, &format!("burst ready: received {n}"))?;

    let mut block = Vec::new();
    let mut payload_bytes = 0;
    for burst in 0..BURSTS {
        gate(&mut input, b'g')?;
        for quarter in 0..QUARTERS {
            let prefix = format!("\x1b[{};1H{}:", 4 + quarter, witness(seed, burst, quarter));
            block.clear();
            for n in 0..REPEATS {
                block.extend_from_slice(prefix.as_bytes());
                write!(block, "{n:04x}")?;
            }
            out.write_all(&block)?;
            payload_bytes += block.len();
            if quarter == 0 {
                marker(&mut out, &format!("in flight {burst}"))?;
                gate(&mut input, b'r')?;
            }
        }
        // Only probe after all master-side resizes were acknowledged. Output
        // is not paced by individual writes or sleeps; the PTY must drain it.
        gate(&mut input, b's')?;
        let (Width(w), Height(h)) =
            terminal_size_of(io::stdout()).context("cannot query slave viewport")?;
        marker(&mut out, &format!("batch {burst}: {w}x{h} {payload_bytes}"))?;
    }
    gate(&mut input, b'q')?;
    out.write_all(b"\x1b[2;1H\x1b[2Kdrained")?;
    out.flush()?;
    Ok(())
}
