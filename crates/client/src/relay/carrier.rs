use std::{io, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use astynomux_relay_protocol::{Identity, admission};
use socket2::{SockRef, TcpKeepalive};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

pub(super) async fn read_pin(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(admission::SPKI_LEN);
    File::open(path)
        .await
        .context("opening trusted public key")?
        .take(admission::SPKI_LEN as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .context("reading trusted public key")?;
    ensure!(
        bytes.len() == admission::SPKI_LEN,
        "invalid public key file"
    );
    Ok(bytes)
}

pub(super) struct Route {
    address: String,
    preface: [u8; 69],
    identity: Identity,
}

impl Route {
    pub(super) fn new(address: &str, identity: &Identity, peer: &[u8]) -> Self {
        let mut preface = [0; 69];
        preface[..4].copy_from_slice(b"ASR1");
        preface[5..37].copy_from_slice(&admission::fingerprint(identity.public_key()));
        preface[37..].copy_from_slice(&admission::fingerprint(peer));
        Self {
            address: address.into(),
            preface,
            identity: identity.clone(),
        }
    }

    pub(super) async fn probe(&self, revoked: bool) -> Result<()> {
        tokio::time::timeout(
            super::REGISTRATION_TIMEOUT,
            self.register(b'Q', if revoked { b'R' } else { b'A' }),
        )
        .await
        .context("relay registry probe timed out")??;
        Ok(())
    }

    pub(super) async fn register(&self, role: u8, expected: u8) -> io::Result<TcpStream> {
        let mut socket = TcpStream::connect(self.address.as_str()).await?;
        socket.set_nodelay(true)?;
        // Detect a silent endpoint-to-relay path failure, not a quiet pane.
        // Probes terminate at the TCP peer; they add no bytes to either protocol.
        let keepalive = TcpKeepalive::new().with_time(Duration::from_secs(30));
        #[cfg(any(
            windows,
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple"
        ))]
        let keepalive = keepalive
            .with_interval(Duration::from_secs(5))
            .with_retries(3);
        SockRef::from(&socket).set_tcp_keepalive(&keepalive)?;
        let mut hello = self.preface;
        hello[4] = role;
        socket.write_all(&hello).await?;
        let status = socket.read_u8().await?;
        if expected == b'R' {
            if status != b'R' {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the relay has not confirmed revocation of the old key",
                ));
            }
        } else {
            check(status, b'C')?;
            let mut nonce = [0; 32];
            socket.read_exact(&mut nonce).await?;
            let signature = admission::sign(&self.identity, &hello, &nonce)?;
            socket.write_all(self.identity.public_key()).await?;
            socket.write_all(&signature).await?;
            expect(&mut socket, expected).await?;
        }
        Ok(socket)
    }
}

pub(super) async fn expect(socket: &mut TcpStream, expected: u8) -> io::Result<()> {
    check(socket.read_u8().await?, expected)
}

fn check(status: u8, expected: u8) -> io::Result<()> {
    use io::ErrorKind::*;
    if status == expected {
        return Ok(());
    }
    let (kind, message) = match status {
        b'R' => (
            PermissionDenied,
            "relay refused connection: endpoint key revoked",
        ),
        b'U' => (
            PermissionDenied,
            "relay refused connection: endpoint key not allowed",
        ),
        b'E' => (
            PermissionDenied,
            "relay registry unavailable or key proof refused",
        ),
        b'P' | b'W' if expected == b'C' => (
            PermissionDenied,
            "relay does not enforce authenticated key admission",
        ),
        _ => (InvalidData, "unexpected ASR1 carrier response"),
    };
    Err(io::Error::new(kind, message))
}
