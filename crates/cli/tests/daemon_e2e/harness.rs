use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::protocol::{Reply, Request, read_reply, write_request};
use astynomux_core::transport::{self, Stream};
use astynomux_core::{CommandBuilder, Pane, SessionId, Sessions, Size};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{interval, timeout};

const CLI: &str = env!("CARGO_BIN_EXE_astynomux-cli");
pub const DEADLINE: Duration = Duration::from_secs(10);

// Cargo only provides CARGO_BIN_EXE_* for binaries in the package under test.
// Ask it for the selected core artifact rather than guessing a sibling path.
pub(super) fn build_core_target(kind: &str, target: &str) -> Result<PathBuf> {
    let profile_dir = Path::new(CLI).parent().context("CLI profile directory")?;
    let profile = profile_dir.file_name().context("CLI profile name")?;
    let output = std::process::Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["build", "-p", "astynomux-core", kind, target])
        .arg("--target-dir")
        .arg(profile_dir.parent().context("CLI target directory")?)
        .arg("--profile")
        .arg(if profile == "debug" {
            OsStr::new("dev")
        } else {
            profile
        })
        .arg("--message-format=json-render-diagnostics")
        .output()
        .with_context(|| format!("running cargo build for {target}"))?;
    ensure!(
        output.status.success(),
        "building {target} ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let messages = serde_json::Deserializer::from_slice(&output.stdout);
    for message in messages.into_iter::<serde_json::Value>() {
        let message = message?;
        if message["reason"] == "compiler-artifact"
            && message["target"]["name"] == target
            && let Some(exe) = message["executable"].as_str()
        {
            return Ok(PathBuf::from(exe));
        }
    }
    bail!("Cargo did not report the {target} executable")
}

static DAEMON: LazyLock<PathBuf> = LazyLock::new(|| {
    build_core_target("--bin", "astynomux-core").expect("building the daemon integration fixture")
});

pub struct Sandbox {
    dir: TempDir,
    daemon: &'static Path,
}

impl Sandbox {
    pub fn new() -> Result<Self> {
        // A deeply nested macOS TMPDIR can exceed sockaddr_un.sun_path once
        // the default ~/.local/share/astynomux/astynomux.sock suffix is added.
        #[cfg(unix)]
        let base = PathBuf::from("/tmp");
        #[cfg(windows)]
        let base = std::env::temp_dir();
        let mut dir = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            dir.permissions(fs::Permissions::from_mode(0o700));
        }
        Ok(Self {
            dir: dir.prefix("ax-").tempdir_in(base)?,
            daemon: DAEMON.as_path(),
        })
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }
    pub fn config(&self) -> PathBuf {
        self.path("test.toml")
    }
    pub fn socket(&self) -> PathBuf {
        self.path("private/sock")
    }

    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(program);
        // In particular, a test launched from a Git hook must never add or
        // commit to the caller's GIT_DIR/GIT_INDEX_FILE instead of our repo.
        for (key, _) in std::env::vars_os() {
            if key
                .as_encoded_bytes()
                .get(..4)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"GIT_"))
            {
                cmd.env_remove(key);
            }
        }
        cmd.kill_on_drop(true)
            .stdin(Stdio::null())
            .env("HOME", self.dir.path())
            .env("USERPROFILE", self.dir.path())
            .env("XDG_CONFIG_HOME", self.path(".config"))
            .env("ASTYNOMUX_TEST_ROOT", self.dir.path())
            .env("GIT_CONFIG_GLOBAL", self.path("empty.gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        cmd
    }

    pub fn cli(&self) -> Command {
        let mut cmd = self.command(CLI);
        cmd.arg("--config").arg(self.config());
        cmd
    }

    pub fn daemon(&self) -> Command {
        self.command(self.daemon)
    }

    pub async fn git(&self, repo: &Path, args: &[&str]) -> Result<String> {
        success(self.command("git").current_dir(repo).args(args)).await
    }

    pub async fn start(&self, config: Option<&Path>) -> Result<Child> {
        Ok(self.start_logged(config).await?.0)
    }

    /// Also return startup diagnostics emitted before the readiness message.
    pub async fn start_logged(&self, config: Option<&Path>) -> Result<(Child, String)> {
        let mut cmd = self.daemon();
        #[cfg(unix)]
        cmd.env("SHELL", "/bin/sh");
        #[cfg(windows)]
        cmd.env("ComSpec", "cmd.exe");
        if let Some(config) = config {
            cmd.arg("--config").arg(config);
            let repo = self.path("source repo");
            // Simulate launching the daemon from a hook in the original checkout.
            cmd.env("GIT_DIR", repo.join(".git"))
                .env("GIT_INDEX_FILE", repo.join(".git/index"))
                .env("GIT_WORK_TREE", &repo);
        }
        let mut child = cmd.stderr(Stdio::piped()).spawn()?;
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let mut log = String::new();
        timeout(DEADLINE, async {
            while let Some(line) = lines.next_line().await? {
                if line.contains("listening") {
                    return Ok(());
                }
                log.push_str(&line);
                log.push('\n');
            }
            bail!("daemon exited before listening: {log}")
        })
        .await
        .context("daemon did not report listening")??;
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                eprintln!("daemon: {line}");
            }
        });
        Ok((child, log))
    }

    pub async fn create(&self, name: &str, repo: &Path) -> Result<u64> {
        let id = success(
            self.cli()
                .args(["create", name, "--repo"])
                .arg(repo)
                .arg("--")
                .arg(std::env::current_exe()?)
                .args([
                    "--exact",
                    "fixture::pane_program",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ]),
        )
        .await?;
        let id = id.trim_end_matches(['\r', '\n']);
        ensure!(
            id.bytes().all(|b| b.is_ascii_digit()),
            "create output was not a decimal ID: {id:?}"
        );
        Ok(id.parse()?)
    }
}

