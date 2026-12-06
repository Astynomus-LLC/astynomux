use std::{
    io::{self, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    thread,
    time::Duration,
};

use astynomux_relay_protocol::{Identity, Session, read_wire_frame};
use rcgen::{KeyPair, PKCS_ML_DSA_65};

fn identity() -> Identity {
    Identity::from_pkcs8(
        KeyPair::generate_for(&PKCS_ML_DSA_65)
            .unwrap()
            .serialize_der(),
    )
    .unwrap()
}

fn sockets() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    for socket in [&client, &server] {
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
    }
    (client, server)
}

#[test]
fn wrong_peer_key_fails_setup_on_both_sides() {
    let (client_id, server_id, stranger) = (identity(), identity(), identity());
    for wrong_client_pin in [false, true] {
        let (client, server) = sockets();
        let server_pin = if wrong_client_pin {
            server_id.public_key()
        } else {
            stranger.public_key()
        };
        let client_pin = if wrong_client_pin {
            stranger.public_key()
        } else {
            client_id.public_key()
        };
        thread::scope(|scope| {
            let receiver = scope.spawn(|| Session::accept(server, &server_id, client_pin));
            assert!(Session::connect(client, &client_id, server_pin).is_err());
            assert!(receiver.join().unwrap().is_err());
        });
    }
}

#[test]
fn reject_malformed_or_classical_local_key_and_self_pin() {
    let valid = identity();
    let classical = KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    assert!(Identity::from_pkcs8(classical.serialize_der()).is_err());
    assert!(Identity::from_pkcs8(vec![0, 1]).is_err());
    let mut trailing = KeyPair::generate_for(&PKCS_ML_DSA_65)
        .unwrap()
        .serialize_der();
    trailing.push(0);
    assert!(Identity::from_pkcs8(trailing).is_err());
    for pin in [valid.public_key(), &[1, 2]] {
        // Invalid configuration must fail before the first transport write.
        let mut transport = io::Cursor::new(Vec::new());
        assert!(Session::connect(&mut transport, &valid, pin).is_err());
        assert!(transport.into_inner().is_empty());
    }
}

