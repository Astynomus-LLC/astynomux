use super::*;
use astynomux_relay_protocol::{AsyncClient, Identity};
use rcgen::{KeyPair, PKCS_ML_DSA_65};
use tokio::{io::AsyncReadExt, net::TcpListener};

fn identity() -> Identity {
    Identity::from_pkcs8(
        KeyPair::generate_for(&PKCS_ML_DSA_65)
            .unwrap()
            .serialize_der(),
    )
    .unwrap()
}

async fn paired(listener: &TcpListener) -> io::Result<(TcpStream, TcpStream)> {
    let (dialer, (host, _)) = tokio::try_join!(
        TcpStream::connect(listener.local_addr()?),
        listener.accept(),
    )?;
    Ok((dialer, host))
}

#[tokio::test]
async fn only_pinned_clients_reach_daemon_and_leaving_closes_an_idle_watch() -> Result<()> {
    let root = crate::socket_test_dir()?;
    let path = Arc::<Path>::from(root.path().join("ipc/s"));
    let daemon = transport::Listener::bind(&path)?;
    let incoming = TcpListener::bind("127.0.0.1:0").await?;
    let (host, viewer, stranger) = (identity(), identity(), identity());
    let server = AsyncServer::new(&host, viewer.public_key())?;
    let (updates, _) = watch::channel(());

    timeout(Duration::from_secs(5), async {
        // Give the stranger an already-paired carrier and the *correct* host
        // pin. This tests the host's authorization, not the relay's routing.
        let (client_io, host_io) = paired(&incoming).await?;
        let worker = tokio::spawn(bridge(
            server.clone(),
            host_io,
            path.clone(),
            updates.subscribe(),
        ));
        let client = AsyncClient::new(&stranger, host.public_key())?;
        assert!(client.connect(client_io).await.is_err());
        assert!(worker.await?.is_err());

        let (client_io, host_io) = paired(&incoming).await?;
        let worker = tokio::spawn(bridge(server, host_io, path, updates.subscribe()));
        let client = AsyncClient::new(&viewer, host.public_key())?;
        let mut tls = client.connect(client_io).await?;
        tls.write_all(b"subscribe").await?;
        tls.flush().await?;
        // If the stranger had opened a daemon socket it would be first in
        // this accept queue, and its stream could not contain this request.
        let mut socket = daemon.accept().await?;
        let mut command = [0; 9];
        socket.read_exact(&mut command).await?;
        assert_eq!(&command, b"subscribe");
        // There are no server application writes pending. Waking an idle
        // reader must flush the TLS control record, not wait for daemon I/O.
        updates.send_replace(());
        let mut header = [0u8; 5];
        assert!(tls.get_ref().0.peek(&mut header).await? > 0);
        assert_eq!(header[0], 23);
        socket.write_all(b"after rotation").await?;
        let mut row = [0; 14];
        tls.read_exact(&mut row).await?;
        assert_eq!(&row, b"after rotation");
        tls.shutdown().await?;
        // An idle watch has nothing to write; a bridge waiting for both copy
        // directions to finish would keep the daemon socket open forever.
        assert_eq!(socket.read(&mut command).await?, 0);
        worker.await??;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
