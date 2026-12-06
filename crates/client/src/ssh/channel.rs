use std::{
    fmt, io,
    pin::{Pin, pin},
    task::{Context as TaskContext, Poll, ready},
    time::Duration,
};

use anyhow::{Context, bail};
use bytes::{Buf, Bytes};
use russh::{Channel, ChannelMsg, client};
use tokio::{
    io::{AsyncRead, ReadBuf, join},
    runtime::Handle,
    time::timeout,
};

use super::Verify;
use crate::connection::{Duplex, RemoteOpen, RemoteTransport};

const BRIDGE: &str = "astynomux-cli ssh-stdio";
const STDERR_LIMIT: usize = 2048;

pub(super) struct Session(pub(super) client::Handle<Verify>);

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshSession")
            .field("closed", &self.0.is_closed())
            .finish()
    }
}

impl RemoteTransport for Session {
    fn open(&self) -> RemoteOpen<'_> {
        Box::pin(async {
            timeout(Duration::from_secs(10), async {
                let channel = self.0.channel_open_session().await.context("opening SSH session channel")?;
                let mut output = BridgeOutput {
                    channel: Some(channel),
                    runtime: Handle::current(),
                    pending: Bytes::new(),
                    stderr: Vec::new(),
                };
                let channel = output.channel.as_mut().unwrap();
                channel.exec(true, BRIDGE).await.context("requesting remote astynomux-cli ssh-stdio")?;
                loop {
                    match channel.wait().await {
                        Some(ChannelMsg::Success) => break,
                        Some(ChannelMsg::WindowAdjusted { .. }) => continue,
                        Some(ChannelMsg::Failure) => bail!("SSH server refused exec request for {BRIDGE}"),
                        _ => bail!("SSH channel closed or returned unexpected data before accepting {BRIDGE}"),
                    }
                }
                let input = channel.make_writer();
                Ok(Box::new(join(output, input)) as Box<dyn Duplex>)
            }).await.context("timed out opening remote astynomux-cli ssh-stdio channel")?
        })
    }
}

// russh's ChannelStream intentionally discards stderr and exit status. Keep
// stdout as the sole protocol byte stream, retaining a bounded helper diagnostic
// for precisely the case in which the helper cannot connect to the remote daemon.
struct BridgeOutput {
    channel: Option<Channel<client::Msg>>,
    runtime: Handle,
    pending: Bytes,
    stderr: Vec<u8>,
}

impl BridgeOutput {
    fn failure(&self, reason: impl fmt::Display) -> io::Error {
        let detail = String::from_utf8_lossy(&self.stderr);
        let detail = detail.trim();
        let message = if detail.is_empty() {
            format!("{BRIDGE}: {reason}")
        } else {
            format!("{BRIDGE}: {reason}: {detail}")
        };
        io::Error::new(io::ErrorKind::UnexpectedEof, message)
    }
}

impl AsyncRead for BridgeOutput {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        while self.pending.is_empty() && buf.remaining() != 0 {
            let msg = ready!(pin!(self.channel.as_mut().unwrap().wait()).poll(cx));
            match msg {
                Some(ChannelMsg::Data { data }) => self.pending = data,
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    let keep = data.len().min(STDERR_LIMIT - self.stderr.len());
                    self.stderr.extend_from_slice(&data[..keep]);
                }
                Some(ChannelMsg::ExitStatus { exit_status }) if exit_status != 0 => {
                    return Poll::Ready(Err(
                        self.failure(format_args!("exit status {exit_status}"))
                    ));
                }
                Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                    return Poll::Ready(Err(
                        self.failure(format_args!("terminated by {signal_name:?}"))
                    ));
                }
                Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
                    return Poll::Ready(
                        Err(self.failure("remote bridge or SSH connection closed")),
                    );
                }
                _ => {}
            }
        }
        let n = buf.remaining().min(self.pending.len());
        buf.put_slice(&self.pending[..n]);
        self.pending.advance(n);
        Poll::Ready(Ok(()))
    }
}

impl Drop for BridgeOutput {
    fn drop(&mut self) {
        // Cancellation during exec/partial reads also releases the remote daemon
        // socket. Drop may run on the UI thread, outside an entered Tokio runtime.
        let channel = self.channel.take().unwrap();
        self.runtime.spawn(async move {
            let _ = channel.close().await;
        });
    }
}
