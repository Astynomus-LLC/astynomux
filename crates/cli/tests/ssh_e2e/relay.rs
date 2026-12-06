//! No embedded relay or mock daemon. Point ASTYNOMUX_RELAY_BIN at the sibling release.
use super::*;
use astynomux_client::{RelayHost, connect_relay, keys, prepare_rotation, serve_relay};
use std::net::TcpListener;
use tokio::process::Child;

#[derive(Default)]
struct TestKeys(Vec<String>);
impl TestKeys {
    fn generate(&mut self) -> Result<String> {
        let fp = keys::generate()?;
        self.0.push(fp.clone());
        Ok(fp)
    }
}
impl Drop for TestKeys {
    fn drop(&mut self) {
        for fp in &self.0 {
            // The macOS keyring backend reads the secret before deleting it.
            // Our fixture may have created it in the CLI child, whose read ACL
            // correctly excludes this test executable. Delete by reference
            // instead of requesting read access to somebody else's identity.
            #[cfg(target_os = "macos")]
            {
                let deleted = std::process::Command::new("/usr/bin/security")
                    .args([
                        "delete-generic-password",
                        "-s",
                        "org.astynomux.relay.identity.v1",
                        "-a",
                        fp,
                    ])
                    .status();
                if !deleted.is_ok_and(|s| s.success()) {
                    eprintln!("could not delete a test-owned Keychain entry");
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = keys::remove(fp);
        }
    }
}

fn registry(node: &Node, allowed: &[&str], revoked: &[&str]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(node.case.path(""))?;
    use std::io::Write as _;
    writeln!(file, "revoked = {revoked:?}")?;
    for key in allowed {
        writeln!(file, "[[allowed]]\nfingerprint = {key:?}")?;
    }
    file.persist(node.case.path("registry.toml"))?;
    Ok(())
}

fn bridge_cli(node: &Node) -> Command {
    let cmd = node.case.cli();
    #[cfg(target_os = "macos")]
    let cmd = {
        let mut cmd = cmd;
        // An isolated config/socket is sufficient. A fake HOME hides the
        // login keychain, so the helper cannot provision or load its own key.
        cmd.env("HOME", std::env::var_os("HOME").unwrap());
        cmd
    };
    cmd
}

fn endpoints(
    node: &Node,
    address: &str,
    server: String,
    vault: &mut TestKeys,
) -> Result<(RelayHost, RelayHost)> {
    let viewer_key = vault.generate()?;
    keys::export_public(&viewer_key, &node.case.path("viewer.spki"))?;
    let host = RelayHost {
        address: address.into(),
        identity: server,
        peer_key_file: node.case.path("viewer.spki"),
    };
    let viewer = RelayHost {
        address: address.into(),
        identity: viewer_key,
        peer_key_file: node.case.path("server.spki"),
    };
    registry(node, &[&host.identity, &viewer.identity], &[])?;
    Ok((host, viewer))
}

fn launch_relay(node: &Node, port: u16) -> Result<Child> {
    let bin = std::env::var_os("ASTYNOMUX_RELAY_BIN")
        .context("set ASTYNOMUX_RELAY_BIN to the shipping relay executable")?;
    let config = node.case.path("relay.toml");
    fs::write(&config, format!("listen='127.0.0.1'\nport={port}\n"))?;
    Ok(node.case.command(bin).arg(config).spawn()?)
}

#[tokio::test]
#[ignore = "requires shipping astynomux-relay binary and OpenSSH fixture tools"]
async fn same_host_and_reattach_after_relay_restart() -> Result<()> {
    let peer = build_core_target("--test", "acp_e2e")?;
    let host = Remote::start("Relay integration", Auth::Key).await?;
    let node = &host.node;
    let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut vault = TestKeys::default();
    // Generate with the actual executable that will request Keychain access.
    let fp = success(
        bridge_cli(node)
            .arg("relay-keygen")
            .arg(node.case.path("server.spki")),
    )
    .await?
    .trim()
    .to_owned();
    vault.0.push(fp.clone());
    let (server, viewer) = endpoints(node, &addr.to_string(), fp, &mut vault)?;
    let mut relay = launch_relay(node, addr.port())?;
    let mut bridge = bridge_cli(node)
        .arg("relay-serve")
        .arg(server.address)
        .arg(node.case.path("server.spki"))
        .arg(server.peer_key_file)
        .spawn()?;
    let ssh = unknown(&host, &node.case.path("trust"))
        .await?
        .accept()
        .await?;
    let shell = ssh
        .create("sealed-console-471".into(), 72, 5, false)
        .await?;
    let agent = node.acp("sealed-journal-471", &peer).await?;
    let client = connect_relay(&viewer).await?;
    let sessions = client.list().await?;
    assert_eq!(sessions, ssh.list().await?);
    let pane = sessions
        .iter()
        .find(|s| s.id == agent)
        .context("missing ACP session")?
        .pane;
    terminal(&client, shell.id, shell.pane, "sealed-before-471").await?;
    conversation(&client, agent, pane).await?;

    let (grid, mut screen) = watch::channel(PaneView::Connecting);
    let (states, mut roster) = watch::channel(SessionView::Connecting);
    let (talk, mut transcript) = watch::channel(ConversationView::Connecting);
    let complete = |v: &ConversationView| {
        matches!(v, ConversationView::Ready(c) if c.items().iter().any(|i|
        matches!(i.as_ref(), ConversationItem::Message { role: Role::Agent, text, .. } if text == "Saved field-note.txt to the workspace.")))
    };
    let done = |v: &SessionView| matches!(v, SessionView::Ready(s) if s.agents.get(&(agent, pane)).is_some_and(|e| e.state == AgentState::Done));
    let actor = async {
        let generation = match &*screen.wait_for(|v| matches!(v, PaneView::Ready(_))).await? {
            PaneView::Ready(g) => g.generation,
            _ => unreachable!(),
        };
        roster.wait_for(done).await?;
        transcript.wait_for(complete).await?;
        relay.kill().await?;
        screen
            .wait_for(|v| !matches!(v, PaneView::Ready(_)))
            .await?;
        roster
            .wait_for(|v| !matches!(v, SessionView::Ready(_)))
            .await?;
        transcript
            .wait_for(|v| !matches!(v, ConversationView::Ready(_)))
            .await?;
        // The SSH leg remains usable. Write 20 rows *during* the outage, enough to scroll.
        ssh.input(
            shell.id,
            shell.pane,
            Input::Text {
                text: "i=1; while [ $i -le 20 ]; do echo relay-gap-$i; i=$((i+1)); done\n".into(),
            },
        )
        .await?;
        relay = launch_relay(node, addr.port())?;
        let contains = |g: &astynomux_client::Grid, needle: &str| {
            g.history
                .iter()
                .chain(&g.screen)
                .any(|r| r.text() == needle)
        };
        screen.wait_for(|v| matches!(v, PaneView::Ready(g) if g.generation > generation && g.history.iter().any(|r| r.text() == "sealed-before-471") && (1..=20).all(|i| contains(g, &format!("relay-gap-{i}"))))).await?;
        roster.wait_for(done).await?;
        transcript.wait_for(complete).await?;
        drop((screen, roster, transcript));
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(60), async {
        tokio::try_join!(
            client.watch_pane(shell.id, shell.pane, &grid),
            client.watch(&states),
            client.watch_conversation(agent, pane, &talk),
            actor
        )
    })
    .await
    .context("relay reattachment deadline")??;
    // A prolonged outage ends the watch, not the daemon or the reader's last grid.
    let (last, mut history) = watch::channel(PaneView::Connecting);
    let prolonged = async {
        history
            .wait_for(|v| matches!(v, PaneView::Ready(_)))
            .await?;
        relay.kill().await?;
        let offline = history
            .wait_for(|v| {
                matches!(
                    v,
                    PaneView::Offline {
                        status: astynomux_client::RecoveryStatus::Exhausted,
                        ..
                    }
                )
            })
            .await?;
        let g = offline.snapshot().context("exhaustion discarded history")?;
        assert!(g.history.iter().any(|r| r.text() == "sealed-before-471"));
        Ok::<_, anyhow::Error>(())
    };
    let (ended, retained) = timeout(Duration::from_secs(45), async {
        tokio::join!(client.watch_pane(shell.id, shell.pane, &last), prolonged)
    })
    .await
    .context("automatic retries never stopped")?;
    retained?;
    ensure!(
        ended.is_err(),
        "disconnect was reported as a clean pane end"
    );
    ensure!(ssh.inspect(shell.id).await?.info.running == Some(true));
    bridge.kill().await?;
    host.close().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires an unlocked native keychain and ASTYNOMUX_RELAY_BIN"]
async fn native_key_lifecycle_on_live_pane() -> Result<()> {
    let mut node = Node::start().await?;
    let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut vault = TestKeys::default();
    let fp = vault.generate()?;
    keys::export_public(&fp, &node.case.path("server.spki"))?;
    let (server, viewer) = endpoints(&node, &addr.to_string(), fp, &mut vault)?;
    let mut relay = launch_relay(&node, addr.port())?;
    let (own, pin, socket, address) = (
        node.case.path("server.spki"),
        node.case.path("viewer.spki"),
        node.case.socket(),
        addr.to_string(),
    );
    let bridge = tokio::spawn(async move { serve_relay(&address, &own, &pin, &socket).await });
    let local = node.local();
    let shell = local.create("key-lifecycle".into(), 80, 5, false).await?;
    let client = connect_relay(&viewer).await?;
    let (tx, mut rx) = watch::channel(PaneView::Connecting);
    let (roster, mut membership) = watch::channel(SessionView::Connecting);
    let actor = async {
        let generation = match &*rx.wait_for(|v| matches!(v, PaneView::Ready(_))).await? {
            PaneView::Ready(grid) => grid.generation,
            _ => unreachable!(),
        };
        membership
            .wait_for(|v| matches!(v, SessionView::Ready(_)))
            .await?;
        assert_eq!(client.list().await?, local.list().await?);
        println!("Generated OS-keychain identities; relay and local daemon list the same pane.");
        let next = vault.generate()?;
        let error = prepare_rotation(&viewer, &next)
            .await
            .err()
            .context("premature rotation")?;
        assert!(format!("{error:#}").contains("not confirmed revocation"));
        let replace = |fp: &str, selector: &str| -> Result<()> {
            let tmp = node.case.path("replacement.spki");
            keys::export_public(fp, &tmp)?;
            fs::rename(tmp, node.case.path(selector))?;
            Ok(())
        };
        replace(&next, "viewer.spki")?;
        registry(&node, &[&server.identity, &next], &[&viewer.identity])?;
        // Force the desktop's independent one-second metadata relist to see
        // revocation before activation, as it does during an operator handoff.
        membership
            .wait_for(|v| {
                matches!(v, SessionView::Offline {
            status: astynomux_client::RecoveryStatus::AwaitingAdmission, reason, ..
        } if reason.contains("key revoked"))
            })
            .await?;
        prepare_rotation(&viewer, &next).await?.activate();
        membership
            .wait_for(|v| matches!(v, SessionView::Ready(_)))
            .await?;
        let old = connect_relay(&viewer).await?;
        let error = old.list().await.unwrap_err();
        assert!(format!("{error:#}").contains("endpoint key revoked"));
        println!("Viewer rotated; a fresh dial with the old key returned: {error:#}");

        // Also change the bridge's own identity without restarting it or
        // replacing its long-lived daemon socket. Both directions use KeyUpdate.
        let next_host = vault.generate()?;
        registry(
            &node,
            &[&next_host, &next],
            &[&server.identity, &viewer.identity],
        )?;
        replace(&next_host, "server.spki")?;
        timeout(DEADLINE, async {
            loop {
                if client.list().await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("new host identity never admitted")?;
        client
            .input(
                shell.id,
                shell.pane,
                Input::Text {
                    text: "echo rotation-survived".into(),
                },
            )
            .await?;
        client
            .input(shell.id, shell.pane, Input::Key { key: Key::Enter })
            .await?;
        let visible = rx.wait_for(|v| matches!(v, PaneView::Ready(g) if g.history.iter().chain(&g.screen).any(|r| r.text() == "rotation-survived"))).await?;
        let PaneView::Ready(g) = &*visible else {
            unreachable!()
        };
        assert_eq!(
            g.generation, generation,
            "watch reconnected during rotation"
        );
        println!(
            "Both endpoints rotated; original watch generation {generation} rendered rotation-survived."
        );
        drop(visible);
        registry(
            &node,
            &[&next_host],
            &[&next, &viewer.identity, &server.identity],
        )?;
        let error = client.list().await.unwrap_err();
        assert!(format!("{error:#}").contains("endpoint key revoked"));
        println!("Revocation without restart; next request returned: {error:#}");
        drop((rx, membership));
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(40), async {
        tokio::try_join!(
            client.watch_pane(shell.id, shell.pane, &tx),
            client.watch(&roster),
            actor
        )
    })
    .await
    .context("live lifecycle deadline")??;
    bridge.abort();
    relay.kill().await?;
    node.stop().await
}
