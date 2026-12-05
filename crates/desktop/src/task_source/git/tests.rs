use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use tempfile::TempDir;

use super::super::git as local_git;
use super::*;

async fn cmd(repo: &Path, args: &[&str]) -> Vec<u8> {
    checked(
        local_git(repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "tag.gpgSign=false",
            ])
            .args(args),
    )
    .await
    .unwrap()
}

struct Repo {
    _dir: TempDir,
    repo: PathBuf,
    topic: Checkout,
    fork: String,
}

impl Repo {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("source repo");
        let work = dir.path().join("session checkout");
        fs::create_dir(&repo).unwrap();
        cmd(&repo, &["init", "-b", "main"]).await;
        cmd(&repo, &["config", "core.logAllRefUpdates", "true"]).await;
        fs::write(repo.join("tracked"), "first\n").unwrap();
        fs::write(repo.join("rename me"), "preserve my contents\n").unwrap();
        fs::write(repo.join(".gitignore"), "*.ignored\n").unwrap();
        cmd(&repo, &["add", "."]).await;
        cmd(&repo, &["commit", "-m", "initial"]).await;
        cmd(&repo, &["switch", "-c", "release"]).await;
        fs::write(repo.join("release-only"), "existing release work\n").unwrap();
        cmd(&repo, &["add", "."]).await;
        cmd(&repo, &["commit", "-m", "release diverges from default"]).await;
        let fork = String::from_utf8(cmd(&repo, &["rev-parse", "HEAD"]).await)
            .unwrap()
            .trim_end()
            .into();
        // Exactly how core creates the session (no protocol base-branch field).
        cmd(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "session",
                "--",
                work.to_str().unwrap(),
                "HEAD",
            ],
        )
        .await;
        let topic = Checkout {
            path: work,
            branch: "session".into(),
        };
        Self {
            _dir: dir,
            repo,
            topic,
            fork,
        }
    }

    async fn diff(&self) -> Result<Diff> {
        diff(&self.topic, base(&self.topic).await?).await
    }
}

fn file<'a>(d: &'a Diff, name: &str) -> &'a FileChange {
    d.files
        .iter()
        .find(|f| f.path == name)
        .unwrap_or_else(|| panic!("missing {name} in {:?}", d.files))
}

#[tokio::test]
async fn diverged_release_and_dirty_linked_checkout_have_one_net_diff() -> Result<()> {
    let r = Repo::new().await;
    let wt = &r.topic.path;
    assert!(r.diff().await?.files.is_empty());
    fs::write(r.repo.join("base-later"), "not topic work\n")?;
    cmd(&r.repo, &["add", "."]).await;
    cmd(&r.repo, &["commit", "-m", "advance release"]).await;
    fs::write(wt.join("committed"), "topic commit\n")?;
    cmd(wt, &["add", "committed"]).await;
    cmd(wt, &["commit", "-m", "topic diverges"]).await;
    // Publishing the session branch must not erase its committed changes.
    cmd(wt, &["update-ref", "refs/remotes/origin/session", "HEAD"]).await;
    cmd(wt, &["update-ref", "refs/remotes/origin/main", "main"]).await;
    cmd(
        wt,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    )
    .await;
    fs::write(wt.join("tracked"), "staged but replaced\n")?;
    fs::write(wt.join("staged"), "index addition\n")?;
    cmd(wt, &["add", "tracked", "staged"]).await;
    fs::write(wt.join("tracked"), "first\nlast\n")?;
    fs::write(wt.join("notes with spaces"), "visible\n")?;
    fs::write(wt.join("secret.ignored"), "never show\n")?;
    fs::write(wt.join("binary"), [0, 255, 11, 0])?;
    fs::rename(wt.join("rename me"), wt.join("renamed file"))?;
    let index = snapshot::git_path(&r.topic, "index").await?;
    let original = fs::read(&index)?;
    let original_refs = cmd(wt, &["show-ref"]).await;
    let d = r.diff().await?;
    assert_eq!(d.base.branch.as_deref(), Some("release"));
    assert_eq!(d.base.revision, r.fork);
    let mut names: Vec<_> = d.files.iter().map(|f| f.path.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "binary",
            "committed",
            "notes with spaces",
            "renamed file",
            "staged",
            "tracked"
        ]
    );
    assert_eq!(
        (file(&d, "binary").added, file(&d, "binary").removed),
        (None, None)
    );
    assert_eq!(
        file(&d, "renamed file").old_path.as_deref(),
        Some("rename me")
    );
    assert_eq!(file(&d, "renamed file").status, "Renamed");
    assert_eq!(
        (file(&d, "tracked").added, file(&d, "tracked").removed),
        (Some(1), Some(0))
    );
    fs::write(wt.join("tracked"), "changed after listing\n")?;
    let p = patch(&r.topic, &d.base, file(&d, "tracked")).await?;
    assert!(
        p.contains("@@")
            && p.contains("+last\n")
            && !p.contains("staged but replaced")
            && !p.contains("changed after listing")
    );
    assert!(
        patch(&r.topic, &d.base, file(&d, "binary"))
            .await?
            .contains("Binary files")
    );
    assert!(
        patch(&r.topic, &d.base, file(&d, "renamed file"))
            .await?
            .contains("rename from rename me")
    );
    assert_eq!(fs::read(index)?, original);
    assert_eq!(cmd(wt, &["show-ref"]).await, original_refs);
    assert_eq!(
        fs::read_to_string(wt.join("tracked"))?,
        "changed after listing\n"
    );
    Ok(())
}

