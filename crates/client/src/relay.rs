//! One authenticated TLS circuit per daemon connection. The carrier pairs
//! outbound sockets after checking registry policy; daemon authorization stays end to end.

mod bridge;
mod carrier;
mod rotation;

use std::{fmt, io, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use astynomux_relay_protocol::AsyncClient;
use serde::{Deserialize, Serialize};
use tokio::{
    net::TcpStream,
    sync::Mutex,
    time::{sleep, timeout},
};

use crate::{
    DaemonClient,
    connection::{Duplex, RemoteOpen, RemoteTransport},
};
use carrier::{Route, read_pin};
use rotation::{Active, Local, UpdatingStream};
pub use rotation::{PreparedRotation, prepare_rotation};

pub use bridge::serve_relay;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayHost {
    /// A TCP host and port, never a web URL or credential.
    pub address: String,
    /// SHA-256 fingerprint identifying the private key in this user's OS vault.
    #[serde(default)]
    pub identity: String,
    /// The other endpoint's independently authenticated DER SPKI.
    pub peer_key_file: PathBuf,
}

impl RelayHost {
    /// Check settings without network access or opening a key file.
    pub fn validate(&self) -> Result<()> {
        let address = self.address.as_str();
        let valid = if let Ok(socket) = address.parse::<SocketAddr>() {
            socket.port() != 0
        } else {
            address.rsplit_once(':').is_some_and(|(host, port)| {
                !host.is_empty()
                    && host
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_'))
                    && port.bytes().all(|c| c.is_ascii_digit())
                    && port.parse::<u16>().is_ok_and(|p| p != 0)
            })
        };
        ensure!(
            valid,
            "relay address must be HOST:PORT or [IPv6]:PORT (port 1–65535)"
        );
        ensure!(
            self.identity.len() == 64
                && self
                    .identity
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "generate an endpoint key in the OS keychain"
        );
        ensure!(
            self.peer_key_file.is_absolute(),
            "the trusted peer public key must be an absolute file path"
        );
        Ok(())
    }
}

/// Load a pinned relay endpoint. Network I/O and authentication happen on
/// each open, including the first one; no idle probe or control is replayed.
pub async fn connect_relay(host: &RelayHost) -> Result<DaemonClient> {
    let local = Local::load(host).await?;
    let peer = read_pin(&host.peer_key_file).await?;
    let profile = Profile::new(local.clone(), peer)?;
    Ok(DaemonClient::remote(
        format!("relay {}", host.address).into(),
        Dialer {
            active: Active::new(local),
            registration: Mutex::new(profile),
        },
    ))
}

struct Profile {
    local: Arc<Local>,
    peer: Vec<u8>,
    route: Route,
    tls: AsyncClient,
}

impl Profile {
    fn new(local: Arc<Local>, peer: Vec<u8>) -> Result<Self> {
        let tls = AsyncClient::new(&local.key, &peer).context("invalid relay endpoint keys")?;
        let route = Route::new(&local.host.address, &local.key, &peer);
        Ok(Self {
            local,
            peer,
            route,
            tls,
        })
    }
}

struct Dialer {
    active: Arc<Active>,
    // Serialize registration, not TLS negotiation or use of the daemon streams.
    registration: Mutex<Profile>,
}

impl fmt::Debug for Dialer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RelayDialer")
    }
}

impl Profile {
    async fn pair(&self) -> Result<TcpStream> {
        let mut delay = Duration::from_millis(30);
        let mut retries = 6;
        loop {
            match self.route.register(b'D', b'P').await {
                Ok(socket) => return Ok(socket),
                // A missing waiter is a socket close, not an ASR1 message. The
                // host may still be replacing a just-consumed registration.
                Err(e)
                    if retries > 0
                        && matches!(
                            e.kind(),
                            io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::BrokenPipe
                        ) =>
                {
                    retries -= 1;
                    sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_millis(480));
                }
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(e.into()),
                Err(e) => {
                    return Err(e).context(
                        "relay registration failed (host offline, busy, or route mismatched)",
                    );
                }
            }
        }
    }
}

/// An auxiliary daemon connection could not be opened. No daemon request
/// was sent; this says nothing about an already authenticated subscription.
#[derive(Debug)]
pub(crate) struct CircuitSetup;

impl fmt::Display for CircuitSetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("opening relay circuit")
    }
}

impl Dialer {
    async fn open_circuit(&self) -> Result<Box<dyn Duplex>> {
        let (carrier, tls, updates) = timeout(REGISTRATION_TIMEOUT, async {
            let mut profile = self.registration.lock().await;
            let (local, updates) = self.active.snapshot();
            let peer = read_pin(&local.host.peer_key_file).await?;
            if !Arc::ptr_eq(&local, &profile.local) || peer != profile.peer {
                *profile = Profile::new(local, peer)?;
            }
            Ok::<_, anyhow::Error>((profile.pair().await?, profile.tls.clone(), updates))
        })
        .await
        .context("relay registration timed out")??;
        // Never retry TLS verification, and never retry any daemon bytes.
        let stream = timeout(HANDSHAKE_TIMEOUT, tls.connect(carrier))
            .await
            .context("relay handshake timed out")?
            .context("authenticating pinned relay host")?;
        Ok(Box::new(UpdatingStream::new(stream, updates)) as Box<dyn Duplex>)
    }
}

impl RemoteTransport for Dialer {
    fn open(&self) -> RemoteOpen<'_> {
        Box::pin(async { self.open_circuit().await.context(CircuitSetup) })
    }

    fn retry_watches(&self) -> bool {
        true
    }
}
