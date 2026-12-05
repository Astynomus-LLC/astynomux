use super::*;
use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use astynomux_core::protocol::{Frame, Input, Paint, Row};
use astynomux_core::{Axis, Size};
use harness::{Client, finish, output, success};
use serde_json::json;
use tokio::time::interval;

fn command(role: &str) -> Result<Vec<String>> {
    Ok(vec![
        std::env::current_exe()?
            .to_str()
            .context("test path is not UTF-8")?
            .into(),
        "--exact".into(),
        format!("child::{role}"),
        "--ignored".into(),
        "--nocapture".into(),
        "--test-threads=1".into(),
    ])
}

async fn repository(case: &Sandbox) -> Result<PathBuf> {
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
            "user.email=test@invalid",
            "commit",
            "-qm",
            "base",
        ],
    )
    .await?;
    Ok(repo)
}

async fn split(case: &Sandbox, session: u64, axis: Axis, command: Vec<String>) -> Result<u64> {
    Ok(created(
        case,
        Request::Split {
            session,
            pane: None,
            axis,
            adapter: None,
            tsp: false,
            command,
        },
    )
    .await?
    .pane)
}

async fn inspect(case: &Sandbox, session: u64) -> Result<Value> {
    let reply = serde_json::to_value(control(case, Request::Inspect { session }).await?)?;
    ensure!(reply["type"] == "session", "inspect: {reply}");
    Ok(reply["session"].clone())
}

fn attach(session: u64, pane: u64) -> Request {
    Request::Attach {
        session,
        pane: Some(pane),
        graphics: false,
    }
}

// Wait for a particular foreground program's output, not a guessed PTY delay.
async fn showing(case: &Sandbox, session: u64, pane: u64, suffix: &str) -> Result<String> {
    let mut stream = connection(&case.socket(), &attach(session, pane)).await?;
    timeout(DEADLINE, async {
        loop {
            match read_reply(&mut stream).await? {
                Some(Reply::Frame { frame }) => {
                    if let Some(text) = frame
                        .screen
                        .iter()
                        .map(Row::text)
                        .find(|s| s.ends_with(suffix))
                    {
                        return Ok(text);
                    }
                }
                other => bail!("pane {pane} waiting for {suffix:?}: {other:?}"),
            }
        }
    })
    .await
    .with_context(|| format!("pane {pane} did not show {suffix:?}"))?
}

async fn frame(case: &Sandbox, session: u64, pane: u64) -> Result<Frame> {
    // A new connection has no prior history splice. Revision counters need
    // not survive daemon lifetimes, unlike the coordinates of retained rows.
    match control(case, attach(session, pane)).await? {
        Reply::Frame { mut frame } => {
            frame.revision = 0;
            Ok(frame)
        }
        other => bail!("first pane {pane} attach response: {other:?}"),
    }
}

fn launch(case: &Sandbox, pid: u32) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(
        case.path(&format!("launches/{pid}")),
    )?)?)
}

fn launch_count(case: &Sandbox) -> Result<usize> {
    Ok(fs::read_dir(case.path("launches"))?.count())
}

struct Sample {
    session: u64,
    pane: u64,
    pid: u32,
}