#[tokio::test]
async fn canceling_staged_changes_are_clean_even_for_binary() -> Result<()> {
    let r = Repo::new().await;
    let wt = &r.topic.path;
    fs::write(wt.join("tracked"), [0, 255])?;
    cmd(wt, &["add", "tracked"]).await;
    fs::write(wt.join("tracked"), "first\n")?;
    cmd(wt, &["rm", "--cached", "release-only"]).await;
    assert!(r.diff().await?.files.is_empty());
    Ok(())
}

#[tokio::test]
async fn ambiguous_fork_keeps_commits_but_no_pr_target() -> Result<()> {
    let r = Repo::new().await;
    let wt = &r.topic.path;
    cmd(&r.repo, &["branch", "other-release", "release"]).await;
    fs::write(wt.join("feature"), "feature\n")?;
    cmd(wt, &["add", "feature"]).await;
    cmd(wt, &["commit", "-m", "feature"]).await;
    let d = r.diff().await?;
    assert!(d.base.branch.is_none() && d.base.label.contains("branch.session.gh-merge-base"));
    assert_eq!(d.base.revision, r.fork);
    assert_eq!(file(&d, "feature").added, Some(1));
    cmd(
        wt,
        &["config", "branch.session.gh-merge-base", "other-release"],
    )
    .await;
    assert_eq!(
        base(&r.topic).await?.branch.as_deref(),
        Some("other-release")
    );
    cmd(
        wt,
        &["config", "branch.session.gh-merge-base", "does-not-exist"],
    )
    .await;
    assert!(
        base(&r.topic)
            .await
            .unwrap_err()
            .to_string()
            .contains("does-not-exist")
    );
    cmd(wt, &["config", "branch.session.gh-merge-base", "session"]).await;
    assert!(base(&r.topic).await.is_err());
    cmd(wt, &["switch", "--detach"]).await;
    assert!(patch(&r.topic, &d.base, file(&d, "feature")).await.is_err());
    assert!(base(&r.topic).await.is_err());
    Ok(())
}

#[tokio::test]
async fn deleted_named_base_is_not_silently_replaced_with_a_different_branch() -> Result<()> {
    let r = Repo::new().await;
    let path = r._dir.path().join("named fork");
    cmd(
        &r.repo,
        &[
            "worktree",
            "add",
            "-b",
            "named-topic",
            "--",
            path.to_str().unwrap(),
            "release",
        ],
    )
    .await;
    let named = Checkout {
        path,
        branch: "named-topic".into(),
    };
    assert_eq!(base(&named).await?.branch.as_deref(), Some("release"));
    cmd(&r.repo, &["switch", "main"]).await;
    cmd(&r.repo, &["branch", "-D", "release"]).await;
    // The remaining 'session' ref points at exactly the same commit.
    let b = base(&named).await?;
    assert_eq!(b.revision, r.fork);
    assert!(b.branch.is_none());
    Ok(())
}

