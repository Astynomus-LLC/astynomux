use std::{
    env,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::{config::Config, transport};
use tokio::time::{Instant, sleep, timeout_at};

use crate::{DaemonClient, feed::list_connected};

#[cfg(unix)]
const DAEMON: &str = "astynomux-core";
#[cfg(windows)]
const DAEMON: &str = "astynomux-core.exe";
const RETRY: Duration = Duration::from_millis(40);

/// Attach to the configured local daemon, starting it only if needed. The
/// returned client does not own the process and dropping it never stops it.
pub async fn ensure_daemon(config_path: Option<&Path>, timeout: Duration) -> Result<DaemonClient> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("daemon startup timeout is too large")?;
    // Resolve once, so the daemon sees the same TOML even if its parent
    // changes working directory between reading config and spawning it.
    let absolute = config_path.map(std::path::absolute).transpose()?;
    let config_path = absolute.as_deref();
    let (config, binary) = Config::load_for_launch(config_path)?;
    let socket = &config.socket_path;
    ensure_running(&config, deadline, || daemon_command(binary, config_path))
        .await
        .with_context(|| format!("daemon at {}", socket.display()))?;
    Ok(DaemonClient::new(config.socket_path))
}

/// Only absence/refusal *from connect* admits the launch path. Once a peer
/// accepted a connection, a timeout, bad version, EOF, etc. is an error on
/// that occupied endpoint, never a reason to launch a second process.
async fn ready(socket: &Path, deadline: Instant) -> Result<bool> {
    let stream = match timeout_at(deadline, transport::connect(socket))
        .await
        .context("timed out connecting to the local socket")?
    {
        Ok(stream) => stream,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(false);
        }
        Err(e) => return Err(e).context("connect to daemon"),
    };
    timeout_at(deadline, list_connected(stream))
        .await
        .context("timed out waiting for a reply from the connected peer")?
        .context("connected peer did not answer a daemon list request")?;
    Ok(true)
}

async fn retry(deadline: Instant, stage: &'static str) -> Result<()> {
    timeout_at(deadline, sleep(RETRY)).await.context(stage)
}

async fn ensure_running(
    config: &Config,
    deadline: Instant,
    command: impl FnOnce() -> Result<Command>,
) -> Result<()> {
    let socket = &config.socket_path;
    let lease = loop {
        if ready(socket, deadline).await? {
            return Ok(());
        }
        match transport::try_launch_lease(socket) {
            Ok(lease) => break lease,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                retry(deadline, "timed out waiting for the other daemon launcher").await?;
            }
            Err(e) => return Err(e).context("acquire private launch lock"),
        }
    };
    // Another launcher might have finished while we waited. A manually
    // started daemon can also own its store long before it accepts requests.
    loop {
        if ready(socket, deadline).await? {
            return Ok(());
        }
        if !transport::daemon_store_in_use(&config.data_dir)
            .with_context(|| format!("inspect daemon lease in {}", config.data_dir.display()))?
        {
            break;
        }
        retry(
            deadline,
            "timed out: the data directory is in use but the configured daemon socket is not ready",
        )
        .await?;
    }
    transport::check_launch_endpoint(socket).context("cannot launch on occupied socket path")?;
    let cmd = command()?;
    let binary = PathBuf::from(cmd.get_program());
    let mut cmd = detach(cmd);
    ensure!(
        Instant::now() < deadline,
        "timed out before spawning {}",
        binary.display()
    );
    // Wait off-runtime: even dropping the whole client's Tokio runtime must
    // neither kill the child nor leave a zombie when it eventually exits.
    // Keep the launch lease past a readiness timeout; the child may be slow.
    let (finished, mut exited) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("core-wait".into())
        .spawn(move || {
            let result = cmd.status();
            drop(lease);
            let _ = finished.send(result);
        })
        .context("start daemon wait thread")?;
    loop {
        if ready(socket, deadline).await? {
            return Ok(());
        }
        tokio::select! {
            status = &mut exited => {
                let status = status.context("daemon reaper stopped")?
                    .with_context(|| format!("start or wait for {}", binary.display()))?;
                // A separately started daemon may have won the bind race.
                if ready(socket, deadline).await? { return Ok(()); }
                bail!("{} exited with {status} before the socket was ready", binary.display());
            }
            result = retry(deadline, "timed out waiting for the spawned daemon to accept connections") => {
                result.with_context(|| format!("starting {}", binary.display()))?;
            }
        }
    }
}

fn daemon_command(binary: Option<PathBuf>, config_path: Option<&Path>) -> Result<Command> {
    let binary = match binary {
        Some(path) => {
            executable(&path)
                .with_context(|| format!("configured daemon_binary {}", path.display()))?;
            path
        }
        None => discover(
            &env::current_exe().context("locate app executable")?,
            env::var_os("PATH").as_deref(),
        )?,
    };
    let mut cmd = Command::new(binary);
    if let Some(path) = config_path {
        cmd.arg("--config").arg(path);
    }
    Ok(cmd)
}

fn executable(path: &Path) -> io::Result<()> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not an executable file",
        ));
    }
    #[cfg(unix)]
    {
        use rustix::fs::{Access, AtFlags, CWD, accessat};
        accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS)?;
    }
    #[cfg(windows)]
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an .exe, not a shell command",
        ));
    }
    Ok(())
}

fn discover(app: &Path, path: Option<&OsStr>) -> Result<PathBuf> {
    let sibling = app.with_file_name(DAEMON);
    match executable(&sibling) {
        Ok(()) => return Ok(sibling),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("daemon alongside app: {}", sibling.display()));
        }
    }
    if let Some(path) = path {
        for dir in env::split_paths(path) {
            let candidate = dir.join(DAEMON);
            if executable(&candidate).is_ok() {
                // Passing an absolute path avoids the implicit extra Windows
                // search locations and preserves an explicitly relative PATH entry.
                return Ok(std::path::absolute(candidate)?);
            }
        }
    }
    bail!(
        "could not find {DAEMON} beside {} or on PATH; set daemon_binary in the config",
        app.display()
    )
}

fn detach(mut cmd: Command) -> Command {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe; don't allocate or take locks
        // between fork and exec. A new session has no controlling terminal.
        unsafe {
            cmd.pre_exec(|| {
                rustix::process::setsid()
                    .map(|_| ())
                    .map_err(io::Error::from)
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE;
        // Phase 1 registers Ctrl-C/Break handlers: keep a console, but make it
        // hidden (SW_HIDE) and independent of the launcher and its console.
        cmd.creation_flags(CREATE_NEW_CONSOLE).show_window(0);
    }
    cmd
}

#[cfg(test)]
mod tests;
