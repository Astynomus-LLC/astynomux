//! Local host boundary. In Phase 5 these operations must run on the daemon's
//! host; a remote session's worktree path is not a path on the client machine.
pub(crate) mod git;
pub(crate) mod github;

use std::{
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{process::Command, time::timeout};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Checkout {
    pub path: PathBuf,
    pub branch: String,
}

/// Reading a linked worktree must not inherit the shell's index, cwd override,
/// hooks or pager; nor may a partial clone fetch missing objects on inspection.
fn git(path: &Path) -> Command {
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key
            .as_encoded_bytes()
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"GIT_"))
        {
            cmd.env_remove(key);
        }
    }
    if let Some(parent) = path.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    cmd.current_dir(path)
        .args([
            "--no-pager",
            "-c",
            if cfg!(windows) {
                "core.hooksPath=NUL"
            } else {
                "core.hooksPath=/dev/null"
            },
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
        ])
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    cmd
}

async fn run(cmd: &mut Command) -> Result<Output> {
    // Never format the command: Git transport credentials can be in its env.
    let tool = cmd.as_std().get_program().to_string_lossy().into_owned();
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    timeout(Duration::from_secs(45), cmd.kill_on_drop(true).output())
        .await
        .with_context(|| format!("{tool} timed out"))?
        .with_context(|| format!("could not run {tool}"))
}

async fn checked(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = run(cmd).await?;
    if !out.status.success() {
        bail!(
            "{} ({}): {}",
            cmd.as_std().get_program().to_string_lossy(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}
