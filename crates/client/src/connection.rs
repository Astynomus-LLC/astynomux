use std::{fmt, io, path::PathBuf, pin::Pin, task, time::Duration};

use anyhow::{Context, Result};
use astynomux_core::{
    protocol::{Reply, Request, read_reply, write_request},
    transport::{self, Stream},
};
use tokio::{
    io::{AsyncRead, BufReader, ReadBuf},
    time,
};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
pub(super) const RECONNECT_DELAY: Duration = Duration::from_secs(1);
pub(super) type Reader = BufReader<ReadSocket>;

// The decoder flattens read failures into protocol errors. Preserve the OS
// error kind: EOF halfway through a record is a lost connection, not bad JSON.
pub(super) struct ReadSocket {
    stream: Stream,
    failure: Option<io::ErrorKind>,
}

impl AsyncRead for ReadSocket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> task::Poll<io::Result<()>> {
        let before = buf.remaining();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        match &result {
            task::Poll::Ready(Ok(())) if before != 0 && buf.remaining() == before => {
                self.failure = Some(io::ErrorKind::UnexpectedEof);
            }
            task::Poll::Ready(Err(error)) => self.failure = Some(error.kind()),
            _ => {}
        }
        result
    }
}

#[derive(Debug)]
struct PeerError {
    code: String,
    message: String,
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PeerError {}

pub(super) fn peer_error(error: &anyhow::Error, code: &str) -> bool {
    error
        .downcast_ref::<PeerError>()
        .is_some_and(|e| e.code == code)
}

pub(super) fn unknown_native_ui_request(error: &anyhow::Error) -> bool {
    error.downcast_ref::<PeerError>().is_some_and(|e| {
        e.code == "invalid_message" && e.message.starts_with("unknown variant `set_native_ui`,")
    })
}

pub(super) fn recoverable(error: &anyhow::Error) -> bool {
    use io::ErrorKind::*;
    error.is::<time::error::Elapsed>()
        || error.downcast_ref::<io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                NotFound
                    | ConnectionRefused
                    | ConnectionReset
                    | ConnectionAborted
                    | NotConnected
                    | BrokenPipe
                    | UnexpectedEof
                    | TimedOut
                    | Interrupted
                    | WouldBlock
            )
        })
}

/// Client for one daemon's filesystem AF_UNIX socket. No process ownership.
#[derive(Clone, Debug)]
pub struct DaemonClient {
    pub(super) socket_path: PathBuf,
}

impl DaemonClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    pub(super) async fn connect(&self) -> Result<Stream> {
        time::timeout(CONTROL_TIMEOUT, transport::connect(&self.socket_path))
            .await
            .context("daemon connection timed out")?
            .with_context(|| format!("connecting to {}", self.socket_path.display()))
    }

    pub(super) async fn open(&self, request: Request) -> Result<(Reader, Reply)> {
        exchange(self.connect().await?, request).await
    }
}

pub(super) async fn exchange(mut stream: Stream, request: Request) -> Result<(Reader, Reply)> {
    time::timeout(CONTROL_TIMEOUT, async {
        write_request(&mut stream, &request)
            .await
            .context("writing request")?;
        let mut reader = BufReader::new(ReadSocket {
            stream,
            failure: None,
        });
        let reply = receive(&mut reader).await?;
        Ok((reader, reply))
    })
    .await
    .context("daemon reply timed out")?
}

pub(super) async fn receive(reader: &mut Reader) -> Result<Reply> {
    match read_reply(reader)
        .await
        .map_err(|e| {
            let code = e.code;
            let error = match reader.get_ref().failure {
                Some(kind) => anyhow::Error::new(io::Error::new(kind, e)),
                None => anyhow::Error::new(e),
            };
            error.context(code)
        })?
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "daemon closed the connection")
        })? {
        Reply::Error { code, message } => Err(PeerError { code, message }.into()),
        reply => Ok(reply),
    }
}
