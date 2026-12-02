#[path = "torture/child.rs"]
mod child;
#[path = "torture/workload.rs"]
mod workload;

use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::{CommandBuilder, MouseButton, Pty, Signal, Size, Terminal};
use tokio::time::timeout;

use workload::{BURSTS, QUARTERS, REPEATS, Rng, paste_text, point, witness};

const USAGE: &str = "Usage: astynomux-torture [--seed N]";
const DEFAULT_SEED: u64 = 0xa57_2024;

// Each checkpoint stays on screen until the recipient receives the next ack.
// Test the whole expected image: ConPTY can repaint rows in a different order
// than the application's writes. Subscribe *before* inspecting the grid.
async fn checkpoint(pty: &Pty, label: &str, rows: &[(u16, &str)]) -> Result<()> {
    let mut revisions = pty.subscribe();
    let exited = pty.wait();
    tokio::pin!(exited);
    let observe = async {
        loop {
            if pty.with_terminal(|t| {
                t.row_text(child::MARKER_ROW).as_deref() == Some(label)
                    && rows
                        .iter()
                        .all(|&(y, text)| t.row_text(y).as_deref() == Some(text))
            }) {
                return Ok(());
            }
            tokio::select! {
                r = revisions.changed() => r.context("revision stream closed")?,
                r = &mut exited => bail!("child exited early: {}", r?),
            }
        }
    };
    timeout(Duration::from_secs(8), observe)
        .await
        .context("checkpoint timed out")
        .and_then(|r| r)
        .with_context(|| {
            let grid = pty.with_terminal(|t| {
                (0..t.size().rows())
                    .filter_map(|y| t.row_text(y))
                    .collect::<Vec<_>>()
            });
            format!("awaiting {label:?}, rows={rows:?}; observed grid={grid:?}")
        })
}

fn encode(t: &Terminal, seed: u64, on: bool) -> Result<Vec<u8>> {
    let text = paste_text(seed, on);
    let mut packet = t.paste(&text).into_owned();
    let (x, y) = point(seed);
    for pressed in [true, false] {
        let report = t.mouse_button(MouseButton::Right, pressed, x, y);
        ensure!(
            report.is_some() == on,
            "unexpected mouse report on={on} pressed={pressed}: {report:?}"
        );
        if let Some(report) = report {
            packet.extend_from_slice(&report);
        }
    }
    packet.push(b'!');
    Ok(packet)
}

