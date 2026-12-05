use super::*;
use Permission::{Exec, Network};
use serde_json::json;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};

fn broker(dir: &Path, id: &str, declarations: &[Permission], grants: &[Permission]) -> Broker {
    Broker::new(
        id,
        dir,
        &declarations.iter().copied().collect(),
        &grants.iter().copied().collect(),
    )
    .unwrap()
}
fn call(b: &Broker, op: &str, data: Value) -> Result<Value> {
    b.invoke(op, data, Instant::now() + IO_TIME)
}
fn denied(r: Result<Value>, permission: Permission) {
    assert!(r.unwrap_err().to_string().contains(permission.as_str()));
}
fn listen() -> TcpListener {
    let l = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    l.set_nonblocking(true).unwrap();
    l
}
fn serve(l: TcpListener, f: impl FnOnce(TcpStream) + Send + 'static) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let until = Instant::now() + IO_TIME;
        loop {
            match l.accept() {
                Ok((s, _)) => {
                    // Darwin inherits O_NONBLOCK on accept; only the listener
                    // is polled. The fixture reads complete HTTP records.
                    s.set_nonblocking(false).unwrap();
                    s.set_read_timeout(Some(IO_TIME)).unwrap();
                    s.set_write_timeout(Some(IO_TIME)).unwrap();
                    return f(s);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                    thread::sleep(Duration::from_millis(1))
                }
                Err(e) => panic!("loopback accept: {e}"),
            }
        }
    })
}

