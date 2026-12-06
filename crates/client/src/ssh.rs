//! One authenticated SSH login, with an independent exec channel per daemon connection.

mod channel;
mod trust;

use std::{
    fmt,
    net::{IpAddr, Ipv6Addr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use russh::{
    client,
    keys::{
        self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate,
        agent::{AgentIdentity, client::AgentClient},
        ssh_key::Fingerprint,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{task::spawn_blocking, time::timeout};

use crate::DaemonClient;
use trust::PinFile;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
// Allow time for an agent's confirmation dialog or hardware token touch.
const AUTH_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SshHost {
    pub name: String,
    pub address: String,
    /// Absolute path to a user's key, or None to ask their SSH agent to sign.
    pub identity: Option<PathBuf>,
}

impl SshHost {
    pub fn validate(&self) -> Result<()> {
        self.parse().map(|_| ())
    }

    fn parse(&self) -> Result<Address<'_>> {
        ensure!(
            !self.name.is_empty()
                && self.name.trim() == self.name
                && !self.name.contains(char::is_control),
            "provide a nonblank host name without control characters or surrounding whitespace"
        );
        ensure!(
            self.identity.as_ref().is_none_or(|path| path.is_absolute()),
            "SSH identity must be an absolute key file path"
        );
        Address::parse(&self.address)
    }
}

struct Address<'a> {
    user: Option<&'a str>,
    host: &'a str,
    port: u16,
}

impl<'a> Address<'a> {
    fn parse(address: &'a str) -> Result<Self> {
        ensure!(
            !address.contains(|c: char| c.is_whitespace() || c.is_control()),
            "SSH address must be [user@]host[:port], without spaces"
        );
        let (user, address) = match address.split_once('@') {
            Some((user, address)) => {
                ensure!(
                    !user.is_empty() && !user.contains([':', '/']),
                    "invalid SSH user (passwords and URLs are not supported)"
                );
                (Some(user), address)
            }
            None => (None, address),
        };
        let (host, port) = if let Some(rest) = address.strip_prefix('[') {
            let (host, suffix) = rest.split_once(']').context("unterminated IPv6 address")?;
            host.parse::<Ipv6Addr>()
                .context("invalid bracketed IPv6 address")?;
            (
                host,
                if suffix.is_empty() {
                    None
                } else {
                    Some(
                        suffix
                            .strip_prefix(':')
                            .context("expected :port after IPv6 address")?,
                    )
                },
            )
        } else if address.parse::<Ipv6Addr>().is_ok() {
            (address, None)
        } else {
            let (host, port) = address
                .split_once(':')
                .map_or((address, None), |(h, p)| (h, Some(p)));
            ensure!(
                !host.is_empty()
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
                "invalid SSH hostname; use [IPv6]:port for an IPv6 address with a port"
            );
            (host, port)
        };
        let port = match port {
            Some(p) => {
                ensure!(
                    !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()),
                    "invalid SSH port; expected 1–65535"
                );
                let port: u16 = p.parse().context("invalid SSH port; expected 1–65535")?;
                ensure!(port != 0, "invalid SSH port; expected 1–65535");
                port
            }
            None => 22,
        };
        Ok(Self { user, host, port })
    }
}

#[derive(Debug)]
pub enum SshConnection {
    Ready(DaemonClient),
    Unknown(SshChallenge),
}

/// No live login, authentication request or exec channel is held by a challenge.
#[derive(Debug)]
pub struct SshChallenge {
    pub fingerprint: String,
    observed: Fingerprint,
    pin: PinFile,
    login: Login,
}

impl SshChallenge {
    pub async fn accept(self) -> Result<DaemonClient> {
        let Self {
            observed,
            pin,
            login,
            ..
        } = self;
        let target = login.target.clone();
        async {
            // Recheck exactly the reviewed key, even if the address has changed
            // owners while the user was considering the fingerprint.
            let handle = login.handshake(Some(observed)).await?;
            spawn_blocking(move || pin.install(observed)).await??;
            login.authenticate(handle).await
        }
        .await
        .context(target)
    }
}

/// Perform key exchange before asking for any credentials. Only an explicitly
/// accepted pin can authenticate. A mismatch never becomes another challenge.
pub async fn connect_ssh(host: &SshHost, trust_dir: &Path) -> Result<SshConnection> {
    let address = host
        .parse()
        .with_context(|| format!("SSH host {}", host.name))?;
    let target: Arc<str> = format!("SSH host {} ({})", host.name, host.address).into();
    let login = Login {
        target: target.clone(),
        user: match address.user {
            Some(user) => user.to_owned(),
            None => whoami::username()
                .context("looking up the OS account for SSH")
                .context(target.clone())?,
        },
        host: address
            .host
            .parse::<IpAddr>()
            .map_or_else(|_| address.host.to_ascii_lowercase(), |ip| ip.to_string()),
        port: address.port,
        identity: host.identity.clone(),
    };
    let pin = PinFile::new(trust_dir, &login.host, login.port);
    async {
        let (pin, expected) = spawn_blocking(move || pin.load()).await??;
        match login.handshake(expected).await {
            Ok(handle) => Ok(SshConnection::Ready(login.authenticate(handle).await?)),
            Err(error) => match error.downcast::<Unpinned>() {
                Ok(Unpinned(observed)) => Ok(SshConnection::Unknown(SshChallenge {
                    fingerprint: observed.to_string(),
                    observed,
                    pin,
                    login,
                })),
                Err(error) => Err(error),
            },
        }
    }
    .await
    .context(target)
}

#[derive(Debug)]
struct Login {
    target: Arc<str>,
    user: String,
    host: String,
    port: u16,
    identity: Option<PathBuf>,
}

impl Login {
    async fn handshake(&self, expected: Option<Fingerprint>) -> Result<client::Handle<Verify>> {
        let config = client::Config {
            nodelay: true,
            keepalive_interval: Some(Duration::from_secs(15)),
            // The SSH engine also owns a task during key exchange. Bound it
            // if the caller cancels while a silent peer is holding KEX open.
            inactivity_timeout: Some(Duration::from_secs(120)),
            ..Default::default()
        };
        timeout(
            HANDSHAKE_TIMEOUT,
            client::connect(
                Arc::new(config),
                (self.host.as_str(), self.port),
                Verify(expected),
            ),
        )
        .await
        .context("SSH connection or key exchange timed out")?
        .context("SSH connection and host key verification")
    }

    async fn authenticate(self, mut handle: client::Handle<Verify>) -> Result<DaemonClient> {
        timeout(AUTH_TIMEOUT, async {
            if let Some(path) = self.identity {
                let key = spawn_blocking(move || {
                    keys::load_secret_key(&path, None).with_context(|| {
                        format!(
                            "reading SSH identity {} (load encrypted keys into ssh-agent instead)",
                            path.display()
                        )
                    })
                })
                .await??;
                let hash = if key.algorithm().is_rsa() {
                    Some(
                        rsa_hash(&handle)
                            .await?
                            .context("SSH server does not accept RSA SHA-2 signatures")?,
                    )
                } else {
                    None
                };
                let result = handle
                    .authenticate_publickey(
                        &self.user,
                        PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                    )
                    .await
                    .context("SSH public key authentication")?;
                ensure!(
                    result.success(),
                    "server refused public key authentication for {}",
                    self.user
                );
            } else {
                authenticate_agent(&mut handle, &self.user).await?;
            }
            Ok(DaemonClient::remote(self.target, channel::Session(handle)))
        })
        .await
        .context("SSH public key authentication timed out")?
    }
}

async fn rsa_hash(handle: &client::Handle<Verify>) -> Result<Option<HashAlg>> {
    // If no extension was sent, try SHA-256. Never fall back to SHA-1.
    Ok(handle
        .best_supported_rsa_hash()
        .await?
        .unwrap_or(Some(HashAlg::Sha256)))
}

async fn authenticate_agent(handle: &mut client::Handle<Verify>, user: &str) -> Result<()> {
    #[cfg(unix)]
    let mut agent = AgentClient::connect_env()
        .await
        .context("connecting to ssh-agent via SSH_AUTH_SOCK")?;
    #[cfg(windows)]
    let mut agent = {
        let pipe = std::env::var_os("SSH_AUTH_SOCK")
            .unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".into());
        AgentClient::connect_named_pipe(pipe).await.context("connecting to Windows OpenSSH agent (named pipe; enable the ssh-agent service or select a key file)")?
    };
    if let Some(binding) = handle.agent_session_binding() {
        match agent.bind_session(binding, false).await {
            Ok(()) | Err(keys::Error::AgentFailure) => {} // older agents reject unknown extensions
            Err(e) => return Err(e).context("binding ssh-agent to the verified SSH server"),
        }
    }
    let identities = agent
        .request_identities()
        .await
        .context("listing ssh-agent identities")?;
    ensure!(
        !identities.is_empty(),
        "ssh-agent has no identities; load a key or select a key file"
    );
    let mut rsa = None;
    let mut declined = false;
    for identity in identities {
        let hash = if identity.public_key().algorithm().is_rsa() {
            let supported = match rsa {
                Some(cached) => cached,
                None => *rsa.insert(rsa_hash(handle).await?),
            };
            let Some(hash) = supported else { continue };
            Some(hash)
        } else {
            None
        };
        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                handle
                    .authenticate_publickey_with(user, key, hash, &mut agent)
                    .await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                handle
                    .authenticate_certificate_with(user, certificate, hash, &mut agent)
                    .await
            }
        };
        match result {
            Ok(result) if result.success() => return Ok(()),
            Ok(_) => {}
            Err(russh::AgentAuthError::Key(keys::Error::AgentFailure)) => declined = true,
            Err(error) => return Err(error).context("ssh-agent public key authentication"),
        }
    }
    ensure!(
        !declined,
        "ssh-agent declined to sign for {user} and no other identity authenticated"
    );
    bail!("server refused ssh-agent public key authentication for {user}")
}

#[derive(Debug)]
struct Unpinned(Fingerprint);

impl fmt::Display for Unpinned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unrecognized SSH host key {}", self.0)
    }
}
impl std::error::Error for Unpinned {}

struct Verify(Option<Fingerprint>);

impl client::Handler for Verify {
    type Error = anyhow::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            bail!("expected a pinned SSH host key, not a host certificate");
        };
        let observed = key.fingerprint(HashAlg::Sha256);
        let Some(expected) = self.0 else {
            return Err(Unpinned(observed).into());
        };
        trust::verify(expected, observed)?;
        Ok(true)
    }
}
