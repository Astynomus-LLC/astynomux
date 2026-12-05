use super::super::{Checkout, checked, git, run};
use anyhow::{Context, Result, bail, ensure};
use std::path::{Path, PathBuf};

pub(super) struct Remote {
    pub repo: String,
    pub push_block: Option<String>,
}

// Never use the Git URL as a command, API endpoint, credential target, or link.
// Extract two GitHub path components, rejecting userinfo, lookalikes and nonstandard ports.
fn repository(url: &str) -> Result<String> {
    let path = [
        "https://github.com/",
        "https://github.com:443/",
        "ssh://git@github.com/",
        "ssh://git@github.com:22/",
        "git@github.com:",
        "ssh://github.com/",
        "ssh://github.com:22/",
        "github.com:",
    ]
    .iter()
    .find_map(|prefix| {
        url.get(..prefix.len())
            .filter(|s| s.eq_ignore_ascii_case(prefix))
            .map(|_| &url[prefix.len()..])
    })
    .context("Not a supported GitHub.com remote (expected a GitHub HTTPS or SSH repository URL)")?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let (owner, name) = path
        .split_once('/')
        .context("GitHub remote is missing its repository name")?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    ensure!(
        !owner.is_empty()
            && !owner.starts_with('-')
            && !owner.ends_with('-')
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "Invalid GitHub owner in remote URL"
    );
    ensure!(
        !name.is_empty()
            && !matches!(name, "." | "..")
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "Invalid GitHub repository path in remote URL"
    );
    Ok(format!("{owner}/{name}"))
}

fn safe_remote(name: &str) -> bool {
    !name.starts_with('-')
        && name.split('/').all(|c| !matches!(c, "" | "." | ".."))
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
}

async fn setting(path: &Path, key: &str) -> Result<Option<String>> {
    let out = run(git(path).args(["config", "--null", "--get-all", key])).await?;
    if out.status.code() == Some(1) && out.stdout.is_empty() && out.stderr.is_empty() {
        return Ok(None);
    }
    ensure!(
        out.status.success(),
        "Could not read {key}: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let bytes = out
        .stdout
        .strip_suffix(&[0])
        .context("Malformed Git config value")?;
    let value = std::str::from_utf8(bytes)?;
    ensure!(
        !value.contains('\0'),
        "Multiple values for {key}; select a single session remote"
    );
    Ok(Some(value.to_owned()))
}

fn select<'a>(names: &'a str, upstream: Option<&'a str>, push: Option<&'a str>) -> Result<&'a str> {
    let selected = if let Some(configured) = upstream.or(push) {
        configured
    } else if names.lines().any(|n| n == "origin") {
        "origin"
    } else {
        let mut names = names.lines();
        let first = names
            .next()
            .context("No Git remote configured for this session")?;
        ensure!(
            names.next().is_none(),
            "Multiple remotes and no origin; configure the session branch's remote"
        );
        first
    };
    ensure!(
        safe_remote(selected),
        "Session remote is local or has an unsupported name"
    );
    ensure!(
        names.lines().any(|n| n == selected),
        "Session branch points to a missing remote"
    );
    Ok(selected)
}

fn single_repository(bytes: &[u8]) -> Result<String> {
    let text = std::str::from_utf8(bytes)?;
    let mut lines = text.lines();
    let url = lines.next().context("Remote has no URL")?;
    ensure!(
        lines.next().is_none(),
        "Remote has multiple URLs; configure exactly one GitHub repository"
    );
    repository(url)
}

