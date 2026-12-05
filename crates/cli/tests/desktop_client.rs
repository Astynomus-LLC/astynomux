//! Exercise the desktop's framework-independent feed against the shipped executables.
#[allow(dead_code)]
#[path = "daemon_e2e/harness.rs"]
mod harness;

use std::{fs, sync::Arc};

use anyhow::Result;
use astynomux_client::{AgentState, SessionSnapshot, SessionView, ensure_daemon};
use harness::{DEADLINE, Sandbox, success};
use tokio::{sync::watch, time::timeout};

const CLI: &str = env!("CARGO_BIN_EXE_astynomux-cli");

async fn until(
    rx: &mut watch::Receiver<SessionView>,
    condition: impl Fn(&SessionSnapshot) -> bool,
) -> Result<Arc<SessionSnapshot>> {
    let view = timeout(
        DEADLINE,
        rx.wait_for(|view| matches!(view, SessionView::Ready(s) if condition(s))),
    )
    .await??;
    let SessionView::Ready(snapshot) = &*view else {
        unreachable!()
    };
    Ok(Arc::clone(snapshot))
}

#[tokio::test]
async fn cli_and_desktop_see_the_same_sessions_and_live_pane_observations() -> Result<()> {
    let case = Sandbox::new()?;
    // Joining a listening daemon must not even require a usable executable.
    fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\ndaemon_binary = 'not-installed'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let client = ensure_daemon(Some(&case.config()), DEADLINE).await?;
    let (tx, mut rx) = watch::channel(SessionView::Connecting);
    let feed = tokio::spawn(async move { client.watch(&tx).await });
    until(&mut rx, |s| s.sessions.is_empty()).await?;

    let quiet = success(case.cli().args(["create", "finished", "--", CLI, "--help"])).await?;
    let quiet: u64 = quiet.trim().parse()?;
    let id = success(
        case.cli()
            .args(["create", "review", "--adapter", "pi", "--", CLI, "ingest"]),
    )
    .await?;
    let id = id.trim();
    let review: u64 = id.parse()?;
    let snapshot = until(&mut rx, |s| {
        s.sessions.len() == 2
            && s.pane_labels.len() == 2
            && s.sessions
                .iter()
                .any(|i| i.id == quiet && i.running == Some(false))
    })
    .await?;
    let projection: Vec<_> = snapshot
        .sessions
        .iter()
        .map(|info| {
            let state = match info.running {
                Some(true) => "running",
                Some(false) => "stopped",
                None => "unknown",
            };
            format!("{}\t{}\t{state}", info.id, info.name)
        })
        .collect();
    let list = success(case.cli().arg("list")).await?;
    assert_eq!(projection, list.lines().collect::<Vec<_>>());

    let pane = snapshot
        .sessions
        .iter()
        .find(|s| s.id == review)
        .unwrap()
        .pane;
    assert_eq!(snapshot.pane_labels[&(review, pane)], "pi");
    assert!(!snapshot.agents.contains_key(&(review, pane)));
    let quiet_pane = snapshot
        .sessions
        .iter()
        .find(|s| s.id == quiet)
        .unwrap()
        .pane;
    assert_eq!(
        snapshot.pane_labels[&(quiet, quiet_pane)],
        std::path::Path::new(CLI)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
    );
    for (line, state) in [
        ("{\"type\":\"agent_start\"}\r", AgentState::Working),
        (
            "{\"type\":\"tool_execution_start\",\"toolName\":\"ask\"}\r",
            AgentState::WaitingForInput,
        ),
        (
            "{\"type\":\"tool_execution_end\",\"toolName\":\"ask\"}\r",
            AgentState::Working,
        ),
        (
            "{\"type\":\"agent_end\",\"messages\":[{\"role\":\"assistant\",\"stopReason\":\"stop\"}]}\r",
            AgentState::Done,
        ),
    ] {
        success(case.cli().args(["send", id, line])).await?;
        until(&mut rx, |s| {
            s.agents
                .get(&(review, pane))
                .is_some_and(|e| e.state == state)
        })
        .await?;
    }
    success(case.cli().args(["kill", id])).await?;
    until(&mut rx, |s| {
        s.agents.is_empty() && s.sessions.len() == 1 && s.sessions[0].id == quiet
    })
    .await?;

    drop(rx);
    timeout(DEADLINE, feed).await???;
    assert!(daemon.try_wait()?.is_none());
    assert_eq!(
        success(case.cli().arg("list")).await?.trim_end(),
        format!("{quiet}\tfinished\tstopped")
    );
    daemon.kill().await?;
    Ok(())
}