// A wire tap below TLS. Arm it only after the encrypted acceptance byte.
// On the next write, alter one complete ciphertext record or repeat it.
struct Link(TcpStream, Arc<AtomicU8>);
impl Read for Link {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}
impl Write for Link {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.1.swap(0, Ordering::Relaxed) {
            0 => return self.0.write(bytes),
            attack => {
                let mut frame = Vec::new();
                let mut wire = bytes;
                assert!(read_wire_frame(&mut wire, &mut frame)?);
                assert!(wire.is_empty());
                assert_eq!(frame[0], 23);
                if attack == 1 {
                    *frame.last_mut().unwrap() ^= 1;
                } else {
                    self.0.write_all(&frame)?;
                }
                self.0.write_all(&frame)?;
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[test]
fn modified_or_replayed_record_is_fatal() {
    let (client_id, server_id) = (identity(), identity());
    const DATA: &[u8] = b"{\"version\":{\"major\":1,\"minor\":10},\"type\":\"list\"}\n";
    for attack in [1, 2] {
        let (client, server) = sockets();
        thread::scope(|scope| {
            let receiver = scope.spawn(|| {
                let mut session =
                    Session::accept(server, &server_id, client_id.public_key()).unwrap();
                let mut buf = [0; 128];
                // The original may already have been delivered before the repeat arrives.
                let mut delivered = Vec::new();
                loop {
                    match session.receive(&mut buf) {
                        Ok(0) => panic!("record damage turned into clean EOF"),
                        Ok(n) => {
                            delivered.extend_from_slice(&buf[..n]);
                            assert!(DATA.starts_with(&delivered));
                        }
                        Err(e) => {
                            assert_eq!(e.kind(), ErrorKind::InvalidData);
                            break;
                        }
                    }
                }
                if attack == 1 {
                    assert!(delivered.is_empty());
                }
                assert_eq!(
                    session.send(DATA).unwrap_err().kind(),
                    ErrorKind::NotConnected
                );
                assert_eq!(
                    session.receive(&mut buf).unwrap_err().kind(),
                    ErrorKind::NotConnected
                );
            });
            let mode = Arc::new(AtomicU8::new(0));
            let mut session = Session::connect(
                Link(client, mode.clone()),
                &client_id,
                server_id.public_key(),
            )
            .unwrap();
            mode.store(attack, Ordering::Relaxed);
            session.send(DATA).unwrap();
            receiver.join().unwrap();
        });
    }
}

#[test]
fn opaque_stream_spans_records_and_key_updates_then_closes_cleanly() {
    let (client_id, server_id) = (identity(), identity());
    let (client, server) = sockets();
    let data: Vec<u8> = (0..1_100_000).map(|i| (i % 256) as u8).collect();
    thread::scope(|scope| {
        let receiver = scope.spawn(|| {
            let mut session = Session::accept(server, &server_id, client_id.public_key()).unwrap();
            assert_eq!(session.receive(&mut []).unwrap(), 0);
            let mut buf = [0; 4001];
            let mut pos = 0;
            while pos < data.len() {
                let n = session.receive(&mut buf).unwrap();
                assert_ne!(n, 0);
                assert_eq!(&data[pos..pos + n], &buf[..n]);
                pos += n;
            }
            session.rekey().unwrap();
            session.send(b"received").unwrap();
            session.close().unwrap();
        });
        let mut session = Session::connect(client, &client_id, server_id.public_key()).unwrap();
        session.send(&data[..173]).unwrap();
        session.rekey().unwrap();
        session.send(&data[173..]).unwrap();
        let mut reply = Vec::new();
        let mut buf = [0; 3];
        loop {
            let n = session.receive(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            reply.extend_from_slice(&buf[..n]);
        }
        assert_eq!(reply, b"received");
        receiver.join().unwrap();
    });
}

#[test]
fn transport_eof_is_not_authenticated_close() {
    let (client_id, server_id) = (identity(), identity());
    let (client, server) = sockets();
    thread::scope(|scope| {
        let receiver = scope.spawn(|| {
            let mut session = Session::accept(server, &server_id, client_id.public_key()).unwrap();
            assert_eq!(
                session.receive(&mut [0]).unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        });
        drop(Session::connect(client, &client_id, server_id.public_key()).unwrap());
        receiver.join().unwrap();
    });
}

// Exercise both mixed-role pairs: in particular, a handshake alone is *not*
// agreement on the application stream's first byte (the encrypted READY).
#[cfg(feature = "async-io")]
#[tokio::test]
async fn async_endpoints_interoperate_with_blocking_sessions() {
    use astynomux_relay_protocol::{AsyncClient, AsyncServer, Rekey};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    async fn exchange(mut tls: impl AsyncRead + AsyncWrite + Rekey + Unpin) {
        let mut data = [0; 5];
        tls.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"first");
        tls.request_rekey().unwrap();
        tls.flush().await.unwrap();
        tls.write_all(b"!").await.unwrap();
        tls.flush().await.unwrap();
        assert_eq!(tls.read(&mut data).await.unwrap(), 0);
    }

    for async_dials in [true, false] {
        let (asynchronous, blocking) = sockets();
        asynchronous.set_nonblocking(true).unwrap();
        let io = tokio::net::TcpStream::from_std(asynchronous).unwrap();
        let (a, b) = (identity(), identity());
        let (a_pin, b_pin) = (a.public_key().to_vec(), b.public_key().to_vec());
        let peer = tokio::task::spawn_blocking(move || {
            let mut session = if async_dials {
                Session::accept(blocking, &b, &a_pin)
            } else {
                Session::connect(blocking, &b, &a_pin)
            }
            .unwrap();
            session.send(b"first").unwrap();
            let mut reply = [0];
            assert_eq!(session.receive(&mut reply).unwrap(), 1);
            assert_eq!(&reply, b"!");
            session.close().unwrap();
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            if async_dials {
                let client = AsyncClient::new(&a, &b_pin).unwrap();
                exchange(client.connect(io).await.unwrap()).await;
            } else {
                let server = AsyncServer::new(&a, &b_pin).unwrap();
                exchange(server.accept(io).await.unwrap()).await;
            }
        })
        .await
        .unwrap();
        peer.await.unwrap();
    }
}
