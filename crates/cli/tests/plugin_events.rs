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

    plugins.send(Action::Enable("mod:monitor".into()))?;
    until(&mut updates, "initial daemon cut", |s| {
        panel_text(s) == Some("cut:")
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
