use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;
use tokio::process::Command;

use super::super::{checked, git, run};
use super::{Checkout, os_string};

/// Only changed worktree bytes get materialized as Git blobs. All writable Git
/// state for staging is private; existing blobs/trees are borrowed as alternates.
#[derive(Debug)]
pub(super) struct Snapshot {
    pub checkout: Checkout,
    pub revision: String,
    git_dir: PathBuf,
    dir: TempDir,
}

impl Snapshot {
    pub async fn capture(checkout: &Checkout, revision: &str) -> Result<Self> {
        let paths = checked(git(&checkout.path).args([
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "index",
            "--git-path",
            "objects",
        ]))
        .await?;
        // rev-parse has no NUL-output option. Ask separately when a repository
        // path itself contains a newline (a delimiter in the fast two-path form).
        let paths = paths
            .strip_suffix(b"\n")
            .context("invalid git-path output")?;
        let mut lines = paths.split(|b| *b == b'\n');
        let (index, objects) = match (lines.next(), lines.next(), lines.next()) {
            (Some(index), Some(objects), None) => (
                PathBuf::from(os_string(index)?),
                PathBuf::from(os_string(objects)?),
            ),
            _ => (
                git_path(checkout, "index").await?,
                git_path(checkout, "objects").await?,
            ),
        };
        let git_dir = index
            .parent()
            .context("Git index has no parent")?
            .to_owned();
        let dir = tokio::task::spawn_blocking(move || -> Result<TempDir> {
            let dir = tempfile::Builder::new()
                .prefix("astynomux-diff-")
                .tempdir()?;
            fs::create_dir_all(dir.path().join("objects/info"))?;
            fs::create_dir(dir.path().join("empty"))?;
            // Git's alternates file uses C-quoted paths. Even newlines, non-UTF8
            // bytes and platform path-list separators are data, never delimiters.
            let mut alt =
                io::BufWriter::new(File::create(dir.path().join("objects/info/alternates"))?);
            alt.write_all(b"\"")?;
            for &b in objects.as_os_str().as_encoded_bytes() {
                match b {
                    b' '..=b'~' if !matches!(b, b'"' | b'\\') => alt.write_all(&[b])?,
                    _ => write!(alt, "\\{b:03o}")?,
                }
            }
            alt.write_all(b"\"\n")?;
            alt.flush()?;
            match File::open(&index) {
                Ok(mut source) => {
                    // Copy from a single open inode; a real git add may atomically
                    // replace the source index while this read is in flight.
                    let mut copy = File::create(dir.path().join("index"))?;
                    io::copy(&mut source, &mut copy)?;
                    copy.set_modified(source.metadata()?.modified()?)?; // preserve racy-index detection
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e).context("reading worktree index"),
            }
            Ok(dir)
        })
        .await??;
        let result = Self {
            checkout: checkout.clone(),
            revision: revision.into(),
            git_dir,
            dir,
        };
        // Never resolve conflicts by silently staging conflict-marker text.
        let conflicts = checked(result.command().args(["ls-files", "--unmerged", "-z"])).await?;
        ensure!(
            conflicts.is_empty(),
            "worktree has unmerged index entries; resolve them before reviewing its net diff"
        );
        let mut add = result.command();
        disable_filters(checkout, &mut add).await?;
        checked(add.args(["add", "--all", "--", "."]))
            .await
            .context("reading net worktree changes")?;
        Ok(result)
    }

    fn command(&self) -> Command {
        let mut cmd = git(&self.checkout.path);
        cmd.env("GIT_INDEX_FILE", self.dir.path().join("index"))
            .env("GIT_OBJECT_DIRECTORY", self.dir.path().join("objects"))
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args([
                "-c",
                "core.splitIndex=false",
                "-c",
                "core.untrackedCache=false",
                "-c",
                "submodule.recurse=false",
                "-c",
                "core.ignoreStat=false",
            ]);
        cmd
    }

    pub fn diff(&self) -> Command {
        let mut cmd = self.command();
        // Some Git diff paths optimize cached reads by opening a matching file
        // on disk. Use an empty worktree so even those reads use snapshot blobs
        // (and indexed attributes), never later working bytes or a clean filter.
        let empty = self.dir.path().join("empty");
        cmd.current_dir(&empty)
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", empty)
            .args([
                "diff",
                "--cached",
                "--no-relative",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--submodule=short",
                "--ignore-submodules=dirty",
                "--find-renames",
                "--src-prefix=a/",
                "--dst-prefix=b/",
            ]);
        cmd
    }
}

pub(super) async fn git_path(checkout: &Checkout, name: &str) -> Result<PathBuf> {
    let out = checked(git(&checkout.path).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        name,
    ]))
    .await?;
    Ok(PathBuf::from(os_string(
        out.strip_suffix(b"\n").context("invalid git-path output")?,
    )?))
}

async fn disable_filters(checkout: &Checkout, command: &mut Command) -> Result<()> {
    let keys = run(git(&checkout.path).args([
        "config",
        "--includes",
        "--null",
        "--name-only",
        "--get-regexp",
        r"^filter\..*\.(clean|smudge|process|required)$",
    ]))
    .await?;
    ensure!(
        keys.status.success() || keys.status.code() == Some(1),
        "reading Git filters: {}",
        String::from_utf8_lossy(&keys.stderr).trim()
    );
    let mut count = 0;
    for key in keys.stdout.split(|b| *b == 0).filter(|key| !key.is_empty()) {
        // Keep key/value separate: a driver subsection can itself contain '='.
        let value = if key.ends_with(b".required") {
            "false"
        } else {
            ""
        };
        command
            .env(format!("GIT_CONFIG_KEY_{count}"), os_string(key)?)
            .env(format!("GIT_CONFIG_VALUE_{count}"), value);
        count += 1;
    }
    command.env("GIT_CONFIG_COUNT", count.to_string());
    Ok(())
}
