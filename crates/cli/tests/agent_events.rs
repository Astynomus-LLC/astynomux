//! Wire integration with real PTYs, CLI ingress processes and a CLI subscriber.
//! Native samples here are regression inputs, not evidence of live model runs.
#[allow(dead_code)]
#[path = "daemon_e2e/harness.rs"]
mod harness;

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use astynomux_client::{AgentEvent, DaemonClient, SessionView};
use astynomux_core::agent::{ADAPTER_ENV, RUN_ENV, SOCKET_ENV};
use harness::{DEADLINE, Sandbox, output, published, success};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::watch;
use tokio::time::timeout;

const CLI: &str = env!("CARGO_BIN_EXE_astynomux-cli");

#[test]
#[ignore = "slave-side executable for agent_events"]
fn observation_child() -> Result<()> {
    #[cfg(windows)]
    astynomux_cli::enable_vt_output()?;
    let root = PathBuf::from(std::env::var_os("ASTYNOMUX_TEST_ROOT").context("missing test root")?);
    let source = std::env::var(ADAPTER_ENV).ok();
    let name = source.as_deref().unwrap_or("screen");
    let route = json!([
        source,
        std::env::var(RUN_ENV).ok(),
        std::env::var_os(SOCKET_ENV).map(PathBuf::from)
    ]);
    let tmp = root.join(format!("{name}.tmp"));
    fs::write(&tmp, serde_json::to_vec(&route)?)?;
    fs::rename(tmp, root.join(format!("{name}.ready")))?;
    let paint = |line: &str| -> io::Result<()> {
        let mut out = io::stdout().lock();
        write!(out, "\x1b[2J\x1b[H{line}")?;
        out.flush()
    };
    paint(if source.is_some() {
        "Error: authentication failed"
    } else {
        "Working..."
    })?;
    for input in io::stdin().lock().lines() {
        match input?.trim() {
            "ask" => paint("Continue? [y/N]")?,
            "resume" => paint("Thinking…")?,
            "finish" => paint("Task complete")?,
            "exit" => break,
            _ => anyhow::bail!("unexpected fixture input"),
        }
    }
    std::process::exit(0)
}

fn sandbox() -> Result<Sandbox> {
    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\n",
    )?;
    Ok(case)
}

