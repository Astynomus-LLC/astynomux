//! The strip orders pane handles. All handles for a session borrow one attachment.
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OpenTab {
    Session { session: u64, pane: u64 },
    Pane(Arc<str>),
}

impl OpenTab {
    fn session(&self) -> Option<u64> {
        match self {
            Self::Session { session, .. } => Some(*session),
            Self::Pane(_) => None,
        }
    }
}

pub(super) struct Tab<V> {
    pub session: u64,
    pub name: String,
    pub view: V,
}

pub(super) struct Tabs<V> {
    pub open: Vec<OpenTab>,
    attachments: BTreeMap<u64, Tab<V>>,
    pub selected: Option<usize>,
}

impl<V> Default for Tabs<V> {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            attachments: BTreeMap::new(),
            selected: None,
        }
    }
}

impl<V> Tabs<V> {
    pub fn sessions(&self) -> impl Iterator<Item = &Tab<V>> {
        self.attachments.values()
    }

    pub fn tab(&self, id: u64) -> Option<&Tab<V>> {
        self.attachments.get(&id)
    }

    pub fn current(&self) -> Option<&OpenTab> {
        self.open.get(self.selected?)
    }

    pub fn active(&self) -> Option<&Tab<V>> {
        self.tab(self.current()?.session()?)
    }

    pub fn select(&mut self, id: &OpenTab) -> bool {
        if let Some(i) = self.open.iter().position(|t| t == id) {
            self.selected = Some(i);
            return true;
        }
        false
    }

    pub fn attach(&mut self, session: u64, pane: u64, new: impl FnOnce() -> Tab<V>) {
        if let Some(i) = self.open.iter().position(|t| t.session() == Some(session)) {
            self.selected = Some(i);
        } else {
            self.attachments.insert(session, new());
            self.selected = Some(self.open.len());
            self.open.push(OpenTab::Session { session, pane });
        }
    }

    /// Only a successful inspect from this session's own grid establishes pane
    /// membership. A session list, event label cache or failed read never does.
    pub fn sync_panes(
        &mut self,
        session: u64,
        panes: impl Iterator<Item = u64> + Clone,
        focus: Option<u64>,
    ) {
        let Some(first) = self.open.iter().position(|t| t.session() == Some(session)) else {
            return;
        };
        let count = self.open[first..]
            .iter()
            .take_while(|t| t.session() == Some(session))
            .count();
        let handles = panes.map(|pane| OpenTab::Session { session, pane });
        let active = self.current().cloned();
        if !self.open[first..first + count]
            .iter()
            .cloned()
            .eq(handles.clone())
        {
            self.open.splice(first..first + count, handles);
            if let Some(tab) = &active
                && !self.select(tab)
            {
                self.selected = Some(first);
            }
        }
        if active.as_ref().and_then(OpenTab::session) == Some(session)
            && let Some(pane) = focus
        {
            self.select(&OpenTab::Session { session, pane });
        }
    }

    pub fn open_pane(&mut self, id: Arc<str>) {
        if !self.select(&OpenTab::Pane(id.clone())) {
            self.selected = Some(self.open.len());
            self.open.push(OpenTab::Pane(id));
        }
    }

    pub fn retain_sessions(&mut self, mut keep: impl FnMut(u64) -> bool) {
        self.attachments.retain(|&id, _| keep(id));
        let selected = self.selected;
        let mut index = 0;
        let mut before = 0;
        self.open.retain(|t| {
            let keep = t
                .session()
                .is_none_or(|id| self.attachments.contains_key(&id));
            if keep && selected.is_some_and(|active| index < active) {
                before += 1;
            }
            index += 1;
            keep
        });
        self.selected = self.open.len().checked_sub(1).map(|last| before.min(last));
    }

    pub fn detach(&mut self, tab: &OpenTab) {
        if let Some(session) = tab.session() {
            self.retain_sessions(|id| id != session);
            return;
        }
        let current = self.current().cloned();
        let Some(index) = self.open.iter().position(|t| t == tab) else {
            return;
        };
        self.open.remove(index);
        if !current.as_ref().is_some_and(|t| self.select(t)) {
            self.selected = self.open.len().checked_sub(1).map(|last| index.min(last));
        }
    }

    pub fn next(&self, reverse: bool) -> Option<OpenTab> {
        let index = self.selected?;
        let n = self.open.len();
        Some(self.open[(index + if reverse { n - 1 } else { 1 }) % n].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn leaf(session: u64, pane: u64) -> OpenTab {
        OpenTab::Session { session, pane }
    }

    #[test]
    fn reattaching_selects_the_original_view_and_detaching_only_drops_that_view() {
        use std::rc::Rc;
        let sessions = [Rc::new("first child"), Rc::new("second child")];
        let mut tabs = Tabs::default();
        for (i, process) in sessions.iter().enumerate() {
            tabs.attach(i as u64, 10, || Tab {
                session: i as u64,
                name: i.to_string(),
                view: Rc::clone(process),
            });
        }
        assert_eq!(tabs.next(false), Some(leaf(0, 10)));
        tabs.attach(0, 10, || panic!("switching tabs must not attach again"));
        assert!(Rc::ptr_eq(&tabs.active().unwrap().view, &sessions[0]));
        assert_eq!(tabs.next(true), Some(leaf(1, 10)));
        tabs.detach(&leaf(0, 10));
        assert_eq!(Rc::strong_count(&sessions[0]), 1);
        assert!(Rc::ptr_eq(&tabs.active().unwrap().view, &sessions[1]));
        tabs.detach(&leaf(1, 10));
        assert!(tabs.active().is_none());
        assert_eq!(tabs.next(false), None);
    }

    #[test]
    fn a_pane_shares_the_tab_order_but_never_becomes_a_session_target() {
        let board: Arc<str> = "agent-status.board".into();
        let mut tabs = Tabs::default();
        for session in [4, 5] {
            tabs.attach(session, 10, || Tab {
                session,
                name: session.to_string(),
                view: (),
            });
            tabs.open_pane(board.clone());
        }
        assert_eq!(tabs.open.len(), 3);
        assert!(tabs.active().is_none());
        assert_eq!(tabs.next(true), Some(leaf(4, 10)));
        assert_eq!(tabs.next(false), Some(leaf(5, 10)));
        tabs.sync_panes(4, [10, 11].into_iter(), Some(11));
        assert!(matches!(tabs.current(), Some(OpenTab::Pane(id)) if id == &board));
        assert!(tabs.select(&leaf(4, 11)));
        assert_eq!(tabs.next(true), Some(leaf(4, 10)));
        tabs.sync_panes(4, [11].into_iter(), Some(11));
        assert_eq!(tabs.current(), Some(&leaf(4, 11)));
        assert_eq!(tabs.sessions().count(), 2);
        tabs.detach(&OpenTab::Pane(board));
        assert_eq!(tabs.next(false), Some(leaf(5, 10)));
        tabs.detach(&leaf(4, 11));
        tabs.sync_panes(4, [10, 11].into_iter(), None);
        assert_eq!(tabs.open, vec![leaf(5, 10)]);
    }
}