#[tokio::test]
async fn desktop_fix_request_reaches_the_addressed_session_inbox() -> Result<()> {
    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir='data'\nsocket_path='private/sock'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let client = astynomux_client::DaemonClient::new(case.socket());
    let task = client.create("task".into(), 80, 24, false).await?.id;
    let other = client.create("other".into(), 80, 24, false).await?.id;
    let text = "Please fix CI: ledger total\nExpected 42; got 41.";
    client
        .send_message(other, other, "separate inbox".into())
        .await?;
    let sequence = client.send_message(task, task, text.into()).await?;
    let received = timeout(
        DEADLINE,
        success(case.cli().args(["receive", &task.to_string()])),
    )
    .await??;
    let delivery: serde_json::Value = serde_json::from_str(&received)?;
    assert_eq!(delivery["type"], "delivery");
    assert_eq!(
        delivery["message"],
        serde_json::json!({"sequence": sequence, "from": task, "to": task, "kind": "text", "text": text})
    );
    daemon.kill().await?;
    Ok(())
}

fn terminal(
    client: &astynomux_client::DaemonClient,
    session: u64,
    pane: u64,
) -> (
    watch::Receiver<astynomux_client::PaneView>,
    tokio::task::JoinHandle<Result<()>>,
) {
    let client = client.clone();
    let (tx, rx) = watch::channel(astynomux_client::PaneView::Connecting);
    let worker = tokio::spawn(async move { client.watch_pane(session, pane, &tx).await });
    (rx, worker)
}

async fn shows(
    rx: &mut watch::Receiver<astynomux_client::PaneView>,
    condition: impl Fn(&astynomux_client::Grid) -> bool,
) -> Result<()> {
    timeout(
        DEADLINE,
        rx.wait_for(|v| matches!(v, astynomux_client::PaneView::Ready(g) if condition(g))),
    )
    .await??;
    Ok(())
}

#[tokio::test]
async fn addressed_shell_controls_and_reattachment_survive_focus_and_view_changes() -> Result<()> {
    use astynomux_client::{Axis, DaemonClient, Input, Key, PaneView, Size};

    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let client = DaemonClient::new(case.socket());
    let policy = client.set_native_ui(true).await?;
    let shell = client
        .create("desktop".into(), 81, 12, policy.shell_tsp)
        .await?;
    let (id, left) = (shell.id, shell.pane);
    let right = client
        .split(id, left, Axis::Horizontal, policy.shell_tsp)
        .await?
        .pane;
    let (mut rx, viewer) = terminal(&client, id, left);
    shows(&mut rx, |g| (g.cols, g.rows) == (40, 12)).await?;
    // Target the nonfocused half of an odd-width canvas. Resizing the
    // focused right half to 50 instead would produce a 99-column canvas.
    client.resize(id, left, 50, 12).await?;
    shows(&mut rx, |g| (g.cols, g.rows) == (50, 12)).await?;
    let details = client.inspect(id).await?;
    assert_eq!(
        (details.cols, details.rows, details.info.pane),
        (101, 12, right)
    );
    assert!(details.panes.iter().all(|p| p.metadata.default_shell));
    assert!(
        details
            .panes
            .iter()
            .all(|p| !p.metadata.tsp && p.foreground.is_none())
    );
    // A stale Return to shell or key cannot become a destructive pane close
    // or ordinary shell input. The marker below still reaches the same shell.
    assert!(client.close_foreground(id, left, 1).await.is_err());
    assert!(
        client
            .foreground_input(id, left, 1, Input::Key { key: Key::Enter })
            .await
            .is_err()
    );
    // The sandbox starts /bin/sh or cmd.exe; the output row, unlike a
    // command echo, contains only the marker.
    const MARKER: &str = "desktop-left-41";
    client
        .input(
            id,
            left,
            Input::Text {
                text: format!("echo {MARKER}"),
            },
        )
        .await?;
    client
        .input(id, left, Input::Key { key: Key::Enter })
        .await?;
    let has_marker = |g: &astynomux_client::Grid| {
        g.history
            .iter()
            .chain(&g.screen)
            .any(|r| r.text() == MARKER)
    };
    shows(&mut rx, has_marker).await?;
    drop(rx);
    timeout(DEADLINE, viewer).await???;
    // No viewer owned the process. New attach recovers the same output
    // without replaying shell input, and is still pinned to the left shell.
    let (mut rx, viewer) = terminal(&client, id, left);
    shows(&mut rx, has_marker).await?;
    // An explicit TSP request remains independent of desktop launch policy.
    let bottom = client.split(id, left, Axis::Vertical, true).await?.pane;
    let details = client.inspect(id).await?;
    assert!(
        details
            .panes
            .iter()
            .find(|p| p.metadata.id == bottom)
            .unwrap()
            .metadata
            .tsp
    );
    let rects = details
        .layout
        .rectangles(Size::new(details.cols, details.rows)?)?;
    let geometry: Vec<_> = rects
        .iter()
        .map(|(p, r)| (p.0, r.x, r.y, r.size.cols(), r.size.rows()))
        .collect();
    assert_eq!(
        geometry,
        [
            (left, 0, 0, 50, 6),
            (bottom, 0, 6, 50, 6),
            (right, 50, 0, 51, 12)
        ]
    );
    assert_eq!(details.info.pane, bottom);
    client.close_pane(id, left).await?;
    timeout(DEADLINE, viewer).await???;
    assert!(matches!(*rx.borrow(), PaneView::Ended));
    let details = client.inspect(id).await?;
    let survivors: Vec<_> = details.panes.iter().map(|p| p.metadata.id).collect();
    assert_eq!(survivors, [bottom, right]);
    let stale = client
        .input(id, left, Input::Key { key: Key::Enter })
        .await
        .unwrap_err();
    assert!(format!("{stale:#}").contains("not_found"));
    client.close_pane(id, bottom).await?;
    client.close_pane(id, right).await?;
    assert!(client.list().await?.is_empty());
    daemon.kill().await?;
    Ok(())
}