async fn setup_session(
    case: &Sandbox,
    repo: &Path,
    name: &str,
    axis: Axis,
) -> Result<(Value, Vec<Sample>)> {
    let start = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let tree = case.path(&format!("data/worktrees/{name}"));
    let first = create(case, name, Some(repo), command("editor")?).await?;
    let id = first.id;
    let durable = state(case)?;
    let saved = by_id(&durable["sessions"], id)?;
    assert_eq!(saved["layout"], json!({"pane": first.pane}));
    assert_eq!(saved["focused"], first.pane);
    let second = split(case, id, axis, command("worker")?).await?;
    let expected = json!({
        "axis": match axis { Axis::Horizontal => "horizontal", Axis::Vertical => "vertical" },
        "children": [{"pane": first.pane}, {"pane": second}]
    });
    let saved = state(case)?;
    let saved = by_id(&saved["sessions"], id)?;
    assert_eq!(saved["layout"], expected);
    assert_eq!(saved["focused"], second);
    if axis == Axis::Horizontal {
        let disposable = split(case, id, Axis::Vertical, Vec::new()).await?;
        let saved = state(case)?;
        let shell = by_id(&by_id(&saved["sessions"], id)?["panes"], disposable)?;
        assert_eq!(shell["default_shell"], true);
        assert!(!shell["command"][0].as_str().unwrap().is_empty());
        ok(
            case,
            Request::ClosePane {
                session: id,
                pane: Some(disposable),
            },
        )
        .await?;
        let saved = state(case)?;
        let saved = by_id(&saved["sessions"], id)?;
        assert_eq!(saved["focused"], second);
        assert_eq!(saved["layout"], expected);
        assert!(by_id(&saved["panes"], disposable).is_err());
        ok(
            case,
            Request::Resize {
                session: id,
                pane: Some(second),
                cols: 32,
                rows: 4,
            },
        )
        .await?;
        let saved = state(case)?;
        assert_eq!(
            by_id(&saved["sessions"], id)?["size"],
            json!({"cols":64,"rows":4})
        );
    }
    let saved = state(case)?;
    let saved = by_id(&saved["sessions"], id)?;
    let info = inspect(case, id).await?;
    assert_eq!(info["name"], name);
    assert_eq!(info["id"], id);
    assert_eq!(info["layout"], expected);
    assert_eq!(info["pane"], second);
    assert_eq!(
        json!({"cols": info["cols"], "rows": info["rows"]}),
        saved["size"]
    );
    assert_eq!(saved["worktree"]["path"], info["worktree"]);
    assert_eq!(saved["worktree"]["branch"], name);
    let fork = case.git(repo, &["rev-parse", "HEAD"]).await?;
    assert_eq!(saved["worktree"]["base"], fork.trim());
    assert_eq!(info["branch"], name);
    assert_eq!(
        Path::new(info["worktree"].as_str().unwrap()).canonicalize()?,
        tree.canonicalize()?
    );
    assert_eq!(saved["created_at_ms"], info["created_at_ms"]);
    let end = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    assert!((start..=end).contains(&info["created_at_ms"].as_u64().unwrap()));
    let mut samples = Vec::new();
    for (pane, role) in [(first.pane, "editor"), (second, "worker")] {
        let row = showing(case, id, pane, " BOOT").await?;
        let pid = row.strip_suffix(" BOOT").unwrap().parse()?;
        let record = launch(case, pid)?;
        let meta = by_id(&info["panes"], pane)?;
        assert_eq!(meta["running"], true);
        assert_eq!(meta["command"], json!(command(role)?));
        assert_eq!(meta["command"], record["argv"]);
        assert_eq!(meta["default_shell"], false);
        assert!((start..=end).contains(&meta["created_at_ms"].as_u64().unwrap()));
        let cwd = Path::new(meta["cwd"].as_str().unwrap()).canonicalize()?;
        assert_eq!(cwd, tree.canonicalize()?);
        assert_eq!(record["cwd"], json!(cwd));
        assert_eq!(record["branch"], name);
        for key in ["command", "cwd", "default_shell", "created_at_ms"] {
            assert_eq!(by_id(&saved["panes"], pane)?[key], meta[key]);
        }
        samples.push(Sample {
            session: id,
            pane,
            pid,
        });
    }
    fs::write(tree.join("task.txt"), format!("in progress: {name}\n"))?;
    fs::write(tree.join("staged.txt"), format!("index: {name}\n"))?;
    case.git(&tree, &["add", "staged.txt"]).await?;
    println!(
        "live {name} session {id}: layout={expected} focus={second} pids={},{}",
        samples[0].pid, samples[1].pid
    );
    Ok((info, samples))
}

