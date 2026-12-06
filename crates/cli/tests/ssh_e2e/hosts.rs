use std::{
    fs::{self, OpenOptions},
    net::{Shutdown, TcpStream},
    os::{fd::OwnedFd, unix::fs::symlink},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use astynomux_client::{DaemonClient, SshHost};
use tokio::{
    net::TcpListener,
    process::{Child, Command},
    task::{JoinHandle, JoinSet},
    time::timeout,
};

use super::harness::{DEADLINE, Sandbox, success};

pub struct Node {
    pub case: Sandbox,
    daemon: Child,
}

impl Node {
    pub async fn start() -> Result<Self> {
        let case = Sandbox::new()?;
        fs::write(
            case.config(),
            "data_dir='data'\nsocket_path='private/sock'\n",
        )?;
        let daemon = case.start(Some(&case.config())).await?;
        Ok(Self { case, daemon })
    }

    pub fn local(&self) -> DaemonClient {
        DaemonClient::new(self.case.socket())
    }

    pub async fn acp(&self, name: &str, peer: &Path) -> Result<u64> {
        let id = success(
            self.case
                .cli()
                .args(["create-acp", name, "--cwd"])
                .arg(self.case.path(""))
                .arg("--")
                .arg(peer)
                .arg("--interactive-acp"),
        )
        .await?;
        Ok(id.trim().parse()?)
    }

    pub async fn stop(&mut self) -> Result<()> {
        use rustix::process::{Pid, Signal, kill_process};
        let pid = Pid::from_raw(self.daemon.id().context("daemon exited early")? as i32)
            .context("invalid daemon PID")?;
        kill_process(pid, Signal::TERM)?;
        ensure!(timeout(DEADLINE, self.daemon.wait()).await??.success());
        Ok(())
    }
}

pub async fn key(case: &Sandbox, basename: &str) -> Result<PathBuf> {
    let path = case.path(basename);
    success(
        case.command("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&path),
    )
    .await?;
    Ok(path)
}

async fn fingerprint(case: &Sandbox, key: &Path) -> Result<String> {
    let out = success(
        case.command("ssh-keygen")
            .args(["-E", "sha256", "-lf"])
            .arg(key.with_extension("pub")),
    )
    .await?;
    Ok(out
        .split_whitespace()
        .nth(1)
        .context("missing SHA256 fingerprint")?
        .to_owned())
}

struct Connection(TcpStream);

impl Drop for Connection {
    fn drop(&mut self) {
        // sshd can fork. Close the connection even if one of its children
        // still has a duplicate fd when the server task is cancelled.
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

// Inetd mode needs no privileged port, sshd service, pidfile or system config.
// The listener owns the port continuously, including across a host-key rotation.
// Every accepted TCP connection gets an actual OpenSSH process; dropping the
// task closes the listener and kills/reaps the processes in its JoinSet.
fn serve(listener: Arc<TcpListener>, config: PathBuf, log: PathBuf) -> JoinHandle<Result<()>> {
    tokio::spawn(async move {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                connection = listener.accept() => {
                    let (stream, _) = connection?;
                    let stream = stream.into_std()?;
                    stream.set_nonblocking(false)?;
                    let input = OwnedFd::from(stream.try_clone()?);
                    let output = OwnedFd::from(stream.try_clone()?);
                    let stderr = OpenOptions::new().create(true).append(true).open(&log)?;
                    let mut child = Command::new("/usr/sbin/sshd")
                        .args(["-i", "-e", "-f"]).arg(&config)
                        .stdin(Stdio::from(input)).stdout(Stdio::from(output)).stderr(stderr)
                        .kill_on_drop(true).spawn().context("starting OpenSSH sshd")?;
                    let guard = Connection(stream);
                    clients.spawn(async move {
                        let _guard = guard;
                        child.wait().await
                    });
                }
                Some(status) = clients.join_next(), if !clients.is_empty() => {
                    // Declining an unknown key and rejecting a login intentionally
                    // cause non-successful sshd exits; syscall failures still fail.
                    status??;
                }
            }
        }
    })
}

pub struct Remote {
    // Stop accepting logins before dropping the daemon and its sandbox.
    workers: JoinHandle<Result<()>>,
    listener: Arc<TcpListener>,
    pub node: Node,
    pub host: SshHost,
    pub fingerprints: [String; 2],
}

pub enum Auth {
    Key,
    KeyThenPassword,
}

impl Remote {
    pub async fn start(name: &str, auth: Auth) -> Result<Self> {
        let node = Node::start().await?;
        let case = &node.case;
        let identity = key(case, "identity").await?;
        let user = success(case.command("id").arg("-un")).await?;
        let user = user.trim();
        symlink(
            env!("CARGO_BIN_EXE_astynomux-cli"),
            case.path("astynomux-cli"),
        )?;
        let listener = Arc::new(TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?);
        let addr = listener.local_addr()?;
        let host = SshHost {
            name: name.to_owned(),
            address: format!("{user}@{addr}"),
            identity: Some(identity),
        };
        let (methods, password) = match auth {
            Auth::Key => ("publickey", "no"),
            // Never expose password-only authentication, even on loopback.
            Auth::KeyThenPassword => ("publickey,password", "yes"),
        };
        let mut fingerprints = [String::new(), String::new()];
        for (i, fp) in fingerprints.iter_mut().enumerate() {
            let host_key = key(case, &format!("host{i}")).await?;
            *fp = fingerprint(case, &host_key).await?;
            // All interpolated paths are under /tmp/ax-<alphanumeric>, including
            // the symlink to Cargo's binary. Never run a client-supplied string.
            let root = case.path("");
            let root = root.display();
            let config = case.path(&format!("sshd{i}.conf"));
            fs::write(
                &config,
                format!(
                    "HostKey {host_key}\nAuthorizedKeysFile {root}/identity.pub\nAllowUsers {user}\n\
                 AuthenticationMethods {methods}\nPasswordAuthentication {password}\nKbdInteractiveAuthentication no\n\
                 UsePAM no\nStrictModes no\nDisableForwarding yes\nPermitTTY no\nPermitUserRC no\nLogLevel DEBUG2\n\
                 ForceCommand test \"$SSH_ORIGINAL_COMMAND\" = 'astynomux-cli ssh-stdio' && echo exec >> {root}/exec.log && exec {root}/astynomux-cli --config {root}/test.toml ssh-stdio\n",
                    host_key = host_key.display(),
                ),
            )?;
            success(
                case.command("/usr/sbin/sshd")
                    .args(["-t", "-f"])
                    .arg(&config),
            )
            .await?;
        }
        let workers = serve(
            listener.clone(),
            case.path("sshd0.conf"),
            case.path("sshd.log"),
        );
        Ok(Self {
            workers,
            listener,
            node,
            host,
            fingerprints,
        })
    }

    pub fn server_log(&self) -> Result<String> {
        Ok(fs::read_to_string(self.node.case.path("sshd.log"))?)
    }

    async fn stop_connections(&mut self) -> Result<()> {
        self.workers.abort();
        match (&mut self.workers).await {
            Err(err) if err.is_cancelled() => (),
            other => other??,
        }
        Ok(())
    }

    pub async fn close(mut self) -> Result<()> {
        self.stop_connections().await?;
        self.node.stop().await
    }

    pub async fn restart(&mut self, key_index: usize) -> Result<()> {
        self.stop_connections().await?;
        self.workers = serve(
            self.listener.clone(),
            self.node.case.path(&format!("sshd{key_index}.conf")),
            self.node.case.path("sshd.log"),
        );
        Ok(())
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.workers.abort();
    }
}