// This is the child executable selected by the test below. Its comparisons
// happen on the slave side, after the real daemon has written the input bytes.
#[test]
#[ignore = "raw PTY child for the Kitty attachment test"]
fn kitty_pty_child() -> Result<()> {
    use std::io::{Read, Write, stdin, stdout};
    let _raw = astynomux_cli::console::Console::enter()?;
    let mut out = stdout().lock();
    let mut input = stdin().lock();
    out.write_all(b"\x1b[2J\x1b[3J\x1b[H\x1b[>3u\x1b[?u")?;
    out.flush()?;
    let mut mode = [0; 5];
    input.read_exact(&mut mode)?;
    assert_eq!(&mode, b"\x1b[?3u");
    out.write_all(b"\x1b[3;5H\x1b_Ga=T,f=100,i=17,c=2,r=1,C=1,q=2;iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==\x1b\\")?;
    out.flush()?;
    let expected = b"\x1b[103;5u\x1b[103;5:3u\x1b[103;6u\x1b[103;6:2u\x1b[103;6:3u";
    let mut bytes = vec![0; expected.len()];
    input.read_exact(&mut bytes)?;
    assert_eq!(bytes, expected);
    out.write_all(b"\x1b[<u\x1b[2J\x1b[HPTY verified every byte.")?;
    out.flush()?;
    Ok(())
}

#[tokio::test]
async fn red_png_and_keyboard_flags_reattach_to_the_exact_pty() -> Result<()> {
    use astynomux_client::{DaemonClient, Input, PaneView};
    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir='data'\nsocket_path='private/sock'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let client = DaemonClient::new(case.socket());
    let id: u64 = success(
        case.cli()
            .args(["create", "raster", "--"])
            .arg(std::env::current_exe()?)
            .args([
                "--exact",
                "kitty_pty_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ]),
    )
    .await?
    .trim()
    .parse()?;
    let left = client.inspect(id).await?.info.pane;
    let right = client
        .split(id, left, astynomux_client::Axis::Horizontal, false)
        .await?
        .pane;
    let (mut sibling, sibling_task) = terminal(&client, id, right);
    shows(&mut sibling, |_| true).await?;
    let is_red = |g: &astynomux_client::Grid| {
        g.keyboard_flags == 3
            && g.placements.iter().any(|p| {
                (p.col, p.row, p.cols, p.rows) == (4, 2, 2, 1)
                    && g.images[&p.image].rgba == [255, 0, 0, 255]
            })
    };
    let (mut view, task) = terminal(&client, id, left);
    shows(&mut view, is_red).await?;
    drop(view);
    timeout(DEADLINE, task).await???;
    let (mut view, task) = terminal(&client, id, left);
    shows(&mut view, is_red).await?;
    client
        .input(
            id,
            left,
            Input::Bytes {
                bytes: b"\x1b[103;5u\x1b[103;5:3u\x1b[103;6u\x1b[103;6:2u\x1b[103;6:3u".into(),
            },
        )
        .await?;
    shows(&mut view, |g| {
        g.placements.is_empty()
            && g.images.is_empty()
            && g.keyboard_flags == 0
            && g.screen
                .iter()
                .any(|r| r.text().starts_with("PTY verified every byte."))
    })
    .await?;
    client.close_pane(id, left).await?;
    timeout(DEADLINE, task).await???;
    assert!(matches!(*view.borrow(), PaneView::Ended));
    shows(&mut sibling, |g| g.cols == 80).await?;
    assert!(matches!(&*sibling.borrow(), PaneView::Ready(g)
        if g.placements.is_empty() && g.images.is_empty() && g.keyboard_flags == 0));
    drop(sibling);
    timeout(DEADLINE, sibling_task).await???;
    daemon.kill().await?;
    Ok(())
}
