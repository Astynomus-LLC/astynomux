use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context as TaskContext, Poll, ready},
};

use anyhow::{Context, Result, ensure};
use astynomux_relay_protocol::{Identity, Rekey};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    sync::watch,
    task::spawn_blocking,
    time::timeout,
};
use tokio_stream::{Stream, wrappers::WatchStream};

use super::{HANDSHAKE_TIMEOUT, Profile, REGISTRATION_TIMEOUT, RelayHost, Route, read_pin};
use crate::keys;

pub(super) struct Local {
    pub host: RelayHost,
    pub key: Identity,
}

impl Local {
    pub async fn load(host: &RelayHost) -> Result<Arc<Self>> {
        host.validate()?;
        let host = host.clone();
        spawn_blocking(move || {
            Ok(Arc::new(Self {
                key: keys::load(&host.identity)?,
                host,
            }))
        })
        .await?
    }
}

// One app may have several windows on the same host. Weak handles do not
// keep the windows, their TLS credentials or their network channels alive.
static DIALERS: Mutex<Vec<Weak<Active>>> = Mutex::new(Vec::new());

pub(super) struct Active {
    local: Mutex<Arc<Local>>,
    updates: watch::Sender<()>,
}

impl Active {
    pub fn new(local: Arc<Local>) -> Arc<Self> {
        let active = Arc::new(Self {
            local: Mutex::new(local),
            updates: watch::channel(()).0,
        });
        let mut dialers = DIALERS.lock().unwrap();
        dialers.retain(|weak| weak.strong_count() != 0);
        dialers.push(Arc::downgrade(&active));
        active
    }

    pub fn snapshot(&self) -> (Arc<Local>, watch::Receiver<()>) {
        let local = self.local.lock().unwrap();
        (local.clone(), self.updates.subscribe())
    }
}

/// Complete the admission checks and a fresh mutually pinned TLS handshake
/// before persisting the replacement reference. This never sends a daemon request.
pub async fn prepare_rotation(old: &RelayHost, replacement: &str) -> Result<PreparedRotation> {
    ensure!(
        old.identity != replacement,
        "choose a different replacement key"
    );
    let peer = read_pin(&old.peer_key_file).await?;
    let prior = Local::load(old).await?;
    let next = Local::load(&RelayHost {
        identity: replacement.to_owned(),
        ..old.clone()
    })
    .await?;
    let profile = Profile::new(next.clone(), peer)?;
    Route::new(&old.address, &prior.key, &profile.peer)
        .probe(true)
        .await?;
    profile.route.probe(false).await?;
    let carrier = timeout(REGISTRATION_TIMEOUT, profile.pair())
        .await
        .context("pairing with the updated host timed out")??;
    timeout(HANDSHAKE_TIMEOUT, async {
        let mut tls = profile.tls.connect(carrier).await?;
        tls.shutdown().await
    })
    .await
    .context("rotation handshake timed out")?
    .context("the host did not authenticate the replacement")?;
    Ok(PreparedRotation {
        old: old.clone(),
        next,
    })
}

#[must_use = "persist the replacement reference, then activate the verified rotation"]
pub struct PreparedRotation {
    old: RelayHost,
    next: Arc<Local>,
}

impl PreparedRotation {
    /// Publish only after the caller's compare-and-swap on settings succeeds.
    pub fn activate(self) {
        let dialers = DIALERS.lock().unwrap();
        for active in dialers.iter().filter_map(Weak::upgrade) {
            let mut local = active.local.lock().unwrap();
            if local.host == self.old {
                *local = self.next.clone();
                active.updates.send_replace(());
            }
        }
    }
}

/// Drive a TLS KeyUpdate on the *existing* socket, including when the only
/// outstanding operation is an idle subscription read. Never cancel a copy,
/// discard buffered daemon bytes, or replay a partially completed operation.
pub(super) struct UpdatingStream<S> {
    tls: S,
    changes: WatchStream<()>,
    flushing_update: bool,
}

impl<S: AsyncWrite + Rekey + Unpin> UpdatingStream<S> {
    pub fn new(tls: S, updates: watch::Receiver<()>) -> Self {
        Self {
            tls,
            changes: WatchStream::from_changes(updates),
            flushing_update: false,
        }
    }

    fn poll_update(&mut self, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        if let Poll::Ready(Some(())) = Pin::new(&mut self.changes).poll_next(cx) {
            self.tls.request_rekey()?;
            self.flushing_update = true;
            // Register for the next rotation even if the next I/O is an idle read.
            cx.waker().wake_by_ref();
        }
        if self.flushing_update {
            ready!(Pin::new(&mut self.tls).poll_flush(cx))?;
            self.flushing_update = false;
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + AsyncWrite + Rekey + Unpin> AsyncRead for UpdatingStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        ready!(self.poll_update(cx))?;
        Pin::new(&mut self.tls).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Rekey + Unpin> AsyncWrite for UpdatingStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        ready!(self.poll_update(cx))?;
        Pin::new(&mut self.tls).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_update(cx))?;
        Pin::new(&mut self.tls).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tls).poll_shutdown(cx)
    }
}
