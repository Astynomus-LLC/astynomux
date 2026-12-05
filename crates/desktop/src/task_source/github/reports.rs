use super::{Api, Check, Ci, Comment, Page, Pull};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::HashSet;

pub(super) fn encoded(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
    out
}

#[derive(Deserialize)]
struct Repo {
    full_name: String,
}
#[derive(Deserialize)]
struct Head {
    #[serde(rename = "ref")]
    name: String,
    repo: Option<Repo>,
}
#[derive(Deserialize)]
struct Target {
    #[serde(rename = "ref")]
    name: String,
}
#[derive(Deserialize)]
struct RemotePull {
    number: u64,
    title: String,
    html_url: String,
    state: String,
    head: Head,
    base: Target,
}

pub(super) async fn pull(api: &Api, branch: &str, base: Option<&str>) -> Result<Option<Pull>> {
    let owner = api.repo.split_once('/').unwrap().0;
    let pulls: Vec<RemotePull> = api
        .list(&format!(
            "pulls?state=open&head={}%3A{}",
            encoded(owner),
            encoded(branch)
        ))
        .await?;
    let candidates: Vec<_> = pulls
        .into_iter()
        .filter(|p| {
            p.head.name == branch
                && p.head
                    .repo
                    .as_ref()
                    .is_some_and(|r| r.full_name.eq_ignore_ascii_case(&api.repo))
        })
        .collect();
    let mut candidates = candidates.into_iter();
    let first = match candidates.next() {
        Some(p) => p,
        None => return Ok(None),
    };
    let selected = if candidates.len() == 0 {
        first
    } else {
        let mut matching = std::iter::once(first)
            .chain(candidates)
            .filter(|p| Some(p.base.name.as_str()) == base);
        let p = matching
            .next()
            .context("Multiple open PRs from this branch; no unique match for the session base")?;
        ensure!(
            matching.next().is_none(),
            "Multiple open PRs from this branch target the session base"
        );
        p
    };
    ensure!(
        selected.number > 0 && selected.state == "open",
        "Unexpected pull request identity or state in the open pull request list"
    );
    ensure!(
        selected.html_url.eq_ignore_ascii_case(&format!(
            "https://github.com/{}/pull/{}",
            api.repo, selected.number
        )),
        "Unexpected pull request URL for the session repository"
    );
    Ok(Some(Pull {
        number: selected.number,
        title: selected.title,
        state: selected.state,
        url: selected.html_url,
        base: selected.base.name,
    }))
}

#[derive(Deserialize)]
struct Author {
    login: String,
}
#[derive(Deserialize)]
struct Inline {
    path: String,
    side: Option<String>,
    line: Option<u64>,
    original_line: Option<u64>,
    position: Option<u64>,
    original_position: Option<u64>,
    subject_type: Option<String>,
    user: Option<Author>,
    body: String,
}
impl From<Inline> for Comment {
    fn from(i: Inline) -> Self {
        let file = i.subject_type.as_deref() == Some("file");
        let outdated = !file
            && i.line.is_none()
            && (i.original_line.is_some()
                || (i.position.is_none() && i.original_position.is_some()));
        Self {
            path: i.path,
            side: i
                .side
                .unwrap_or_else(|| if file { "file" } else { "unknown" }.into()),
            line: i.line.or(i.original_line),
            outdated,
            author: i
                .user
                .map(|u| u.login)
                .unwrap_or_else(|| "deleted user".into()),
            body: i.body,
        }
    }
}

pub(super) async fn comments(api: &Api, pull: u64) -> Result<Vec<Comment>> {
    Ok(api
        .list::<Inline>(&format!("pulls/{pull}/comments"))
        .await?
        .into_iter()
        .map(Into::into)
        .collect())
}

#[derive(Deserialize)]
struct Output {
    title: Option<String>,
    summary: Option<String>,
    text: Option<String>,
    annotations_count: u64,
}
#[derive(Deserialize)]
struct App {
    slug: Option<String>,
}
#[derive(Deserialize)]
struct Run {
    id: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    details_url: Option<String>,
    output: Output,
    app: Option<App>,
}
#[derive(Deserialize)]
struct Runs {
    check_runs: Vec<Run>,
}
impl Page<Run> for Runs {
    fn rows(self) -> Vec<Run> {
        self.check_runs
    }
}
#[derive(Deserialize)]
struct Annotation {
    path: String,
    start_line: u64,
    message: String,
}
#[derive(Deserialize)]
struct Job {
    steps: Vec<Step>,
}
#[derive(Deserialize)]
struct Step {
    name: String,
    conclusion: Option<String>,
}
#[derive(Deserialize)]
struct Status {
    context: String,
    state: String,
    description: Option<String>,
    target_url: Option<String>,
}

