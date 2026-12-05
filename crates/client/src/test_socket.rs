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
