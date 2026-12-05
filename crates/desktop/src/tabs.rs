//! Tabs are handles to views, never daemon sessions. Removing the last handle
//! drops that view's socket subscriptions; there is no process control here.
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TabId {
    Session(u64),
    Pane(Arc<str>),
}

pub(super) enum OpenTab<V> {
    Session(Tab<V>),
    Pane(Arc<str>),
}

impl<V> OpenTab<V> {
    pub fn id(&self) -> TabId {
        match self {
            Self::Session(t) => TabId::Session(t.session),
            Self::Pane(id) => TabId::Pane(id.clone()),
        }
    }

    fn matches(&self, key: &TabId) -> bool {
        match (self, key) {
            (Self::Session(t), TabId::Session(id)) => t.session == *id,
            (Self::Pane(a), TabId::Pane(b)) => a == b,
            _ => false,
        }
    }

    pub fn session(&self) -> Option<&Tab<V>> {
        match self {
            Self::Session(t) => Some(t),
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
    pub open: Vec<OpenTab<V>>,
    pub selected: Option<usize>,
}

impl<V> Default for Tabs<V> {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            selected: None,
        }
    }
}

impl<V> Tabs<V> {
    pub fn sessions(&self) -> impl Iterator<Item = &Tab<V>> {
        self.open.iter().filter_map(OpenTab::session)
    }

    pub fn tab(&self, id: u64) -> Option<&Tab<V>> {
        self.sessions().find(|t| t.session == id)
    }

    pub fn current(&self) -> Option<&OpenTab<V>> {
        self.open.get(self.selected?)
    }

    pub fn active(&self) -> Option<&Tab<V>> {
        self.current()?.session()
    }

    pub fn select(&mut self, id: &TabId) -> bool {
        if let Some(i) = self.open.iter().position(|t| t.matches(id)) {
            self.selected = Some(i);
            return true;
        }
        false
    }

    pub fn attach(&mut self, id: u64, new: impl FnOnce() -> Tab<V>) {
        if !self.select(&TabId::Session(id)) {
            self.selected = Some(self.open.len());
            self.open.push(OpenTab::Session(new()));
        }
    }

    pub fn open_pane(&mut self, id: Arc<str>) {
        if !self.select(&TabId::Pane(id.clone())) {
            self.selected = Some(self.open.len());
            self.open.push(OpenTab::Pane(id));
        }
    }

    pub fn close(&mut self, id: &TabId) {
        if let Some(i) = self.open.iter().position(|t| t.matches(id)) {
            self.open.remove(i);
            self.selected = self.selected.and_then(|active| {
                if active > i {
                    Some(active - 1)
                } else if active < self.open.len() {
                    Some(active)
                } else {
                    self.open.len().checked_sub(1)
                }
            });
        }
    }

    pub fn next(&self, reverse: bool) -> Option<TabId> {
        let index = self.selected?;
        let n = self.open.len();
        Some(self.open[(index + if reverse { n - 1 } else { 1 }) % n].id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reattaching_selects_the_original_view_and_detaching_only_drops_that_view() {
        use std::rc::Rc;
        let sessions = [Rc::new("first child"), Rc::new("second child")];
        let mut tabs = Tabs::default();
        for (i, process) in sessions.iter().enumerate() {
            tabs.attach(i as u64, || Tab {
                session: i as u64,
                name: i.to_string(),
                view: Rc::clone(process),
            });
        }
        assert_eq!(tabs.next(false), Some(TabId::Session(0)));
        tabs.attach(0, || panic!("switching tabs must not attach again"));
        assert!(Rc::ptr_eq(&tabs.active().unwrap().view, &sessions[0]));
        assert_eq!(tabs.next(true), Some(TabId::Session(1)));
        tabs.close(&TabId::Session(0));
        assert_eq!(Rc::strong_count(&sessions[0]), 1);
        assert!(Rc::ptr_eq(&tabs.active().unwrap().view, &sessions[1]));
        tabs.close(&TabId::Session(1));
        assert!(tabs.active().is_none());
        assert_eq!(tabs.next(false), None);
    }

    #[test]
    fn a_pane_shares_the_tab_order_but_never_becomes_a_session_target() {
        let board: Arc<str> = "agent-status.board".into();
        let mut tabs = Tabs::default();
        for session in [4, 5] {
            tabs.attach(session, || Tab {
                session,
                name: session.to_string(),
                view: (),
            });
            tabs.open_pane(board.clone());
        }
        assert_eq!(tabs.open.len(), 3);
        assert!(tabs.active().is_none());
        assert_eq!(tabs.next(true), Some(TabId::Session(4)));
        assert_eq!(tabs.next(false), Some(TabId::Session(5)));
        tabs.close(&TabId::Session(4));
        assert!(matches!(tabs.current(), Some(OpenTab::Pane(id)) if id == &board));
        tabs.close(&TabId::Pane(board));
        assert_eq!(tabs.active().unwrap().session, 5);
    }
}
