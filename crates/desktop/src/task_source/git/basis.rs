use std::collections::BTreeSet;
use std::io::{self, BufRead, Read};

use anyhow::{Context, Result, bail, ensure};

use super::super::{checked, git, run};
use super::{Base, Checkout, snapshot::git_path};

pub(super) async fn verify_checkout(c: &Checkout) -> Result<()> {
    ensure!(
        c.path.is_absolute(),
        "session worktree is not an absolute path"
    );
    let location =
        checked(git(&c.path).args(["rev-parse", "--is-inside-work-tree", "--show-prefix"])).await?;
    ensure!(
        location == b"true\n\n",
        "session path is not a Git worktree root"
    );
    let actual = checked(git(&c.path).args(["symbolic-ref", "--quiet", "HEAD"]))
        .await
        .context("session worktree has no checked-out branch")?;
    ensure!(
        actual.strip_suffix(b"\n") == Some(format!("refs/heads/{}", c.branch).as_bytes()),
        "worktree is not on its assigned branch {}",
        c.branch
    );
    Ok(())
}

struct Branch {
    full: String,
    name: String,
    tip: String,
    upstream: String,
}

async fn branches(c: &Checkout, contains: Option<&str>) -> Result<Vec<Branch>> {
    let mut cmd = git(&c.path);
    cmd.args([
        "for-each-ref",
        "--format=%(refname)%09%(objectname)%09%(symref)%09%(upstream)",
    ]);
    if let Some(hash) = contains {
        cmd.args(["--contains", hash]);
    }
    let out = checked(cmd.args(["refs/heads/", "refs/remotes/"])).await?;
    let mut refs = Vec::new();
    for line in std::str::from_utf8(&out)?.lines() {
        let mut parts = line.split('\t');
        let full = parts.next().unwrap();
        let tip = parts.next().context("missing Git object name")?;
        let sym = parts.next().context("missing Git ref type")?;
        let upstream = parts.next().context("missing upstream field")?;
        if !sym.is_empty() {
            continue;
        } // origin/HEAD is a hint, never a branch of its own
        let name = full
            .strip_prefix("refs/heads/")
            .or_else(|| {
                full.strip_prefix("refs/remotes/")?
                    .split_once('/')
                    .map(|(_, n)| n)
            })
            .context("unexpected Git branch ref")?;
        refs.push(Branch {
            full: full.into(),
            tip: tip.into(),
            name: name.into(),
            upstream: upstream.into(),
        });
    }
    Ok(refs)
}

fn named<'a>(refs: &'a [Branch], value: &str) -> Option<&'a Branch> {
    let local = format!("refs/heads/{value}");
    if let Some(r) = refs.iter().find(|r| r.full == value || r.full == local) {
        return Some(r);
    }
    let qualified = format!("refs/remotes/{value}");
    if let Some(r) = refs.iter().find(|r| r.full == qualified) {
        return Some(r);
    }
    // An unqualified remote-only name is useful, but only with a unique ref.
    let mut matches = refs.iter().filter(|r| r.name == value);
    let r = matches.next()?;
    matches.next().is_none().then_some(r)
}

async fn named_base(c: &Checkout, r: &Branch, head: &str) -> Result<Base> {
    ensure!(
        r.name != c.branch,
        "base cannot be the session branch or its same-name tracking branch"
    );
    let result = checked(git(&c.path).args(["merge-base", "--all", &r.tip, head]))
        .await
        .with_context(|| format!("no common commit with {}", r.name))?;
    let mut lines = std::str::from_utf8(&result)?.lines();
    let revision = lines.next().context("empty merge base")?.to_owned();
    ensure!(
        lines.next().is_none(),
        "multiple merge bases with {}",
        r.name
    );
    Ok(Base {
        label: r.name.clone(),
        revision,
        branch: Some(r.name.clone()),
    })
}

fn hint(c: &Checkout) -> String {
    format!("set branch.{}.gh-merge-base to the base branch", c.branch)
}

