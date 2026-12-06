//! A trusted Settings control. Render paths only paint memory; Open and Install
//! are the only actions that submit network work. Closing abandons outstanding
//! work (including an in-flight file that hasn't reached the installer yet).
mod github;
#[cfg(test)]
mod tests;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Context as _;
use gpui::{Context, Div, Window, div, prelude::*, rgb};

use self::github::{Github, Index};
use super::manager::settings_control;
use crate::{
    SessionWindow,
    chrome::{CAPTION, Chrome, MD, SM, XS},
};

const ROWS: usize = 8;

#[derive(Default)]
pub(super) struct Gallery {
    github: Github,
    browser: Option<Browser>,
}

#[derive(Default)]
struct Browser {
    closed: Arc<AtomicBool>,
    index: Option<Index>,
    page: usize,
    downloading: Option<usize>,
    error: Option<String>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

impl SessionWindow {
    fn open_gallery(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(manager) = self.plugins.manager.as_mut() else {
            return;
        };
        if manager.gallery.browser.is_some() {
            return;
        }
        let browser = Browser::default();
        let closed = browser.closed.clone();
        let github = manager.gallery.github.clone();
        manager.gallery.browser = Some(browser);
        let job = self.io.spawn_blocking({
            let closed = closed.clone();
            move || github.search(&closed)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await.context("Gallery search worker stopped");
            let _ = this.update(cx, |this, cx| {
                if closed.load(Ordering::Acquire) {
                    return;
                }
                let b = this.gallery_mut();
                match result {
                    Ok(index) => b.index = Some(index),
                    Err(e) => b.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn close_gallery(&mut self) {
        if let Some(manager) = &mut self.plugins.manager {
            manager.gallery.browser = None;
        }
    }

    fn gallery_mut(&mut self) -> &mut Browser {
        self.plugins
            .manager
            .as_mut()
            .and_then(|m| m.gallery.browser.as_mut())
            .expect("gallery control belongs to an open browser")
    }

    fn install_gallery_entry(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(manager) = self.plugins.manager.as_mut() else {
            return;
        };
        let Some(b) = manager.gallery.browser.as_mut() else {
            return;
        };
        let Some(entry) = b.index.as_ref().and_then(|idx| idx.entries.get(i)) else {
            return;
        };
        if b.downloading.is_some() || !entry.installable() {
            return;
        }
        let entry = entry.clone();
        let closed = b.closed.clone();
        b.downloading = Some(i);
        b.error = None;
        let github = manager.gallery.github.clone();
        let job = self.io.spawn_blocking(move || github.stage(&entry));
        cx.spawn(async move |this, cx| {
            let staged = job
                .await
                .context("Gallery download worker stopped")
                .and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                // Never install a result into a newly reopened Settings window.
                if closed.load(Ordering::Acquire) {
                    return;
                }
                let result = staged.and_then(|(path, staging)| {
                    this.plugins
                        .service
                        .as_ref()
                        .context("No local plugin worker")?
                        .install_staged(path, staging)
                });
                let b = this.gallery_mut();
                b.downloading = None;
                b.error = result.err().map(|e| format!("{e:#}"));
                // The host snapshot reports success/rejection, just as for a local file.
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn gallery_browser(&self, c: Chrome, cx: &mut Context<Self>) -> Div {
        let mut panel = div().mb(MD).flex().flex_col().gap(XS);
        let Some(browser) = self
            .plugins
            .manager
            .as_ref()
            .and_then(|m| m.gallery.browser.as_ref())
        else {
            return panel.child(
                div().flex().child(
                    settings_control(
                        "open-gallery",
                        "Browse GitHub gallery…",
                        c,
                        cx,
                        Self::open_gallery,
                    )
                    .debug_selector(|| "open-gallery".into()),
                ),
            );
        };
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap(SM)
                .child("Community gallery")
                .child(
                    settings_control("close-gallery", "Close gallery", c, cx, |this, _, cx| {
                        this.close_gallery();
                        cx.notify();
                    })
                    .debug_selector(|| "close-gallery".into()),
                ),
        );
        if let Some(error) = &browser.error {
            panel = panel.child(div().text_color(rgb(c.error)).child(error.clone()));
        }
        let Some(index) = &browser.index else {
            return panel.when(browser.error.is_none(), |d| {
                d.child("Searching public GitHub topics…")
            });
        };
        for warning in &index.warnings {
            panel = panel.child(div().text_color(rgb(c.error)).child(warning.clone()));
        }
        if index.entries.is_empty() {
            return panel.child(if index.warnings.is_empty() {
                "No tagged public layouts or mods found."
            } else {
                "No entries available. Close and reopen to search again."
            });
        }
        panel = panel.child(
            div()
                .text_size(CAPTION)
                .text_color(rgb(c.muted))
                .child("From GitHub · Installing a layout switches to it. Mods install disabled."),
        );
        let start = browser.page * ROWS;
        for (i, entry) in index.entries.iter().enumerate().skip(start).take(ROWS) {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(SM)
                .child(format!("{} · {}", entry.kind.label(), entry.repo));
            if !entry.installable() {
                row = row.child(
                    div()
                        .text_size(CAPTION)
                        .text_color(rgb(c.muted))
                        .child("Unavailable: repository name is not a portable asset name."),
                );
            } else if browser.downloading == Some(i) {
                row = row.child("Downloading…");
            } else if browser.downloading.is_none() {
                row = row.child(
                    settings_control(
                        ("gallery-install", i),
                        "Install",
                        c,
                        cx,
                        move |this, _, cx| {
                            this.install_gallery_entry(i, cx);
                        },
                    )
                    .debug_selector(move || format!("gallery-install:{i}")),
                );
            }
            panel = panel.child(row);
        }
        if index.entries.len() > ROWS {
            let mut nav = div().flex().items_center().gap(SM).child(format!(
                "Page {} of {}",
                browser.page + 1,
                index.entries.len().div_ceil(ROWS)
            ));
            for (label, page) in [
                ("Previous", browser.page.checked_sub(1)),
                (
                    "Next",
                    (start + ROWS < index.entries.len()).then_some(browser.page + 1),
                ),
            ] {
                if let Some(page) = page {
                    nav = nav.child(settings_control(label, label, c, cx, move |this, _, cx| {
                        this.gallery_mut().page = page;
                        cx.notify();
                    }));
                }
            }
            panel = panel.child(nav);
        }
        panel
    }
}
