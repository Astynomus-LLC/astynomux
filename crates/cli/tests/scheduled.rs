//! Real core daemon, Git repository and PTY. The first client connects only
//! after an unattended scheduled child has committed the literal task as data.
#[allow(dead_code)]
#[path = "daemon_e2e/harness.rs"]
mod harness;

use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::protocol::{Reply, Request, read_reply};
use chrono::{DateTime, Utc};
use harness::{DEADLINE, Sandbox, connection, success};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::ChildStderr;
use tokio::time::{interval, timeout};

const TASK: &str = "Review literal $(nothing); verify spaces\nand the second line";

async fn message(lines: &mut Lines<BufReader<ChildStderr>>, expected: &str) -> Result<String> {
    timeout(DEADLINE, async {
        while let Some(line) = lines.next_line().await? {
            eprintln!("daemon: {line}");
            if line.contains(expected) {
                return Ok(line);
            }
        }
        bail!("daemon exited before {expected:?}")
    })
    .await
    .with_context(|| format!("no daemon diagnostic containing {expected:?}"))?
}

async fn initialize_repo(case: &Sandbox, dir: &Path) -> Result<()> {
    fs::create_dir(dir)?;
    case.git(dir, &["init", "-q", "-b", "main"]).await?;
    fs::write(dir.join("tracked"), "scheduled source\n")?;
    case.git(dir, &["add", "tracked"]).await?;
    case.git(
        dir,
        &[
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=Test",
            "commit",
            "-qm",
            "source",
        ],
    )
    .await?;
    Ok(())
}

async fn control(case: &Sandbox, request: Request) -> Result<Reply> {
    timeout(DEADLINE, async {
        let mut conn = connection(&case.socket(), &request).await?;
        read_reply(&mut conn).await?.context("missing reply")
    })
    .await?
}

#[tokio::test]
async fn unattended_fire_survives_launch_failure_and_downtime() -> Result<()> {
    let case = Sandbox::new()?;
    let ready = case.path("prepared repo");
    let repo = case.path("scheduled source");
    initialize_repo(&case, &ready).await?;
    let argv = [
        "git",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "user.name=Scheduled",
        "commit",
        "--allow-empty",
        "-m",
    ];
    fs::write(
        case.config(),
        format!(
            "data_dir = 'data'\nsocket_path = 'private/sock'\n[harnesses]\ncodex = {}\n[[schedules]]\nname = 'review'\nversion = 1\ncron = '* * * * * *'\nharness = 'codex'\nrepo = 'scheduled source'\ntask = {}\n",
            serde_json::to_string(&argv)?,
            serde_json::to_string(TASK)?
        ),
    )?;
    let mut child = case
        .daemon()
        .arg("--config")
        .arg(case.config())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    message(&mut lines, "listening").await?;
    // The first slot encounters a missing repo. A failed job must not kill the
    // daemon, retry that slot, or require a client to arm the next attempt.
    let failure = message(&mut lines, "launch failed").await?;
    assert!(
        failure.contains("review") && failure.contains("scheduled source"),
        "{failure}"
    );
    fs::rename(ready, &repo)?;
    message(&mut lines, "started session").await?;

    // Observe the effect externally, without any socket connection. Multiple
    // fires during a slow test are legal; select a branch by its actual commit.
    let mut ticks = interval(Duration::from_millis(30));
    let branch = timeout(DEADLINE, async {
        loop {
            let refs = case
                .git(
                    &repo,
                    &[
                        "for-each-ref",
                        "--format=%(refname:short) %(subject)",
                        "refs/heads/review-*",
                    ],
                )
                .await?;
            if let Some(name) = refs.lines().find_map(|line| {
                line.split_once(' ')
                    .filter(|(_, subject)| subject.starts_with("Review literal"))
                    .map(|(name, _)| name.to_owned())
            }) {
                return Ok::<_, anyhow::Error>(name);
            }
            ticks.tick().await;
        }
    })
    .await
    .context("scheduled PTY did not commit the task")??;
    let committed = case
        .git(&repo, &["show", "-s", "--format=%B", &branch])
        .await?;
    assert_eq!(
        committed
            .trim_end_matches(['\r', '\n'])
            .replace("\r\n", "\n"),
        TASK
    );
    assert_eq!(
        case.git(&repo, &["show", &format!("{branch}:tracked")])
            .await?
            .trim_end(),
        "scheduled source"
    );
    let Reply::Sessions { sessions } = control(&case, Request::List).await? else {
        bail!("expected list");
    };
    let session = sessions
        .iter()
        .find(|s| s.name == branch)
        .context("missing scheduled session")?;
    let Reply::Session { session: details } = control(
        &case,
        Request::Inspect {
            session: session.id,
        },
    )
    .await?
    else {
        bail!("expected inspect");
    };
    let pane = &details.panes[0].metadata;
    assert_eq!(pane.adapter.as_deref(), Some("codex"));
    assert_eq!(pane.command[..argv.len()], argv);
    assert_eq!(pane.command[argv.len()..], [TASK]);
    assert_eq!(Some(&pane.cwd), session.worktree.as_ref());
    let slot_ms = branch
        .strip_prefix("review-")
        .context("missing schedule slot")?
        .parse::<u64>()?
        * 1000;
    assert!((slot_ms..=slot_ms + DEADLINE.as_millis() as u64).contains(&pane.created_at_ms));
    let listed: Value = serde_json::from_str(&success(case.cli().arg("schedules")).await?)?;
    assert_eq!(listed["schedules"][0]["task"], TASK);
    println!(
        "unattended: slot {slot_ms} ms, PTY created {} ms; session {} branch {branch}; {} received exact task: {committed}",
        pane.created_at_ms,
        session.id,
        pane.adapter.as_deref().unwrap()
    );

    // Real downtime: wait for the persisted next slot (not a speculative
    // process-start delay). After restart that branch must never be created.
    timeout(DEADLINE, child.kill()).await??;
    let state: Value = serde_json::from_slice(&fs::read(case.path("data/state.json"))?)?;
    let missed: DateTime<Utc> = state["schedule_cursors"]["review"]["next_at"]
        .as_str()
        .context("missing cursor")?
        .parse()?;
    let deadline = SystemTime::from(missed) + Duration::from_millis(100);
    tokio::time::sleep(
        deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    )
    .await;
    let (mut restarted, log) = case.start_logged(Some(&case.config())).await?;
    assert!(
        log.contains("schedule review: missed slot")
            && log.contains(&missed.to_string())
            && log.contains("skipped"),
        "{log}"
    );
    let boot: Value = serde_json::from_slice(&fs::read(case.path("data/state.json"))?)?;
    let next: DateTime<Utc> = boot["schedule_cursors"]["review"]["next_at"]
        .as_str()
        .context("no resumed cursor")?
        .parse()?;
    ensure!(next > missed, "restart failed to advance cursor");
    let missed_branch = format!("review-{}", missed.timestamp());
    assert!(
        case.git(&repo, &["branch", "--list", &missed_branch])
            .await?
            .trim()
            .is_empty()
    );
    println!("restart: {}", log.trim());
    timeout(DEADLINE, restarted.kill()).await??;
    Ok(())
}
