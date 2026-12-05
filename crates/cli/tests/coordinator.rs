//! Two ordinary PTY sessions drive the real CLI. The programs below are
//! deterministic regression workloads, not a substitute for a live model demo.
#[allow(dead_code)]
#[path = "daemon_e2e/harness.rs"]
mod harness;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use astynomux_core::protocol::{Reply, Request, read_reply};
use harness::{Sandbox, connection, published, success};
use serde_json::{Value, json};

const CLI: &str = env!("CARGO_BIN_EXE_astynomux-cli");
const TASK: &str = "Read ledger.txt and apply the two instructions in your mailbox.";

fn cli(args: &[&str]) -> Result<String> {
    // No --config: just the control identity inherited by the actual child.
    let out = Command::new(CLI).args(args).output()?;
    ensure!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
}

fn json_cli(args: &[&str]) -> Result<Value> {
    Ok(serde_json::from_str(&cli(args)?)?)
}

#[test]
#[ignore = "coordinator workload launched by the daemon"]
fn coordinator_program() -> Result<()> {
    fs::write("parent-only.tmp", "must not appear in helper's worktree")?;
    let child = cli(&["helper", "self", "ledger-worker", "pi", TASK])?;
    let ready = json_cli(&["receive", "self"])?;
    assert_eq!(ready["message"]["from"], child.parse::<u64>()?);
    assert_eq!(ready["message"]["text"], "ready");
    let details = json_cli(&["inspect", &child])?;
    assert_eq!(details["panes"][0]["agent"]["state"], "working");
    assert_eq!(
        cli(&["message", "self", "self", "private to manager"])?,
        "2"
    );
    assert_eq!(cli(&["message", "self", &child, "sum"])?, "1");
    assert_eq!(cli(&["message", "self", &child, "multiply by 3"])?, "2");
    let delivery = json_cli(&["wait-report", "self", &child])?;
    let root = PathBuf::from(std::env::var_os("ASTYNOMUX_TEST_ROOT").context("missing root")?);
    fs::write(root.join("manager.tmp"), serde_json::to_vec(&delivery)?)?;
    fs::rename(root.join("manager.tmp"), root.join("manager.received"))?;
    Ok(())
}

#[test]
#[ignore = "helper workload launched by the daemon"]
fn helper_program() -> Result<()> {
    let prompt = std::env::args().next_back().context("missing task")?;
    ensure!(
        prompt.contains(TASK),
        "helper got a different task: {prompt:?}"
    );
    ensure!(
        !std::path::Path::new("parent-only.tmp").exists(),
        "shared working copy"
    );
    cli(&["start-task"])?;
    let self_info = json_cli(&["inspect", "self"])?;
    let parent = self_info["helper"]["coordinator"]
        .as_u64()
        .context("missing coordinator")?;
    cli(&["message", "self", &parent.to_string(), "ready"])?;
    let first = json_cli(&["receive", "self"])?;
    assert_eq!(first["message"]["from"], parent);
    assert_eq!(first["message"]["text"], "sum");
    let second = json_cli(&["receive", "self", "1"])?;
    let factor: i64 = second["message"]["text"]
        .as_str()
        .and_then(|s| s.strip_prefix("multiply by "))
        .context("expected factor instruction")?
        .parse()?;
    let numbers = fs::read_to_string("ledger.txt")?
        .split_whitespace()
        .map(str::parse::<i64>)
        .collect::<Result<Vec<_>, _>>()?;
    let report = format!(
        "{} readings; scaled total {}",
        numbers.len(),
        factor * numbers.iter().sum::<i64>()
    );
    cli(&["report", &report])?;
    Ok(())
}

#[tokio::test]
async fn manager_checks_working_messages_helper_and_receives_same_done_as_watch() -> Result<()> {
    let case = Sandbox::new()?;
    let exe = std::env::current_exe()?;
    let prefix = json!([
        exe,
        "--exact",
        "helper_program",
        "--ignored",
        "--nocapture",
        "--test-threads=1"
    ]);
    fs::write(
        case.config(),
        format!("data_dir = 'data'\nsocket_path = 'private/sock'\n[harnesses]\npi = {prefix}\n"),
    )?;
    let repo = case.path("source repo");
    fs::create_dir(&repo)?;
    case.git(&repo, &["init", "-q"]).await?;
    fs::write(repo.join("ledger.txt"), "3\n11\n-2\n10\n")?;
    case.git(&repo, &["add", "ledger.txt"]).await?;
    case.git(
        &repo,
        &[
            "-c",
            "user.name=Ledger",
            "-c",
            "user.email=ledger@example.invalid",
            "commit",
            "-qm",
            "ledger input",
        ],
    )
    .await?;
    let mut daemon = case.start(Some(&case.config())).await?;
    let parent: u64 = success(
        case.cli()
            .args(["create", "planner", "--repo"])
            .arg(&repo)
            .arg("--")
            .arg(exe)
            .args([
                "--exact",
                "coordinator_program",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ]),
    )
    .await?
    .trim()
    .parse()?;
    let delivery: Value = serde_json::from_str(&published(&case.path("manager.received")).await?)?;
    let mail = &delivery["message"];
    assert_eq!(mail["to"], parent);
    assert_eq!(mail["sequence"], 3);
    assert_eq!(mail["kind"], "report");
    assert_eq!(mail["report"], "4 readings; scaled total 66");
    let helper = mail["from"].as_u64().unwrap();
    let event = &mail["event"];
    assert_eq!(event["session"], helper);
    assert_eq!(event["previous"], "working");
    assert_eq!(event["state"], "done");
    let mut watch = connection(&case.socket(), &Request::Subscribe).await?;
    let Some(Reply::Subscribed { states }) = read_reply(&mut watch).await? else {
        anyhow::bail!("expected snapshot")
    };
    assert!(
        states
            .iter()
            .any(|e| serde_json::to_value(e).unwrap() == *event)
    );
    assert!(!serde_json::to_string(&states)?.contains("scaled total"));
    for (id, after, expected) in [
        (parent, 1, "private to manager"),
        (helper, 0, "sum"),
        (helper, 1, "multiply by 3"),
    ] {
        let (id, after) = (id.to_string(), after.to_string());
        let replay: Value =
            serde_json::from_str(&success(case.cli().args(["receive", &id, &after])).await?)?;
        assert_eq!(replay["message"]["text"], expected);
        println!("inbox {id} after {after}: {}", replay["message"]);
    }
    println!("ordinary coordinator {parent} received: {mail}");
    daemon.kill().await?;
    let mut restarted = case.start(Some(&case.config())).await?;
    let parent = parent.to_string();
    let helper = helper.to_string();
    let restored: Value =
        serde_json::from_str(&success(case.cli().args(["inspect", &helper])).await?)?;
    assert_eq!(restored["helper"]["coordinator"], mail["to"]);
    assert_eq!(restored["helper"]["pane"], event["pane"]);
    assert_eq!(restored["running"], false);
    assert!(restored["panes"][0].get("agent").is_none());
    let stale = harness::output(case.cli().args(["receive", &parent, "3"])).await?;
    assert!(
        !stale.status.success()
            && String::from_utf8_lossy(&stale.stderr).contains("invalid_request")
    );
    assert_eq!(
        success(case.cli().args(["message", &helper, &parent, "new daemon"]))
            .await?
            .trim(),
        "1"
    );
    restarted.kill().await?;
    Ok(())
}
