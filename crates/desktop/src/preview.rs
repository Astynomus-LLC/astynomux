//! The window owns URL choices. Only the displayed session has a native view;
//! detaching a tab does not discard its typed address or close a daemon pane.
use std::collections::BTreeMap;

use astynomux_client::{SessionInfo, SessionView, browser_tools::Grant};
use gpui::{Context, Entity, Subscription, prelude::*};
use url::Url;

use crate::{
    SessionWindow,
    browser::{BrowserPane, ShareRequested, SubmittedUrl},
    grid::{AppLocation, SessionGrid},
};

struct Mounted {
    session: u64,
    grid: Entity<SessionGrid>,
    pane: Entity<BrowserPane>,
    _subscriptions: [Subscription; 3],
}

#[derive(Default)]
pub(super) struct PreviewDock {
    pub open: bool,
    typed: BTreeMap<u64, Url>,
    mounted: Option<Mounted>,
}

impl PreviewDock {
    pub fn pane(&self) -> Option<&Entity<BrowserPane>> {
        self.mounted.as_ref().map(|m| &m.pane)
    }

    pub fn retain_sessions(&mut self, previous: Option<&[SessionInfo]>, current: &[SessionInfo]) {
        self.typed.retain(|id, _| {
            current.iter().any(|s| s.id == *id)
                || previous.is_some_and(|old| !old.iter().any(|s| s.id == *id))
        });
    }
}

impl SessionWindow {
    pub(super) fn toggle_browser(&mut self, cx: &mut Context<Self>) {
        if self.scope.host.is_some()
            || self.plugins.occupies_workspace()
            || !matches!(self.view, SessionView::Ready(_))
            || self.tabs.active().is_none()
        {
            return;
        }
        self.preview.open = !self.preview.open;
        self.sync_browser(cx);
        cx.notify();
    }

    pub(super) fn sync_browser(&mut self, cx: &mut Context<Self>) {
        let selected = self.tabs.active().filter(|_| {
            self.scope.host.is_none()
                && !self.plugins.occupies_workspace()
                && self.preview.open
                && matches!(self.view, SessionView::Ready(_))
        });
        let device = self.settings.preview_device();
        let covered = self.settings_dialog.is_some() || self.plugins.palette_open();
        if self.preview.mounted.as_ref().map(|m| m.session) == selected.map(|t| t.session) {
            if let Some(mount) = &self.preview.mounted {
                mount
                    .pane
                    .update(cx, |pane, cx| pane.sync_presentation(device, covered, cx));
            }
            return;
        }
        if let Some(old) = self.preview.mounted.take() {
            // A rendered GPUI frame can still retain the old entity. Unmount
            // the platform child immediately, not when that frame is reclaimed.
            old.pane.update(cx, |p, cx| p.set_url(None, cx));
            old.grid.update(cx, |g, cx| g.preview(false, cx));
        }
        let Some(tab) = selected else { return };
        let session = tab.session;
        let grid = tab.view.grid.clone();
        let typed = self.preview.typed.get(&session);
        let announced = grid.update(cx, |g, cx| g.preview(typed.is_none(), cx));
        let pane = cx.new(|cx| BrowserPane::new(typed.cloned().or(announced), device, covered, cx));
        let location = cx.subscribe(&grid, |this, source, found: &AppLocation, cx| {
            if let Some(m) = &this.preview.mounted
                && m.grid == source
                && !this.preview.typed.contains_key(&m.session)
            {
                m.pane
                    .update(cx, |p, cx| p.set_url(found.0.as_deref().cloned(), cx));
            }
        });
        let submit = cx.subscribe(&pane, |this, pane, submitted: &SubmittedUrl, cx| {
            let Some(m) = this.preview.mounted.as_ref().filter(|m| m.pane == pane) else {
                return;
            };
            if let Some(url) = &submitted.0 {
                this.preview.typed.insert(m.session, url.clone());
                m.grid.update(cx, |g, cx| g.preview(false, cx));
            } else {
                this.preview.typed.remove(&m.session);
                let default = m.grid.update(cx, |g, cx| g.preview(true, cx));
                pane.update(cx, |p, cx| p.set_url(default, cx));
            }
        });
        let share = cx.subscribe(&pane, |this, source, request: &ShareRequested, cx| {
            let Some(m) = this.preview.mounted.as_ref().filter(|m| m.pane == source) else {
                return;
            };
            let Some(client) = &this.client else { return };
            source.update(cx, |p, cx| {
                p.share_if_current(request, || Grant::open(client, m.session, &this.io), cx);
            });
        });
        self.preview.mounted = Some(Mounted {
            session,
            grid,
            pane,
            _subscriptions: [location, submit, share],
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_roster_cut_cannot_forget_a_new_tabs_typed_address() {
        let session = |id| SessionInfo {
            id,
            name: id.to_string(),
            pane: id + 1,
            worktree: None,
            running: Some(true),
            settlement: Default::default(),
        };
        let old = [session(1), session(3)];
        let next = [session(3), session(5)];
        let mut dock = PreviewDock::default();
        let url = Url::parse("http://localhost:9000/").unwrap();
        for id in [1, 3, 5] {
            dock.typed.insert(id, url.clone());
        }
        dock.retain_sessions(Some(&old), &old);
        assert_eq!(dock.typed.get(&5), Some(&url));
        dock.retain_sessions(Some(&old), &next);
        assert!(!dock.typed.contains_key(&1));
        assert_eq!(dock.typed.get(&3), Some(&url));
        assert_eq!(dock.typed.get(&5), Some(&url));
    }
}