struct Watch {
    _child: Child,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Watch {
    async fn start(case: &Sandbox) -> Result<(Self, Value)> {
        let mut child = case.cli().arg("watch").stdout(Stdio::piped()).spawn()?;
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut this = Self {
            _child: child,
            lines,
        };
        let initial = this.next().await?;
        assert_eq!(initial["type"], "subscribed");
        Ok((this, initial["states"].clone()))
    }

    async fn next(&mut self) -> Result<Value> {
        let line = timeout(DEADLINE, self.lines.next_line())
            .await
            .context("no CLI event")??
            .context("CLI watcher exited")?;
        Ok(serde_json::from_str(&line)?)
    }

    async fn transition(
        &mut self,
        pane: &Observed,
        previous: Option<&str>,
        state: &str,
    ) -> Result<Value> {
        let msg = self.next().await?;
        assert_eq!(msg["type"], "agent_event", "{msg}");
        let event = &msg["event"];
        let expected = json!({"session": pane.session, "pane": pane.id, "previous": previous, "state": state, "source": pane.source, "confidence": if pane.source == "screen" { "low" } else { "high" }});
        let mut normalized = event.clone();
        let fields = normalized
            .as_object_mut()
            .context("missing normalized event")?;
        assert!(
            fields
                .remove("timestamp_ms")
                .and_then(|v| v.as_u64())
                .is_some_and(|n| n > 0)
        );
        if let Some(detail) = fields.remove("detail") {
            assert!(
                detail
                    .as_str()
                    .is_some_and(|s| s.len() <= 256 && !s.contains("PRIVATE"))
            );
        }
        // Same required keys; no transcript, prompts or native event fields.
        assert_eq!(normalized, expected);
        Ok(event.clone())
    }
}

struct Observed {
    session: u64,
    id: u64,
    source: String,
    route: Value,
}

impl Observed {
    async fn launch(case: &Sandbox, source: &str, split: Option<u64>) -> Result<Self> {
        let mut cmd = case.cli();
        if let Some(session) = split {
            cmd.args(["split", &session.to_string(), "horizontal"]);
        } else {
            cmd.args(["create", source]);
        }
        if source != "screen" {
            cmd.args(["--adapter", source]);
        }
        cmd.arg("--").arg(std::env::current_exe()?).args([
            "--exact",
            "observation_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]);
        let created: u64 = success(&mut cmd).await?.trim().parse()?;
        let session = split.unwrap_or(created);
        let details = inspect(case, session).await?;
        let id = details["pane"].as_u64().unwrap();
        if split.is_some() {
            assert_eq!(id, created);
        }
        let route: Value =
            serde_json::from_str(&published(&case.path(&format!("{source}.ready"))).await?)?;
        if source == "screen" {
            assert_eq!(route, json!([null, null, null]));
        } else {
            assert_eq!(route[0], source);
            assert_eq!(route[2], json!(case.socket()));
        }
        Ok(Self {
            session,
            id,
            source: source.into(),
            route,
        })
    }

    fn producer(&self, case: &Sandbox) -> Command {
        let mut cmd = case.command(CLI);
        for (n, key) in [ADAPTER_ENV, RUN_ENV, SOCKET_ENV].iter().enumerate() {
            cmd.env(key, self.route[n].as_str().unwrap());
        }
        cmd
    }

    async fn submit(
        &self,
        case: &Sandbox,
        command: &str,
        bytes: &[u8],
    ) -> Result<std::process::Output> {
        let mut child = self
            .producer(case)
            .arg(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(bytes).await?;
        Ok(timeout(DEADLINE, child.wait_with_output()).await??)
    }
}

async fn inspect(case: &Sandbox, session: u64) -> Result<Value> {
    Ok(serde_json::from_str(
        &success(case.cli().args(["inspect", &session.to_string()])).await?,
    )?)
}

fn check_ingress(out: std::process::Output) -> Result<()> {
    ensure!(
        out.status.success(),
        "ingress: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    ensure!(out.stdout.is_empty(), "observer wrote hook stdout");
    Ok(())
}

#[tokio::test]
async fn cli_stream_is_identical_from_every_adapter_and_native_panes_never_publish_screen_cues()
-> Result<()> {
    let case = sandbox()?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let (mut watch, initial) = Watch::start(&case).await?;
    assert_eq!(initial, json!([]));
    let client = DaemonClient::new(case.socket());
    let (tx, mut desktop) = watch::channel(SessionView::Connecting);
    let feed = tokio::spawn(async move { client.watch(&tx).await });
    timeout(
        DEADLINE,
        desktop.wait_for(|v| matches!(v, SessionView::Ready(s) if s.sessions.is_empty())),
    )
    .await??;

    let shell = Observed::launch(&case, "screen", None).await?;
    let executable = std::env::current_exe()?;
    let label = executable.file_name().unwrap().to_str().unwrap();
    let key = (shell.session, shell.id);
    let mut previous = None;
    for (input, after) in [
        (None, "working"),
        (Some("ask"), "waiting_for_input"),
        (Some("resume"), "working"),
        (Some("finish"), "done"),
    ] {
        if let Some(input) = input {
            success(
                case.cli()
                    .args(["send", &shell.session.to_string(), &format!("{input}\r")]),
            )
            .await?;
        }
        let exact = watch.transition(&shell, previous, after).await?;
        let expected: AgentEvent = serde_json::from_value(exact)?;
        let view = timeout(
            DEADLINE,
            desktop.wait_for(|v| {
                matches!(v, SessionView::Ready(s) if s.pane_labels.contains_key(&key)
                    && s.agents.get(&key).is_some_and(|e| e.state == expected.state))
            }),
        )
        .await??;
        let SessionView::Ready(snapshot) = &*view else {
            unreachable!()
        };
        assert_eq!(*snapshot.agents[&key], expected);
        assert_eq!(snapshot.pane_labels[&key], label);
        previous = Some(after);
    }
    drop(desktop);
    timeout(DEADLINE, feed).await???;

    let claude = Observed::launch(&case, "claude", None).await?;
    let codex = Observed::launch(&case, "codex", Some(claude.session)).await?;
    let pi = Observed::launch(&case, "pi", None).await?;
    let oc = Observed::launch(&case, "opencode", None).await?;
    let prompt =
        br#"{"hook_event_name":"UserPromptSubmit","session_id":"main","prompt":"PRIVATE"}"#;
    for bytes in [
        prompt.as_slice(),
        prompt.as_slice(),
        br#"{"hook_event_name":"PermissionRequest","session_id":"main","tool_name":"Write"}"#,
        br#"{"hook_event_name":"PostToolUse","session_id":"main","tool_name":"Write"}"#,
        br#"{"hook_event_name":"Stop","session_id":"main"}"#,
    ] {
        check_ingress(claude.submit(&case, "hook", bytes).await?)?;
    }
    // The duplicate prompt does not move the transition or enqueue a sample.
    let mut before = None;
    for after in ["working", "waiting_for_input", "working", "done"] {
        watch.transition(&claude, before, after).await?;
        before = Some(after);
    }

    let log = case.path("rollout.jsonl");
    fs::write(
        &log,
        b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
    )?;
    success(codex.producer(&case).arg("follow").arg(&log)).await?;
    let second = output(codex.producer(&case).arg("follow").arg(&log)).await?;
    assert!(
        !second.status.success() && String::from_utf8_lossy(&second.stderr).contains("conflict")
    );
    let mut appends = OpenOptions::new().append(true).open(log)?;
    appends.write_all(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t\"}}\n{\"type\":\"event_msg\",")?;
    watch.transition(&codex, None, "working").await?;
    appends.write_all(b"\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t\"}}\n")?;
    watch.transition(&codex, Some("working"), "done").await?;

    check_ingress(pi.submit(&case, "ingest", b"{\"type\":\"agent_start\"}\n{\"type\":\"agent_end\",\"isTerminal\":true,\"messages\":[{\"role\":\"assistant\",\"stopReason\":\"stop\"}]}\n").await?)?;
    watch.transition(&pi, None, "working").await?;
    watch.transition(&pi, Some("working"), "done").await?;
    check_ingress(oc.submit(&case, "ingest", b"{\"type\":\"step_start\",\"sessionID\":\"s\",\"part\":{\"type\":\"step-start\",\"sessionID\":\"s\"}}\n{\"type\":\"step_finish\",\"sessionID\":\"s\",\"part\":{\"type\":\"step-finish\",\"sessionID\":\"s\",\"reason\":\"stop\"}}\n").await?)?;
    watch.transition(&oc, None, "working").await?;
    let final_oc = watch.transition(&oc, Some("working"), "done").await?;

    let (_late, states) = Watch::start(&case).await?;
    assert_eq!(states.as_array().unwrap().len(), 5);
    assert!(states.as_array().unwrap().contains(&final_oc));
    assert_eq!(
        inspect(&case, oc.session).await?["panes"][0]["agent"],
        final_oc
    );
    success(case.cli().args([
        "close-pane",
        &claude.session.to_string(),
        &claude.id.to_string(),
    ]))
    .await?;
    let clear = watch.next().await?;
    assert_eq!(
        (&clear["type"], &clear["pane"]),
        (&json!("agent_cleared"), &json!(claude.id))
    );
    let stale = claude.submit(&case, "hook", prompt).await?;
    assert!(
        !stale.status.success() && String::from_utf8_lossy(&stale.stderr).contains("not_found")
    );
    println!(
        "real CLI: {} native + screen records; close retired pane {}, not its focused sibling {}",
        states.as_array().unwrap().len(),
        claude.id,
        codex.id
    );
    daemon.kill().await?;
    Ok(())
}

#[tokio::test]
async fn restart_restores_native_selection_not_activity_or_previous_generation_authority()
-> Result<()> {
    let case = sandbox()?;
    let config = case.config();
    let mut daemon = case.start(Some(&config)).await?;
    let old = Observed::launch(&case, "claude", None).await?;
    let input = br#"{"hook_event_name":"UserPromptSubmit","session_id":"s","prompt":"PRIVATE"}"#;
    check_ingress(old.submit(&case, "hook", input).await?)?;
    let disk = fs::read_to_string(case.path("data/state.json"))?;
    assert!(!disk.contains(old.route[1].as_str().unwrap()) && !disk.contains("PRIVATE"));
    daemon.kill().await?;
    fs::remove_file(case.path("claude.ready"))?;
    let mut daemon = case.start(Some(&config)).await?;
    let (mut watch, initial) = Watch::start(&case).await?;
    assert_eq!(initial, json!([]));
    let details = inspect(&case, old.session).await?;
    assert_eq!(details["panes"][0]["adapter"], "claude");
    assert!(details["panes"][0].get("agent").is_none());
    success(case.cli().args(["respawn", &old.session.to_string()])).await?;
    let new_route = serde_json::from_str(&published(&case.path("claude.ready")).await?)?;
    let stale = old.submit(&case, "hook", input).await?;
    assert!(
        !stale.status.success() && String::from_utf8_lossy(&stale.stderr).contains("not_found")
    );
    let new = Observed {
        route: new_route,
        ..old
    };
    check_ingress(new.submit(&case, "hook", input).await?)?;
    watch.transition(&new, None, "working").await?;
    // A second respawn in the *same* daemon must revoke this run as well.
    let sid = new.session.to_string();
    success(case.cli().args(["send", &sid, "exit\r"])).await?;
    timeout(DEADLINE, async {
        while inspect(&case, new.session).await?["panes"][0]["running"] == true {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        anyhow::Ok(())
    })
    .await??;
    success(case.cli().args(["respawn", &sid])).await?;
    let cleared = watch.next().await?;
    assert_eq!(
        (&cleared["type"], &cleared["pane"]),
        (&json!("agent_cleared"), &json!(new.id))
    );
    let stale = new.submit(&case, "hook", input).await?;
    assert!(
        !stale.status.success() && String::from_utf8_lossy(&stale.stderr).contains("not_found")
    );
    daemon.kill().await?;
    Ok(())
}

#[tokio::test]
async fn prompt_four_checkpoint_opens_without_treating_its_saved_screen_as_a_live_agent()
-> Result<()> {
    let case = sandbox()?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let (mut watch, _) = Watch::start(&case).await?;
    let shell = Observed::launch(&case, "screen", None).await?;
    watch.transition(&shell, None, "working").await?;
    daemon.kill().await?;
    let path = case.path("data/state.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&path)?)?;
    old["version"] = json!({"major": 1, "minor": 1});
    assert!(old["sessions"][0]["panes"][0].get("adapter").is_none());
    fs::write(&path, serde_json::to_vec(&old)?)?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let (mut watch, states) = Watch::start(&case).await?;
    assert_eq!(states, json!([]));
    success(case.cli().args(["respawn", &shell.session.to_string()])).await?;
    watch.transition(&shell, None, "working").await?;
    daemon.kill().await?;
    Ok(())
}
