use std::{io::Read, path::Path, thread};

use anyhow::{Context, Result};
use astynomux_core::transport;
use tokio::io::{self, AsyncWriteExt};
use tokio::{runtime::Handle, sync::oneshot};

/// One SSH exec, one local connection. The daemon can end a transaction while
/// the peer still holds stdin open; stdin EOF only half-closes the socket.
pub(super) async fn bridge(socket: &Path) -> Result<()> {
    let stream = transport::connect(socket)
        .await
        .with_context(|| format!("connecting to daemon socket {}", socket.display()))?;
    let (mut replies, mut requests) = io::split(stream);
    let io = Handle::current();
    let (done, input) = oneshot::channel();
    // OS pipe reads are not cancellable on all platforms. A detached reader
    // lets this short-lived helper exit at daemon EOF; a blocked tokio::stdin
    // read would pin the runtime's blocking pool during shutdown.
    thread::Builder::new()
        .name("ssh-stdin".into())
        .spawn(move || {
            let result = (|| -> std::io::Result<()> {
                let mut stdin = std::io::stdin().lock();
                let mut buf = [0; 8192];
                loop {
                    match stdin.read(&mut buf) {
                        Ok(0) => return io.block_on(requests.shutdown()),
                        Ok(n) => io.block_on(requests.write_all(&buf[..n]))?,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    }
                }
            })();
            let _ = done.send(result);
        })?;
    let output = async {
        let mut stdout = io::stdout();
        io::copy(&mut replies, &mut stdout).await?;
        stdout.flush().await
    };
    tokio::pin!(output);
    tokio::select! {
        reply = &mut output => { reply.context("forwarding daemon output")?; }
        result = input => {
            result.context("stdin reader stopped")?.context("forwarding SSH input")?;
            output.await.context("draining daemon output")?;
        }
    }
    Ok(())
}
