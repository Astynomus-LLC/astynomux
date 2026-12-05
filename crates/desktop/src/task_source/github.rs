//! Host evidence is tied to the selected worktree's repository and its *published*
//! branch tip. Reads do not fetch objects, publish a branch, or modify the repo.
mod push;
mod remote;
mod reports;

use super::{Checkout, checked, git, git::Base, run};
use anyhow::{Context, Result, bail, ensure};
use remote::Remote;
use serde::{Deserialize, de::DeserializeOwned};
use std::{io, process::Stdio};
use tokio::process::Command;

#[derive(Clone, Debug)]
pub(crate) struct Host {
    pub repository: String,
    pub pull: Result<Option<Pull>, String>,
    pub comments: Result<Vec<Comment>, String>,
    pub ci: Result<Ci, String>,
    pub create_disabled: Option<String>,
}
#[derive(Clone, Debug)]
pub(crate) struct Pull {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub base: String,
}
#[derive(Clone, Debug)]
pub(crate) struct Comment {
    pub path: String,
    pub side: String,
    pub line: Option<u64>,
    pub outdated: bool,
    pub author: String,
    pub body: String,
}
#[derive(Clone, Debug)]
pub(crate) struct Ci {
    pub sha: Option<String>,
    pub state: String,
    pub explanation: String,
    pub checks: Vec<Check>,
}
#[derive(Clone, Debug)]
pub(crate) struct Check {
    pub name: String,
    pub state: String,
    pub summary: String,
    pub url: Option<String>,
}

// Whitelist the platform/user context needed to find trusted executables and
// the user's gh keyring. Do not inherit tracing, endpoint overrides, helpers,
// proxy configuration, or unscoped token/header environment overrides.
fn clean_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear().stdin(Stdio::null()).kill_on_drop(true);
    for key in [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "SystemRoot",
        "WINDIR",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "PATHEXT",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd
}

struct Api {
    repo: String,
    cwd: tempfile::TempDir,
}
trait Page<T> {
    fn rows(self) -> Vec<T>;
}
impl<T> Page<T> for Vec<T> {
    fn rows(self) -> Vec<T> {
        self
    }
}