fn state(status: &str, conclusion: Option<&str>) -> &'static str {
    match (status, conclusion) {
        ("queued" | "in_progress" | "waiting" | "pending" | "requested" | "expected", _) => {
            "pending"
        }
        (
            "completed",
            Some(
                "failure" | "timed_out" | "cancelled" | "stale" | "startup_failure"
                | "action_required",
            ),
        )
        | ("failure" | "error", _) => "failing",
        ("completed", Some("success")) | ("success", _) => "success",
        ("completed", Some("neutral" | "skipped")) => "skipped",
        _ => "unknown",
    }
}

// The URL itself is display-only. Only a decimal job ID from this very
// repository can contribute to a request, always to the pinned GitHub API.
fn actions_job_id(repo: &str, url: &str) -> Option<u64> {
    let url = url.split(['?', '#']).next()?;
    let tail = url.strip_prefix("https://github.com/")?;
    let (owner, rest) = tail.split_once('/')?;
    let (name, path) = rest.split_once('/')?;
    let (want_owner, want_name) = repo.split_once('/')?;
    if !owner.eq_ignore_ascii_case(want_owner) || !name.eq_ignore_ascii_case(want_name) {
        return None;
    }
    let (run, job) = path.strip_prefix("actions/runs/")?.split_once("/job/")?;
    if !run.is_empty()
        && run.bytes().all(|b| b.is_ascii_digit())
        && job.bytes().all(|b| b.is_ascii_digit())
    {
        job.parse().ok()
    } else {
        None
    }
}

impl Run {
    async fn evidence(self, api: &Api) -> Check {
        let state = state(&self.status, self.conclusion.as_deref());
        let mut evidence = vec![self.conclusion.unwrap_or(self.status)];
        for s in [self.output.title, self.output.summary, self.output.text]
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
        {
            evidence.push(s);
        }
        if state == "failing" {
            if self.output.annotations_count > 0 {
                match api
                    .get::<Vec<Annotation>>(&format!(
                        "check-runs/{}/annotations?per_page=10",
                        self.id
                    ))
                    .await
                {
                    Ok(notes) => evidence.extend(
                        notes
                            .into_iter()
                            .map(|n| format!("{}:{} — {}", n.path, n.start_line, n.message)),
                    ),
                    Err(e) => evidence.push(format!("Annotations unavailable: {e:#}")),
                }
            }
            if self.app.and_then(|a| a.slug).as_deref() == Some("github-actions")
                && let Some(id) = self
                    .details_url
                    .as_deref()
                    .and_then(|url| actions_job_id(&api.repo, url))
            {
                match api.get::<Job>(&format!("actions/jobs/{id}")).await {
                    Ok(job) => evidence.extend(
                        job.steps
                            .into_iter()
                            .filter(|s| state_for_step(s) == "failing")
                            .map(|s| {
                                format!(
                                    "Failed step: {} ({})",
                                    s.name,
                                    s.conclusion.unwrap_or_default()
                                )
                            }),
                    ),
                    Err(e) => evidence.push(format!("Job steps unavailable: {e:#}")),
                }
            }
        }
        Check {
            name: self.name,
            state: state.into(),
            summary: evidence.join("\n"),
            url: self.details_url,
        }
    }
}
fn state_for_step(step: &Step) -> &'static str {
    state("completed", step.conclusion.as_deref())
}

fn legacy(statuses: Vec<Status>) -> Vec<Check> {
    // GitHub returns statuses newest first; an old failure in the same context
    // must not override a later successful re-run.
    let mut seen = HashSet::new();
    statuses
        .into_iter()
        .filter(|s| seen.insert(s.context.to_ascii_lowercase()))
        .map(|s| Check {
            name: s.context,
            state: state(&s.state, None).into(),
            summary: s
                .description
                .filter(|s| !s.is_empty())
                .map_or_else(|| s.state.clone(), |d| format!("{}: {d}", s.state)),
            url: s.target_url,
        })
        .collect()
}

fn aggregate(checks: &[Check], incomplete: bool) -> &'static str {
    if checks.iter().any(|c| c.state == "failing") {
        "failing"
    } else if incomplete || checks.iter().any(|c| c.state == "unknown") {
        "unknown"
    } else if checks.iter().any(|c| c.state == "pending") {
        "pending"
    } else if checks.iter().any(|c| c.state == "success") {
        "success"
    } else {
        "skipped"
    }
}

#[derive(Deserialize)]
struct Workflows {
    total_count: u64,
}

fn empty_ci(workflows: Result<Workflows>, published: bool) -> (&'static str, String) {
    let reports = if published {
        "No checks or statuses have reported on this commit."
    } else {
        "Branch not published on GitHub; there is no remote commit to check."
    };
    let (state, configuration) = match workflows {
        Ok(Workflows { total_count: 0 }) => (
            "no CI",
            "No GitHub Actions workflows are configured.".into(),
        ),
        Ok(_) => (
            "no reports",
            "GitHub Actions workflows are configured.".into(),
        ),
        Err(e) => (
            "no reports",
            format!("Workflow configuration unavailable: {e:#}"),
        ),
    };
    (
        if published { state } else { "unpublished" },
        format!("{reports} {configuration}"),
    )
}

