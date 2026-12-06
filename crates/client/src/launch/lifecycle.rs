use std::fmt;

use astynomux_core::{
    managed::{self, Activity, Operation, Outcome},
    protocol::{Reply, Request, Version},
};
use tokio::time::timeout;

use super::*;
use crate::connection::{Stream, exchange, peer_version, rejected_version};

// Newer desktops can require additional session features. A combined handoff
// needs only the opt-in 1.12 lifecycle operation; the next desktop has already
// checked its own session protocol requirements against its chosen core.
fn supports_restart(v: Version) -> bool {
    v.major == crate::VERSION.major && v.minor >= 12
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreManagement {
    Managed,
    Stopped,
    Unmanaged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartMode {
    Graceful,
    Force,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scope {
    config: PathBuf,
    socket: PathBuf,
    data: PathBuf,
}
impl From<&Config> for Scope {
    fn from(c: &Config) -> Self {
        Self {
            config: c.config_path.clone(),
            socket: c.socket_path.clone(),
            data: c.data_dir.clone(),
        }
    }
}

#[derive(Clone, Debug)]
struct Confirmed {
    instance: [u8; 32],
    fingerprint: [u8; 32],
    release: String,
    protocol: Version,
}

/// Read-only assessment of the configured local endpoint. The display fields
/// are not authority: restart uses only the private evidence in this snapshot.
#[derive(Clone, Debug)]
pub struct LocalCoreStatus {
    pub management: CoreManagement,
    pub release: Option<String>,
    pub protocol: Option<Version>,
    pub active_sessions: Option<usize>,
    pub active_names: Vec<String>,
    scope: Scope,
    confirmed: Option<Confirmed>,
    was_stopped: bool,
}
impl LocalCoreStatus {
    fn unverified(config: &Config) -> Self {
        Self {
            management: CoreManagement::Unmanaged,
            release: None,
            protocol: None,
            active_sessions: None,
            active_names: Vec::new(),
            scope: config.into(),
            confirmed: None,
            was_stopped: false,
        }
    }
}

/// Only an authenticated supervisor which issued the graceful request and
/// still holds the live child can produce this result. No automatic escalation.
#[derive(Debug)]
pub struct GracefulStopTimedOut;
impl fmt::Display for GracefulStopTimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the identified core has not exited; force stop may lose unsaved work")
    }
}
impl std::error::Error for GracefulStopTimedOut {}

impl DaemonClient {
    /// Read-only and safe over SSH/relay: no lifecycle authority is involved.
    pub async fn core_release(&self) -> Result<(String, Version)> {
        let (reader, reply) = self.open(Request::CoreInfo { challenge: None }).await?;
        let Reply::CoreInfo { release, .. } = reply else {
            bail!("missing core release information")
        };
        Ok((release, peer_version(&reader)))
    }
}

struct Report {
    release: String,
    version: Version,
    activity: Activity,
    proof: Option<[u8; 32]>,
}
enum Endpoint {
    Absent,
    Legacy(Version),
    Report(Report),
}

async fn probe(socket: &Path, challenge: [u8; 32]) -> Result<Endpoint> {
    let stream = match timeout(Duration::from_secs(3), transport::connect(socket)).await? {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ) =>
        {
            return Ok(Endpoint::Absent);
        }
        Err(e) => return Err(e.into()),
    };
    match exchange(
        Stream::Local(stream),
        Request::CoreInfo {
            challenge: Some(challenge),
        },
    )
    .await
    {
        Ok((
            reader,
            Reply::CoreInfo {
                release,
                activity,
                proof,
            },
        )) => Ok(Endpoint::Report(Report {
            release,
            version: peer_version(&reader),
            activity,
            proof,
        })),
        Ok(_) => bail!("local peer did not return core release information"),
        Err(e) => match rejected_version(&e) {
            Some(version) => Ok(Endpoint::Legacy(version)),
            None => Err(e),
        },
    }
}

impl Report {
    fn verified(&self, auth: &Authority, challenge: &[u8; 32]) -> bool {
        supports_restart(self.version)
            && self.proof.as_ref().is_some_and(|p| {
                auth.verifies(challenge, &self.release, self.version, &self.activity, p)
            })
    }
}

