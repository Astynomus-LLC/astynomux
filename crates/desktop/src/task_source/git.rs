//! Local CLI adapter for the task surface; the daemon takes over in Phase 5.
mod basis;
mod snapshot;
#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{Checkout, checked};
use snapshot::Snapshot;

pub(crate) use basis::base;

#[derive(Clone, Debug)]
pub(crate) struct Base {
    pub label: String,
    pub revision: String,
    pub branch: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Diff {
    pub base: Base,
    pub files: Vec<FileChange>,
}

#[derive(Clone, Debug)]
pub(crate) struct FileChange {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub added: Option<usize>,
    pub removed: Option<usize>,
    // Most names are UTF-8 and need no separate native representation.
    native: Option<OsString>,
    old_native: Option<OsString>,
    snapshot: Arc<Snapshot>,
}

pub(crate) async fn diff(checkout: &Checkout, base: Base) -> Result<Diff> {
    basis::verify_checkout(checkout).await?;
    let snapshot = Arc::new(Snapshot::capture(checkout, &base.revision).await?);
    let records = checked(
        snapshot
            .diff()
            .args(["--raw", "--numstat", "-z", &base.revision, "--"]),
    )
    .await?;
    Ok(Diff {
        files: parse(&records, &snapshot)?,
        base,
    })
}

fn os_string(bytes: &[u8]) -> Result<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(OsStr::from_bytes(bytes).into())
    }
    #[cfg(not(unix))]
    {
        Ok(std::str::from_utf8(bytes)
            .context("Git returned a non-Unicode path")?
            .into())
    }
}

fn name(bytes: &[u8]) -> Result<(String, Option<OsString>)> {
    ensure!(!bytes.is_empty(), "empty Git path");
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok((s.into(), None)),
        Err(_) => Ok((bytes.escape_ascii().to_string(), Some(os_string(bytes)?))),
    }
}

fn count(bytes: &[u8]) -> Result<Option<usize>> {
    if bytes == b"-" {
        return Ok(None);
    }
    Ok(Some(std::str::from_utf8(bytes)?.parse()?))
}

fn parse(records: &[u8], snapshot: &Arc<Snapshot>) -> Result<Vec<FileChange>> {
    // One Git invocation: its raw section gives mode/status, then its numstat section
    // gives both counts in the same diff-queue order. Only the latter's first two
    // tabs are delimiters. Renames carry two separate NUL-terminated path fields.
    if records.is_empty() {
        return Ok(Vec::new());
    }
    let mut fields = records
        .strip_suffix(&[0])
        .context("unterminated Git diff record")?
        .split(|b| *b == 0)
        .peekable();
    let mut raw = Vec::new();
    while fields.peek().is_some_and(|s| s.starts_with(b":")) {
        let header = std::str::from_utf8(fields.next().unwrap())?;
        let mut parts = header[1..].split_ascii_whitespace();
        let before = parts.next().context("missing Git file mode")?;
        let after = parts.next().context("missing Git file mode")?;
        let status = parts.nth(2).context("missing Git file status")?;
        let first = fields.next().context("missing Git path")?;
        let (status, old, current) = match status.as_bytes().first() {
            Some(b'R') => (
                "Renamed",
                Some(first),
                fields.next().context("missing rename target")?,
            ),
            Some(b'A') => ("Added", None, first),
            Some(b'D') => ("Deleted", None, first),
            Some(b'T') => ("Type changed", None, first),
            Some(b'M') => (
                if before == after {
                    "Modified"
                } else {
                    "Mode changed"
                },
                None,
                first,
            ),
            _ => bail!("unexpected Git diff status: {status}"),
        };
        raw.push((status, old, current));
    }
    let mut files = Vec::with_capacity(raw.len());
    for (status, old, current) in raw {
        let stat = fields.next().context("missing Git diff statistics")?;
        let mut cols = stat.splitn(3, |b| *b == b'\t');
        let added = count(cols.next().unwrap())?;
        let removed = count(cols.next().context("missing Git removal count")?)?;
        let path = cols.next().context("missing Git numstat path")?;
        if let Some(old) = old {
            ensure!(
                path.is_empty() && fields.next() == Some(old) && fields.next() == Some(current),
                "Git rename and numstat paths disagree"
            );
        } else {
            ensure!(path == current, "Git status and numstat paths disagree");
        }
        let (path, native) = name(current)?;
        let (old_path, old_native) = match old {
            Some(old) => {
                let (s, os) = name(old)?;
                (Some(s), os)
            }
            None => (None, None),
        };
        files.push(FileChange {
            path,
            old_path,
            status: status.into(),
            added,
            removed,
            native,
            old_native,
            snapshot: Arc::clone(snapshot),
        });
    }
    ensure!(
        fields.next().is_none(),
        "unexpected trailing Git diff records"
    );
    Ok(files)
}

pub(crate) async fn patch(checkout: &Checkout, base: &Base, file: &FileChange) -> Result<String> {
    ensure!(
        &file.snapshot.checkout == checkout && file.snapshot.revision == base.revision,
        "selected file belongs to a different diff"
    );
    basis::verify_checkout(checkout).await?;
    let mut cmd = file.snapshot.diff();
    cmd.args(["--patch", "--unified=3", &base.revision, "--"]);
    if let Some(old) = &file.old_path {
        cmd.arg(
            file.old_native
                .as_deref()
                .unwrap_or_else(|| OsStr::new(old)),
        );
    }
    cmd.arg(
        file.native
            .as_deref()
            .unwrap_or_else(|| OsStr::new(&file.path)),
    );
    bounded_patch(cmd).await
}

const PATCH_LIMIT: usize = 256 * 1024;

async fn bounded_patch(mut command: Command) -> Result<String> {
    // Do not use output() and truncate afterwards: a selected generated file can
    // have gigabytes of patch text. Dropping the child on overflow/timeout kills it.
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("starting git diff")?;
    let mut stdout = child.stdout.take().unwrap().take(PATCH_LIMIT as u64 + 1);
    let mut stderr = child.stderr.take().unwrap().take(16 * 1024);
    let mut buf = Vec::new();
    let mut errors = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        let (out, err) = tokio::join!(
            async {
                stdout.read_to_end(&mut buf).await?;
                drop(stdout); // SIGPIPE a writer even if it races the explicit kill below.
                if buf.len() > PATCH_LIMIT {
                    let _ = child.start_kill();
                }
                child.wait().await
            },
            async {
                stderr.read_to_end(&mut errors).await?;
                drop(stderr);
                std::io::Result::Ok(())
            }
        );
        err?;
        let status = out?;
        if buf.len() > PATCH_LIMIT {
            buf.truncate(PATCH_LIMIT);
            buf.extend_from_slice(b"\n[patch truncated at 256 KiB]\n");
        } else {
            ensure!(
                status.success(),
                "git diff ({status}): {}",
                String::from_utf8_lossy(&errors).trim()
            );
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    })
    .await
    .context("git diff timed out")?
}
