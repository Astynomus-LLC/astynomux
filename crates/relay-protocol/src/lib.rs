//! End-to-end Astynomux relay protocol v1. One reliable, ordered duplex byte
//! stream per session. The caller supplies the transport, identity and peer pin.
#![forbid(unsafe_code)]

pub mod admission;
#[cfg(feature = "async-io")]
mod async_io;
mod auth;
mod frame;

#[cfg(feature = "async-io")]
pub use async_io::{AsyncClient, AsyncServer, Rekey};
pub use auth::Identity;
pub use frame::{MAX_WIRE_FRAME, read_wire_frame};

use rustls::Connection;
use std::io::{self, ErrorKind, Read, Write};

// TLS 1.3 sends no final server Finished after verifying the client's key.
// Reserve the first encrypted server byte so connect cannot return too early.
const READY: u8 = 1;

/// Mutually authenticated endpoint. All operations are blocking. A failed
/// operation destroys the connection: never retry part of a mutating payload.
pub struct Session<T> {
    channel: Option<Channel<T>>,
}

struct Channel<T> {
    tls: Connection,
    io: T,
}

fn invalid(error: rustls::Error) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, error)
}

fn check_alpn(protocol: Option<&[u8]>) -> io::Result<()> {
    if protocol != Some(auth::ALPN) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "relay version not negotiated",
        ));
    }
    Ok(())
}

fn check_ready(bytes: &[u8]) -> io::Result<()> {
    if bytes != [READY] {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "missing relay acceptance",
        ));
    }
    Ok(())
}

impl<T: Read + Write> Channel<T> {
    fn flush(&mut self) -> io::Result<()> {
        while self.tls.wants_write() {
            match self.tls.write_tls(&mut self.io) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(_) => (),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        self.io.flush()
    }

    fn send(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let n = self.tls.writer().write(data)?;
            if n == 0 {
                return Err(ErrorKind::WriteZero.into());
            }
            self.flush()?;
            data = &data[n..];
        }
        Ok(())
    }

    fn receive(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.tls.reader().read(buf) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.tls.complete_io(&mut self.io)?;
                }
                result => return result,
            }
        }
    }
}

impl<T: Read + Write> Session<T> {
    /// Initiate a fresh handshake and wait for the pinned peer to accept our key.
    pub fn connect(io: T, identity: &Identity, peer_spki: &[u8]) -> io::Result<Self> {
        Self::establish(io, auth::client(identity, peer_spki).map_err(invalid)?)
    }

    /// Authenticate the client before sending the encrypted acceptance byte.
    pub fn accept(io: T, identity: &Identity, peer_spki: &[u8]) -> io::Result<Self> {
        Self::establish(io, auth::server(identity, peer_spki).map_err(invalid)?)
    }

    fn establish(io: T, tls: Connection) -> io::Result<Self> {
        let mut channel = Channel { tls, io };
        while channel.tls.is_handshaking() {
            if channel.tls.complete_io(&mut channel.io)? == (0, 0) {
                return Err(ErrorKind::UnexpectedEof.into());
            }
        }
        check_alpn(channel.tls.alpn_protocol())?;
        if matches!(channel.tls, Connection::Server(_)) {
            channel.send(&[READY])?;
        } else {
            let mut ready = [0];
            let n = channel.receive(&mut ready)?;
            check_ready(&ready[..n])?;
        }
        Ok(Self {
            channel: Some(channel),
        })
    }

    fn run<R>(&mut self, op: impl FnOnce(&mut Channel<T>) -> io::Result<R>) -> io::Result<R> {
        let channel = self.channel.as_mut().ok_or(ErrorKind::NotConnected)?;
        let result = op(channel);
        if result.is_err() {
            self.channel = None;
        }
        result
    }

    /// Send opaque bytes; large inputs span bounded TLS records. No daemon
    /// length limit, parsing, implicit delimiter, or delivery acknowledgement.
    pub fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.run(|channel| channel.send(bytes))
    }

    /// Read authenticated bytes, not necessarily a complete daemon message.
    /// With a nonempty buffer, zero is authenticated close; bare EOF is an error.
    pub fn receive(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.run(|channel| {
            if buf.is_empty() {
                Ok(0)
            } else {
                channel.receive(buf)
            }
        })
    }

    /// Send a standard TLS 1.3 KeyUpdate. For new identity keys or fresh KEX,
    /// establish a new session using the replacement identity and peer pin.
    pub fn rekey(&mut self) -> io::Result<()> {
        self.run(|channel| {
            channel.tls.refresh_traffic_keys().map_err(invalid)?;
            channel.flush()
        })
    }

    /// Send authenticated close_notify before releasing the transport.
    pub fn close(mut self) -> io::Result<()> {
        self.run(|channel| {
            channel.tls.send_close_notify();
            channel.flush()
        })
    }
}
