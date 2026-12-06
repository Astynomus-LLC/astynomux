//! The same host/worker as the desktop, with the shipped daemon, CLI and a real PTY.
#[allow(dead_code)]
#[path = "daemon_e2e/harness.rs"]
mod harness;

use anyhow::{Context, Result};
use astynomux_client::ensure_daemon;
use astynomux_plugins::{Action, DesktopPlugins, Snapshot, View, window_config::Side};
use harness::{DEADLINE, Sandbox, success};
use std::{fs, io::Write, path::Path, sync::Arc};
use tokio::{sync::watch, time::timeout};

async fn status(rx: &mut watch::Receiver<Arc<Snapshot>>, expected: &str) -> Result<()> {
    timeout(
        DEADLINE,
        rx.wait_for(|s| {
            s.plugins
                .get("monitor")
                .and_then(|p| p.ui.status.get("states"))
                .is_some_and(|v| v.text == expected)
        }),
    )
    .await??;
    Ok(())
}

#[tokio::test]
async fn normal_script_install_preserves_adjacent_daemon_transitions_and_clear() -> Result<()> {
    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let client = ensure_daemon(Some(&case.config()), DEADLINE).await?;
    let (plugins, mut snapshot) =
        DesktopPlugins::start(case.path("desktop"), tokio::runtime::Handle::current());
    plugins.connect(client);
    let script = case.path("monitor.js");
    fs::write(
        &script,
        r#"
        let seen=[]; api.status.register('states','States','connecting');
        api.events.subscribe(f=>{
          if(f.type==='subscribed') seen=['cut:'+f.states.map(e=>e.state).join(',')];
          else seen.push(f.type==='agent_event' ? f.event.state : f.type);
          api.status.set('states',seen.join('/'));
        });
    "#,
    )?;
    plugins.send(Action::Install(script))?;
    plugins.send(Action::Enable("monitor".into()))?;
    status(&mut snapshot, "cut:").await?;
    let id = success(case.cli().args([
        "create",
        "proof",
        "--adapter",
        "pi",
        "--",
        env!("CARGO_BIN_EXE_astynomux-cli"),
        "ingest",
    ]))
    .await?;
    let id = id.trim();
    for record in [
        "{\"type\":\"agent_start\"}\r",
        "{\"type\":\"tool_execution_start\",\"toolName\":\"ask\"}\r",
        "{\"type\":\"tool_execution_end\",\"toolName\":\"ask\"}\r",
        "{\"type\":\"agent_end\",\"messages\":[{\"role\":\"assistant\",\"stopReason\":\"stop\"}]}\r",
    ] {
        success(case.cli().args(["send", id, record])).await?;
    }
    status(&mut snapshot, "cut:/working/waiting_for_input/working/done").await?;
    plugins.send(Action::Reload("monitor".into()))?;
    status(&mut snapshot, "cut:done").await?;
    success(case.cli().args(["kill", id])).await?;
    status(&mut snapshot, "cut:done/agent_cleared").await?;
    plugins.send(Action::Disable("monitor".into()))?;
    timeout(
        DEADLINE,
        snapshot.wait_for(|s| {
            s.plugins
                .get("monitor")
                .is_some_and(|p| !p.enabled && !p.loaded && p.ui.status.is_empty())
        }),
    )
    .await??;
    drop(plugins);
    // Wait for the worker to release its lease and event subscription.
    timeout(DEADLINE, snapshot.changed()).await?.unwrap_err();
    daemon.kill().await?;
    Ok(())
}

async fn until(
    rx: &mut watch::Receiver<Arc<Snapshot>>,
    what: &str,
    matches: impl Fn(&Snapshot) -> bool,
) -> Result<()> {
    timeout(DEADLINE, rx.wait_for(|s| matches(s)))
        .await
        .with_context(|| format!("waiting for {what}"))??;
    Ok(())
}

fn editor_rename(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(bytes)?;
    tmp.persist(path)?;
    Ok(())
}

fn panel_text(s: &Snapshot) -> Option<&str> {
    match &s.plugins.get("mod:monitor")?.ui.panels.get("state")?.view {
        View::Text { text } => Some(text),
        _ => None,
    }
}