impl Api {
    fn command(&self) -> Command {
        let mut cmd = clean_command("gh");
        for key in ["GH_TOKEN", "GITHUB_TOKEN", "GH_CONFIG_DIR"] {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        cmd.current_dir(self.cwd.path())
            .env("GH_HOST", "github.com")
            .env("GH_REPO", format!("github.com/{}", self.repo))
            .env("GH_TELEMETRY", "false")
            .env("DO_NOT_TRACK", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_SPINNER_DISABLED", "1")
            .env("NO_COLOR", "1");
        cmd
    }
    fn request(&self) -> Command {
        let mut cmd = self.command();
        cmd.args(["api", "--hostname", "github.com"]);
        cmd
    }
    async fn json<T: DeserializeOwned>(&self, cmd: &mut Command) -> Result<T> {
        let output = run(cmd).await.map_err(|err| {
            if err.chain().any(|e| {
                e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
            }) {
                anyhow::anyhow!("GitHub CLI (gh) is not installed or not on PATH")
            } else {
                err
            }
        })?;
        ensure!(
            output.status.success(),
            "GitHub request failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        serde_json::from_slice(&output.stdout).context("Unexpected GitHub response")
    }
    async fn get<T: DeserializeOwned>(&self, suffix: &str) -> Result<T> {
        self.json(self.request().arg(format!("repos/{}/{suffix}", self.repo)))
            .await
    }
    async fn list<T: DeserializeOwned>(&self, suffix: &str) -> Result<Vec<T>> {
        self.pages::<T, Vec<T>>(suffix).await
    }
    async fn pages<T, P: Page<T> + DeserializeOwned>(&self, suffix: &str) -> Result<Vec<T>> {
        let sep = if suffix.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for n in 1u64.. {
            // Construct every page on the pinned repo rather than following a
            // URL from Link headers (or any remote-supplied details_url).
            let rows = self
                .get::<P>(&format!("{suffix}{sep}per_page=100&page={n}"))
                .await?
                .rows();
            let done = rows.len() < 100;
            all.extend(rows);
            if done {
                break;
            }
        }
        Ok(all)
    }
    async fn repository(&self, source: &str, base: Option<&str>) -> Result<Repository> {
        #[derive(Deserialize)]
        struct Graph {
            data: Data,
        }
        #[derive(Deserialize)]
        struct Data {
            repository: Option<Repository>,
        }
        let (owner, name) = self.repo.split_once('/').unwrap();
        const QUERY: &str = "query=query($owner:String!,$name:String!,$source:String!,$base:String!){repository(owner:$owner,name:$name){nameWithOwner isArchived viewerPermission source:ref(qualifiedName:$source){target{oid}} base:ref(qualifiedName:$base){target{oid}}}}";
        let graph: Graph = self
            .json(self.request().args([
                "graphql",
                "-f",
                QUERY,
                "-f",
                &format!("owner={owner}"),
                "-f",
                &format!("name={name}"),
                "-f",
                &format!("source=refs/heads/{source}"),
                "-f",
                &format!("base=refs/heads/{}", base.unwrap_or(source)),
            ]))
            .await?;
        let r = graph
            .data
            .repository
            .context("GitHub repository is missing or the authenticated account cannot read it")?;
        ensure!(
            r.name_with_owner.eq_ignore_ascii_case(&self.repo),
            "GitHub repository moved; update the session remote before proceeding"
        );
        for reference in [&r.source, &r.base].into_iter().flatten() {
            remote::oid(&reference.target.oid)?;
        }
        Ok(r)
    }

    async fn knows_commit(&self, sha: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct Graph {
            data: Data,
        }
        #[derive(Deserialize)]
        struct Data {
            repository: Objects,
        }
        #[derive(Deserialize)]
        struct Objects {
            object: Option<Object>,
        }
        const QUERY: &str = "query=query($owner:String!,$name:String!,$oid:GitObjectID!){repository(owner:$owner,name:$name){object(oid:$oid){oid}}}";
        let (owner, name) = self.repo.split_once('/').unwrap();
        let graph: Graph = self
            .json(self.request().args([
                "graphql",
                "-f",
                QUERY,
                "-f",
                &format!("owner={owner}"),
                "-f",
                &format!("name={name}"),
                "-f",
                &format!("oid={}", remote::oid(sha)?),
            ]))
            .await?;
        Ok(graph.data.repository.object.is_some_and(|o| o.oid == sha))
    }
}

#[derive(Deserialize)]
struct Object {
    oid: String,
}
#[derive(Deserialize)]
struct Ref {
    target: Object,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name_with_owner: String,
    is_archived: bool,
    viewer_permission: Option<String>,
    source: Option<Ref>,
    base: Option<Ref>,
}
impl Repository {
    fn tip(&self) -> Option<&str> {
        self.source.as_ref().map(|r| r.target.oid.as_str())
    }
}

struct Session {
    api: Api,
    remote: Remote,
    head: String,
    repository: Repository,
}
impl Session {
    async fn open(
        checkout: &Checkout,
        target: Option<&str>,
        expected_repository: Option<&str>,
    ) -> Result<Self> {
        let head = remote::assigned(checkout).await?;
        let remote = remote::resolve(checkout).await?;
        if let Some(expected) = expected_repository {
            guard_repository(&remote, expected)?;
        }
        let api = Api {
            repo: remote.repo.clone(),
            cwd: tempfile::tempdir()?,
        };
        let repository = api.repository(&checkout.branch, target).await?;
        Ok(Self {
            api,
            remote,
            head,
            repository,
        })
    }

    async fn can_create(
        &self,
        checkout: &Checkout,
        base: &Base,
        pull: &Result<Option<Pull>, String>,
    ) -> Result<()> {
        match pull {
            Ok(Some(pr)) => bail!("An open pull request already exists (#{}).", pr.number),
            Err(e) => bail!("Cannot confirm whether a pull request already exists: {e}"),
            Ok(None) => (),
        }
        if let Some(reason) = &self.remote.push_block {
            bail!("{reason}");
        }
        ensure!(!self.repository.is_archived, "Repository is archived");
        let target = base
            .branch
            .as_deref()
            .context("No unambiguous base branch for a pull request")?;
        ensure!(
            target != checkout.branch,
            "The session branch is the base branch"
        );
        let base_tip = &self
            .repository
            .base
            .as_ref()
            .context("Base branch does not exist on this GitHub remote")?
            .target
            .oid;
        ensure!(
            base.revision != self.head,
            "No new committed changes on the session branch; commit your work first"
        );
        match remote::ancestor(&checkout.path, &self.head, base_tip).await {
            Ok(true) => bail!("No new commits relative to the GitHub base branch"),
            Ok(false) => {
                checked(git(&checkout.path).args(["merge-base", &self.head, base_tip])).await
                    .context("No verifiable common ancestor with the GitHub base; fetch the remote and check the session base")?;
            }
            Err(_) => {
                // The local checkout need not have fetched today's base tip.
                // If the head is unknown to GitHub, it cannot be merged there;
                // demonstrate shared history using the local merge base instead.
                #[derive(Deserialize)]
                struct Comparison {
                    ahead_by: u64,
                    merge_base_commit: ObjectSha,
                }
                #[derive(Deserialize)]
                struct ObjectSha {
                    sha: String,
                }
                let known = self.repository.tip() == Some(&self.head)
                    || self.api.knows_commit(&self.head).await?;
                let other = if known { &self.head } else { &base.revision };
                let comparison: Comparison = self.api.get(&format!("compare/{base_tip}...{}?per_page=1", remote::oid(other)?)).await
                    .context("Cannot verify ancestry against the GitHub base; fetch the remote and refresh")?;
                remote::oid(&comparison.merge_base_commit.sha)?;
                ensure!(
                    !known || comparison.ahead_by > 0,
                    "No new commits relative to the GitHub base branch"
                );
            }
        }
        if self.repository.tip() != Some(&self.head) {
            ensure!(
                matches!(
                    self.repository.viewer_permission.as_deref(),
                    Some("WRITE" | "MAINTAIN" | "ADMIN")
                ),
                "No confirmed write permission to publish the session branch"
            );
            if let Some(published) = self.repository.tip() {
                ensure!(
                    remote::ancestor(&checkout.path, published, &self.head).await?,
                    "Published session branch has diverged or is ahead; integrate the remote changes before creating a PR"
                );
            }
        }
        Ok(())
    }

    async fn guard_mutation(&self, checkout: &Checkout, base: &Base) -> Result<()> {
        guard_base(&super::git::base(checkout).await?, base)?;
        guard_repository(&remote::resolve(checkout).await?, &self.api.repo)?;
        ensure!(
            remote::assigned(checkout).await? == self.head,
            "Session branch changed; refresh before creating a pull request"
        );
        Ok(())
    }
}

fn guard_repository(remote: &Remote, expected: &str) -> Result<()> {
    ensure!(
        remote.repo.eq_ignore_ascii_case(expected),
        "Session remote changed; refresh before creating a pull request"
    );
    if let Some(reason) = &remote.push_block {
        bail!("{reason}");
    }
    Ok(())
}

fn guard_base(current: &Base, expected: &Base) -> Result<()> {
    ensure!(
        current.branch == expected.branch && current.revision == expected.revision,
        "Session base changed; refresh before creating a pull request"
    );
    Ok(())
}

fn section<T>(result: Result<T>) -> Result<T, String> {
    result.map_err(|e| format!("{e:#}"))
}

pub(crate) async fn inspect(checkout: &Checkout, base: Option<&Base>) -> Result<Host> {
    let target = base.and_then(|b| b.branch.as_deref());
    let session = Session::open(checkout, target, None).await?;
    let review = async {
        let pull = section(reports::pull(&session.api, &checkout.branch, target).await);
        let comments = match &pull {
            Ok(Some(p)) => section(reports::comments(&session.api, p.number).await),
            Ok(None) => Ok(Vec::new()),
            Err(e) => Err(format!("Review comments unavailable: {e}")),
        };
        let create_disabled = match base {
            Some(base) => session
                .can_create(checkout, base, &pull)
                .await
                .err()
                .map(|e| format!("{e:#}")),
            None => Some("Resolve the worktree comparison base before creating a PR.".into()),
        };
        (pull, comments, create_disabled)
    };
    let ((pull, comments, create_disabled), ci) = tokio::join!(
        review,
        reports::ci(&session.api, session.repository.tip(), &session.head)
    );
    Ok(Host {
        repository: session.api.repo,
        pull,
        comments,
        ci: section(ci),
        create_disabled,
    })
}

pub(crate) async fn create(
    checkout: &Checkout,
    base: &Base,
    expected_repository: &str,
) -> Result<String> {
    let current = super::git::base(checkout).await?;
    guard_base(&current, base)?;
    let session = Session::open(
        checkout,
        current.branch.as_deref(),
        Some(expected_repository),
    )
    .await?;
    let pull = section(reports::pull(&session.api, &checkout.branch, base.branch.as_deref()).await);
    session.can_create(checkout, base, &pull).await?;
    let target = base
        .branch
        .as_deref()
        .context("No pull request base branch")?;
    if session.repository.tip() != Some(&session.head) {
        session.guard_mutation(checkout, base).await?;
        push::publish(checkout, &session.api, &session.head).await?;
        let fresh = session.api.repository(&checkout.branch, Some(target)).await.context("Branch pushed, but could not confirm its published tip. Refresh; no pull request was attempted")?;
        ensure!(
            fresh.tip() == Some(&session.head),
            "Branch pushed, but GitHub's branch tip changed. Refresh; no pull request was attempted"
        );
    }
    session.guard_mutation(checkout, base).await?;
    #[derive(Deserialize)]
    struct Created {
        html_url: String,
        number: u64,
    }
    let api = &session.api;
    let subject = checked(git(&checkout.path).args([
        "log",
        "-1",
        "--no-show-signature",
        "--format=%s",
        &session.head,
        "--",
    ]))
    .await?;
    let subject = String::from_utf8_lossy(&subject);
    let title: String = subject.trim().chars().take(200).collect();
    let title = if title.is_empty() {
        checkout.branch.clone()
    } else {
        title
    };
    let pr: Created = api
        .json(api.request().args([
            "--method",
            "POST",
            &format!("repos/{}/pulls", api.repo),
            "-f",
            &format!("head={}", checkout.branch),
            "-f",
            &format!("base={target}"),
            "-f",
            &format!("title={title}"),
        ]))
        .await
        .context("Could not confirm PR creation. Refresh before trying again")?;
    ensure!(
        pr.html_url.eq_ignore_ascii_case(&format!(
            "https://github.com/{}/pull/{}",
            api.repo, pr.number
        )),
        "Unexpected created PR URL; refresh the session to see the pull request"
    );
    Ok(pr.html_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutation_requires_displayed_repository_and_single_matching_push_target() {
        let mut remote = Remote {
            repo: "Acme/code".into(),
            push_block: None,
        };
        assert!(guard_repository(&remote, "acme/CODE").is_ok());
        assert!(guard_repository(&remote, "fork/code").is_err());
        remote.push_block = Some("multiple push URLs".into());
        assert!(guard_repository(&remote, "Acme/code").is_err());
    }

    #[test]
    fn changed_base_branch_is_not_hidden_by_unchanged_merge_base() {
        let base = Base {
            label: "trunk".into(),
            branch: Some("trunk".into()),
            revision: "shared".into(),
        };
        let changed = Base {
            branch: Some("release".into()),
            ..base.clone()
        };
        assert!(guard_base(&changed, &base).is_err());
    }
}
