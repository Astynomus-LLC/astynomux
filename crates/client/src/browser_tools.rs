//! A temporary capability for one desktop preview. This socket never speaks the daemon protocol.

use std::{
    future::{Future, poll_fn},
    io::{self, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use astynomux_core::transport::{self, Listener, Stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    runtime::Handle,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

use crate::DaemonClient;

const KEY_BYTES: usize = 16;
const MAX_TARGET: usize = 8192;
// JSON escaping can expand an 8 KiB target sixfold.
const MAX_REQUEST: usize = 50 * 1024;
const MAX_REPLY: usize = 256 * 1024;
const GUI_TIMEOUT: Duration = Duration::from_secs(3);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
const CLIENT_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Read,
    Navigate { target: String },
    Reload,
}

impl Command {
    fn validate(&self) -> Result<()> {
        if let Self::Navigate { target } = self {
            ensure!(
                !target.is_empty() && target.len() <= MAX_TARGET,
                "navigation target must be 1–8192 bytes"
            );
        }
        Ok(())
    }
}

pub struct Call {
    pub command: Command,
    pub reply: oneshot::Sender<Result<Value>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request<'a> {
    key: &'a str,
    command: Command,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Ok(Value),
    Error(String),
}

fn endpoint(daemon: &Path, session: u64, key: &str) -> Result<PathBuf> {
    let file = daemon
        .file_name()
        .context("invalid inherited daemon socket")?;
    let parent = daemon
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // Resolve Unix aliases such as /tmp vs /private/tmp without lengthening sun_path.
    #[cfg(unix)]
    let location = parent.canonicalize();
    // Do not perform network filesystem I/O on an inherited UNC/device path before
    // transport has had a chance to reject it.
    #[cfg(windows)]
    let location = std::path::absolute(parent);
    let location = location.context("locating the daemon socket directory")?;
    let mut hash = Sha256::new();
    hash.update(b"astynomux preview v1\0");
    hash.update(key.as_bytes());
    hash.update(session.to_be_bytes());
    hash.update(location.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(file.as_encoded_bytes());
    // No longer than the default daemon basename. A collision fails closed at bind/authentication.
    let name = hex::encode(&hash.finalize()[..7]);
    ensure!(
        !name
            .as_bytes()
            .eq_ignore_ascii_case(file.as_encoded_bytes()),
        "preview endpoint collides with the daemon socket"
    );
    Ok(parent.join(name))
}

type Server = Pin<Box<dyn Future<Output = ()> + Send>>;

pub struct Grant {
    key: Arc<str>,
    server: Arc<Mutex<Option<Server>>>,
    task: JoinHandle<()>,
}

impl Grant {
    pub fn open(
        client: &DaemonClient,
        session: u64,
        io: &Handle,
    ) -> Result<(Self, mpsc::Receiver<Call>)> {
        let socket = client
            .local_socket()
            .context("browser preview grants are only available for a local daemon")?;
        let mut secret = [0; KEY_BYTES];
        getrandom::fill(&mut secret).map_err(|e| anyhow!("generating preview grant: {e}"))?;
        let key: Arc<str> = hex::encode(secret).into();
        let path = endpoint(socket, session, &key)?;
        let _entered = io.enter();
        let listener = Listener::bind(&path).context("binding private preview endpoint")?;
        let (tx, rx) = mpsc::channel(1);
        let server: Server = Box::pin(serve(listener, Arc::clone(&key), tx));
        let server = Arc::new(Mutex::new(Some(server)));
        let active = Arc::clone(&server);
        let task = io.spawn(poll_fn(move |cx| {
            let mut slot = active.lock().unwrap();
            match slot.as_mut() {
                Some(server) => server.as_mut().poll(cx),
                None => Poll::Ready(()),
            }
        }));
        Ok((Self { key, server, task }, rx))
    }

    pub fn key(&self) -> &str {
        &self.key
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        // abort() alone may race another poll, or leave cleanup pending on a stopped runtime.
        // Take the whole future between polls: listener, stream and callback receiver close
        // synchronously. No detached request can complete with document data after this returns.
        self.task.abort();
        self.server.lock().unwrap().take();
    }
}

async fn serve(listener: Listener, key: Arc<str>, calls: mpsc::Sender<Call>) {
    // One bounded, time-limited exchange at a time; no task or buffer per queued peer.
    while let Ok(mut stream) = listener.accept().await {
        let _ = timeout(CONNECTION_TIMEOUT, exchange(&mut stream, &key, &calls)).await;
    }
}

async fn exchange(stream: &mut Stream, key: &str, calls: &mpsc::Sender<Call>) -> Result<()> {
    let bytes = read_frame(stream, MAX_REQUEST).await?;
    let reply = match serde_json::from_slice::<Request<'_>>(&bytes) {
        Err(_) => Reply::Error("malformed preview request".into()),
        Ok(request) if !bool::from(key.as_bytes().ct_eq(request.key.as_bytes())) => {
            Reply::Error("invalid preview grant".into())
        }
        Ok(request) => {
            let invoke = async {
                request.command.validate()?;
                let (reply, result) = oneshot::channel();
                calls
                    .send(Call {
                        command: request.command,
                        reply,
                    })
                    .await
                    .map_err(|_| anyhow!("preview is closed"))?;
                let value = result.await.context("preview stopped before replying")??;
                ensure!(value.is_object(), "invalid preview result");
                Ok(value)
            };
            // A peer that timed out in the listen backlog must not enqueue a stale navigation.
            let result: Result<Value> = tokio::select! {
                biased;
                _ = stream.read_u8() => return Ok(()),
                result = timeout(GUI_TIMEOUT, invoke) => result
                    .unwrap_or_else(|_| Err(anyhow!("preview did not respond in time"))),
            };
            match result {
                Ok(value) => Reply::Ok(value),
                Err(error) => Reply::Error(error_message(&error, key)),
            }
        }
    };
    let frame = encode(&reply, MAX_REPLY).or_else(|_| {
        encode(
            &Reply::Error("preview result exceeds size limit".into()),
            MAX_REPLY,
        )
    })?;
    stream.write_all(&frame).await?;
    Ok(())
}

// Do not allocate an unbounded serialization buffer and check it after the fact.
struct LimitedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for LimitedBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("preview frame exceeds size limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn error_message(error: &anyhow::Error, key: &str) -> String {
    let mut output = LimitedBuffer {
        bytes: Vec::new(),
        limit: 1024,
    };
    if write!(output, "{error}").is_ok() {
        let message = String::from_utf8(output.bytes).expect("Display wrote UTF-8");
        if !message.contains(key) && !message.chars().any(char::is_control) {
            return message;
        }
    }
    "preview operation failed".into()
}

fn encode(value: &impl Serialize, limit: usize) -> Result<Vec<u8>> {
    let mut frame = LimitedBuffer {
        bytes: vec![0; 4],
        limit: 4 + limit,
    };
    serde_json::to_writer(&mut frame, value)?;
    let length = (frame.bytes.len() - 4) as u32;
    frame.bytes[..4].copy_from_slice(&length.to_be_bytes());
    Ok(frame.bytes)
}

async fn read_frame(stream: &mut Stream, limit: usize) -> Result<Vec<u8>> {
    let size = stream.read_u32().await? as usize;
    ensure!(size > 0 && size <= limit, "invalid preview frame size");
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).await?;
    Ok(bytes)
}

/// Contact only the grant scoped to this daemon path and pane session, never the daemon itself.
pub async fn request(daemon: &Path, session: u64, key: &str, command: Command) -> Result<Value> {
    ensure!(
        key.len() == 2 * KEY_BYTES && key.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
        "invalid preview grant format"
    );
    command.validate()?;
    let path = endpoint(daemon, session, key)?;
    let frame = encode(&Request { key, command }, MAX_REQUEST)?;
    timeout(CLIENT_TIMEOUT, async {
        let mut stream = transport::connect(&path).await.map_err(|e| {
            anyhow!(
                "preview grant is unavailable for this pane (closed or revoked?): {}",
                e.kind()
            )
        })?;
        stream
            .write_all(&frame)
            .await
            .context("sending preview request")?;
        let bytes = read_frame(&mut stream, MAX_REPLY)
            .await
            .context("preview closed without a complete reply")?;
        match serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid preview reply"))? {
            Reply::Ok(value) if value.is_object() => Ok(value),
            Reply::Error(message) => bail!("{}", error_message(&anyhow!(message), key)),
            _ => bail!("invalid preview result"),
        }
    })
    .await
    .context("preview request timed out")?
}

#[cfg(test)]
mod tests;