fn saved_output(case: &Sandbox, panes: &[Sample], phase: &str) -> Result<bool> {
    let snapshot = state(case)?;
    for p in panes {
        let session = by_id(&snapshot["sessions"], p.session)?;
        let pane = by_id(&session["panes"], p.pane)?;
        let screen = pane["terminal"]["primary"]["screen"]
            .as_array()
            .context("missing saved primary screen")?;
        let marker = format!("{phase} {}", p.pid);
        if !screen
            .iter()
            .any(|row| row["chars"].as_str() == Some(marker.as_str()))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn await_periodic(case: &Sandbox, panes: &[Sample]) -> Result<()> {
    timeout(DEADLINE, async {
        let mut ticks = interval(Duration::from_millis(30));
        while !saved_output(case, panes, "periodic")? {
            ticks.tick().await;
        }
        Ok(())
    })
    .await
    .context("new PTY output never reached periodic state.json")?
}

async fn observed_exit(case: &Sandbox, pid: u32) -> Result<()> {
    let fd = File::open(case.path(&format!("alive-{pid}")))?;
    timeout(DEADLINE, async {
        let mut ticks = interval(Duration::from_millis(20));
        loop {
            match fd.try_lock() {
                Ok(()) => return Ok(()),
                Err(fs::TryLockError::WouldBlock) => ticks.tick().await,
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            };
        }
    })
    .await
    .with_context(|| format!("old PTY child {pid} retained its lifetime lock"))?
}

async fn dirty(case: &Sandbox, name: &str) -> Result<()> {
    let tree = case.path(&format!("data/worktrees/{name}"));
    assert_eq!(
        case.git(&tree, &["symbolic-ref", "--short", "HEAD"])
            .await?
            .trim(),
        name
    );
    assert_eq!(
        fs::read_to_string(tree.join("task.txt"))?,
        format!("in progress: {name}\n")
    );
    assert_eq!(
        case.git(&tree, &["show", ":staged.txt"]).await?,
        format!("index: {name}\n")
    );
    assert_eq!(
        case.git(&tree, &["status", "--porcelain"])
            .await?
            .lines()
            .collect::<Vec<_>>(),
        ["A  staged.txt", " M task.txt"]
    );
    Ok(())
}

#[tokio::test]
async fn restart_after_sigkill() -> Result<()> {
    timeout(Duration::from_secs(60), restart(sandbox()?, Exit::Kill))
        .await
        .context("crash restart demo deadline")?
}

#[cfg(unix)]
#[tokio::test]
async fn restart_after_clean_signal() -> Result<()> {
    timeout(Duration::from_secs(60), restart(sandbox()?, Exit::Term))
        .await
        .context("clean restart demo deadline")?
}

async fn restart(case: Sandbox, exit: Exit) -> Result<()> {
    let repo = repository(&case).await?;
    fs::create_dir(case.path("launches"))?;
    let periodic = File::create(case.path("periodic"))?;
    let shutdown = File::create(case.path("shutdown"))?;
    periodic.lock()?;
    shutdown.lock()?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let (alpha, mut panes) = setup_session(&case, &repo, "alpha", Axis::Horizontal).await?;
    let (bravo, other) = setup_session(&case, &repo, "bravo", Axis::Vertical).await?;
    panes.extend(other);
    let disposable = create(&case, "scratch", None, vec![]).await?;
    ok(
        &case,
        Request::Kill {
            session: disposable.id,
        },
    )
    .await?;
    let snap = state(&case)?;
    assert_eq!(snap["sessions"].as_array().unwrap().len(), 2);
    assert!(by_id(&snap["sessions"], disposable.id).is_err());
    let high_water = snap["next_id"].as_u64().unwrap();
    assert!(high_water > disposable.id.max(disposable.pane));

    // No more mutations (including resizes from CLI attach) until restart.
    assert!(!saved_output(&case, &panes, "periodic")?);
    periodic.unlock()?;
    await_periodic(&case, &panes).await?;
    let phase = match exit {
        Exit::Kill => "periodic",
        #[cfg(unix)]
        Exit::Term => {
            // A second burst just before SIGTERM exercises the final save;
            // wait only for daemon consumption, NOT another periodic commit.
            shutdown.unlock()?;
            "shutdown"
        }
    };
    let mut frames = Vec::new();
    for p in &panes {
        let marker = format!("{phase} {}", p.pid);
        showing(&case, p.session, p.pane, &marker).await?;
        let f = frame(&case, p.session, p.pane).await?;
        assert_eq!((f.session, f.pane), (p.session, p.pane));
        assert_eq!(
            f.history.iter().map(Row::text).collect::<Vec<_>>(),
            ["L08", "L09", "L10", "L11", "L12"]
        );
        assert_eq!(f.history_from, f.history_start);
        assert_eq!(
            f.screen.iter().map(Row::text).collect::<Vec<_>>(),
            ["L13", "L14", "界e\u{301}", marker.as_str()]
        );
        assert_eq!(f.cursor, (marker.len() as u16, 3));
        assert!(!f.cursor_visible && f.application_cursor && f.bracketed_paste);
        let styled = &f.screen[2];
        assert!(
            styled
                .styles
                .iter()
                .any(|r| r.style.fg == Some(Paint::Rgb([17, 93, 201])) && r.style.flags & 2 != 0)
        );
        assert!(
            styled
                .marks
                .iter()
                .any(|m| m.col == 2 && m.text == "\u{301}")
        );
        frames.push(f);
    }
    assert_eq!(launch_count(&case)?, 4);
    println!(
        "{exit:?}: periodic state.json contains all four post-mutation PTY markers; final {phase} output on disk before signal: {}",
        saved_output(&case, &panes, phase)?
    );
    stop(&case, &mut daemon, exit).await?;
    assert!(saved_output(&case, &panes, phase)?);
    for p in &panes {
        observed_exit(&case, p.pid).await?;
    }
    periodic.lock()?; // hold the explicitly respawned child at its clean boot screen
    let mut daemon = case.start(Some(&case.config())).await?;
    let Reply::Sessions { sessions } = control(&case, Request::List).await? else {
        bail!("expected list");
    };
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|s| s.running == Some(false)));
    for mut old in [alpha, bravo] {
        if let Some(running) = old.get_mut("running") {
            *running = json!(false);
        }
        for p in old["panes"].as_array_mut().unwrap() {
            p["running"] = json!(false);
        }
        let id = old["id"].as_u64().unwrap();
        let now = inspect(&case, id).await?;
        assert_eq!(
            now, old,
            "metadata/layout/creation times changed on restart"
        );
        dirty(&case, now["name"].as_str().unwrap()).await?;
    }
    for (p, f) in panes.iter().zip(&frames) {
        assert_eq!(
            &frame(&case, p.session, p.pane).await?,
            f,
            "restored pane {}",
            p.pane
        );
        let blocked = control(
            &case,
            Request::Input {
                session: p.session,
                pane: Some(p.pane),
                input: Input::Text {
                    text: "no\n".into(),
                },
            },
        )
        .await?;
        ensure!(
            matches!(blocked, Reply::Error { .. }),
            "stopped pane {} accepted input",
            p.pane
        );
    }

    // Explicitly attach a NON-focused leaf. Accidentally following focus
    // would show the other process's marker and replace the wrong pane.
    let p = &panes[0];
    let f = &frames[0];
    let size = Size::new(f.cols, f.rows)?;
    let marker = format!("{phase} {}", p.pid);
    let a = Client::attach_pane(&case, p.session, Some(p.pane), size).await?;
    let b = Client::attach_pane(&case, p.session, Some(p.pane), size).await?;
    let view = a.showing(&marker).await?;
    assert_eq!(view, b.showing(&marker).await?);
    let history: Vec<_> = f.history.iter().map(Row::text).collect();
    assert!(view.history.ends_with(&history));
    assert_eq!(
        view.grid,
        f.screen.iter().map(Row::text).collect::<Vec<_>>()
    );
    assert_eq!(
        launch_count(&case)?,
        4,
        "restore/attach ran a saved command"
    );
    println!(
        "{exit:?}: all four panes stopped and reproduced exact frames/layout; two real CLI views of {}:{} show history={history:?} grid={:?}",
        p.session, p.pane, view.grid
    );

    let mut old_stream = connection(&case.socket(), &attach(p.session, p.pane)).await?;
    ensure!(matches!(
        read_reply(&mut old_stream).await?,
        Some(Reply::Frame { .. })
    ));
    let sid = p.session.to_string();
    let pid = p.pane.to_string();
    let tree = case.path("data/worktrees/alpha");
    case.git(&tree, &["switch", "-c", "user-edits"]).await?;
    let rejected = control(
        &case,
        Request::Respawn {
            session: p.session,
            pane: Some(p.pane),
        },
    )
    .await?;
    ensure!(
        matches!(rejected, Reply::Error { .. }),
        "respawn used the wrong branch: {rejected:?}"
    );
    assert_eq!(
        case.git(&tree, &["symbolic-ref", "--short", "HEAD"])
            .await?
            .trim(),
        "user-edits"
    );
    assert_eq!(
        launch_count(&case)?,
        4,
        "branch mismatch executed the saved command"
    );
    assert_eq!(
        &frame(&case, p.session, p.pane).await?,
        f,
        "failed respawn changed the saved grid"
    );
    assert_eq!(
        by_id(&inspect(&case, p.session).await?["panes"], p.pane)?["running"],
        false
    );
    println!(
        "{exit:?}: branch mismatch refused without executing, changing the grid, or checking out alpha"
    );
    case.git(&tree, &["switch", "alpha"]).await?;
    dirty(&case, "alpha").await?;
    success(case.cli().args(["respawn", &sid, &pid])).await?;
    finish(&mut old_stream, false).await?;
    assert!(a.pane().wait().await?.success() && b.pane().wait().await?.success());
    let row = showing(&case, p.session, p.pane, " BOOT").await?;
    let fresh_pid: u32 = row.strip_suffix(" BOOT").unwrap().parse()?;
    assert_ne!(fresh_pid, p.pid);
    assert_eq!(launch(&case, fresh_pid)?, launch(&case, p.pid)?);
    let fresh = frame(&case, p.session, p.pane).await?;
    assert_eq!(fresh.pane, p.pane);
    assert!(fresh.cursor_visible && !fresh.application_cursor && !fresh.bracketed_paste);
    assert!(
        !fresh
            .history
            .iter()
            .chain(&fresh.screen)
            .any(|r| r.text() == marker || r.text() == "L12")
    );
    let now = inspect(&case, p.session).await?;
    let cli_info: Value =
        serde_json::from_str(&success(case.cli().args(["inspect", &sid])).await?)?;
    assert_eq!(cli_info.get("session").unwrap_or(&cli_info), &now);
    assert_eq!(by_id(&now["panes"], p.pane)?["running"], true);
    assert_eq!(by_id(&now["panes"], panes[1].pane)?["running"], false);
    let Reply::Sessions { sessions } = control(&case, Request::List).await? else {
        bail!("expected sessions");
    };
    assert!(
        sessions
            .iter()
            .any(|s| s.id == p.session && s.running == Some(true))
    );
    let refused = output(case.cli().args(["respawn", &sid, &pid])).await?;
    assert!(!refused.status.success(), "respawned a running pane");
    assert_eq!(launch_count(&case)?, 5, "unexpected extra execution");
    dirty(&case, "alpha").await?;
    assert_eq!(fs::read_to_string(repo.join("task.txt"))?, "original\n");
    println!(
        "{exit:?}: respawn pane {}: pid {} -> {fresh_pid}, same argv/cwd/alpha branch; staged and dirty files intact; running respawn refused",
        p.pane, p.pid
    );
    let newer = create(&case, "fresh", None, vec![]).await?;
    assert!(
        newer.id >= high_water && newer.pane >= high_water,
        "reused a retired ID"
    );
    for id in [newer.id, panes[0].session, panes[2].session] {
        ok(&case, Request::Kill { session: id }).await?;
    }
    stop(&case, &mut daemon, exit).await
}