#[tokio::test]
async fn linked_head_creation_keeps_fork_after_branch_log_expires() -> Result<()> {
    let r = Repo::new().await;
    let wt = &r.topic.path;
    fs::write(wt.join("survives"), "session work\n")?;
    cmd(wt, &["add", "survives"]).await;
    cmd(wt, &["commit", "-m", "session advance"]).await;
    cmd(
        wt,
        &["reflog", "expire", "--expire=all", "refs/heads/session"],
    )
    .await;
    let d = r.diff().await?;
    assert_eq!(d.base.revision, r.fork);
    assert_eq!(file(&d, "survives").added, Some(1));
    let wrong = Checkout {
        path: wt.clone(),
        branch: "release".into(),
    };
    assert!(
        base(&wrong)
            .await
            .unwrap_err()
            .to_string()
            .contains("assigned branch")
    );
    Ok(())
}

#[tokio::test]
async fn no_creation_evidence_requires_a_different_upstream_or_explicit_base() -> Result<()> {
    let r = Repo::new().await;
    let wt = &r.topic.path;
    cmd(wt, &["reflog", "expire", "--expire=all", "--all"]).await;
    cmd(
        wt,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/local-fixture",
        ],
    )
    .await;
    cmd(wt, &["update-ref", "refs/remotes/origin/session", "HEAD"]).await;
    cmd(wt, &["branch", "--set-upstream-to=origin/session"]).await;
    assert!(
        base(&r.topic)
            .await
            .unwrap_err()
            .to_string()
            .contains("branch.session.gh-merge-base")
    );
    cmd(wt, &["branch", "--set-upstream-to=release"]).await;
    assert_eq!(base(&r.topic).await?.branch.as_deref(), Some("release"));
    Ok(())
}

#[tokio::test]
async fn attributes_cannot_execute_filters_external_diff_or_textconv() -> Result<()> {
    let r = Repo::new().await;
    let wt = &r.topic.path;
    fs::write(
        wt.join(".gitattributes"),
        "*.guard filter=guard diff=guard\n",
    )?;
    for k in [
        "filter.guard.clean",
        "filter.guard.process",
        "diff.guard.command",
        "diff.guard.textconv",
    ] {
        cmd(wt, &["config", k, "astynomux-nonexistent-forbidden-helper"]).await;
    }
    cmd(wt, &["config", "filter.guard.required", "true"]).await;
    fs::write(wt.join("probe.guard"), "plain bytes\n")?;
    let d = r.diff().await?;
    let f = file(&d, "probe.guard");
    assert_eq!(f.added, Some(1));
    assert!(patch(&r.topic, &d.base, f).await?.contains("+plain bytes"));
    Ok(())
}

#[tokio::test]
async fn generated_file_patch_is_bounded_and_marked() -> Result<()> {
    let r = Repo::new().await;
    fs::write(
        r.topic.path.join("generated"),
        "generated line\n".repeat(PATCH_LIMIT / 10),
    )?;
    let d = r.diff().await?;
    let p = patch(&r.topic, &d.base, file(&d, "generated")).await?;
    assert!(p.ends_with("[patch truncated at 256 KiB]\n"));
    assert!(p.len() < PATCH_LIMIT + 64);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn literal_paths_mode_and_non_utf8_names_are_selectable() -> Result<()> {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let r = Repo::new().await;
    let wt = &r.topic.path;
    cmd(wt, &["config", "core.filemode", "true"]).await;
    let odd = ":(exclude)*\twith\ncontrol";
    fs::write(wt.join(odd), "literal\n")?;
    // APFS does not allow non-UTF-8 directory entries. Git trees do. Put
    // such a path in the base without checking it out, then select its deletion.
    let blob = String::from_utf8(cmd(&r.repo, &["rev-parse", "HEAD:tracked"]).await)?;
    checked(
        local_git(&r.repo)
            .args([
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                blob.trim_end(),
            ])
            .arg(OsStr::from_bytes(b"invalid\xff")),
    )
    .await?;
    cmd(&r.repo, &["commit", "-m", "base with native pathname"]).await;
    cmd(wt, &["update-ref", "refs/heads/session", "release"]).await;
    fs::set_permissions(wt.join("tracked"), fs::Permissions::from_mode(0o755))?;
    let d = r.diff().await?;
    let mode = file(&d, "tracked");
    assert_eq!(mode.status, "Mode changed");
    assert!(
        patch(&r.topic, &d.base, mode)
            .await?
            .contains("new mode 100755")
    );
    let p = patch(&r.topic, &d.base, file(&d, odd)).await?;
    assert!(p.contains("+literal") && !p.contains("-first"));
    let native = d.files.iter().find(|f| f.native.is_some()).unwrap();
    assert_eq!(native.status, "Deleted");
    assert!(patch(&r.topic, &d.base, native).await?.contains("-first"));
    Ok(())
}