pub async fn output(cmd: &mut Command) -> Result<Output> {
    timeout(DEADLINE, cmd.output())
        .await
        .with_context(|| format!("timed out: {cmd:?}"))?
        .with_context(|| format!("running {cmd:?}"))
}

pub async fn success(cmd: &mut Command) -> Result<String> {
    let out = output(cmd).await?;
    ensure!(
        out.status.success(),
        "{cmd:?}: {}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

// Poll a *published condition* with a deadline. There is no delay guessed to
// be long enough for a child, a daemon, or a terminal redraw to finish.
pub async fn published(path: &Path) -> Result<String> {
    let mut ticks = interval(Duration::from_millis(10));
    timeout(DEADLINE, async {
        loop {
            match fs::read_to_string(path) {
                Ok(s) => return Ok(s),
                Err(e) if e.kind() == ErrorKind::NotFound => ticks.tick().await,
                Err(e) => return Err(anyhow::Error::from(e)),
            };
        }
    })
    .await
    .with_context(|| format!("fixture did not publish {}", path.display()))?
}

pub async fn connection(socket: &Path, request: &Request) -> Result<BufReader<Stream>> {
    let mut stream = transport::connect(socket).await?;
    write_request(&mut stream, request).await?;
    Ok(BufReader::new(stream))
}

pub async fn finish(stream: &mut BufReader<Stream>, detached: bool) -> Result<()> {
    loop {
        match read_reply(stream).await? {
            Some(Reply::Frame { .. }) => continue,
            Some(Reply::Detached) if detached => break,
            Some(Reply::Ended) if !detached => break,
            other => bail!("unexpected stream termination: {other:?}"),
        }
    }
    ensure!(
        read_reply(stream).await?.is_none(),
        "expected EOF after final event"
    );
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub struct View {
    pub history: Vec<String>,
    pub grid: Vec<String>,
}

// Each real CLI owns a slave terminal. Prompt 2's Sessions/Pane gives the
// test access to the *host* VT's actual scrollback and grid after ANSI paint.
pub struct Client {
    host: Sessions,
    id: SessionId,
}

impl Client {
    pub async fn attach(case: &Sandbox, session: u64, size: Size) -> Result<Self> {
        Self::attach_pane(case, session, None, size).await
    }

    pub async fn attach_pane(
        case: &Sandbox,
        session: u64,
        pane: Option<u64>,
        size: Size,
    ) -> Result<Self> {
        let mut cmd = CommandBuilder::new(CLI);
        cmd.arg("--config");
        cmd.arg(case.config());
        cmd.arg("attach");
        cmd.arg(session.to_string());
        if let Some(pane) = pane {
            cmd.arg(pane.to_string());
        }
        let mut host = Sessions::default();
        let id = host.create(cmd, size).await?;
        Ok(Self { host, id })
    }

    pub fn pane(&self) -> &Pane {
        let session = self.host.get(self.id).unwrap();
        session.pane(session.focused()).unwrap()
    }

    pub fn resize(&mut self, size: Size) -> Result<()> {
        self.host.get_mut(self.id).unwrap().resize(size)
    }

    pub async fn showing(&self, marker: &str) -> Result<View> {
        let pane = self.pane();
        let mut changed = pane.subscribe();
        let view = || {
            pane.with_terminal(|term| View {
                history: (0..term.history_len())
                    .map(|i| term.history_row_text(i).unwrap())
                    .collect(),
                grid: (0..term.size().rows())
                    .map(|i| term.row_text(i).unwrap())
                    .collect(),
            })
        };
        timeout(DEADLINE, async {
            loop {
                let current = view();
                if current.grid.iter().any(|s| s == marker) { return Ok(current); }
                tokio::select! {
                    rev = changed.changed() => rev?,
                    status = pane.wait() => bail!("attach exited {status:?} before {marker:?}: {:?}", view()),
                }
            }
        }).await.with_context(|| format!("attach did not render {marker:?}: {:?}", view()))?
    }
}
