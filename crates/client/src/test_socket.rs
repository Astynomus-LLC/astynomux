use std::time::Duration;

use astynomux_core::{
    protocol::{Request, read_request},
    transport::{Listener, Stream},
};
use tokio::{io::BufReader, time::timeout};

use crate::DaemonClient;

pub(super) fn endpoint() -> (tempfile::TempDir, Listener, DaemonClient) {
    let dir = crate::socket_test_dir().unwrap();
    let path = dir.path().join("ipc/s");
    let listener = Listener::bind(&path).unwrap();
    (dir, listener, DaemonClient::new(path))
}

pub(super) async fn bounded(f: impl Future<Output = ()>) {
    timeout(Duration::from_secs(12), f)
        .await
        .expect("local socket test timed out");
}

pub(super) async fn accept(listener: &Listener) -> (Request, Stream) {
    let mut input = BufReader::new(listener.accept().await.unwrap());
    let request = read_request(&mut input)
        .await
        .unwrap()
        .expect("expected request");
    (request, input.into_inner())
}

/// A fresh full-duplex channel per open; the peer controls when each reply
/// and EOF arrives. No OS sockets or wall-clock sleeps in the recovery tests.
pub(super) struct Peer(tokio::sync::mpsc::UnboundedReceiver<tokio::io::DuplexStream>);

pub(super) fn resumable() -> (DaemonClient, Peer) {
    use crate::connection::{Duplex, RemoteOpen, RemoteTransport};
    #[derive(Debug)]
    struct Carrier(tokio::sync::mpsc::UnboundedSender<tokio::io::DuplexStream>);
    impl RemoteTransport for Carrier {
        fn open(&self) -> RemoteOpen<'_> {
            Box::pin(async move {
                let (channel, other) = tokio::io::duplex(16 * 1024);
                self.0.send(other).expect("test peer is listening");
                Ok(Box::new(channel) as Box<dyn Duplex>)
            })
        }
        fn retry_watches(&self) -> bool {
            true
        }
    }
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (
        DaemonClient::remote("test endpoint".into(), Carrier(tx)),
        Peer(rx),
    )
}

impl Peer {
    pub(super) async fn next(&mut self) -> (Request, tokio::io::DuplexStream) {
        let socket = timeout(Duration::from_secs(20), self.0.recv())
            .await
            .expect("no fresh attachment")
            .expect("watch stopped");
        let mut reader = BufReader::new(socket);
        let request = read_request(&mut reader).await.unwrap().expect("request");
        (request, reader.into_inner())
    }
}
