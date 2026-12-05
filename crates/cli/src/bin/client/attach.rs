use std::io;
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use astynomux_cli::console::{Console, read_keyboard};
use astynomux_core::protocol::{Frame, Input, Reply, Request, read_reply, write_request};
use astynomux_core::transport::Stream;
use tokio::io::{AsyncBufRead, BufReader};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

use super::{control, control_ok, display, open, tty};

// stdio on a Windows console or inherited pipe is not an async socket. Do
// not use tokio::io::stdin()/spawn_blocking: shutdown would join a blocked
// read even after the session was killed or the daemon connection closed.
fn read_input(queue: mpsc::Sender<Vec<u8>>) -> io::Result<()> {
    read_keyboard(|buf| {
        let end = buf.iter().position(|&b| b == 0x1d).unwrap_or(buf.len());
        if end != 0 {
            // Bound paste backlog without ever blocking the detach key behind
            // a child that no longer reads its PTY. Never silently drop input.
            match queue.try_send(buf[..end].to_vec()) {
                Ok(()) => (),
                Err(mpsc::error::TrySendError::Closed(_)) => return Ok(false),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    return Err(io::Error::other(
                        "input queue full; session is not consuming input",
                    ));
                }
            }
        }
        Ok(end == buf.len())
    })
}

async fn send_input(
    socket: &Path,
    session: u64,
    pane: u64,
    mut queue: mpsc::Receiver<Vec<u8>>,
) -> Result<()> {
    while let Some(bytes) = queue.recv().await {
        let request = Request::Input {
            session,
            pane: Some(pane),
            input: Input::Bytes { bytes },
        };
        control_ok(socket, &request).await?;
    }
    Ok(())
}

async fn resize(socket: &Path, session: u64, pane: u64, cols: u16, rows: u16) -> Result<()> {
    control_ok(
        socket,
        &Request::Resize {
            session,
            pane: Some(pane),
            cols,
            rows,
        },
    )
    .await
}

async fn watch_size(
    socket: &Path,
    session: u64,
    pane: u64,
    mut previous: Option<(u16, u16)>,
) -> Result<()> {
    #[cfg(unix)]
    let mut winch = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    loop {
        // Subscribe before sampling: catch resizes during the attach handshake.
        let size = tty::pane_size();
        if size != previous {
            if let Some((cols, rows)) = size {
                resize(socket, session, pane, cols, rows).await?;
            }
            previous = size;
        }
        #[cfg(unix)]
        winch.recv().await.context("SIGWINCH listener closed")?;
        #[cfg(windows)]
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn receive(
    mut reader: impl AsyncBufRead + Unpin,
    frames: mpsc::Sender<Frame>,
    mut stop_drawing: watch::Receiver<bool>,
) -> Result<()> {
    // One persistent read future; resize/input must never cancel half a line.
    loop {
        match read_reply(&mut reader)
            .await?
            .context("daemon disconnected during attach")?
        {
            Reply::Frame { frame } => {
                if !*stop_drawing.borrow() {
                    tokio::select! {
                        sent = frames.send(frame) => sent.context("terminal output closed")?,
                        _ = stop_drawing.changed() => (),
                    }
                }
            }
            Reply::Ended | Reply::Detached => return Ok(()),
            Reply::Error { code, message } => bail!("{code}: {message}"),
            _ => bail!("unexpected daemon reply during attach"),
        }
    }
}

async fn interact(
    socket: &Path,
    session: u64,
    pane: u64,
    stream: Stream,
    initial_size: Option<(u16, u16)>,
    mut signal: tty::Stop,
    frames: mpsc::Sender<Frame>,
    stop_drawing: &watch::Sender<bool>,
) -> Result<()> {
    let (read, mut write) = tokio::io::split(stream);
    let replies = receive(BufReader::new(read), frames, stop_drawing.subscribe());
    tokio::pin!(replies);

    let (queue, pending) = mpsc::channel(256);
    let (done, mut keyboard) = oneshot::channel();
    thread::Builder::new()
        .name("keyboard".into())
        .spawn(move || {
            let _ = done.send(read_input(queue));
        })?;
    let input = send_input(socket, session, pane, pending);
    tokio::pin!(input);
    let mut delivered = true;
    tokio::select! {
        biased;
        _ = signal.wait() => (),
        eof = &mut keyboard => {
            eof.context("keyboard reader stopped")??;
            // Deliver text preceding Ctrl-] (including a pipe's final write),
            // but never let a stuck input control RPC trap the user here.
            match timeout(Duration::from_millis(500), &mut input).await {
                Ok(result) => result?,
                Err(_) => delivered = false,
            }
        }
        result = &mut input => {
            result?;
            keyboard.await.context("keyboard reader stopped")??;
        }
        result = &mut replies => return result,
        result = watch_size(socket, session, pane, initial_size) => return result,
    }

    stop_drawing.send_replace(true);
    timeout(Duration::from_secs(2), async {
        write_request(&mut write, &Request::Detach).await?;
        replies.await
    })
    .await
    .context("daemon did not acknowledge detach; connection closed")??;
    if !delivered {
        bail!("detached before the daemon acknowledged all input");
    }
    Ok(())
}

pub(super) async fn run(socket: &Path, session: u64, requested: Option<u64>) -> Result<()> {
    // Resolve once: a concurrent split can change focus while this client is
    // reading its keyboard. Every RPC from this view must target the same ID.
    let Reply::Sessions { sessions } = control(socket, &Request::List).await? else {
        bail!("expected a session list");
    };
    let info = sessions
        .iter()
        .find(|s| s.id == session)
        .context("session not found")?;
    let pane = requested.unwrap_or(info.pane);
    let running = match info.running {
        None => true, // Old daemon: retains its original resize-on-attach policy.
        Some(false) => false,
        Some(true) => {
            let Reply::Session { session: details } =
                control(socket, &Request::Inspect { session }).await?
            else {
                bail!("expected session details");
            };
            details
                .panes
                .iter()
                .find(|p| p.metadata.id == pane)
                .context("pane not found")?
                .running
        }
    };
    let size = tty::pane_size();
    // Merely opening a stopped pane must not reflow its saved grid. The user
    // can still request a resize by changing the size of the viewing terminal.
    if running && let Some((cols, rows)) = size {
        resize(socket, session, pane, cols, rows).await?;
    }
    let stream = open(
        socket,
        &Request::Attach {
            session,
            pane: Some(pane),
            graphics: false,
        },
    )
    .await?;
    let signal = tty::Stop::new()?;
    let _terminal = Console::enter().context("setting terminal raw mode")?;
    let (frames, queue) = mpsc::channel(1);
    let (stop, stopping) = watch::channel(false);
    let (done, mut output) = oneshot::channel();
    thread::Builder::new()
        .name("display".into())
        .spawn(move || {
            let _ = done.send(display::run(queue, stopping));
        })?;
    let result = tokio::select! {
        biased;
        result = interact(socket, session, pane, stream, size, signal, frames, &stop) => result,
        painted = &mut output => return painted.context("display thread stopped")?.map_err(Into::into),
    };
    // Closing the frame queue lets the renderer finish its final frame and
    // reset ANSI modes. A blocked stdout cannot hold terminal raw mode hostage.
    if result.is_err() {
        stop.send_replace(true);
    }
    if let Ok(painted) = timeout(Duration::from_millis(500), output).await {
        painted.context("display thread stopped")??;
    }
    result
}
