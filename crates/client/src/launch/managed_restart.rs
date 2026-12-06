//! A private, relocatable desktop + core fixture. The sibling runs the real
//! pinned daemon CLI. No network, shell-script signal emulation or PATH daemon.
use std::{fs, path::Path, process::Command, time::Duration};

use anyhow::{Context, Result, ensure};
use astynomux_client::{CoreManagement, RestartMode, inspect_local_core, restart_local_core};
use astynomux_core::{
    RELEASE_VERSION,
    config::Config,
    managed::{Authority, Operation, Outcome},
    protocol::{self, Reply, Request},
    transport,
};

const CORE: &str = "astynomux-core";
const CONFIG: &str = "config.toml";

fn main() -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = exe.parent().context("executable directory")?;
    if exe.file_stem().is_some_and(|s| s == CORE) {
        if std::env::args_os()
            .nth(1)
            .is_some_and(|s| s == "--supervise")
            && root.join("reject-start").exists()
        {
            anyhow::bail!("fixture supervisor refused startup");
        }
        return astynomux_core::run_cli();
    }
    if exe.file_stem().is_some_and(|s| s == "fixture-desktop") {
        if std::env::args_os()
            .nth(1)
            .is_some_and(|s| s == "--live-pane")
        {
            loop {
                std::thread::park();
            }
        }
        let path = root.join(CONFIG);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        return runtime.block_on(async {
            if std::env::args_os().nth(1).is_some_and(|s| s == "--cleanup") {
                return tokio::time::timeout(Duration::from_secs(10), cleanup(&path)).await?;
            }
            tokio::time::timeout(Duration::from_secs(50), exercise(&path)).await?
        });
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix("am");
    #[cfg(unix)]
    let temp = builder.tempdir_in("/tmp")?;
    #[cfg(windows)]
    let temp = builder.tempdir()?;
    let root = temp.path();
    let install = |stem: &str| -> Result<_> {
        let path = root.join(format!("{stem}{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(&exe, &path).is_err() {
            fs::copy(&exe, &path)?;
        }
        Ok(path)
    };
    install(CORE)?;
    let app = install("fixture-desktop")?;
    fs::write(
        root.join(CONFIG),
        "socket_path = 'private/s'\ndata_dir = 'private'\n",
    )?;
    let status = Command::new(&app).status()?;
    if !status.success() {
        let _ = Command::new(&app).arg("--cleanup").status();
        anyhow::bail!("managed restart scenario: {status}");
    }
    Ok(())
}

async fn request(config: &Config, req: Request) -> Result<Reply> {
    let mut stream = transport::connect(&config.socket_path).await?;
    protocol::write_request(&mut stream, &req).await?;
    protocol::read_reply(&mut tokio::io::BufReader::new(stream))
        .await?
        .context("missing reply")
}

async fn cleanup(path: &Path) -> Result<()> {
    let cfg = Config::load(Some(path))?;
    if let Some(auth) = Authority::load(&cfg)?
        && let Ok(Reply::CoreInfo { activity, .. }) =
            request(&cfg, Request::CoreInfo { challenge: None }).await
    {
        auth.control(&cfg, Operation::Graceful, activity.fingerprint)
            .await?;
    }
    Ok(())
}

async fn exercise(path: &Path) -> Result<()> {
    let cfg = Config::load(Some(path))?;
    let config = Some(path);
    let graceful = RestartMode::Graceful;
    let stopped = inspect_local_core(config).await?;
    ensure!(stopped.management == CoreManagement::Stopped);
    let idle = restart_local_core(config, &stopped, RELEASE_VERSION, graceful).await?;
    ensure!(idle.management == CoreManagement::Managed && idle.active_sessions == Some(0));
    let old = Authority::load(&cfg)?.context("missing initial authority")?;
    let created = request(
        &cfg,
        Request::Create {
            name: "live".into(),
            repo: None,
            adapter: None,
            tsp: false,
            command: vec![
                std::env::current_exe()?
                    .to_str()
                    .context("fixture path")?
                    .into(),
                "--live-pane".into(),
            ],
            cols: 80,
            rows: 24,
        },
    )
    .await?;
    ensure!(
        matches!(created, Reply::Created { .. }),
        "session creation: {created:?}"
    );
    ensure!(
        restart_local_core(config, &idle, RELEASE_VERSION, graceful)
            .await
            .is_err(),
        "stale activity accepted"
    );
    let live = inspect_local_core(config).await?;
    ensure!(live.active_names == ["live"]);
    ensure!(
        restart_local_core(config, &live, "99.0.0", graceful)
            .await
            .is_err(),
        "wrong binary accepted"
    );
    ensure!(
        restart_local_core(config, &live, RELEASE_VERSION, RestartMode::Force)
            .await
            .is_err(),
        "unconfirmed force accepted"
    );
    ensure!(old.control(&cfg, Operation::Probe, [0; 32]).await? == Outcome::Alive);
    let replacement = restart_local_core(config, &live, RELEASE_VERSION, graceful).await?;
    let new = Authority::load(&cfg)?.context("missing replacement authority")?;
    ensure!(new.instance() != old.instance());
    ensure!(old.control(&cfg, Operation::Probe, [0; 32]).await? == Outcome::Exited);
    ensure!(
        replacement.management == CoreManagement::Managed && replacement.active_sessions == Some(0)
    );
    // A stale confirmation can never affect the replacement, even if both are
    // the same release, use the same config and answer on exactly the same path.
    ensure!(
        restart_local_core(config, &live, RELEASE_VERSION, graceful)
            .await
            .is_err()
    );
    ensure!(new.control(&cfg, Operation::Probe, [0; 32]).await? == Outcome::Alive);
    fs::write(path.with_file_name("reject-start"), "")?;
    let error = restart_local_core(config, &replacement, RELEASE_VERSION, graceful)
        .await
        .unwrap_err();
    ensure!(
        format!("{error:#}").contains("exited with"),
        "wrong failure: {error:#}"
    );
    ensure!(new.control(&cfg, Operation::Probe, [0; 32]).await? == Outcome::Exited);
    ensure!(transport::connect(&cfg.socket_path).await.is_err());
    Ok(())
}
