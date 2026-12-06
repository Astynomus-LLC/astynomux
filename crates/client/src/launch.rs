use std::{
    env,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::{config::Config, managed::Authority, transport};
use astynomux_updates::{Product, ReleaseInfo};
use tokio::time::{Instant, sleep, timeout_at};

use crate::{DaemonClient, feed::list_connected};

#[cfg(unix)]
const DAEMON: &str = "astynomux-core";
#[cfg(windows)]
const DAEMON: &str = "astynomux-core.exe";
const RETRY: Duration = Duration::from_millis(40);

mod lifecycle;
pub use lifecycle::*;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    Configured,
    Selected,
    StagedDesktop(PathBuf),
    Bundled,
    Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binary {
    path: PathBuf,
    source: Source,
}

impl Binary {
    fn managed(&self) -> bool {
        matches!(
            self.source,
            Source::Bundled | Source::Selected | Source::StagedDesktop(_)
        )
    }

    fn launch(&self, config: &Config) -> Launch {
        let mut command = Command::new(&self.path);
        if self.managed() {
            command.arg("--supervise");
        }
        let rollback = match &self.source {
            Source::Selected => Some((Product::Core, self.path.clone())),
            Source::StagedDesktop(desktop) => Some((Product::Desktop, desktop.clone())),
            _ => None,
        };
        command.arg("--config").arg(&config.config_path);
        Launch {
            command,
            managed: self.managed(),
            rollback,
        }
    }
}

struct Launch {
    command: Command,
    managed: bool,
    rollback: Option<(Product, PathBuf)>,
}

fn config_dir(config: &Config) -> Result<&Path> {
    config
        .config_path
        .parent()
        .context("config needs a parent directory")
}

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
    ensure_running(&config, deadline, || async {
        let cfg = config.clone();
        tokio::task::spawn_blocking(move || Ok(resolve(&cfg, binary)?
            .context("could not find a bundled, independently installed or PATH core; set daemon_binary in the config")?.launch(&cfg))).await?
    })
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

async fn ensure_running<Fut: Future<Output = Result<Launch>>>(
    config: &Config,
    deadline: Instant,
    command: impl FnOnce() -> Fut,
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
    let Launch {
        command,
        managed,
        rollback,
    } = timeout_at(deadline, command())
        .await
        .context("timed out selecting the core executable")??;
    let binary = PathBuf::from(command.get_program());
    let mut cmd = detach(command);
    let authority = if managed {
        cmd.stdin(Stdio::piped());
        Some(Authority::mint(config)?)
    } else {
        None
    };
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
            let result = (|| -> io::Result<_> {
                let mut child = cmd.spawn()?;
                let boot = authority
                    .map(|id| id.bootstrap(child.stdin.take().expect("piped supervisor stdin")))
                    .transpose();
                let status = child.wait();
                boot?;
                status
            })();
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
                let status = status.context("daemon reaper stopped")?;
                // A separately started daemon may have won the bind race.
                if ready(socket, deadline).await? { return Ok(()); }
                if let Some((product, failed)) = rollback {
                    astynomux_updates::rollback(config_dir(config)?, product, &failed)
                        .context("failed to restore the preceding core selection after a startup failure")?;
                }
                let status = status.with_context(|| format!("start or wait for {}", binary.display()))?;
                bail!("{} exited with {status} before the socket was ready", binary.display());
            }
            result = retry(deadline, "timed out waiting for the spawned daemon to accept connections") => {
                result.with_context(|| format!("starting {}", binary.display()))?;
            }
        }
    }
}

fn resolve(config: &Config, explicit: Option<PathBuf>) -> Result<Option<Binary>> {
    if let Some(path) = explicit {
        executable(&path)
            .with_context(|| format!("configured daemon_binary {}", path.display()))?;
        return Ok(Some(Binary {
            path,
            source: Source::Configured,
        }));
    }
    discover(config, &env::current_exe()?, env::var_os("PATH").as_deref())
}

fn sibling(app: &Path) -> Result<Option<PathBuf>> {
    let sibling = app.with_file_name(DAEMON);
    match executable(&sibling) {
        Ok(()) => Ok(Some(sibling)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("daemon alongside app: {}", sibling.display())),
    }
}

pub fn bundled_core_version() -> Result<Option<String>> {
    Ok(bundled(&env::current_exe()?)?.map(|(_, info)| info.version))
}

fn bundled(app: &Path) -> Result<Option<(Binary, ReleaseInfo)>> {
    sibling(app)?
        .map(|path| {
            let info = astynomux_updates::binary_info(&path)
                .with_context(|| format!("read bundled core release at {}", path.display()))?;
            Ok((
                Binary {
                    path,
                    source: Source::Bundled,
                },
                info,
            ))
        })
        .transpose()
}

fn managed_candidate(dir: &Path, app: &Path) -> Result<Option<(Binary, ReleaseInfo)>> {
    let bundled = bundled(app)?;
    let baseline = ReleaseInfo {
        version: bundled
            .as_ref()
            .map_or("0.0.0", |(_, info)| info.version.as_str())
            .to_owned(),
        protocol_major: crate::VERSION.major.try_into()?,
        protocol_minor: crate::VERSION.minor.try_into()?,
    };
    if let Some(path) = astynomux_updates::selected_core(dir, &baseline)? {
        let info = astynomux_updates::binary_info(&path)?;
        return Ok(Some((
            Binary {
                path,
                source: Source::Selected,
            },
            info,
        )));
    }
    Ok(bundled)
}

fn discover(config: &Config, app: &Path, path: Option<&OsStr>) -> Result<Option<Binary>> {
    if let Some((candidate, _)) = managed_candidate(config_dir(config)?, app)? {
        return Ok(Some(candidate));
    }
    if let Some(path) = path {
        for dir in env::split_paths(path) {
            let path = dir.join(DAEMON);
            if executable(&path).is_ok() {
                return Ok(Some(Binary {
                    path: std::path::absolute(path)?,
                    source: Source::Path,
                }));
            }
        }
    }
    Ok(None)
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
