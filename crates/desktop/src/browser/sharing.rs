//! A grant belongs to one mounted native view, not to a session's saved URL.
use std::rc::Rc;

use anyhow::{Context as _, Result};
use astynomux_client::browser_tools::{Call, Grant};
use gpui::{
    App, ClipboardItem, Context, Div, EventEmitter, SharedString, Task, div, prelude::*, rgb,
};
use tokio::sync::{mpsc, oneshot};
use url::Url;

use super::{BrowserPane, Chrome, Surface, button};
use crate::chrome::{ADDRESS_BASIS, XS};

pub(crate) struct ShareRequested(Url);
impl EventEmitter<ShareRequested> for BrowserPane {}

pub(super) struct Access {
    grant: Rc<Grant>,
    _dispatch: Task<()>,
}

impl Access {
    fn copy(&self, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(format!(
            "astynomux-cli browser {} read",
            self.grant.key()
        )));
    }
}

impl BrowserPane {
    pub(crate) fn share_if_current(
        &mut self,
        request: &ShareRequested,
        open: impl FnOnce() -> Result<(Grant, mpsc::Receiver<Call>)>,
        cx: &mut Context<Self>,
    ) {
        let Surface::Live(live) = &mut self.surface else {
            return;
        };
        if self.covered
            || self.url.as_ref() != Some(&request.0)
            || !live.view.agent_shareable()
            || live.access.is_some()
        {
            return;
        }
        let (grant, mut calls) = match open() {
            Ok(channel) => channel,
            Err(error) => {
                live.share_error = Some(format!("Cannot share this preview: {error:#}").into());
                cx.notify();
                return;
            }
        };
        let grant = Rc::new(grant);
        let lease = Rc::downgrade(&grant);
        let dispatch = cx.spawn(async move |pane, cx| {
            while let Some(Call { command, mut reply }) = calls.recv().await {
                if reply.is_closed() { continue; }
                let (send, result) = oneshot::channel();
                let dispatched = pane.update(cx, |pane, _| {
                    if let Surface::Live(live) = &pane.surface
                        && let Some(access) = &live.access
                        && Rc::as_ptr(&access.grant) == lease.as_ptr()
                    {
                        if pane.covered {
                            let _ = send.send(Err(anyhow::anyhow!("Preview is covered by Settings.")));
                        } else {
                            live.view.agent_command(command, send);
                        }
                        return true;
                    }
                    false
                });
                if !matches!(dispatched, Ok(true)) { break; }
                // A callback may outlive the document or a client deadline. Never
                // forward it after revocation, even if the next view has the same URL.
                tokio::select! {
                    _ = reply.closed() => (),
                    page = result => {
                        if lease.strong_count() == 0 { break; }
                        let _ = reply.send(page.context("preview closed before replying").and_then(|p| p));
                    }
                }
            }
        });
        let access = Access {
            grant,
            _dispatch: dispatch,
        };
        access.copy(cx);
        live.access = Some(access);
        live.share_error = None;
        cx.notify();
    }

    pub(super) fn share_error(&self) -> Option<SharedString> {
        match &self.surface {
            Surface::Live(live) => live.share_error.clone(),
            _ => None,
        }
    }

    pub(super) fn address_and_sharing(&self, c: Chrome, cx: &mut Context<Self>) -> Div {
        let row = div().flex().flex_wrap().items_start().gap(XS).child(
            div()
                .min_w_0()
                .flex_1()
                .flex_basis(ADDRESS_BASIS)
                .child(self.address.clone()),
        );
        match &self.surface {
            Surface::Live(live) if live.access.is_some() => row
                .child(
                    button("Copy command", c).on_click(cx.listener(|pane, _, _, cx| {
                        if let Surface::Live(live) = &pane.surface
                            && let Some(access) = &live.access
                        {
                            access.copy(cx);
                        }
                    })),
                )
                .child(
                    button("Stop sharing", c)
                        .text_color(rgb(c.attention))
                        .on_click(cx.listener(|pane, _, _, cx| {
                            if let Surface::Live(live) = &mut pane.surface {
                                live.access = None;
                                cx.notify();
                            }
                        })),
                ),
            Surface::Live(live) if live.view.agent_shareable() => row.child(
                button("Share & copy", c).on_click(cx.listener(|pane, _, _, cx| {
                    if let Some(url) = &pane.url {
                        cx.emit(ShareRequested(url.clone()));
                    }
                })),
            ),
            _ => row,
        }
    }
}
