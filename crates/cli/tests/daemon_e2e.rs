// Run the observable two-client demo with:
// cargo test -p astynomux-cli --test daemon_e2e two_clients -- --nocapture
#[path = "daemon_e2e/fixture.rs"]
mod fixture;
#[path = "daemon_e2e/harness.rs"]
mod harness;

use std::fs::{self, File};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::protocol::{Input, Key, Reply, Request, Row, read_reply, write_request};
use astynomux_core::transport;
use astynomux_core::{Signal, Size};
use harness::{Client, DEADLINE, Sandbox, connection, finish, output, published, success};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::time::timeout;

async fn stop(child: &mut Child, socket: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process};
        let pid = child.id().context("daemon has exited")?;
        kill_process(Pid::from_raw(pid as i32).unwrap(), Signal::INT)?;
        let status = timeout(DEADLINE, child.wait()).await??;
        ensure!(status.success(), "daemon: {status}");
        ensure!(!socket.exists(), "graceful shutdown left socket {socket:?}");
    }
    #[cfg(windows)]
    {
        // TerminateProcess is abrupt; process teardown does not run the
        // listener's unlink guard. The enclosing tempdir owns the stale path.
        timeout(DEADLINE, child.kill()).await??;
    }
    ensure!(
        transport::connect(socket).await.is_err(),
        "daemon still accepts connections"
    );
    Ok(())
}

#[tokio::test]
async fn startup_rejects_bad_config_and_uses_defaults_without_a_file() -> Result<()> {
    timeout(Duration::from_secs(25), check_startup(Sandbox::new()?))
        .await
        .context("daemon startup test deadline")?
}