pub(super) async fn ci(api: &Api, source: Option<&str>, local: &str) -> Result<Ci> {
    let Some(sha) = source else {
        let (state, explanation) = empty_ci(api.get("actions/workflows?per_page=1").await, false);
        return Ok(Ci {
            sha: None,
            state: state.into(),
            explanation,
            checks: vec![],
        });
    };
    let runs_path = format!("commits/{sha}/check-runs?filter=latest");
    let status_path = format!("commits/{sha}/statuses");
    let (runs, statuses) = tokio::join!(
        api.pages::<Run, Runs>(&runs_path),
        api.list::<Status>(&status_path)
    );
    let mut notes = Vec::new();
    let mut checks = Vec::new();
    match runs {
        Ok(runs) => {
            for run in runs {
                checks.push(run.evidence(api).await);
            }
        }
        Err(e) => notes.push(format!("Check runs unavailable: {e:#}")),
    }
    match statuses {
        Ok(list) => checks.extend(legacy(list)),
        Err(e) => notes.push(format!("Commit statuses unavailable: {e:#}")),
    }
    let label = if checks.is_empty() && notes.is_empty() {
        let (state, explanation) = empty_ci(api.get("actions/workflows?per_page=1").await, true);
        notes.push(explanation);
        state
    } else {
        ensure!(
            !checks.is_empty() || notes.is_empty(),
            "{}",
            notes.join("\n")
        );
        aggregate(&checks, !notes.is_empty())
    };
    if sha != local {
        notes.push(
            "Showing the published branch commit, which differs from the local session HEAD."
                .into(),
        );
    }
    Ok(Ci {
        sha: Some(sha.into()),
        state: label.into(),
        explanation: notes.join("\n"),
        checks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn check(state: &str) -> Check {
        Check {
            name: "job".into(),
            state: state.into(),
            summary: String::new(),
            url: None,
        }
    }
    #[test]
    fn absence_of_reports_is_not_proof_of_absent_workflows() {
        assert_eq!(
            empty_ci(Ok(Workflows { total_count: 1 }), true).0,
            "no reports"
        );
        assert_eq!(empty_ci(Ok(Workflows { total_count: 0 }), true).0, "no CI");
        let (state, note) = empty_ci(Err(anyhow::anyhow!("permission denied")), true);
        assert_eq!(state, "no reports");
        assert!(note.contains("permission denied"));
        let (state, note) = empty_ci(Ok(Workflows { total_count: 0 }), false);
        assert_eq!(state, "unpublished");
        assert!(note.contains("No GitHub Actions workflows"));
    }

    #[test]
    fn failure_dominates_pending_but_incomplete_never_reports_green() {
        assert_eq!(
            aggregate(&[check("pending"), check("failing")], false),
            "failing"
        );
        assert_eq!(
            aggregate(&[check("success"), check("pending")], false),
            "pending"
        );
        assert_eq!(
            aggregate(&[check("skipped"), check("success")], false),
            "success"
        );
        assert_eq!(aggregate(&[check("skipped")], false), "skipped");
        assert_eq!(aggregate(&[check("success")], true), "unknown");
        assert_eq!(state("completed", Some("startup_failure")), "failing");
        assert_eq!(state("completed", Some("unrecognized")), "unknown");
    }
    #[test]
    fn duplicate_statuses_respect_latest_context_and_keep_evidence() {
        let status = |state: &str| Status {
            context: "lint".into(),
            state: state.into(),
            description: Some("2 warnings".into()),
            target_url: None,
        };
        let checks = legacy(vec![status("success"), status("failure")]);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].state, "success");
        assert!(checks[0].summary.contains("2 warnings"));
    }
    #[test]
    fn outdated_annotations_attach_to_original_line_and_side() {
        let row: Inline = serde_json::from_str(r#"{"path":"lib.rs","side":"LEFT","line":null,"original_line":13,"body":"use the old API","user":null}"#).unwrap();
        let c = Comment::from(row);
        assert_eq!(
            (c.path.as_str(), c.line, c.side.as_str(), c.outdated),
            ("lib.rs", Some(13), "LEFT", true)
        );
    }
    #[test]
    fn does_not_follow_links_or_trust_another_repositorys_job_ids() {
        assert_eq!(
            actions_job_id("a/b", "https://github.com/A/B/actions/runs/4/job/55#step:1"),
            Some(55)
        );
        for url in [
            "https://example.com/a/b/actions/runs/4/job/55",
            "https://github.com/a/c/actions/runs/4/job/55",
            "https://github.com/a/b/actions/runs/4/job/../55",
        ] {
            assert!(actions_job_id("a/b", url).is_none());
        }
        assert_eq!(
            encoded("feature/{owner}&x=1"),
            "feature%2F%7Bowner%7D%26x%3D1"
        );
    }
}
