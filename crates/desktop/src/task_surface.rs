//! One local view per attached session; switching views never mutates a pane.
mod changes;
mod render;

use std::time::Duration;

use anyhow::{Context as _, Result};
use astynomux_client::{DaemonClient, PullRequestLink};
use gpui::{
    Context, FocusHandle, ListAlignment, ListOffset, ListState, Task, Timer, Window, prelude::*,
};
use tokio::{runtime::Handle, task::JoinSet};

use crate::chrome::{LINE, ROW};
use crate::task_source::{
    Checkout,
    git::{self, Base, Diff},
    github::{self, Host},
};
use changes::{FileRow, Patch};

type Section<T> = Option<Result<T, String>>;
const HOST_REFRESH: Duration = Duration::from_secs(30);

// Dropping a hidden view's GPUI read task aborts its Tokio operation. The child
// CLI processes use kill_on_drop. Mutations, in contrast, finish exactly once.
async fn reading<T: Send + 'static>(
    io: &Handle,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let mut job = JoinSet::new();
    job.spawn_on(work, io);
    job.join_next()
        .await
        .expect("one task")
        .context("task reader stopped")?
}

async fn confirm_pull_link(
    client: DaemonClient,
    session: u64,
    link: PullRequestLink,
) -> Result<PullRequestLink> {
    client.link_pull_request(session, link.clone()).await?;
    Ok(link)
}

pub(super) struct TaskSurface {
    session: u64,
    client: DaemonClient,
    io: Handle,
    focus: FocusHandle,
    visible: bool,
    source: Section<(Checkout, Option<Base>)>,
    diff: Section<Diff>,
    host: Section<Host>,
    linked_pr: Option<PullRequestLink>,
    files: Vec<FileRow>,
    selected: Option<usize>,
    preferred: Option<String>,
    patch: Section<Patch>,
    file_list: ListState,
    detail_list: ListState,
    expanded_ci: bool,
    stacked_files: bool,
    writing: Option<&'static str>,
    receipt: Section<String>,
    source_job: Option<Task<()>>,
    diff_job: Option<Task<()>>,
    patch_job: Option<Task<()>>,
    host_job: Option<Task<()>>,
}

