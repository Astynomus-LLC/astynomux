use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector, client, server};

use crate::{Identity, READY, auth, check_alpn, check_ready, invalid};

/// A reusable pin policy, not a reusable channel. Each connect starts a fresh
/// handshake, with the same profile and encrypted READY as blocking `Session`.
#[derive(Clone)]
pub struct AsyncClient(TlsConnector);

impl AsyncClient {
    pub fn new(identity: &Identity, peer_spki: &[u8]) -> io::Result<Self> {
        let config = auth::client_config(identity, peer_spki).map_err(invalid)?;
        Ok(Self(config.into()))
    }

    pub async fn connect<T: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: T,
    ) -> io::Result<client::TlsStream<T>> {
        let mut tls = self.0.connect(auth::server_name(), io).await?;
        check_alpn(tls.get_ref().1.alpn_protocol())?;
        let mut ready = [0];
        let n = tls.read(&mut ready).await?;
        check_ready(&ready[..n])?;
        Ok(tls)
    }
}

/// Server counterpart of `AsyncClient`. Daemon access is safe to grant only
/// after `accept` succeeds, never on the carrier's routing acknowledgement.
#[derive(Clone)]
pub struct AsyncServer(TlsAcceptor);

impl AsyncServer {
    pub fn new(identity: &Identity, peer_spki: &[u8]) -> io::Result<Self> {
        let config = auth::server_config(identity, peer_spki).map_err(invalid)?;
        Ok(Self(config.into()))
    }

    pub async fn accept<T: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: T,
    ) -> io::Result<server::TlsStream<T>> {
        let mut tls = self.0.accept(io).await?;
        check_alpn(tls.get_ref().1.alpn_protocol())?;
        tls.write_all(&[READY]).await?;
        tls.flush().await?;
        Ok(tls)
    }
}

/// Queue a standard TLS 1.3 KeyUpdate without replacing the authenticated peer.
/// Flush this same stream to send the request, even when no application writes follow.
pub trait Rekey {
    fn request_rekey(&mut self) -> io::Result<()>;
}

impl<T> Rekey for client::TlsStream<T> {
    fn request_rekey(&mut self) -> io::Result<()> {
        self.get_mut().1.refresh_traffic_keys().map_err(invalid)
    }
}

impl<T> Rekey for server::TlsStream<T> {
    fn request_rekey(&mut self) -> io::Result<()> {
        self.get_mut().1.refresh_traffic_keys().map_err(invalid)
    }
}