async fn check_startup(case: Sandbox) -> Result<()> {
    let config = case.config();
    fs::write(&config, "scrollback_lines = not-a-toml-value\n")?;
    let bad = output(case.daemon().arg("--config").arg(&config)).await?;
    let error = String::from_utf8_lossy(&bad.stderr);
    ensure!(
        !bad.status.success() && error.contains("test.toml") && error.contains("scrollback_lines"),
        "{error}"
    );
    // No default config in this isolated HOME/USERPROFILE. Neither daemon
    // nor CLI gets --config, and a peer connects to the documented default.
    let mut daemon = case.start(None).await?;
    success(
        case.command(env!("CARGO_BIN_EXE_astynomux-cli"))
            .arg("list"),
    )
    .await?;
    let socket = case.path(".local/share/astynomux/astynomux.sock");
    let mut list = connection(&socket, &Request::List).await?;
    ensure!(
        matches!(read_reply(&mut list).await?, Some(Reply::Sessions { sessions }) if sessions.is_empty())
    );
    ensure!(read_reply(&mut list).await?.is_none());
    // With neither --repo nor a command, a real shell still receives input.
    let cli = || case.command(env!("CARGO_BIN_EXE_astynomux-cli"));
    let id = success(cli().args(["create", "plain"])).await?;
    let id = id.trim();
    let mut view = connection(
        &socket,
        &Request::Attach {
            session: id.parse()?,
            pane: None,
            graphics: false,
        },
    )
    .await?;
    // The PTY can echo typeahead before a login shell prints its first prompt.
    // Start the output on a fresh row; the input itself must not contain that row.
    #[cfg(unix)]
    let command = "printf '\\n%s%s\\n' DEFAULT- SHELL-RAN\r";
    #[cfg(windows)]
    let command = "echo.&echo DEFAULT-^SHELL-RAN\r";
    success(cli().args(["send", id, command])).await?;
    let mut screen = Vec::new();
    timeout(DEADLINE, async {
        loop {
            let Some(Reply::Frame { frame }) = read_reply(&mut view).await? else {
                bail!("default shell view closed before shell output");
            };
            screen = frame.screen;
            if screen.iter().any(|row| row.text() == "DEFAULT-SHELL-RAN") {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await
    .with_context(|| {
        let rows: Vec<_> = screen.iter().map(Row::text).collect();
        format!("default shell output missing; last screen: {rows:?}")
    })??;
    success(cli().args(["kill", id])).await?;
    finish(&mut view, false).await?;
    stop(&mut daemon, &socket).await
}

async fn rejection_tests(socket: &Path) -> Result<()> {
    let mut stream = transport::connect(socket).await?;
    // The unsupported major takes precedence even over an unknown payload.
    stream
        .write_all(b"{\"version\":{\"major\":99,\"minor\":0},\"type\":\"future\"}\n")
        .await?;
    let mut future = BufReader::new(stream);
    ensure!(
        matches!(read_reply(&mut future).await?, Some(Reply::Error { code, message }) if code == "unsupported_version" && !message.is_empty())
    );
    ensure!(read_reply(&mut future).await?.is_none());
    let mut absent = connection(
        socket,
        &Request::Attach {
            session: u64::MAX,
            pane: None,
            graphics: false,
        },
    )
    .await?;
    ensure!(
        matches!(read_reply(&mut absent).await?, Some(Reply::Error { code, .. }) if code == "not_found")
    );
    ensure!(read_reply(&mut absent).await?.is_none());
    Ok(())
}

async fn child_pid(case: &Sandbox, task: &str) -> Result<u32> {
    let marker = published(&case.path(&format!("{task}.ready"))).await?;
    let (pid, cwd) = marker.split_once('\n').context("missing child cwd")?;
    let expected = case.path(&format!("data/worktrees/{task}"));
    assert_eq!(Path::new(cwd), expected.canonicalize()?);
    let branch = case
        .git(&expected, &["symbolic-ref", "--short", "HEAD"])
        .await?;
    assert_eq!(branch.trim(), task);
    println!(
        "{task}: child pid={pid}, cwd={cwd}, branch={}",
        branch.trim()
    );
    Ok(pid.parse()?)
}

#[tokio::test]
async fn two_clients_detach_progress_reattach_and_independent_worktrees() -> Result<()> {
    timeout(Duration::from_secs(45), demo(Sandbox::new()?))
        .await
        .context("two-client demo deadline")?
}

async fn demo(case: Sandbox) -> Result<()> {
    fs::write(
        case.config(),
        "socket_path = 'private/sock'\ndata_dir = 'data'\nscrollback_lines = 8\n",
    )?;
    let repo = case.path("source repo");
    fs::create_dir(&repo)?;
    case.git(&repo, &["init", "-q", "-b", "trunk"]).await?;
    fs::write(repo.join("task.txt"), "original\n")?;
    case.git(&repo, &["add", "task.txt"]).await?;
    case.git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@invalid",
            "commit",
            "-qm",
            "base",
        ],
    )
    .await?;
    let gate = File::create(case.path("gate"))?;
    gate.lock()?;
    let socket = case.socket();
    let mut daemon = case.start(Some(&case.config())).await?;
    rejection_tests(&socket).await?;

    let id = case.create("alpha", &repo).await?;
    let other = case.create("bravo", &repo).await?;
    assert_ne!(id, other);
    let pid = child_pid(&case, "alpha").await?;
    let other_pid = child_pid(&case, "bravo").await?;
    assert_ne!(pid, other_pid);
    let list = success(case.cli().arg("list")).await?;
    assert!(list.contains("alpha") && list.contains("bravo"), "{list}");

    let small = Size::new(40, 5)?;
    let larger = Size::new(43, 6)?;
    let a = Client::attach(&case, id, small).await?;
    let mut b = Client::attach(&case, id, small).await?;
    let ready = format!("READY pid={pid}");
    a.showing(&ready).await?;
    b.showing(&ready).await?;
    a.pane().write(b"k").await?;
    let raw = format!("RAW pid={pid} key=6b");
    let va = a.showing(&raw).await?;
    let vb = b.showing(&raw).await?;
    assert_eq!(va, vb, "two independently parsed client terminals");
    let expected_history: Vec<_> = (1..=8).map(|i| format!("L{i:02}")).collect();
    assert!(va.history.ends_with(&expected_history), "{va:?}");
    assert_eq!(va.grid, ["L09", "L10", "L11", "L12", &raw]);
    println!(
        "session {id}, two CLI terminals agree: history={:?} grid={:?}",
        va.history, va.grid
    );

    a.pane().write(&[0x1d]).await?;
    assert!(
        a.pane().wait().await?.success(),
        "Ctrl-] did not detach cleanly"
    );
    let attach = Request::Attach {
        session: id,
        pane: None,
        graphics: false,
    };
    let mut resize_observer = connection(&socket, &attach).await?;
    b.resize(larger)?;
    loop {
        match read_reply(&mut resize_observer).await? {
            Some(Reply::Frame { frame }) if (frame.cols, frame.rows) == (43, 6) => break,
            Some(Reply::Frame { .. }) => continue,
            other => bail!("resize stream stopped: {other:?}"),
        }
    }
    write_request(resize_observer.get_mut(), &Request::Detach).await?;
    finish(&mut resize_observer, true).await?;
    drop(resize_observer);
    b.pane().write(b"s").await?;
    b.showing("SIZE 43x6").await?; // kernel size queried in the original child
    success(case.cli().args(["send", &id.to_string(), "!"])).await?;
    b.showing("ARMED").await?;
    b.pane().signal(Signal::Kill).await?;
    assert!(
        !b.pane().wait().await?.success(),
        "second client was not killed"
    );
    gate.unlock()?;
    assert_eq!(
        published(&case.path("headless.done")).await?,
        pid.to_string()
    );
    println!(
        "Ctrl-] detached A; child saw resize 43x6; killed B; pid {pid} produced 6 lines and received a terminal reply with no clients"
    );

    // Verify both the *first wire snapshot* and what a fresh CLI actually
    // paints into a new host terminal. Neither has any prior client cache.
    let mut monitor = connection(&socket, &attach).await?;
    let Some(Reply::Frame { frame }) = read_reply(&mut monitor).await? else {
        bail!("missing reattach snapshot")
    };
    assert_eq!((frame.session, frame.cols, frame.rows), (id, 43, 6));
    assert_eq!(frame.history_from, frame.history_start);
    let history: Vec<_> = frame.history.iter().map(Row::text).collect();
    let grid: Vec<_> = frame.screen.iter().map(Row::text).collect();
    let headless = format!("HEADLESS pid={pid}");
    assert_eq!(
        history,
        [
            "L09",
            "L10",
            "L11",
            "L12",
            &raw,
            "SIZE 43x6",
            "ARMED",
            "H01"
        ]
    );
    assert_eq!(grid, ["H02", "H03", "H04", "H05", "H06", &headless]);
    let c = Client::attach(&case, id, larger).await?;
    let vc = c.showing(&headless).await?;
    assert_eq!(vc.grid, grid);
    assert!(
        vc.history.ends_with(&history),
        "new client history {:?} vs {history:?}",
        vc.history
    );
    println!("fresh CLI reattached: history={history:?} grid={grid:?}");
    success(case.cli().args(["send", &id.to_string(), "z"])).await?;
    let live = format!("LIVE pid={pid}");
    c.showing(&live).await?;
    println!("live after reattach: {live}");
    let mut key = connection(
        &socket,
        &Request::Input {
            session: id,
            pane: Some(frame.pane),
            input: Input::Key { key: Key::Up },
        },
    )
    .await?;
    assert!(matches!(read_reply(&mut key).await?, Some(Reply::Ok)));
    c.showing("KEY application-up").await?;
    success(case.cli().args(["kill", &id.to_string()])).await?;
    finish(&mut monitor, false).await?;
    assert!(c.pane().wait().await?.success());
    success(case.cli().args(["kill", &other.to_string()])).await?;
    // Reusing a now-free session name must not reclaim its dirty worktree.
    let occupied = output(
        case.cli()
            .args(["create", "alpha", "--repo"])
            .arg(&repo)
            .arg("--")
            .arg(std::env::current_exe()?)
            .arg("--list"),
    )
    .await?;
    assert!(!occupied.status.success(), "reused a preserved worktree");

    for (task, pid) in [("alpha", pid), ("bravo", other_pid)] {
        let tree = case.path(&format!("data/worktrees/{task}"));
        assert_eq!(
            fs::read_to_string(tree.join("task.txt"))?,
            format!("{task} pid={pid}\n")
        );
        let status = case.git(&tree, &["status", "--porcelain"]).await?;
        assert_eq!(
            status.lines().collect::<Vec<_>>(),
            ["A  staged.txt", " M task.txt"]
        );
        assert_eq!(
            case.git(&tree, &["show", ":staged.txt"]).await?,
            format!("staged by {task}\n")
        );
        assert_eq!(
            case.git(&tree, &["symbolic-ref", "--short", "HEAD"])
                .await?
                .trim(),
            task
        );
    }
    assert_eq!(fs::read_to_string(repo.join("task.txt"))?, "original\n");
    assert!(
        case.git(&repo, &["status", "--porcelain"])
            .await?
            .is_empty()
    );
    assert_eq!(
        case.git(&repo, &["symbolic-ref", "--short", "HEAD"])
            .await?
            .trim(),
        "trunk"
    );
    let mut list = connection(&socket, &Request::List).await?;
    ensure!(
        matches!(read_reply(&mut list).await?, Some(Reply::Sessions { sessions }) if sessions.is_empty())
    );
    println!(
        "kill ended the stream at EOF; both worktrees kept their own staged.txt index entry and dirty task.txt, original trunk is clean"
    );
    stop(&mut daemon, &socket).await
}