impl TaskSurface {
    pub(super) fn new(
        session: u64,
        client: DaemonClient,
        io: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            session,
            client,
            io,
            focus: cx.focus_handle(),
            visible: false,
            source: None,
            diff: None,
            host: None,
            linked_pr: None,
            files: Vec::new(),
            selected: None,
            preferred: None,
            patch: None,
            file_list: ListState::new(0, ListAlignment::Top, ROW),
            detail_list: ListState::new(0, ListAlignment::Top, LINE * 3.),
            stacked_files: false,
            expanded_ci: false,
            writing: None,
            receipt: None,
            source_job: None,
            diff_job: None,
            patch_job: None,
            host_job: None,
        }
    }

    pub(super) fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window);
        if !self.visible {
            self.visible = true;
            self.refresh(cx);
        }
    }

    pub(super) fn reveal_file(&self) {
        if let Some(item_ix) = self.selected {
            // Jump by index even when this virtual row hasn't been measured yet.
            self.file_list.scroll_to(ListOffset {
                item_ix,
                ..Default::default()
            });
        }
    }

    pub(super) fn hide(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.visible = false;
            self.clear_reads();
            cx.notify();
        }
    }

    fn clear_reads(&mut self) {
        self.source_job = None;
        self.diff_job = None;
        self.patch_job = None;
        self.host_job = None;
        self.source = None;
        self.diff = None; // release this diff's temporary objects when hidden
        self.host = None;
        self.patch = None;
        self.selected = None;
        self.files.clear();
        self.file_list.reset(0);
        self.detail_list.reset(0);
    }

    fn read<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        work: impl Future<Output = Result<T>> + Send + 'static,
        apply: impl FnOnce(&mut Self, Result<T, String>, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let io = self.io.clone();
        cx.spawn(async move |this, cx| {
            let result = reading(&io, work).await.map_err(|e| format!("{e:#}"));
            let _ = this.update(cx, |this, cx| {
                apply(this, result, cx);
                cx.notify();
            });
        })
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.clear_reads();
        let client = self.client.clone();
        let session = self.session;
        self.source_job = Some(self.read(cx, async move {
            let info = client.inspect(session).await?;
            let checkout = Checkout {
                path: info.info.worktree.context("No managed Git worktree. Start a session with astynomux-cli create NAME --repo PATH to inspect its work.")?,
                branch: info.branch.context("The daemon did not report an assigned Git branch.")?,
            };
            let base = git::base(&checkout).await.map_err(|e| format!("{e:#}"));
            Ok((checkout, base))
        }, |this, result, cx| {
            let (checkout, base) = match result {
                Ok(source) => source,
                Err(e) => { this.source = Some(Err(e)); return; }
            };
            let base = match base {
                Ok(base) => {
                    let (repo, against) = (checkout.clone(), base.clone());
                    this.diff_job = Some(this.read(cx, async move { git::diff(&repo, against).await }, |this, diff, cx| {
                        this.diff = Some(diff);
                        this.reindex(true, cx);
                    }));
                    Some(base)
                }
                Err(e) => { this.diff = Some(Err(e)); None }
            };
            // A rebase or expired reflog can obscure the local comparison.
            // Neither an existing pull request nor its checks require that fork.
            this.source = Some(Ok((checkout, base)));
            this.follow_host(cx);
        }));
        cx.notify();
    }

    fn follow_host(&mut self, cx: &mut Context<Self>) {
        let Some(Ok((checkout, base))) = &self.source else {
            return;
        };
        let (io, checkout, base) = (self.io.clone(), checkout.clone(), base.clone());
        let (client, session) = (self.client.clone(), self.session);
        self.host_job = Some(cx.spawn(async move |this, cx| {
            loop {
                let (repo, base) = (checkout.clone(), base.clone());
                let result = reading(
                    &io,
                    async move { github::inspect(&repo, base.as_ref()).await },
                )
                .await;
                let available = result.is_ok();
                let Ok(link) = this.update(cx, |this, cx| {
                    let link = result.as_ref().ok().and_then(|host| {
                        let Ok(Some(pull)) = &host.pull else {
                            return None;
                        };
                        let already_linked = this.linked_pr.as_ref().is_some_and(|link| {
                            link.number == pull.number
                                && link.repository.eq_ignore_ascii_case(&host.repository)
                        });
                        (!already_linked).then(|| PullRequestLink {
                            repository: host.repository.clone(),
                            number: pull.number,
                        })
                    });
                    this.host = Some(result.map_err(|e| format!("{e:#}")));
                    this.reindex(false, cx);
                    cx.notify();
                    link
                }) else {
                    break;
                };
                if !available {
                    break;
                }
                if let Some(link) = link
                    && let Ok(confirmed) =
                        reading(&io, confirm_pull_link(client.clone(), session, link)).await
                    && this
                        .update(cx, |this, _| this.linked_pr = Some(confirmed))
                        .is_err()
                {
                    break;
                }
                Timer::after(HOST_REFRESH).await;
            }
        }));
    }

    fn create_pr(&mut self, cx: &mut Context<Self>) {
        let (Some(Ok((checkout, Some(base)))), Some(Ok(host))) = (&self.source, &self.host) else {
            return;
        };
        if self.writing.is_some()
            || host.create_disabled.is_some()
            || !matches!(host.pull, Ok(None))
        {
            return;
        }
        let (repo, base, destination) = (checkout.clone(), base.clone(), host.repository.clone());
        let (client, session) = (self.client.clone(), self.session);
        self.writing = Some("Creating pull request…");
        self.receipt = None;
        self.host_job = None;
        let job = self.io.spawn(async move {
            let (link, url) = github::create(&repo, &base, &destination).await?;
            let linked = confirm_pull_link(client, session, link).await.ok();
            Ok::<_, anyhow::Error>((url, linked))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await.context("PR task stopped").and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.writing = None;
                this.receipt = Some(
                    result
                        .map(|(url, linked)| {
                            if let Some(link) = linked {
                                this.linked_pr = Some(link);
                                format!("Created {url}")
                            } else {
                                format!("Created {url} · session link not confirmed")
                            }
                        })
                        .map_err(|e| format!("{e:#}")),
                );
                // A lost reply can follow a successful write. Read the host; never repeat it.
                this.host = None;
                if this.visible {
                    this.follow_host(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn ask_fix(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(Ok((checkout, _))), Some(Ok(host))) = (&self.source, &self.host) else {
            return;
        };
        let Ok(ci) = &host.ci else { return };
        let Some(check) = ci
            .checks
            .get(index)
            .filter(|check| check.state == "failing")
        else {
            return;
        };
        if self.writing.is_some() {
            return;
        }
        // Host text is *mail*, never executable keystrokes in a shell. Include the
        // observed commit so a later rerun doesn't make the request ambiguous.
        let text = format!(
            "Please fix the failing GitHub check '{}' for {} on branch {} (commit {}).\nReported check detail:\n{}\n{}",
            check.name,
            host.repository,
            checkout.branch,
            ci.sha.as_deref().unwrap_or("unknown"),
            check.summary.chars().take(4096).collect::<String>(),
            check.url.as_deref().unwrap_or_default()
        );
        let id = self.session;
        let client = self.client.clone();
        self.writing = Some("Sending to session inbox…");
        self.receipt = None;
        let job = self
            .io
            .spawn(async move { client.send_message(id, id, text).await });
        cx.spawn(async move |this, cx| {
            let result = job.await.context("message task stopped").and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.writing = None;
                this.receipt = Some(
                    result
                        .map(|seq| format!("Delivered to session {id} inbox · message #{seq}"))
                        .map_err(|e| format!("Delivery not confirmed: {e:#}")),
                );
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
