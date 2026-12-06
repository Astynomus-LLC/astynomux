use std::{
    fmt, io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task,
    time::Duration,
};

use anyhow::{Context, Result};
use astynomux_core::{
    protocol::{Reply, Request, Version, read_versioned_reply, write_request},
    transport,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader, ReadBuf},
    time,
};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
const RECONNECT_DELAY: Duration = Duration::from_secs(1);

pub(super) struct Reader {
    socket: BufReader<ReadSocket>,
    first_version: Version,
}

pub(super) fn peer_version(reader: &Reader) -> Version {
    reader.first_version
}

pub(super) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<S: AsyncRead + AsyncWrite + Send + Unpin> Duplex for S {}

pub(super) type RemoteOpen<'a> = Pin<Box<dyn Future<Output = Result<Box<dyn Duplex>>> + Send + 'a>>;

pub(super) trait RemoteTransport: fmt::Debug + Send + Sync {
    fn open(&self) -> RemoteOpen<'_>;
    fn retry_watches(&self) -> bool {
        false
    }
}

pub(super) enum Stream {
    Local(transport::Stream),
    Remote(Box<dyn Duplex>, Arc<str>),
}

impl Stream {
    fn io(&mut self) -> &mut dyn Duplex {
        match self {
            Self::Local(socket) => socket,
            Self::Remote(channel, _) => channel.as_mut(),
        }
    }
}

// The decoder flattens read failures into protocol errors. Preserve the OS
// error kind: EOF halfway through a record is a lost connection, not bad JSON.
struct ReadSocket {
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
        let result = Pin::new(self.stream.io()).poll_read(cx, buf);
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
    version: Version,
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

pub(super) fn rejected_version(error: &anyhow::Error) -> Option<Version> {
    error.downcast_ref::<PeerError>().map(|e| e.version)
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
                    | NetworkDown
                    | NetworkUnreachable
                    | HostUnreachable
                    | BrokenPipe
                    | UnexpectedEof
                    | TimedOut
                    | Interrupted
                    | WouldBlock
            )
        })
}

// Only subscriptions may use this budget. A lost control acknowledgement is
// ambiguous, even if another authenticated channel can be opened immediately.
const REMOTE_ATTEMPTS: u8 = 4;
const STABLE_ATTACHMENT: Duration = Duration::from_secs(30);
pub(super) const MAX_INVALID_STREAMS: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryStatus {
    Reconnecting(u8),
    /// The event stream is live but new authenticated metadata reads are refused.
    AwaitingAdmission,
    Exhausted,
    Stopped,
}

impl RecoveryStatus {
    pub fn retrying(self) -> bool {
        matches!(self, Self::Reconnecting(_) | Self::AwaitingAdmission)
    }
}

impl fmt::Display for RecoveryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AwaitingAdmission => f.write_str("New relay connections unavailable"),
            Self::Reconnecting(n) => write!(f, "Reconnecting ({n}/{REMOTE_ATTEMPTS})"),
            Self::Exhausted => f.write_str("Reconnect attempts exhausted"),
            Self::Stopped => f.write_str("Connection stopped"),
        }
    }
}

/// A complete cut and its availability. `Offline.last` is history only:
/// callers must never use its cursor, permission keys or tree to send input.
#[derive(Clone, Debug)]
pub enum WatchView<T> {
    Connecting,
    Ready(T),
    Unavailable(String),
    Offline {
        last: Option<T>,
        status: RecoveryStatus,
        reason: String,
    },
    Ended,
}

impl<T> WatchView<T> {
    pub fn snapshot(&self) -> Option<&T> {
        match self {
            Self::Ready(cut) => Some(cut),
            Self::Offline { last, .. } => last.as_ref(),
            _ => None,
        }
    }

    pub fn offline_notice(&self) -> Option<String> {
        match self {
            Self::Offline { status, reason, .. } => {
                Some(format!("{status} · Read-only · {reason}"))
            }
            _ => None,
        }
    }
}

pub(super) enum WatchRetry {
    Local {
        invalid: u8,
    },
    Manual,
    Bounded {
        attempt: u8,
        attached: Option<time::Instant>,
    },
}

impl WatchRetry {
    pub(super) fn attached(&mut self) {
        if let Self::Bounded { attached, .. } = self {
            *attached = Some(time::Instant::now());
        }
    }