async fn ancestor(c: &Checkout, older: &str, newer: &str) -> Result<bool> {
    let out = run(git(&c.path).args(["merge-base", "--is-ancestor", older, newer])).await?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "checking fork ancestry: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

async fn reflog(c: &Checkout, reference: &str, grep: &str, format: &str) -> Result<String> {
    let out = checked(git(&c.path).args([
        "reflog",
        "show",
        "--no-show-signature",
        "-1",
        grep,
        format,
        reference,
        "--",
    ]))
    .await?;
    Ok(String::from_utf8(out)?)
}

async fn creation(c: &Checkout, topic: &str) -> Result<Option<(String, String)>> {
    let record = reflog(
        c,
        topic,
        "--grep-reflog=^branch: Created from ",
        "--format=%H%x09%gs",
    )
    .await?;
    if let Some((hash, from)) = record.trim_end().split_once("\tbranch: Created from ") {
        return Ok(Some((hash.into(), from.into())));
    }
    // File-backed Git also keeps a linked worktree's own initial HEAD record.
    // Never mistake an expired reflog's oldest surviving reset for creation:
    // require a null predecessor, no subject, and no later checkout switch.
    let path = git_path(c, "logs/HEAD").await?;
    let first = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut line = Vec::new();
        io::BufReader::new(file.take(16 * 1024)).read_until(b'\n', &mut line)?;
        let Some(line) = line.strip_suffix(b"\n") else {
            return Ok(None);
        };
        let (meta, subject) = match line.iter().position(|b| *b == b'\t') {
            Some(n) => (&line[..n], &line[n + 1..]),
            None => (line, &[][..]),
        };
        if !subject.is_empty() {
            return Ok(None);
        }
        let mut fields = meta.split(|b| *b == b' ');
        let old = fields.next().unwrap();
        let new = fields.next().unwrap_or_default();
        if matches!(old.len(), 40 | 64)
            && old.iter().all(|b| *b == b'0')
            && new.len() == old.len()
            && new.iter().all(u8::is_ascii_hexdigit)
        {
            Ok(Some(std::str::from_utf8(new)?.into()))
        } else {
            Ok(None)
        }
    })
    .await??;
    if let Some(hash) = first
        && reflog(
            c,
            "HEAD",
            "--grep-reflog=^checkout: moving from ",
            "--format=%H",
        )
        .await?
        .is_empty()
    {
        return Ok(Some((hash, "HEAD".into())));
    }
    Ok(None)
}

pub(crate) async fn base(c: &Checkout) -> Result<Base> {
    verify_checkout(c).await?;
    let topic = format!("refs/heads/{}", c.branch);
    let refs = branches(c, None).await?;
    let head = refs
        .iter()
        .find(|r| r.full == topic)
        .context("session branch has no commit")?;
    let key = format!("branch.{}.gh-merge-base", c.branch);
    let explicit = run(git(&c.path).args(["config", "--get", &key])).await?;
    if explicit.status.success() {
        let name = std::str::from_utf8(&explicit.stdout)?.trim_end();
        let r = named(&refs, name).with_context(|| {
            format!("{key} does not identify a unique local or remote-tracking branch: {name}")
        })?;
        return named_base(c, r, &head.tip)
            .await
            .with_context(|| format!("invalid {key} ({name})"));
    }
    ensure!(
        explicit.status.code() == Some(1),
        "reading {key}: {}",
        String::from_utf8_lossy(&explicit.stderr).trim()
    );
    let upstream = refs
        .iter()
        .find(|r| r.full == head.upstream && r.name != c.branch);
    let Some((fork, source)) = creation(c, &topic).await? else {
        // A configured *different* upstream is explicit evidence of intent. A
        // same-name tracking branch, origin/HEAD, 'main', and HEAD~1 are not.
        if let Some(r) = upstream {
            return named_base(c, r, &head.tip).await;
        }
        bail!("no recorded branch fork; {}", hint(c));
    };
    let unnamed = source == "HEAD" || source.eq_ignore_ascii_case(&fork);
    if !unnamed && let Some(r) = named(&refs, &source).filter(|r| r.name != c.branch) {
        return named_base(c, r, &head.tip).await;
    }
    ensure!(
        ancestor(c, &fork, &head.tip).await?,
        "recorded fork is no longer an ancestor; {}",
        hint(c)
    );
    let fork_only = || Base {
        label: format!("fork {} · {}", &fork[..12], hint(c)),
        revision: fork.clone(),
        branch: None,
    };
    // A recorded named source that has since vanished is *not* evidence that
    // some other remaining branch containing that commit was the base.
    if !unnamed {
        return Ok(fork_only());
    }
    let containing = branches(c, Some(&fork)).await?;
    let candidates: Vec<_> = containing.iter().filter(|r| r.name != c.branch).collect();
    let names: BTreeSet<_> = candidates.iter().map(|r| &r.name).collect();
    let candidate = upstream
        .filter(|r| candidates.iter().any(|a| a.full == r.full))
        .or_else(|| {
            if names.len() == 1 {
                named(&containing, names.first()?)
            } else {
                None
            }
        });
    if let Some(r) = candidate {
        // Containment alone is too weak: the only remaining branch could have
        // incorporated the original base much later. Require that it actually
        // pointed at the fork, now or in its own reflog.
        let witnessed = if r.tip == fork {
            true
        } else {
            let log = checked(git(&c.path).args([
                "reflog",
                "show",
                "--no-show-signature",
                "--format=%H",
                &r.full,
                "--",
            ]))
            .await?;
            log.split(|b| *b == b'\n').any(|id| id == fork.as_bytes())
        };
        if witnessed {
            return named_base(c, r, &head.tip).await;
        }
    }
    Ok(fork_only())
}
