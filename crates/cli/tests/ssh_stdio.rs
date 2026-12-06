//! A local socket supplies the bytes so the bridge, not the JSON decoder,
//! is responsible for both half-close semantics and preserving a large reply.
use std::{path::Path, process::Stdio, time::Duration};

use anyhow::Result;
use astynomux_core::transport::Listener;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time::timeout;

fn bridge(path: &Path) -> Result<Child> {
    Ok(Command::new(env!("CARGO_BIN_EXE_astynomux-cli"))
        .env(astynomux_core::CONTROL_SOCKET_ENV, path)
        .arg("ssh-stdio")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?)
}

#[tokio::test]
async fn bridge_drains_after_stdin_eof_and_exits_on_daemon_eof() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ipc/s");
    let listener = Listener::bind(&path)?;
    for close_input in [true, false] {
        timeout(Duration::from_secs(5), async {
            let mut child = bridge(&path)?;
            let mut input = child.stdin.take().unwrap();
            input.write_all(b"request\x00\xff\n").await?;
            // Keep stdin open in the second transaction even while waiting
            // for the helper process to finish.
            let _held = if close_input {
                drop(input);
                None
            } else {
                Some(input)
            };
            let server = async {
                let mut stream = listener.accept().await?;
                let mut request = [0; 10];
                stream.read_exact(&mut request).await?;
                assert_eq!(&request, b"request\x00\xff\n");
                if close_input {
                    assert_eq!(stream.read(&mut request).await?, 0);
                }
                let bytes = vec![0xfb; 1024 * 1024 + 17];
                stream.write_all(&bytes).await?;
                Ok::<_, std::io::Error>(bytes)
            };
            let (expected, output) = tokio::try_join!(server, child.wait_with_output())?;
            assert!(output.status.success(), "{:?}", output.stderr);
            assert_eq!(output.stdout.as_slice(), expected.as_slice());
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    }
    drop(listener);
    let failed = timeout(Duration::from_secs(5), bridge(&path)?.wait_with_output()).await??;
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    assert!(String::from_utf8(failed.stderr)?.contains("connecting to daemon socket"));
    Ok(())
}
