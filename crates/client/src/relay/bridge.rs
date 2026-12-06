use std::{io, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use astynomux_core::transport;
use astynomux_relay_protocol::{AsyncServer, admission};
use tokio::{
    io::{AsyncWriteExt, copy, split},
    net::TcpStream,
    sync::watch,
    task::JoinSet,
    time::{sleep, timeout},
};

use super::{
    HANDSHAKE_TIMEOUT, REGISTRATION_TIMEOUT, RelayHost,
    carrier::{Route, expect, read_pin},
    rotation::{Local, UpdatingStream},
};

const MAX_CHANNELS: usize = 64;
const WAIT_TIMEOUT: Duration = Duration::from_secs(130);
const MIN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(3);

/// Opt in to serving one pinned client. Dropping this future releases its
/// outstanding waiter and aborts all workers (including their daemon sockets).
pub async fn serve_relay(
    address: &str,
    own_file: &Path,
    peer_file: &Path,
    socket_path: &Path,
) -> Result<()> {
    ensure!(
        own_file.is_absolute() && peer_file.is_absolute(),
        "supply absolute public-key paths"
    );
    let selections = async || -> Result<(String, Vec<u8>)> {
        let (own, peer) = tokio::try_join!(read_pin(own_file), read_pin(peer_file))?;
        Ok((hex::encode(admission::fingerprint(&own)), peer))
    };
    let (fp, mut peer) = selections().await?;
    let mut local = Local::load(&RelayHost {
        address: address.into(),
        identity: fp,
        peer_key_file: peer_file.into(),
    })
    .await?;
    let mut tls = AsyncServer::new(&local.key, &peer).context("invalid relay endpoint keys")?;
    let (updates, _) = watch::channel(());
    let path = Arc::<Path>::from(socket_path);
    let mut workers = JoinSet::new();
    loop {
        let route = Route::new(address, &local.key, &peer);
        // Replacing either independently provisioned SPKI withdraws only the
        // idle registration. Existing workers and their daemon sockets survive.
        let changed = async {
            loop {
                sleep(Duration::from_millis(500)).await;
                let selected = selections().await;
                if !matches!(&selected, Ok((own, theirs)) if own == &local.host.identity && theirs == &peer)
                {
                    return selected;
                }
            }
        };
        let mut selected = tokio::select! {
            result = changed => result,
            never = accept_channels(&route, &tls, &path, &updates, &mut workers) => match never {},
        };
        loop {
            // Missing, invalid, or only partially provisioned replacement:
            // no new accepts; keep the already authenticated subscriptions.
            if let Ok((fp, candidate)) = selected {
                let replacement = async {
                    let next = if fp == local.host.identity {
                        local.clone()
                    } else {
                        let next = Local::load(&RelayHost {
                            identity: fp,
                            ..local.host.clone()
                        })
                        .await?;
                        Route::new(address, &local.key, &candidate)
                            .probe(true)
                            .await?;
                        Route::new(address, &next.key, &candidate)
                            .probe(false)
                            .await?;
                        next
                    };
                    let tls = AsyncServer::new(&next.key, &candidate)?;
                    Ok::<_, anyhow::Error>((next, tls))
                }
                .await;
                if let Ok((next, server)) = replacement {
                    if next.host.identity != local.host.identity {
                        updates.send_replace(());
                    }
                    local = next;
                    tls = server;
                    peer = candidate;
                    break;
                }
            }
            sleep(MIN_BACKOFF * 5).await;
            selected = selections().await;
        }
    }
}

async fn accept_channels(
    route: &Route,
    tls: &AsyncServer,
    path: &Arc<Path>,
    updates: &watch::Sender<()>,
    workers: &mut JoinSet<io::Result<()>>,
) -> ! {
    let mut backoff = MIN_BACKOFF;
    loop {
        while workers.try_join_next().is_some() {}
        if workers.len() >= MAX_CHANNELS {
            workers.join_next().await;
        }
        match wait_for_pair(route).await {
            Ok(socket) => {
                // Replenish immediately. A slow or unauthenticated client must
                // not occupy the sole waiter until it finishes its handshake.
                workers.spawn(bridge(
                    tls.clone(),
                    socket,
                    path.clone(),
                    updates.subscribe(),
                ));
                backoff = MIN_BACKOFF;
            }
            Err(_) => {
                // The explicit bridge remains available across relay restarts,
                // wait expiry and duplicate registration, without polling.
                sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

async fn wait_for_pair(route: &Route) -> Result<TcpStream> {
    let mut socket = timeout(REGISTRATION_TIMEOUT, route.register(b'W', b'W')).await??;
    timeout(WAIT_TIMEOUT, expect(&mut socket, b'P')).await??;
    Ok(socket)
}

async fn bridge(
    tls: AsyncServer,
    carrier: TcpStream,
    path: Arc<Path>,
    updates: watch::Receiver<()>,
) -> io::Result<()> {
    let mut stream = UpdatingStream::new(
        timeout(HANDSHAKE_TIMEOUT, tls.accept(carrier)).await??,
        updates,
    );
    // A P is just a routing claim. Only a completed, mutually authenticated
    // handshake above can reach the private daemon socket, one per circuit.
    let local = timeout(Duration::from_secs(3), transport::connect(&path)).await??;
    {
        let (mut remote_in, mut remote_out) = split(&mut stream);
        let (mut local_in, mut local_out) = split(local);
        // Daemon watches can be silent forever. Do not wait for both copy
        // directions after a disconnect as copy_bidirectional would on EOF.
        tokio::select! {
            done = copy(&mut remote_in, &mut local_out) => done?,
            done = copy(&mut local_in, &mut remote_out) => done?,
        };
    }
    // The daemon socket is already closed. Send authenticated EOF on orderly
    // completion, but never retain a worker indefinitely for a stalled peer.
    timeout(Duration::from_secs(2), stream.shutdown()).await??;
    Ok(())
}

#[cfg(test)]
mod tests;