#[tokio::test]
async fn saved_layout_and_mod_follow_the_daemon_across_rejected_and_corrected_edits() -> Result<()>
{
    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let root = case.path("desktop");
    fs::create_dir_all(root.join("mods"))?;
    let script = root.join("mods/monitor.js");
    let source = r#"
        let seen = [];
        const label = s => ({type:'text', text:s});
        api.panels.register('state','Live state',label('connecting'));
        api.events.subscribe(f => {
            if (f.type === 'subscribed') seen = ['cut:' + f.states.map(e => e.state).join(',')];
            else seen.push(f.type === 'agent_event' ? f.event.state : f.type);
            api.panels.set('state', label(seen.join('/')));
        });
    "#;
    fs::write(&script, source)?;
    let (plugins, mut updates) =
        DesktopPlugins::start(root.clone(), tokio::runtime::Handle::current());
    plugins.connect(ensure_daemon(Some(&case.config()), DEADLINE).await?);
    until(&mut updates, "disabled mod", |s| {
        s.plugins
            .get("mod:monitor")
            .is_some_and(|p| !p.enabled && !p.loaded)
    })
    .await?;
    plugins.send(Action::CloneLayout {
        source: "default".into(),
        name: "desk".into(),
    })?;
    until(&mut updates, "editable layout", |s| {
        s.window.names.iter().any(|n| n == "desk")
    })
    .await?;
    plugins.send(Action::Enable("mod:monitor".into()))?;
    until(&mut updates, "initial daemon cut", |s| {
        panel_text(s) == Some("cut:")
    })
    .await?;
    let desk = root.join("layouts/desk.json");
    let mut layout: serde_json::Value = serde_json::from_slice(&fs::read(&desk)?)?;
    layout["sidebar"] = "right".into();
    layout["panels"] = serde_json::json!(["mod:monitor.state"]);
    editor_rename(&desk, &serde_json::to_vec(&layout)?)?;
    fs::write(root.join("window.json"), r#"{"layout":"desk"}"#)?;
    until(&mut updates, "selected rearrangement", |s| {
        s.window.active == "desk" && s.window.layout.sidebar == Side::Right
    })
    .await?;

    let generation = updates.borrow().plugins["mod:monitor"].generation;
    let id = success(case.cli().args([
        "create",
        "live",
        "--adapter",
        "pi",
        "--",
        env!("CARGO_BIN_EXE_astynomux-cli"),
        "ingest",
    ]))
    .await?;
    let id = id.trim();
    success(
        case.cli()
            .args(["send", id, "{\"type\":\"agent_start\"}\r"]),
    )
    .await?;
    until(&mut updates, "live daemon event", |s| {
        panel_text(s) == Some("cut:/working")
    })
    .await?;

    // Both bad files are actually saved. The existing VM must still handle
    // ordered events; leaving its last paint on screen isn't a rollback.
    fs::write(&desk, "{")?;
    editor_rename(
        &script,
        b"api.storage.set('leak','bad'); throw Error('rejected-edit')",
    )?;
    until(&mut updates, "both refusals", |s| {
        s.problems.iter().any(|p| p.contains("desk"))
            && (s.problems.iter().any(|p| p.contains("rejected-edit"))
                || s.plugins["mod:monitor"]
                    .error
                    .as_deref()
                    .is_some_and(|p| p.contains("rejected-edit")))
    })
    .await?;
    assert_eq!(updates.borrow().window.layout.sidebar, Side::Right);
    assert_eq!(
        updates.borrow().plugins["mod:monitor"].generation,
        generation
    );
    for frame in [
        "{\"type\":\"tool_execution_start\",\"toolName\":\"ask\"}\r",
        "{\"type\":\"auto_retry_start\"}\r",
        "{\"type\":\"auto_retry_end\",\"success\":false}\r",
        "{\"type\":\"agent_end\",\"messages\":[{\"role\":\"assistant\",\"stopReason\":\"stop\"}]}\r",
    ] {
        success(case.cli().args(["send", id, frame])).await?;
    }
    until(
        &mut updates,
        "retained VM receiving normalized transitions",
        |s| panel_text(s) == Some("cut:/working/waiting_for_input/blocked/error/done"),
    )
    .await?;

    // A fresh listener is seeded with the current daemon cut, not replayed
    // history. A rejected initializer must not have committed private storage.
    let revised = source.replace(
        "'cut:'",
        "'v2/' + (api.storage.get('leak') ?? 'clean') + ':'",
    );
    fs::write(&script, revised)?;
    layout["sidebar"] = "left".into();
    editor_rename(&desk, &serde_json::to_vec(&layout)?)?;
    until(&mut updates, "corrected live files", |s| {
        s.window.layout.sidebar == Side::Left
            && s.window.active == "desk"
            && panel_text(s) == Some("v2/clean:done")
            && s.problems.is_empty()
    })
    .await?;
    let accepted = updates.borrow().plugins["mod:monitor"].generation;
    assert_ne!(accepted, generation);
    fs::write(root.join("window.json"), r#"{"layout":"default"}"#)?;
    until(&mut updates, "same mod in the shipped layout", |s| {
        s.window.active == "default" && panel_text(s) == Some("v2/clean:done")
    })
    .await?;
    assert_eq!(updates.borrow().plugins["mod:monitor"].generation, accepted);
    success(case.cli().args(["kill", id])).await?;
    until(&mut updates, "clear after reload", |s| {
        panel_text(s) == Some("v2/clean:done/agent_cleared")
    })
    .await?;
    daemon.kill().await?;
    Ok(())
}

fn board(s: &Snapshot) -> Option<&View> {
    Some(&s.plugins.get("agent-status")?.ui.panes.get("board")?.view)
}

#[tokio::test]
async fn shipped_renderer_follows_live_agent_and_recovers_in_place_after_bad_save() -> Result<()> {
    use astynomux_client::AgentState::*;

    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let root = case.path("desktop");
    let (plugins, mut updates) =
        DesktopPlugins::start(root.clone(), tokio::runtime::Handle::current());
    plugins.connect(ensure_daemon(Some(&case.config()), DEADLINE).await?);
    let source = root.join("examples/agent-status.js");
    until(&mut updates, "shipped install source", |_| source.is_file()).await?;
    plugins.send(Action::Install(source.clone()))?;
    until(&mut updates, "disabled installation", |s| {
        s.plugins.get("agent-status").is_some_and(|p| {
            !p.loaded && !p.enabled && p.permissions.is_empty() && p.grants.is_empty()
        })
    })
    .await?;
    plugins.send(Action::Enable("agent-status".into()))?;
    let empty = |s: &Snapshot| {
        matches!(board(s), Some(View::Text {text})
        if text == "No running agents")
    };
    until(&mut updates, "empty subscribed board", empty).await?;
    let id = success(case.cli().args([
        "create",
        "field-guide",
        "--adapter",
        "pi",
        "--",
        env!("CARGO_BIN_EXE_astynomux-cli"),
        "ingest",
    ]))
    .await?;
    let id = id.trim();
    until(
        &mut updates,
        "configured agent before its first observation",
        |s| {
            matches!(board(s), Some(View::List {children})
            if matches!(children.as_slice(), [View::Row {children}]
                if matches!(children.as_slice(), [View::Text {text: name}, View::Text {text}, _]
                    if name.starts_with("field-guide · ") && text == "State not reported")))
        },
    )
    .await?;
    let row = |s: &Snapshot, expected| {
        matches!(board(s), Some(View::List {children})
            if matches!(children.as_slice(), [View::Row {children}]
                if matches!(children.as_slice(),
                    [View::Text {text: name}, View::StatusChip {state}, View::Text {text: model}]
                        if name.starts_with("field-guide · ") && *state == expected
                            && model == "Model not reported")))
    };
    for (input, expected) in [
        (r#"{"type":"agent_start"}"#, Working),
        (
            r#"{"type":"tool_execution_start","toolName":"ask"}"#,
            WaitingForInput,
        ),
        (r#"{"type":"auto_retry_start"}"#, Blocked),
        (r#"{"type":"auto_retry_end","success":false}"#, Error),
        (
            r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop"}]}"#,
            Done,
        ),
    ] {
        success(case.cli().args(["send", id, &format!("{input}\r")])).await?;
        until(&mut updates, &format!("{expected:?} board chip"), |s| {
            row(s, expected)
        })
        .await?;
    }

    let installed = root.join("plugins/agent-status.js");
    let broken = r#"api.panes.registerRenderer("board","Agent status",1,()=>{
        throw Error("board demonstration");
    });"#;
    editor_rename(&installed, broken.as_bytes())?;
    until(&mut updates, "hot-reloaded pane-local error", |s| {
        s.plugins.get("agent-status").is_some_and(|p| p.loaded && p.error.is_none())
            && matches!(board(s), Some(View::RenderError {message}) if message.contains("board demonstration"))
    }).await?;
    editor_rename(&installed, &fs::read(source)?)?;
    plugins.send(Action::Check(installed.clone()))?;
    until(&mut updates, "checked corrected renderer", |s| {
        s.feedback.as_deref().is_some_and(|m| m.ends_with(": OK"))
    })
    .await?;
    plugins.send(Action::Reload("agent-status".into()))?;
    until(
        &mut updates,
        "repaired board seeded from current daemon cut",
        |s| row(s, Done),
    )
    .await?;
    success(case.cli().args(["kill", id])).await?;
    until(&mut updates, "cleared board", empty).await?;
    daemon.kill().await?;
    Ok(())
}

#[tokio::test]
async fn session_pulse_counts_sessions_but_jumps_between_waiting_panes() -> Result<()> {
    const OWNER: &str = "session-pulse";
    const CLI: &str = env!("CARGO_BIN_EXE_astynomux-cli");
    const ASK: &str = "{\"type\":\"tool_execution_start\",\"toolName\":\"ask\"}\r";
    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let root = case.path("desktop");
    let (mut plugins, mut rx) =
        DesktopPlugins::start(root.clone(), tokio::runtime::Handle::current());
    plugins.connect(ensure_daemon(Some(&case.config()), DEADLINE).await?);
    let source = root.join("examples/session-pulse.js");
    until(&mut rx, "sample available for installation", |_| {
        source.is_file()
    })
    .await?;
    plugins.send(Action::Install(source.clone()))?;
    until(&mut rx, "permissionless disabled installation", |s| {
        s.plugins
            .get(OWNER)
            .is_some_and(|p| !p.enabled && !p.loaded && p.permissions.is_empty())
    })
    .await?;
    plugins.send(Action::Enable(OWNER.into()))?;
    let count = |s: &Snapshot, expected: &str| {
        s.plugins
            .get(OWNER)
            .and_then(|p| p.ui.status.get("waiting"))
            .is_some_and(|status| status.text == expected)
    };
    until(&mut rx, "subscribed with no waiting agents", |s| {
        count(s, "0")
    })
    .await?;
    let generation = rx.borrow().plugins[OWNER].generation;
    let id = success(
        case.cli()
            .args(["create", "pulse", "--adapter", "pi", "--", CLI, "ingest"]),
    )
    .await?;
    let id = id.trim();
    let session = id.parse()?;
    let details: serde_json::Value =
        serde_json::from_str(&success(case.cli().args(["inspect", id])).await?)?;
    let first = details["pane"].as_u64().context("initial pane")?;
    plugins.select(Some((session, Some(first))));
    let shows = |s: &Snapshot, pane: u64, state| {
        matches!(&s.plugins[OWNER].ui.panels["activity"].view, View::Column {children}
            if children.iter().any(|e| matches!(e, View::Text {text} if *text == format!("Session {id} · Pane {pane}")))
            && children.iter().any(|e| matches!(e, View::StatusChip {state: actual} if *actual == state))
            && children.iter().any(|e| matches!(e, View::Text {text} if text.starts_with("Last activity · ") && text.ends_with(" UTC"))))
    };
    use astynomux_client::AgentState::{WaitingForInput, Working};
    success(case.cli().args(["send", id, ASK])).await?;
    until(&mut rx, "live first pane and count", |s| {
        count(s, "1") && shows(s, first, WaitingForInput)
    })
    .await?;
    let second: u64 = success(case.cli().args([
        "split",
        id,
        "horizontal",
        "--adapter",
        "pi",
        "--",
        CLI,
        "ingest",
    ]))
    .await?
    .trim()
    .parse()?;
    success(case.cli().args(["send", id, ASK])).await?;
    until(&mut rx, "two waiting panes counted once", |s| {
        count(s, "1") && shows(s, second, WaitingForInput)
    })
    .await?;

    let mut revised = fs::read(source)?;
    revised.extend_from_slice(b"\n// Saved installed copy.\n");
    editor_rename(&root.join("plugins/session-pulse.js"), &revised)?;
    until(
        &mut rx,
        "new generation seeded with selection and daemon cut",
        |s| {
            count(s, "1")
                && s.plugins[OWNER].generation != generation
                && shows(s, second, WaitingForInput)
        },
    )
    .await?;
    let generation = rx.borrow().plugins[OWNER].generation;
    plugins.send(Action::Invoke {
        id: OWNER.into(),
        generation,
        command: "next-waiting".into(),
        args: serde_json::Value::Null,
    })?;
    until(&mut rx, "jump completed", |s| {
        s.feedback
            .as_deref()
            .is_some_and(|f| f.starts_with("session-pulse.next-waiting:"))
    })
    .await?;
    let focus = plugins.next_navigation().context("command navigation")?;
    assert_eq!((focus.session, focus.pane), (session, Some(second)));
    success(
        case.cli()
            .args(["send", id, "{\"type\":\"agent_start\"}\r"]),
    )
    .await?;
    until(
        &mut rx,
        "latest activity changed; another pane still waits",
        |s| count(s, "1") && shows(s, second, Working),
    )
    .await?;
    success(case.cli().args(["close-pane", id, &first.to_string()])).await?;
    until(&mut rx, "waiting pane cleared", |s| count(s, "0")).await?;
    daemon.kill().await?;
    until(&mut rx, "disconnected is not zero", |s| count(s, "—")).await?;
    Ok(())
}