    pub(super) fn failed<T>(
        &mut self,
        updates: &tokio::sync::watch::Sender<WatchView<T>>,
        error: &anyhow::Error,
        transient: bool,
        malformed: bool,
    ) -> Option<Duration> {
        let reason = format!("{error:#}");
        if let Self::Bounded { attempt, attached } = self {
            // A flapping peer can return a good first record and drop every
            // time. Only a stable stream earns a fresh retry budget.
            if attached
                .take()
                .is_some_and(|since| since.elapsed() >= STABLE_ATTACHMENT)
            {
                *attempt = 0;
            }
            let mut delay = None;
            updates.send_modify(|view| {
                let last = match std::mem::replace(view, WatchView::Connecting) {
                    WatchView::Ready(cut) => Some(cut),
                    WatchView::Offline { last, .. } => last,
                    _ => None,
                };
                let status = if !transient {
                    RecoveryStatus::Stopped
                } else if *attempt == REMOTE_ATTEMPTS {
                    RecoveryStatus::Exhausted
                } else {
                    delay = Some(RECONNECT_DELAY * (1 << *attempt));
                    *attempt += 1;
                    RecoveryStatus::Reconnecting(*attempt)
                };
                *view = WatchView::Offline {
                    last,
                    status,
                    reason,
                };
            });
            return delay;
        }
        updates.send_if_modified(|view| {
            if matches!(view, WatchView::Unavailable(old) if *old == reason) {
                return false;
            }
            *view = WatchView::Unavailable(reason);
            true
        });
        let Self::Local { invalid } = self else {
            return None;
        };
        if malformed && !transient {
            *invalid += 1;
            return (*invalid < MAX_INVALID_STREAMS).then_some(RECONNECT_DELAY);
        }
        transient.then_some(RECONNECT_DELAY)
    }
}

/// Client for one daemon endpoint. Clones share a remote login, never its channels.
#[derive(Clone, Debug)]
pub struct DaemonClient {
    endpoint: Endpoint,
}

#[derive(Clone, Debug)]
enum Endpoint {
    Local(PathBuf),
    Remote {
        target: Arc<str>,
        transport: Arc<dyn RemoteTransport>,
    },
}

impl DaemonClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            endpoint: Endpoint::Local(socket_path),
        }
    }

    pub(super) fn remote(target: Arc<str>, transport: impl RemoteTransport + 'static) -> Self {
        Self {
            endpoint: Endpoint::Remote {
                target,
                transport: Arc::new(transport),
            },
        }
    }

    pub fn is_local(&self) -> bool {
        self.local_socket().is_some()
    }

    pub(super) fn local_socket(&self) -> Option<&Path> {
        match &self.endpoint {
            Endpoint::Local(path) => Some(path),
            Endpoint::Remote { .. } => None,
        }
    }

    pub(super) fn watch_retry(&self) -> WatchRetry {
        match &self.endpoint {
            Endpoint::Local(_) => WatchRetry::Local { invalid: 0 },
            Endpoint::Remote { transport, .. } if transport.retry_watches() => {
                WatchRetry::Bounded {
                    attempt: 0,
                    attached: None,
                }
            }
            Endpoint::Remote { .. } => WatchRetry::Manual,
        }
    }

    async fn connect(&self) -> Result<Stream> {
        match &self.endpoint {
            Endpoint::Local(path) => time::timeout(CONTROL_TIMEOUT, transport::connect(path))
                .await
                .context("daemon connection timed out")?
                .map(Stream::Local)
                .with_context(|| format!("connecting to {}", path.display())),
            Endpoint::Remote { target, transport } => {
                let channel = transport.open().await.with_context(|| target.clone())?;
                Ok(Stream::Remote(channel, target.clone()))
            }
        }
    }

    pub(super) async fn open(&self, request: Request) -> Result<(Reader, Reply)> {
        let result = exchange(self.connect().await?, request).await;
        match &self.endpoint {
            Endpoint::Local(_) => result,
            Endpoint::Remote { target, .. } => result.with_context(|| target.clone()),
        }
    }
}

pub(super) async fn exchange(mut stream: Stream, request: Request) -> Result<(Reader, Reply)> {
    time::timeout(CONTROL_TIMEOUT, async {
        write_request(&mut stream.io(), &request)
            .await
            .context("writing request")?;
        let mut socket = BufReader::new(ReadSocket {
            stream,
            failure: None,
        });
        let (first_version, reply) = read(&mut socket).await?;
        Ok((
            Reader {
                socket,
                first_version,
            },
            reply,
        ))
    })
    .await
    .context("daemon reply timed out")?
}

pub(super) async fn receive(reader: &mut Reader) -> Result<Reply> {
    let result = read(&mut reader.socket).await.map(|(_, reply)| reply);
    match &reader.socket.get_ref().stream {
        Stream::Local(_) => result,
        Stream::Remote(_, target) => result.with_context(|| target.clone()),
    }
}

async fn read(reader: &mut BufReader<ReadSocket>) -> Result<(Version, Reply)> {
    match read_versioned_reply(reader)
        .await
        .map_err(|e| {
            let code = e.code;
            let error = match reader.get_ref().failure {
                Some(kind) => anyhow::Error::new(io::Error::new(kind, e)),
                None => anyhow::Error::new(e),
            };
            let error = error.context(code);
            if code == "unsupported_version" {
                error.context(
                    "Install matching versions of Astynomux and astynomux-core. \
                     Save running work before restarting the daemon",
                )
            } else {
                error
            }
        })?
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "daemon closed the connection")
        })? {
        (version, Reply::Error { code, message }) => Err(PeerError {
            version,
            code,
            message,
        }
        .into()),
        record => Ok(record),
    }
}