async fn live(pty: &Pty, seed: u64) -> Result<()> {
    let primary = [(0, "primary"), (1, "retained")];
    checkpoint(pty, "primary ready", &primary).await?;
    pty.write(b"g").await?;
    checkpoint(
        pty,
        "alternate ready",
        &[(0, "alternate"), (1, "temporary")],
    )
    .await?;
    pty.write(b"g").await?;
    checkpoint(pty, "primary restored", &primary).await?;
    println!("alternate screen: 1 live switch and restoration verified");
    pty.write(b"g").await?;

    checkpoint(pty, "input on", &[]).await?;
    let mut rng = Rng(seed ^ 0x1a89);
    let mut input_chunks = 0;
    for on in [true, false] {
        // Only the live grid can tell a client which input modes to use.
        // If a backend filters the child's DECSET, report the gap; never
        // synthesize it in another parser to make the test pass.
        let packet = pty.with_terminal(|t| encode(t, seed, on))?;
        let mut left = packet.as_slice();
        while !left.is_empty() {
            let n = (1 + usize::from(rng.below(29))).min(left.len());
            pty.write(&left[..n]).await?;
            left = &left[n..];
            input_chunks += 1;
        }
        let next = if on { "input off" } else { "burst ready" };
        checkpoint(pty, &format!("{next}: received {}", packet.len()), &[]).await?;
        println!(
            "paste + mouse on={on}: recipient verified {} bytes including packet delimiter",
            packet.len()
        );
    }
    println!("randomized input: {input_chunks} live PTY writes");

    let mut storm = Rng(seed ^ 0x62cf);
    let mut resizes = 0;
    let mut witnesses = 0;
    let mut payload_bytes = 0;
    for burst in 0..BURSTS {
        pty.write(b"g").await?;
        let labels: [_; QUARTERS] =
            std::array::from_fn(|q| format!("{}:{:04x}", witness(seed, burst, q), REPEATS - 1));
        let rows: [_; QUARTERS] = std::array::from_fn(|q| (3 + q as u16, labels[q].as_str()));
        checkpoint(pty, &format!("in flight {burst}"), &rows[..1]).await?;
        // The child floods the PTY while this side changes its viewport. Size
        // bands alternate to make every step a real resize, not a no-op.
        for step in 0..6 {
            let width = if step % 2 == 0 { 48 } else { 72 };
            let size = Size::new(width + storm.below(12), 14 + storm.below(9))?;
            pty.resize(size).await?;
            ensure!(
                pty.with_terminal(Terminal::size) == size,
                "grid missed resize {burst}:{step} to {size:?}"
            );
            resizes += 1;
            if step == 0 {
                // Force at least one real resize between portions of this
                // flood regardless of how the OS schedules its PTY threads.
                pty.write(b"r").await?;
            }
        }
        pty.write(b"s").await?;
        let size = pty.with_terminal(Terminal::size);
        // Each addressed record has a six-byte CUP (rows 4..7, column 1).
        payload_bytes += labels
            .iter()
            .map(|s| (6 + s.len()) * REPEATS)
            .sum::<usize>();
        let marker = format!(
            "batch {burst}: {}x{} {payload_bytes}",
            size.cols(),
            size.rows()
        );
        checkpoint(pty, &marker, &rows).await?;
        witnesses += rows.len();
    }
    pty.write(b"q").await?;
    let status = pty.wait().await?;
    ensure!(status.success(), "child failed: {status}");
    ensure!(
        pty.with_terminal(|t| t.row_text(1)).as_deref() == Some("drained"),
        "wait lost child tail"
    );
    println!(
        "resize storm: {resizes} grid resizes, {BURSTS} slave-size probes; flood: {payload_bytes} payload bytes, {witnesses} visible row witnesses, trailing output drained"
    );
    Ok(())
}

async fn parent(seed: u64) -> Result<()> {
    println!("astynomux-torture seed={seed}");
    workload::parser(seed)?;
    let mut cmd = CommandBuilder::new(std::env::current_exe()?);
    cmd.args(["--pty-child", &seed.to_string()]);
    let pty = timeout(Duration::from_secs(10), Pty::spawn(cmd, Size::new(64, 18)?))
        .await
        .context("PTY spawn timed out")??;
    let result = timeout(Duration::from_secs(40), live(&pty, seed))
        .await
        .context("live workload timed out")
        .and_then(|r| r);
    if result.is_err() {
        // The recipient may be waiting at a gate. Do not leave it (or a
        // blocked reader) around after a failed oracle or deadline.
        let cleanup = timeout(Duration::from_secs(3), async {
            let _ = pty.signal(Signal::Kill).await;
            pty.wait().await
        })
        .await;
        if !matches!(cleanup, Ok(Ok(_))) {
            eprintln!("PTY cleanup did not complete: {cleanup:?}");
        }
    }
    result
}

async fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(option) = args.next() else {
        return parent(DEFAULT_SEED).await;
    };
    if matches!(option.as_str(), "--help" | "-h") && args.len() == 0 {
        println!("{USAGE}");
        return Ok(());
    }
    ensure!(
        matches!(option.as_str(), "--seed" | "--pty-child") && args.len() == 1,
        USAGE
    );
    let seed: u64 = args
        .next()
        .unwrap()
        .parse()
        .context("seed must be an unsigned decimal integer")?;
    if option == "--pty-child" {
        child::run(seed)
    } else {
        parent(seed).await
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("astynomux-torture: {error:#}");
        std::process::exit(1);
    }
}