/// Local only. Never starts a daemon, even if no one is listening. Unknown
/// owners, including an old peer which only supports `list`, are not updatable.
pub async fn inspect_local_core(config_path: Option<&Path>) -> Result<LocalCoreStatus> {
    let (config, explicit) = Config::load_for_launch(config_path)?;
    inspect(&config, explicit.is_some()).await
}

async fn inspect(config: &Config, explicit: bool) -> Result<LocalCoreStatus> {
    let mut status = LocalCoreStatus::unverified(config);
    let nonce = managed::challenge()?;
    match probe(&config.socket_path, nonce).await? {
        Endpoint::Absent => {
            if !explicit && !transport::daemon_store_in_use(&config.data_dir)? {
                transport::check_launch_endpoint(&config.socket_path)?;
                // A launcher may already own this endpoint but not have bound
                // its store yet. Never present that window as an empty target.
                let _lease = match transport::try_launch_lease(&config.socket_path) {
                    Ok(lease) => lease,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(status),
                    Err(e) => return Err(e.into()),
                };
                let cfg = config.clone();
                let choice = tokio::task::spawn_blocking(move || resolve(&cfg, None)).await??;
                if choice.as_ref().is_none_or(Binary::managed) {
                    status.management = CoreManagement::Stopped;
                    status.was_stopped = true;
                    status.active_sessions = Some(0);
                }
            }
        }
        Endpoint::Legacy(v) => status.protocol = Some(v),
        Endpoint::Report(r) => {
            if !explicit
                && let Some(auth) = Authority::load(config)?
                && r.verified(&auth, &nonce)
                && auth.control(config, Operation::Probe, [0; 32]).await? == Outcome::Alive
            {
                status.management = CoreManagement::Managed;
                status.confirmed = Some(Confirmed {
                    instance: auth.instance(),
                    fingerprint: r.activity.fingerprint,
                    release: r.release.clone(),
                    protocol: r.version,
                });
            }
            status.active_sessions = Some(r.activity.active_sessions);
            status.active_names = r
                .activity
                .names
                .iter()
                .take(12)
                .map(|name| name.chars().filter(|c| !c.is_control()).take(80).collect())
                .collect();
            status.release = Some(r.release);
            status.protocol = Some(r.version);
        }
    }
    Ok(status)
}

fn next_candidate(dir: &Path) -> Result<Option<(Binary, ReleaseInfo)>> {
    if let Some(staged) = astynomux_updates::staged_desktop_core(dir, env!("CARGO_PKG_VERSION"))? {
        let source = if staged.path == staged.desktop_path.with_file_name(DAEMON) {
            Source::StagedDesktop(staged.desktop_path)
        } else {
            Source::Selected
        };
        return Ok(Some((
            Binary {
                path: staged.path,
                source,
            },
            staged.info,
        )));
    }
    managed_candidate(dir, &env::current_exe()?)
}

/// The managed core a combined restart would select. A staged desktop has
/// its own bundled core and protocol baseline; never compare only to this app.
pub fn next_core_release(config_dir: &Path) -> Result<Option<ReleaseInfo>> {
    Ok(next_candidate(config_dir)?.map(|(_, info)| info))
}

async fn restart_target(scope: &Scope) -> Result<(Binary, ReleaseInfo)> {
    let scope = scope.clone();
    tokio::task::spawn_blocking(move || {
        let (config, explicit) = Config::load_for_launch(Some(&scope.config))?;
        ensure!(
            explicit.is_none(),
            "daemon_binary is explicitly configured; core is not desktop-managed"
        );
        ensure!(
            Scope::from(&config) == scope,
            "local configuration changed; inspect again"
        );
        let (binary, info) = next_candidate(config_dir(&config)?)?
            .context("no selected or bundled managed core binary")?;
        executable(&binary.path).context("selected core is not executable")?;
        Ok((binary, info))
    })
    .await?
}

