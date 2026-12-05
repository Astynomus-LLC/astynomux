// Observable restart demo: cargo test -p astynomux-cli --test persistence restart -- --nocapture
#[path = "persistence/child.rs"]
mod child;
#[allow(dead_code)] // Shared helpers also used by the daemon_e2e integration binary.
#[path = "daemon_e2e/harness.rs"]
mod harness;
#[path = "persistence/invalid.rs"]
mod invalid;
#[path = "persistence/restore.rs"]
mod restore;

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::protocol::{Reply, Request, SessionInfo, read_reply};
use harness::{DEADLINE, Sandbox, connection};
use serde_json::Value;
use tokio::process::Child;
use tokio::time::timeout;

fn sandbox() -> Result<Sandbox> {
    let case = Sandbox::new()?;
    fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\nscrollback_lines = 5\n",
    )?;
    Ok(case)
}

fn state(case: &Sandbox) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(
        case.path("data/state.json"),
    )?)?)
}

fn by_id(items: &Value, id: u64) -> Result<&Value> {
    items
        .as_array()
        .context("expected records")?
        .iter()
        .find(|item| item["id"] == id)
        .with_context(|| format!("record {id} missing"))
}

async fn control(case: &Sandbox, request: Request) -> Result<Reply> {
    timeout(DEADLINE, async {
        let mut stream = connection(&case.socket(), &request).await?;
        read_reply(&mut stream)
            .await?
            .with_context(|| format!("no reply to {request:?}"))
    })
    .await
    .with_context(|| format!("daemon did not answer {request:?}"))?
}

async fn ok(case: &Sandbox, request: Request) -> Result<()> {
    let reply = control(case, request).await?;
    ensure!(matches!(reply, Reply::Ok), "expected ok, got {reply:?}");
    Ok(())
}

async fn created(case: &Sandbox, request: Request) -> Result<SessionInfo> {
    match control(case, request).await? {
        Reply::Created { session } => Ok(session),
        reply => bail!("expected created, got {reply:?}"),
    }
}

async fn create(
    case: &Sandbox,
    name: &str,
    repo: Option<&Path>,
    command: Vec<String>,
) -> Result<SessionInfo> {
    created(
        case,
        Request::Create {
            name: name.into(),
            repo: repo.map(Path::to_path_buf),
            adapter: None,
            tsp: false,
            command,
            cols: 60,
            rows: 8,
        },
    )
    .await
}

#[derive(Clone, Copy, Debug)]
enum Exit {
    #[cfg(unix)]
    Term,
    Kill,
}

async fn stop(case: &Sandbox, child: &mut Child, how: Exit) -> Result<()> {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process};
        use std::os::unix::{fs::FileTypeExt, process::ExitStatusExt};
        let pid = Pid::from_raw(child.id().context("daemon exited early")? as i32).unwrap();
        let signal = match how {
            Exit::Term => Signal::TERM,
            Exit::Kill => Signal::KILL,
        };
        kill_process(pid, signal)?;
        let status = timeout(DEADLINE, child.wait()).await??;
        match how {
            Exit::Term => ensure!(
                status.success() && !case.socket().exists(),
                "SIGTERM: {status}"
            ),
            Exit::Kill => {
                ensure!(
                    status.signal() == Some(Signal::KILL.as_raw()),
                    "SIGKILL: {status}"
                );
                ensure!(
                    fs::symlink_metadata(case.socket())?.file_type().is_socket(),
                    "no stale socket left by SIGKILL"
                );
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = (case, how);
        timeout(DEADLINE, child.kill()).await??;
    }
    Ok(())
}
