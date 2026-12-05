use super::IO_BYTES;
use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Component, Path},
    process::{Child, Command, Stdio},
    sync::{
        LazyLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

// Even a killed primary can be slow to reap (e.g. uninterruptible kernel I/O).
// Never join one on the VM thread. Bound outstanding children, including those
// queued behind a stuck reaper, rather than leaking a thread on each timeout.
struct Slot;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static REAPER: LazyLock<io::Result<mpsc::Sender<(Child, Slot)>>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel::<(Child, Slot)>();
    thread::Builder::new()
        .name("plugin-child-reaper".into())
        .spawn(move || {
            for (mut child, _slot) in rx {
                let _ = child.wait();
            }
        })?;
    Ok(tx)
});
impl Slot {
    fn acquire() -> Result<Self> {
        ACTIVE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < 16).then_some(n + 1)
            })
            .map_err(|_| anyhow!("too many outstanding native children"))?;
        Ok(Self)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    argv: Vec<String>,
    #[serde(default)]
    stdin: String,
}

impl Call {
    pub(super) fn parse(input: Value) -> Result<Self> {
        let call: Self =
            serde_json::from_value(input).map_err(|_| anyhow!("invalid exec request"))?;
        ensure!(
            !call.argv.is_empty() && call.argv.len() <= 64 && !call.argv[0].is_empty(),
            "invalid exec argv"
        );
        ensure!(
            call.argv.iter().all(|s| !s.contains('\0'))
                && call.argv.iter().map(String::len).sum::<usize>() <= 16 * 1024,
            "invalid or oversized exec argv"
        );
        ensure!(call.stdin.len() <= IO_BYTES, "exec stdin too large");
        Ok(call)
    }

    pub(super) fn offline_git(&self) -> bool {
        matches!(self.argv.as_slice(), [git, v] if git == "git" && v == "--version")
            || matches!(self.argv.as_slice(), [git, h, i] if git == "git" && h == "hash-object" && i == "--stdin")
    }

    pub(super) fn run(self, private_root: &Path, deadline: Instant) -> Result<Value> {
        let offline = self.offline_git();
        let program = Path::new(&self.argv[0]);
        let program = if offline {
            // NEVER run a lookalike `git` from PATH, the launch cwd or the package.
            platform::git()?
        } else if program.is_absolute() {
            program.to_owned()
        } else {
            ensure!(
                matches!(
                    (program.components().next(), program.components().nth(1)),
                    (Some(Component::Normal(_)), None)
                ),
                "use a system program name or absolute path"
            );
            platform::system_program(program)?
        };
        platform::check_program(&program)?;
        let mut command = Command::new(program);
        command.env_clear().args(&self.argv[1..]);
        platform::configure(&mut command)?;
        // Never let Git discover the launching repository (including through a
        // gitfile or parent directory), system/user config, filters or helpers.
        // Only the two audited Git invocations ever use this private directory.
        let _empty = if offline {
            let dir = tempfile::tempdir_in(private_root)?;
            let cwd = dir.path().canonicalize()?;
            command
                .current_dir(&cwd)
                .env("HOME", &cwd)
                .env("USERPROFILE", &cwd)
                .env("XDG_CONFIG_HOME", &cwd)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", cwd.join("absent"))
                .env("GIT_ATTR_NOSYSTEM", "1")
                .env("GIT_DIR", "./absent-git-dir")
                .env("GIT_TERMINAL_PROMPT", "0");
            Some(dir)
        } else {
            None
        };
        // Stdin is immutable, bounded and seekable. No writer thread can be
        // stranded on a child (or a descendant) that never consumes the input.
        let stdin = if self.stdin.is_empty() {
            Stdio::null()
        } else {
            let mut tmp = tempfile::NamedTempFile::new_in(private_root)?;
            tmp.write_all(self.stdin.as_bytes())?;
            Stdio::from(File::open(tmp.path())?)
        };
        command
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let reaper = REAPER
            .as_ref()
            .map_err(|_| anyhow!("child supervisor unavailable"))?;
        let slot = Slot::acquire()?;
        ensure!(Instant::now() < deadline, "exec timed out");
        let mut child =
            platform::spawn(&mut command).map_err(|_| anyhow!("failed to start executable"))?;
        let result = platform::start(&child).and_then(|_guard| collect(&mut child, deadline));
        if result.is_err() {
            // collect only reaps the primary after BOTH pipes close. Its pid is
            // still ours on a timeout even if only a descendant holds the pipes.
            platform::terminate(&mut child);
            reaper
                .send((child, slot))
                .map_err(|_| anyhow!("child supervisor unavailable"))?;
        }
        let (code, stdout, stderr) = result?;
        let text = |b| String::from_utf8(b).map_err(|_| anyhow!("exec output is not UTF-8 text"));
        Ok(json!({"code": code, "stdout": text(stdout)?, "stderr": text(stderr)?}))
    }
}

fn collect(child: &mut Child, deadline: Instant) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    platform::prepare(&stdout)?;
    platform::prepare(&stderr)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (mut out_open, mut err_open) = (true, true);
    let mut buf = [0; 8192];
    loop {
        ensure!(Instant::now() < deadline, "exec timed out");
        let prior = out.len() + err.len();
        if out_open {
            out_open = drain(&mut stdout, &mut out, err.len(), &mut buf)?;
        }
        if err_open {
            err_open = drain(&mut stderr, &mut err, out.len(), &mut buf)?;
        }
        if !out_open
            && !err_open
            && let Some(status) = platform::finish(child)?
        {
            return Ok((status.code().unwrap_or(-1), out, err));
        }
        if prior == out.len() + err.len() {
            thread::sleep(
                Duration::from_millis(3).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

fn drain(
    pipe: &mut (impl Read + platform::Pipe),
    out: &mut Vec<u8>,
    other: usize,
    buf: &mut [u8],
) -> Result<bool> {
    match platform::read(pipe, buf) {
        Ok(0) => Ok(false),
        Ok(n) => {
            ensure!(out.len() + other + n <= IO_BYTES, "exec output too large");
            out.extend_from_slice(&buf[..n]);
            Ok(true)
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(true)
        }
        Err(e) => Err(e.into()),
    }
}
