//! Unix OpenSSH fixture, not a requirement for building or using the SSH client.
//! Run with `cargo test -p astynomux-cli --test ssh_e2e direct_ssh -- --ignored --nocapture`.
//! Needs /usr/sbin/sshd, ssh-keygen, ssh-agent, ssh-add and a local account allowed
//! to log in with a key. No sudo, persistent keys, sshd service, or network host.
#![cfg(unix)]

#[path = "ssh_e2e/acp.rs"]
mod acp;
#[allow(dead_code)]
#[path = "daemon_e2e/harness.rs"]
mod harness;
#[path = "ssh_e2e/hosts.rs"]
mod hosts;
#[path = "ssh_e2e/relay.rs"]
mod relay;

use std::{fs, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use astynomux_client::{
    AgentState, ConversationView, DaemonClient, Input, Key, PaneView, SessionView, SshChallenge,
    SshConnection, SshHost, connect_ssh,
    conversation::{ConversationItem, Role},
};
use harness::{DEADLINE, success};
use hosts::{Auth, Node, Remote};
use tokio::{process::Command, sync::watch, time::timeout};

async fn unknown(remote: &Remote, trust: &Path) -> Result<SshChallenge> {
    let SshConnection::Unknown(challenge) = connect_ssh(&remote.host, trust).await? else {
        bail!("unknown host was authenticated without approval");
    };
    assert_eq!(challenge.fingerprint, remote.fingerprints[0]);
    Ok(challenge)
}

async fn pinned(host: &SshHost, trust: &Path) -> Result<DaemonClient> {
    match connect_ssh(host, trust).await? {
        SshConnection::Ready(client) => Ok(client),
        SshConnection::Unknown(_) => bail!("previously accepted endpoint asked for approval again"),
    }
}

async fn rejection(host: &SshHost, trust: &Path) -> Result<String> {
    match connect_ssh(host, trust).await {
        Err(error) => {
            let error = format!("{error:#}");
            ensure!(error.contains(&host.name), "missing host in error: {error}");
            Ok(error)
        }
        Ok(_) => bail!("expected a connection error for {}", host.name),
    }
}

fn no_auth_or_exec(log: &str) -> Result<()> {
    ensure!(
        !log.contains("Accepted key")
            && !log.contains("Accepted publickey")
            && !log.contains("Failed publickey")
            && !log.contains("Starting session:"),
        "sshd saw an authentication attempt or channel before approval: {log}"
    );
    Ok(())
}

const AGENT_CHILD: &str = "ASTYNOMUX_SSH_AGENT_TEST_HOST";

// ssh-agent owns this subprocess's SSH_AUTH_SOCK and exits with it. Other tests
// (and the user's real agent) never see a changed process-global environment.
async fn from_agent(serialized: &str) -> Result<()> {
    let mut host: SshHost = serde_json::from_str(serialized)?;
    let trust = std::env::var_os("ASTYNOMUX_SSH_TEST_TRUST").context("missing test trust dir")?;
    let trust = Path::new(&trust);
    let key = host.identity.take().context("missing fixture key")?;
    success(Command::new("ssh-add").arg(&key)).await?;
    let client = pinned(&host, trust).await?;
    assert_eq!(client.list().await?[0].name, "authenticated-by-agent");
    // An explicitly selected but refused key must not fall back to the good agent.
    host.identity = Some(key.with_file_name("unregistered"));
    let error = rejection(&host, trust).await?;
    ensure!(
        error.to_lowercase().contains("public key authentication"),
        "{error}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires an OpenSSH server and local key/agent tools"]
async fn direct_ssh_authentication_and_host_keys() -> Result<()> {
    if let Ok(host) = std::env::var(AGENT_CHILD) {
        return from_agent(&host).await;
    }
    let mut remote = Remote::start("Observatory", Auth::Key).await?;
    let trust_root = tempfile::tempdir()?;
    let trust = trust_root.path().join("trust");
    let separate = trust_root.path().join("another-client");
    let saved = remote.host.clone();
    let run = async {
        drop(unknown(&remote, &trust).await?);
        let stale = unknown(&remote, &separate).await?;
        let approve = unknown(&remote, &trust).await?;
        no_auth_or_exec(&remote.server_log()?)?;
        assert!(!remote.node.case.path("exec.log").exists());
        let client = approve.accept().await?;
        client
            .create("authenticated-by-agent".into(), 80, 24, false)
            .await?;
        assert!(remote.server_log()?.contains("Accepted publickey"));
        assert!(remote.node.case.path("exec.log").exists());
        drop(client);

        let renamed = SshHost {
            name: "Renamed observatory".into(),
            ..saved.clone()
        };
        assert_eq!(
            pinned(&renamed, &trust).await?.list().await?[0].name,
            "authenticated-by-agent"
        );
        hosts::key(&remote.node.case, "unregistered").await?;
        success(
            remote
                .node
                .case
                .command("ssh-agent")
                .arg(std::env::current_exe()?)
                .args([
                    "--exact",
                    "direct_ssh_authentication_and_host_keys",
                    "--ignored",
                    "--nocapture",
                ])
                .env(AGENT_CHILD, serde_json::to_string(&saved)?)
                .env("ASTYNOMUX_SSH_TEST_TRUST", &trust),
        )
        .await?;

        let since = remote.server_log()?.len();
        remote.restart(1).await?;
        // Rotation during the approval dialog must not authorize the replacement.
        ensure!(
            stale.accept().await.is_err(),
            "approved a different key than displayed"
        );
        let error = rejection(&renamed, &trust).await?;
        ensure!(error.to_lowercase().contains("host key changed"), "{error}");
        for fp in &remote.fingerprints {
            ensure!(error.contains(fp), "expected both fingerprints: {error}");
        }
        no_auth_or_exec(&remote.server_log()?[since..])?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(45), run).await??;
    remote.close().await?;
    // The *same* pinned host, now with nothing listening on its address.
    let error = timeout(DEADLINE, rejection(&saved, &trust)).await??;
    ensure!(error.to_lowercase().contains("refused"), "{error}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires an OpenSSH server and local key tools"]
async fn direct_ssh_refuses_a_password_second_factor() -> Result<()> {
    let remote = Remote::start("Key-and-password", Auth::KeyThenPassword).await?;
    let dir = tempfile::tempdir()?;
    let challenge = unknown(&remote, &dir.path().join("trust")).await?;
    let error = timeout(DEADLINE, challenge.accept())
        .await
        .context("client stalled when sshd required a second factor")?
        .err()
        .context("client authenticated despite the required password")?;
    let error = format!("{error:#}");
    ensure!(error.contains(&remote.host.name), "{error}");
    ensure!(
        error.to_lowercase().contains("public key authentication"),
        "{error}"
    );

    // The key was valid and the server gave partial success, not a generic
    // connection failure. Inspect actual inbound USERAUTH_REQUEST messages,
    // not lists of algorithms or methods the two sides merely advertised.
    let log = remote.server_log()?;
    ensure!(
        log.contains("Partial publickey"),
        "key factor was not accepted: {log}"
    );
    let mut requested_key = false;
    for line in log
        .lines()
        .filter(|l| l.contains("userauth-request for user "))
    {
        let method = line
            .split_once(" method ")
            .and_then(|(_, m)| m.split_whitespace().next())
            .with_context(|| format!("unrecognized sshd auth request: {line}"))?;
        ensure!(
            matches!(method, "none" | "publickey"),
            "client requested {method}: {line}"
        );
        requested_key |= method == "publickey";
    }
    ensure!(requested_key, "missing sshd publickey request log: {log}");
    ensure!(
        !log.contains("Starting session:") && !remote.node.case.path("exec.log").exists(),
        "unexpected SSH session or bridge execution"
    );
    remote.close().await
}

async fn terminal(client: &DaemonClient, session: u64, pane: u64, marker: &str) -> Result<()> {
    let (tx, mut rx) = watch::channel(PaneView::Connecting);
    let watch = client.watch_pane(session, pane, &tx);
    let actor = async {
        rx.wait_for(|v| matches!(v, PaneView::Ready(_))).await?;
        client
            .input(
                session,
                pane,
                Input::Text {
                    text: format!("echo '{marker}'"),
                },
            )
            .await?;
        client
            .input(session, pane, Input::Key { key: Key::Enter })
            .await?;
        // An echoed command contains 'echo' too; this exact output row could
        // only come from the shell that actually consumed the input.
        rx.wait_for(|v| matches!(v, PaneView::Ready(g) if g.history.iter().chain(&g.screen).any(|row| row.text() == marker))).await?;
        drop(rx);
        Ok::<_, anyhow::Error>(())
    };
    timeout(DEADLINE, async { tokio::try_join!(watch, actor) }).await??;
    Ok(())
}

async fn conversation(client: &DaemonClient, session: u64, pane: u64) -> Result<()> {
    let (talk, mut transcript) = watch::channel(ConversationView::Connecting);
    let (events, mut roster) = watch::channel(SessionView::Connecting);
    let actor = async {
        transcript
            .wait_for(|v| matches!(v, ConversationView::Ready(c) if c.items().is_empty()))
            .await?;
        roster.wait_for(|v| matches!(v, SessionView::Ready(s) if s.sessions.iter().any(|i| i.id == session))).await?;
        client
            .prompt(session, pane, None, "write note".into())
            .await?;
        roster.wait_for(|v| matches!(v, SessionView::Ready(s) if s.agents.get(&(session,pane)).is_some_and(|e| e.state == AgentState::WaitingForInput))).await?;
        let permission = {
            let find = |v: &ConversationView| match v {
                ConversationView::Ready(c) => c.items().iter().find_map(|i| match i.as_ref() {
                    ConversationItem::Permission {
                        request_key,
                        options,
                        ..
                    } => options
                        .iter()
                        .find(|opt| opt.id == "write:once/v1")
                        .map(|opt| (*request_key, opt.id.clone())),
                    _ => None,
                }),
                _ => None,
            };
            let cut = transcript.wait_for(|v| find(v).is_some()).await?;
            find(&cut).unwrap()
        };
        client
            .answer_permission(session, pane, permission.0, permission.1)
            .await?;
        transcript.wait_for(|v| matches!(v, ConversationView::Ready(c) if c.items().iter().any(|i|
            matches!(i.as_ref(), ConversationItem::Message { role: Role::Agent, text, .. } if text == "Saved field-note.txt to the workspace.")))).await?;
        roster.wait_for(|v| matches!(v, SessionView::Ready(s) if s.agents.get(&(session,pane)).is_some_and(|e| e.state == AgentState::Done))).await?;
        drop((transcript, roster));
        Ok::<_, anyhow::Error>(())
    };
    timeout(DEADLINE, async {
        tokio::try_join!(
            client.watch_conversation(session, pane, &talk),
            client.watch(&events),
            actor
        )
    })
    .await??;
    Ok(())
}

// Also exercises the shipping binaries and the pinned Git fixture from a clean
// checkout without requiring sshd, a login account, or the sibling core repo.
#[tokio::test]
#[ignore = "builds the pinned core release's ACP test executable"]
async fn pinned_acp_peer_serves_the_bundled_daemon() -> Result<()> {
    let peer = acp::fixture()?;
    let mut node = Node::start().await?;
    let client = node.local();
    let id = node.acp("field-journal", &peer).await?;
    let pane = client
        .list()
        .await?
        .into_iter()
        .find(|session| session.id == id)
        .context("missing local agent")?
        .pane;
    conversation(&client, id, pane).await?;
    assert_eq!(
        fs::read_to_string(node.case.path("field-note.txt"))?,
        "Field note: four trail markers recorded.\n"
    );
    node.stop().await
}

#[tokio::test]
#[ignore = "requires an OpenSSH server and local key tools"]
async fn direct_ssh_two_daemons_and_live_views() -> Result<()> {
    let peer = acp::fixture()?;
    let trust_root = tempfile::tempdir()?;
    let trust = trust_root.path().join("trust");
    let mut a = Remote::start("Observatory", Auth::Key).await?;
    let b = Remote::start("Archive", Auth::Key).await?;
    let ca = unknown(&a, &trust).await?.accept().await?;
    let cb = unknown(&b, &trust).await?.accept().await?;
    let sa = ca.create("weather-console".into(), 80, 24, false).await?;
    let sb = cb.create("archive-console".into(), 80, 24, false).await?;
    // Independent fresh daemon counters intentionally collide. A stale client
    // cannot be detected simply by comparing the wire session or pane ID.
    assert_eq!((sa.id, sa.pane), (sb.id, sb.pane));
    terminal(&ca, sa.id, sa.pane, "Observatory uplink online").await?;
    terminal(&cb, sb.id, sb.pane, "Archive uplink online").await?;
    let id = a.node.acp("field-journal", &peer).await?;
    let again = pinned(&a.host, &trust).await?;
    let list = again.list().await?;
    let mut names: Vec<_> = list.iter().map(|s| s.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["field-journal", "weather-console"]);
    let pane = list
        .iter()
        .find(|i| i.id == id)
        .context("missing remote agent")?
        .pane;
    conversation(&again, id, pane).await?;
    assert_eq!(
        fs::read_to_string(a.node.case.path("field-note.txt"))?,
        "Field note: four trail markers recorded.\n"
    );
    assert!(!b.node.case.path("field-note.txt").exists());
    let b_list = cb.list().await?;
    assert_eq!(
        b_list.iter().map(|i| &*i.name).collect::<Vec<_>>(),
        ["archive-console"]
    );
    drop((again, ca, cb));
    // The listener comes back on the same address with the same key. A client
    // that silently reconnects would keep publishing instead of returning an
    // explicit unavailable state and requiring the user to reconnect.
    let viewer = pinned(&a.host, &trust).await?;
    let (tx, mut rx) = watch::channel(SessionView::Connecting);
    let disconnect = async {
        rx.wait_for(|v| matches!(v, SessionView::Ready(_))).await?;
        a.restart(0).await
    };
    let (watch, cut) = timeout(DEADLINE, async {
        tokio::join!(viewer.watch(&tx), disconnect)
    })
    .await?;
    cut?;
    ensure!(watch.is_err(), "lost roster stream reported success");
    assert!(matches!(&*rx.borrow(), SessionView::Unavailable(reason) if !reason.is_empty()));
    a.close().await?;
    b.close().await?;
    Ok(())
}

// ASTYNOMUX_SSH_DEMO_READY=/absolute/path/ready.json cargo test -p astynomux-cli
//   --test ssh_e2e live_ssh_hosts -- --ignored --exact --nocapture
// Open the desktop with local_config, then add the two SshHost descriptors in
// the UI. Touch rotate to replace host 0's key, then stop to clean up all hosts.
#[tokio::test]
#[ignore = "interactive GPUI fixture; requires ASTYNOMUX_SSH_DEMO_READY"]
async fn live_ssh_hosts() -> Result<()> {
    let ready =
        std::env::var_os("ASTYNOMUX_SSH_DEMO_READY").context("set ASTYNOMUX_SSH_DEMO_READY")?;
    let ready = Path::new(&ready);
    ensure!(
        ready.is_absolute() && !ready.exists(),
        "choose a fresh absolute readiness file"
    );
    let peer = acp::fixture()?;
    let mut local = Node::start().await?;
    let mut a = Remote::start("Observatory", Auth::Key).await?;
    let b = Remote::start("Archive", Auth::Key).await?;
    local
        .local()
        .create("local-workbench".into(), 80, 24, false)
        .await?;
    let shell = a
        .node
        .local()
        .create("weather-console".into(), 80, 24, false)
        .await?;
    terminal(
        &a.node.local(),
        shell.id,
        shell.pane,
        "Observatory uplink online",
    )
    .await?;
    let id = a.node.acp("field-journal", &peer).await?;
    let agent = a.node.local().inspect(id).await?.info;
    conversation(&a.node.local(), id, agent.pane).await?;
    let shell = b
        .node
        .local()
        .create("archive-console".into(), 80, 24, false)
        .await?;
    terminal(
        &b.node.local(),
        shell.id,
        shell.pane,
        "Archive uplink online",
    )
    .await?;
    let rotate = local.case.path("rotate");
    let rotated = local.case.path("rotated");
    let stop = local.case.path("stop");
    let details = serde_json::json!({
        "local_config": local.case.config(), "hosts": [&a.host, &b.host],
        "fingerprints": [&a.fingerprints[0], &b.fingerprints[0]], "replacement_fingerprint": &a.fingerprints[1],
        "rotate": rotate, "rotated": rotated, "stop": stop,
    });
    let mut publish =
        tempfile::NamedTempFile::new_in(ready.parent().context("missing parent dir")?)?;
    serde_json::to_writer_pretty(&mut publish, &details)?;
    let published = publish.into_temp_path();
    published.persist_noclobber(ready)?;
    eprintln!("SSH fixture ready: {}\n{details:#}", ready.display());
    let finish = async {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        while !stop.exists() {
            tick.tick().await;
            if rotate.exists() && !rotated.exists() {
                a.restart(1).await?;
                fs::write(&rotated, &a.fingerprints[1])?;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        done = timeout(Duration::from_secs(3600), finish) => done.context("demo expired after one hour")??,
        signal = tokio::signal::ctrl_c() => signal?,
    }
    fs::remove_file(ready)?;
    a.close().await?;
    b.close().await?;
    local.stop().await?;
    Ok(())
}
