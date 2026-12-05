use std::{path::Path, process::Output, time::Duration};

use anyhow::{Context, Result};
use astynomux_client::{
    DaemonClient,
    browser_tools::{Command, Grant},
};
use astynomux_core::{CONTROL_SOCKET_ENV, SESSION_ENV, transport::Listener};
use serde_json::json;
use tokio::{process::Command as Process, runtime::Handle, time::timeout};

fn cli() -> Process {
    let mut cli = Process::new(env!("CARGO_BIN_EXE_astynomux-cli"));
    cli.env_remove(CONTROL_SOCKET_ENV)
        .env_remove(SESSION_ENV)
        .kill_on_drop(true);
    cli
}

fn pane(socket: &Path, session: &str) -> Process {
    let mut cli = cli();
    cli.env(CONTROL_SOCKET_ENV, socket)
        .env(SESSION_ENV, session);
    cli
}

fn rejected(output: Output, key: &str, explanation: &str) {
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(error.contains(explanation));
    assert!(!error.contains(key));
}

#[tokio::test]
async fn help_works_outside_a_pane_but_access_requires_both_inherited_values() -> Result<()> {
    let help = cli().args(["browser", "--help"]).output().await?;
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout)?.contains("browser GRANT navigate"));
    let key = "0a".repeat(16);
    let args = ["browser", &key, "read"];
    rejected(
        cli().env(SESSION_ENV, "4").args(args).output().await?,
        &key,
        CONTROL_SOCKET_ENV,
    );
    rejected(
        cli()
            .env(CONTROL_SOCKET_ENV, "private/s")
            .args(args)
            .output()
            .await?,
        &key,
        SESSION_ENV,
    );
    rejected(
        pane(Path::new("private/s"), "4")
            .args(["--config", "ignored"])
            .args(args)
            .output()
            .await?,
        &key,
        "not --config",
    );
    Ok(())
}

#[tokio::test]
async fn only_the_matching_pane_scope_can_read_and_navigate_the_granted_view() -> Result<()> {
    timeout(Duration::from_secs(12), async {
        // Keep sockaddr_un short even when TMPDIR is deeply nested. Listener creates
        // the private daemon socket directory with the correct platform permissions.
        #[cfg(unix)]
        let dir = {
            use std::os::unix::fs::PermissionsExt;
            tempfile::Builder::new()
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")?
        };
        #[cfg(windows)]
        let dir = tempfile::tempdir()?;
        let daemon = dir.path().join("p/s");
        let _listener = Listener::bind(&daemon)?;
        let client = DaemonClient::new(daemon.clone());
        let (grant, mut calls) = Grant::open(&client, 4, &Handle::current())?;
        let key = grant.key();
        let args = ["browser", key, "read"];
        rejected(
            pane(&daemon, "5").args(args).output().await?,
            key,
            "unavailable",
        );
        rejected(
            pane(&daemon.with_file_name("another"), "4")
                .args(args)
                .output()
                .await?,
            key,
            "unavailable",
        );

        let mut read = pane(&daemon, "4");
        read.args(args);
        let page = json!({"text": "First line\nSecond line", "viewport_width": 900});
        let (out, ()) = tokio::join!(read.output(), async {
            let call = calls.recv().await.unwrap();
            assert!(matches!(call.command, Command::Read));
            call.reply.send(Ok(page.clone())).unwrap();
        });
        let out = out?;
        assert!(out.status.success());
        let stdout = String::from_utf8(out.stdout)?;
        assert_eq!(stdout.lines().count(), 1);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&stdout)?, page);

        let mut navigate = pane(&daemon, "4");
        navigate.args(["browser", key, "navigate", "/next?q=a%20b"]);
        let (out, ()) = tokio::join!(navigate.output(), async {
            let call = calls.recv().await.unwrap();
            assert!(
                matches!(call.command, Command::Navigate { target } if target == "/next?q=a%20b")
            );
            call.reply.send(Ok(json!({"accepted": true}))).unwrap();
        });
        let out = out?;
        assert!(out.status.success());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout)?,
            json!({"accepted": true})
        );
        Ok(())
    })
    .await
    .context("preview CLI integration timed out")?
}