pub(super) async fn resolve(checkout: &Checkout) -> Result<Remote> {
    let path = &checkout.path;
    let upstream = setting(path, &format!("branch.{}.remote", checkout.branch)).await?;
    let push = match setting(path, &format!("branch.{}.pushRemote", checkout.branch)).await? {
        Some(value) => Some(value),
        None => setting(path, "remote.pushDefault").await?,
    };
    let names = checked(git(path).arg("remote")).await?;
    let selected = select(
        std::str::from_utf8(&names)?,
        upstream.as_deref(),
        push.as_deref(),
    )?;
    let raw = setting(path, &format!("remote.{selected}.url"))
        .await?
        .context("Session remote has no repository URL")?;
    let literal = repository(&raw)?;
    let repo = single_repository(
        &checked(git(path).args(["remote", "get-url", "--all", "--", selected])).await?,
    )?;
    ensure!(
        literal.eq_ignore_ascii_case(&repo),
        "Git URL rewrite targets a different repository; configure the GitHub remote explicitly"
    );
    let push_ok = async {
        ensure!(
            push.as_deref().is_none_or(|v| v == selected),
            "Configured push remote differs from the session branch remote"
        );
        if let Some(raw) = setting(path, &format!("remote.{selected}.pushurl")).await? {
            ensure!(
                repository(&raw)?.eq_ignore_ascii_case(&repo),
                "Configured push URL is not this GitHub repository"
            );
        }
        let target = single_repository(
            &checked(git(path).args(["remote", "get-url", "--push", "--all", "--", selected]))
                .await?,
        )?;
        ensure!(
            target.eq_ignore_ascii_case(&repo),
            "Fetch and push URLs target different GitHub repositories"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    Ok(Remote {
        repo,
        push_block: push_ok.err().map(|e| format!("Unsafe push target: {e:#}")),
    })
}

pub(super) fn oid(text: &str) -> Result<&str> {
    ensure!(
        matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit()),
        "Expected a full Git commit ID"
    );
    Ok(text)
}

pub(super) async fn assigned(checkout: &Checkout) -> Result<String> {
    let branch = &checkout.branch;
    ensure!(
        !branch.is_empty() && !branch.starts_with('-'),
        "Invalid assigned branch name"
    );
    let reference = format!("refs/heads/{branch}");
    checked(git(&checkout.path).args(["check-ref-format", &reference]))
        .await
        .context("Invalid assigned branch name")?;
    let head = checked(git(&checkout.path).args(["symbolic-ref", "--quiet", "HEAD"]))
        .await
        .context("Session is not on its assigned branch")?;
    ensure!(
        std::str::from_utf8(&head)?.trim_end_matches(['\r', '\n']) == reference,
        "Session is not on its assigned branch"
    );
    let sha = checked(git(&checkout.path).args([
        "rev-parse",
        "--verify",
        &format!("{reference}^{{commit}}"),
    ]))
    .await?;
    Ok(oid(std::str::from_utf8(&sha)?.trim_end())?.to_owned())
}

pub(super) async fn ancestor(path: &Path, a: &str, b: &str) -> Result<bool> {
    let out = run(git(path).args(["merge-base", "--is-ancestor", oid(a)?, oid(b)?])).await?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("Cannot verify commit ancestry locally; fetch the selected remote and refresh"),
    }
}

pub(super) async fn object_directory(path: &Path) -> Result<PathBuf> {
    let bytes = checked(git(path).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
    ]))
    .await?;
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(std::str::from_utf8(bytes)?.trim_end_matches('\r'));
    ensure!(
        path.is_absolute(),
        "Cannot locate the session's Git object store"
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_literal_github_repository_urls() {
        for url in [
            "https://github.com/Acme/tool.git",
            "git@github.com:Acme/tool",
            "ssh://git@GitHub.com/Acme/tool.git/",
            "ssh://git@github.com:22/Acme/tool",
            "https://github.com:443/Acme/tool",
        ] {
            assert_eq!(repository(url).unwrap(), "Acme/tool");
        }
        for url in [
            "https://github.com.example/o/r",
            "https://github.com@elsewhere/o/r",
            "https://github.com:123/o/r",
            "https://token@github.com/o/r",
            "ssh://evil@github.com/o/r",
            "ext::ssh host",
            "https://github.com/o/a/b",
            "git@github.com:o/../b",
            "https://github.com/o/%2fr",
            "https://github.com/o/r?key=x",
            "https://github.com/-f/r",
            "https://github.com/o/..",
            "git@github.com:o/r\nhelper",
        ] {
            assert!(repository(url).is_err(), "{url}");
        }
        assert!(single_repository(b"https://github.com/a/b\nhttps://github.com/a/b\n").is_err());
    }

    #[test]
    fn never_guesses_between_remotes_or_ignores_bad_configuration() {
        let names = "fork\norigin\n";
        assert_eq!(select(names, Some("fork"), None).unwrap(), "fork");
        assert_eq!(select(names, None, None).unwrap(), "origin");
        assert_eq!(select("upstream\n", None, None).unwrap(), "upstream");
        assert!(select("a\nb\n", None, None).is_err());
        assert!(select(names, Some("missing"), None).is_err());
        assert!(select(names, Some("."), None).is_err());
        assert!(select("--all\n", None, None).is_err());
        assert!(select("foo/../bar\n", None, None).is_err());
    }
}
