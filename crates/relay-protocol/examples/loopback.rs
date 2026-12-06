use std::error::Error;
use std::io;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use astynomux_relay_protocol::{Identity, Session};

// One v1.10 control transaction. Only the demo knows these bytes' meaning.
const REQUEST: &[u8] = b"{\"version\":{\"major\":1,\"minor\":10},\"type\":\"create\",\"name\":\"cobalt-canary-71\",\"command\":[\"sh\"]}\n";
const REPLY: &[u8] = b"{\"version\":{\"major\":1,\"minor\":10},\"type\":\"created\",\"session\":{\"id\":1,\"name\":\"cobalt-canary-71\",\"pane\":2,\"worktree\":null,\"running\":true}}\n";

fn temporary_identity() -> Result<Identity, Box<dyn Error>> {
    Ok(Identity::from_pkcs8_der(&Identity::generate_pkcs8()?)?)
}

fn bounded(socket: TcpStream) -> io::Result<TcpStream> {
    let timeout = Some(Duration::from_secs(10));
    socket.set_read_timeout(timeout)?;
    socket.set_write_timeout(timeout)?;
    Ok(socket)
}

fn expect(session: &mut Session<TcpStream>, mut expected: &[u8]) -> io::Result<()> {
    let mut buf = [0; 64];
    while !expected.is_empty() {
        let limit = buf.len().min(expected.len());
        let n = session.receive(&mut buf[..limit])?;
        if n == 0 || buf[..n] != expected[..n] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "payload mismatch",
            ));
        }
        expected = &expected[n..];
    }
    Ok(())
}

fn expect_close(session: &mut Session<TcpStream>) -> io::Result<()> {
    if session.receive(&mut [0])? != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected trailing bytes",
        ));
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let port = std::env::args()
        .nth(1)
        .map(|s| s.parse::<u16>())
        .transpose()?
        .unwrap_or(0);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let addr = listener.local_addr()?;
    let client_id = temporary_identity()?;
    let server_id = temporary_identity()?;
    let client_socket = bounded(TcpStream::connect(addr)?)?;

    thread::scope(|scope| -> io::Result<()> {
        let server = scope.spawn(|| -> io::Result<()> {
            let (socket, _) = listener.accept()?;
            let mut session =
                Session::accept(bounded(socket)?, &server_id, client_id.public_key())?;
            expect(&mut session, REQUEST)?;
            session.send(REPLY)?;
            session.close()
        });
        let mut session = Session::connect(client_socket, &client_id, server_id.public_key())?;
        session.rekey()?;
        session.send(REQUEST)?;
        expect(&mut session, REPLY)?;
        expect_close(&mut session)?;
        server
            .join()
            .map_err(|_| io::Error::other("endpoint panicked"))??;
        Ok(())
    })?;
    println!(
        "{addr}: mutually authenticated; rekeyed; verified {} request and {} reply bytes; received close_notify",
        REQUEST.len(),
        REPLY.len()
    );
    Ok(())
}