/// After explicit user consent only. A changed configuration, launch, activity,
/// candidate, or public peer invalidates the confirmation. Success means an
/// authenticated, different managed launch actually serves the selected release.
pub async fn restart_local_core(
    config_path: Option<&Path>,
    observed: &LocalCoreStatus,
    expected_release: &str,
    mode: RestartMode,
) -> Result<LocalCoreStatus> {
    ensure!(
        observed.confirmed.is_some() || observed.was_stopped,
        "unmanaged core cannot be restarted"
    );
    let config = Config::load(config_path)?;
    ensure!(
        observed.scope == Scope::from(&config),
        "local configuration changed; inspect again"
    );
    let (binary, info) = restart_target(&observed.scope).await?;
    ensure!(
        info.version == expected_release,
        "selected core is {}, not {expected_release}; inspect again",
        info.version
    );
    if let Some(old) = &observed.confirmed {
        ensure!(
            !astynomux_updates::is_newer(&old.release, expected_release)?,
            "refusing to downgrade the running core"
        );
    }
    let target_version = Version {
        major: info.protocol_major.into(),
        minor: info.protocol_minor.into(),
    };
    ensure!(
        supports_restart(target_version),
        "selected core protocol {}.{} cannot be verified by this desktop. Restart desktop only first; leave the running core untouched until its shutdown can be confirmed",
        target_version.major,
        target_version.minor
    );
    // Receipt hashes establish which staged executable this is, but not that
    // this OS can still run it. Probe it before stopping the working process.
    let probe_path = binary.path.clone();
    let actual =
        tokio::task::spawn_blocking(move || astynomux_updates::binary_info(&probe_path)).await??;
    ensure!(
        actual == info,
        "verified binary does not report its selected release and protocol"
    );
    let current_target = async || -> Result<()> {
        let (now, report) = restart_target(&observed.scope).await?;
        ensure!(
            now == binary && report == info,
            "core configuration or selection changed; inspect again"
        );
        Ok(())
    };
    if let Some(old) = &observed.confirmed {
        let auth = Authority::load(&config)?
            .filter(|a| a.instance() == old.instance)
            .context("managed core instance changed; inspect again")?;
        let nonce = managed::challenge()?;
        match probe(&config.socket_path, nonce).await {
            Ok(Endpoint::Report(r)) => ensure!(
                r.verified(&auth, &nonce)
                    && r.release == old.release
                    && r.version == old.protocol
                    && r.activity.fingerprint == old.fingerprint,
                "core identity or active sessions changed; inspect and confirm again"
            ),
            Ok(Endpoint::Legacy(_)) => bail!("a different daemon owns the socket; nothing stopped"),
            // A hung or shutting-down child may not answer here. The independent
            // supervisor checks the original fingerprint in the child on graceful
            // stop and permits force only after its own matching timeout.
            Ok(Endpoint::Absent) => {}
            Err(e)
                if e.is::<tokio::time::error::Elapsed>()
                    || e.downcast_ref::<io::Error>().is_some_and(|e| {
                        matches!(
                            e.kind(),
                            io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::BrokenPipe
                        )
                    }) => {}
            Err(e) => return Err(e),
        }
        current_target().await?;
        let op = match mode {
            RestartMode::Graceful => Operation::Graceful,
            RestartMode::Force => Operation::Force,
        };
        match auth.control(&config, op, old.fingerprint).await? {
            Outcome::Exited => {}
            Outcome::Changed => {
                bail!("active work or stop authorization changed; inspect and confirm again")
            }
            Outcome::TimedOut if mode == RestartMode::Graceful => {
                return Err(GracefulStopTimedOut.into());
            }
            other => bail!("could not verify a successful core stop: {other:?}"),
        }
    } else {
        ensure!(
            mode == RestartMode::Graceful && inspect(&config, false).await?.was_stopped,
            "a daemon or launcher appeared; inspect and confirm again"
        );
    }
    ensure_running(
        &config,
        Instant::now() + Duration::from_secs(15),
        || async {
            current_target().await?;
            Ok(binary.launch(&config))
        },
    )
    .await
    .context("starting the selected core")?;
    let replacement = inspect_local_core(Some(&config.config_path)).await?;
    let verified = replacement
        .confirmed
        .as_ref()
        .context("replacement is not a verified managed daemon")?;
    ensure!(
        replacement.scope == observed.scope
            && verified.release == expected_release
            && verified.protocol == target_version
            && observed
                .confirmed
                .as_ref()
                .is_none_or(|old| old.instance != verified.instance),
        "replacement core identity, release or protocol did not match; restart not confirmed"
    );
    Ok(replacement)
}