#[test]
fn grants_and_declarations_are_independent_at_every_gate() {
    let d = tempfile::tempdir().unwrap();
    let l = listen();
    let http = json!({"method":"GET","url":format!("http://{}/", l.local_addr().unwrap())});
    for (decl, grant) in [(&[Exec, Network][..], &[][..]), (&[], &[Exec, Network][..])] {
        let b = broker(d.path(), "one", decl, grant);
        denied(call(&b, "network.request", http.clone()), Network);
        denied(
            call(&b, "exec.run", json!({"argv":["git","--version"]})),
            Exec,
        );
    }
    for (decl, grant) in [
        (&[Exec][..], &[Exec][..]),
        (&[Exec, Network], &[Exec]),
        (&[Exec], &[Exec, Network]),
    ] {
        let b = broker(d.path(), "one", decl, grant);
        for argv in [
            json!(["git", "-c", "foo.bar=baz", "--version"]),
            json!(["./git", "--version"]),
            json!(["git", "hash-object", "-w", "--stdin"]),
        ] {
            denied(call(&b, "exec.run", json!({"argv":argv})), Network);
        }
        denied(call(&b, "network.request", http.clone()), Network);
    }
    assert_eq!(l.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
}

#[test]
fn offline_git_hashes_exact_stdin() {
    let d = tempfile::tempdir().unwrap();
    let b = broker(d.path(), "one", &[Exec], &[Exec]);
    assert!(
        call(&b, "exec.run", json!({"argv":["git","--version"]})).unwrap()["stdout"]
            .as_str()
            .unwrap()
            .starts_with("git version ")
    );
    assert_eq!(
        call(
            &b,
            "exec.run",
            json!({"argv":["git","hash-object","--stdin"],"stdin":"hello\n"})
        )
        .unwrap(),
        json!({"code":0,"stdout":"ce013625030ba8dba906f756967f9e9ca394464a\n","stderr":""})
    );
}

#[cfg(unix)]
#[test]
fn granted_native_argv_is_literal_and_output_is_bounded() {
    let d = tempfile::tempdir().unwrap();
    let b = broker(d.path(), "one", &[Exec, Network], &[Network, Exec]);
    let literal = "$(not-a-command) * 'two spaces'";
    let out = call(
        &b,
        "exec.run",
        json!({"argv":["/usr/bin/printf","%s",literal]}),
    )
    .unwrap();
    assert_eq!(out, json!({"code":0,"stdout":literal,"stderr":""}));
    let err = call(&b, "exec.run", json!({"argv":["/usr/bin/yes"]})).unwrap_err();
    assert!(err.to_string().contains("output too large"));
}

#[cfg(unix)]
#[test]
fn inherited_pipes_do_not_hold_the_worker_or_its_io_threads() {
    let d = tempfile::tempdir().unwrap();
    let b = broker(d.path(), "one", &[Exec, Network], &[Exec, Network]);
    let start = Instant::now();
    // The primary exits immediately but the grandchild holds its stdout/stderr.
    let r = b.invoke(
        "exec.run",
        json!({"argv":["/bin/sh","-c","sleep 5 & exit 0"], "stdin":"a".repeat(IO_BYTES)}),
        start + Duration::from_millis(150),
    );
    assert!(r.unwrap_err().to_string().contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn http_sends_explicit_method_header_and_body_and_does_not_follow() {
    let d = tempfile::tempdir().unwrap();
    let b = broker(d.path(), "one", &[Network], &[Network]);
    let l = listen();
    let url = format!("http://{}/join?q=1", l.local_addr().unwrap());
    let forbidden = listen();
    let redirect = forbidden.local_addr().unwrap();
    let server = serve(l, move |mut s| {
        let mut r = BufReader::new(&s);
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        assert_eq!(line, "POST /join?q=1 HTTP/1.1\r\n");
        let mut headers = Vec::new();
        loop {
            line.clear();
            r.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            assert!(!line.is_empty());
            headers.push(line.trim().to_ascii_lowercase());
        }
        assert!(
            headers
                .iter()
                .any(|h| h == "authorization: bearer explicit")
        );
        assert!(
            headers
                .iter()
                .all(|h| !h.starts_with("cookie:") && !h.starts_with("proxy-authorization:"))
        );
        let mut body = [0; 6];
        r.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"enroll");
        write!(s, "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{redirect}/forbidden\r\nContent-Length: 7\r\nConnection: close\r\n\r\ninspect").unwrap();
    });
    assert_eq!(call(&b, "network.request", json!({"url":url,"method":"POST","headers":{"authorization":"Bearer explicit"},"body":"enroll"})).unwrap(), json!({"status":307,"body":"inspect"}));
    server.join().unwrap();
    assert_eq!(
        forbidden.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn rejects_oversized_response_unsafe_requests_and_expired_calls() {
    let d = tempfile::tempdir().unwrap();
    let b = broker(d.path(), "one", &[Network], &[Network]);
    let l = listen();
    let url = format!("http://{}/", l.local_addr().unwrap());
    for data in [
        json!({"url":"file:///dev/null","method":"GET"}),
        json!({"url":url,"method":"CONNECT"}),
        json!({"url":url,"method":"PUT","headers":{"Content-Length":"0"}}),
        json!({"url":url,"method":"POST","body":"x".repeat(IO_BYTES + 1)}),
    ] {
        assert!(call(&b, "network.request", data).is_err());
    }
    assert!(
        b.invoke(
            "network.request",
            json!({"url":url,"method":"GET"}),
            Instant::now()
        )
        .is_err()
    );
    assert_eq!(l.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    let server = serve(l, |mut s| {
        read_get(&s);
        write!(
            s,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            IO_BYTES + 1
        )
        .unwrap();
        s.write_all(&vec![b'x'; IO_BYTES + 1]).unwrap();
    });
    assert!(
        call(&b, "network.request", json!({"url":url,"method":"GET"}))
            .unwrap_err()
            .to_string()
            .contains("response too large")
    );
    server.join().unwrap();
}

fn read_get(s: &TcpStream) {
    let mut reader = BufReader::new(s);
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
    }
}

#[test]
fn stalled_response_body_respects_the_turn_deadline() {
    let d = tempfile::tempdir().unwrap();
    let b = broker(d.path(), "one", &[Network], &[Network]);
    let l = listen();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let (release, wait) = std::sync::mpsc::channel();
    let server = serve(l, move |mut s| {
        read_get(&s);
        write!(
            s,
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nx"
        )
        .unwrap();
        let _ = wait.recv_timeout(Duration::from_secs(2));
        let _ = s.write_all(b"y");
    });
    let r = b.invoke(
        "network.request",
        json!({"url":url,"method":"GET"}),
        Instant::now() + Duration::from_millis(300),
    );
    let _ = release.send(());
    server.join().unwrap();
    assert!(r.is_err(), "a late final byte must not extend the turn");
}

#[cfg(unix)]
#[test]
fn executable_plain_text_never_falls_back_to_a_shell() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let d = tempfile::tempdir().unwrap();
    let script = d.path().join("plain-text");
    fs::write(&script, b"echo implicit-shell\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let b = broker(d.path(), "one", &[Exec, Network], &[Exec, Network]);
    assert!(call(&b, "exec.run", json!({"argv":[script]})).is_err());
}

#[test]
fn private_storage_is_atomic_across_quota_failure_and_reopen() {
    let d = tempfile::tempdir().unwrap();
    let a = broker(d.path(), "alpha", &[], &[]);
    let b = broker(d.path(), "beta", &[], &[]);
    let value = json!({"cursor":"42","outbox":[1,2,3]});
    call(&a, "storage.set", json!({"key":"sync","value":value})).unwrap();
    assert_eq!(call(&b, "storage.get", json!("sync")).unwrap(), Value::Null);
    assert!(
        call(
            &b,
            "storage.set",
            json!({"key":"../alpha.json","value":null})
        )
        .is_err()
    );
    assert!(Broker::new("../alpha", d.path(), &BTreeSet::new(), &BTreeSet::new()).is_err());
    assert!(
        call(
            &a,
            "storage.set",
            json!({"key":"sync","value":"\0".repeat(48 * 1024)})
        )
        .is_err()
    );
    assert_eq!(call(&a, "storage.get", json!("sync")).unwrap(), value);
    drop(a);
    let a = broker(d.path(), "alpha", &[], &[]);
    assert_eq!(call(&a, "storage.get", json!("sync")).unwrap(), value);
}

#[cfg(unix)]
#[test]
fn store_does_not_follow_links_to_another_plugin() {
    let d = tempfile::tempdir().unwrap();
    let a = broker(d.path(), "alpha", &[], &[]);
    call(&a, "storage.set", json!({"key":"x","value":123})).unwrap();
    std::os::unix::fs::symlink(d.path().join("alpha.json"), d.path().join("beta.json")).unwrap();
    assert!(Broker::new("beta", d.path(), &BTreeSet::new(), &BTreeSet::new()).is_err());
}
