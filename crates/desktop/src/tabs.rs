//! Tabs are handles to views, never daemon sessions. Removing the last handle
//! drops that view's socket subscriptions; there is no process control here.
pub(super) struct Tab<V> {
    pub session: u64,
    pub name: String,
    pub view: V,
}

pub(super) struct Tabs<V> {
    pub open: Vec<Tab<V>>,
    pub active: Option<u64>,
}

impl<V> Default for Tabs<V> {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            active: None,
        }
    }
}

impl<V> Tabs<V> {
    pub fn tab(&self, id: u64) -> Option<&Tab<V>> {
        self.open.iter().find(|t| t.session == id)
    }
    pub fn active(&self) -> Option<&Tab<V>> {
        self.tab(self.active?)
    }

    pub fn attach(&mut self, id: u64, new: impl FnOnce() -> Tab<V>) {
        if self.tab(id).is_none() {
            self.open.push(new());
        }
        self.active = Some(id);
    }

    pub fn close(&mut self, id: u64) {
        if let Some(i) = self.open.iter().position(|t| t.session == id) {
            self.open.remove(i);
            if self.active == Some(id) {
                self.active = self
                    .open
                    .get(i)
                    .or_else(|| self.open.last())
                    .map(|t| t.session);
            }
        }
    }

    pub fn next(&self, reverse: bool) -> Option<u64> {
        let index = self
            .open
            .iter()
            .position(|t| Some(t.session) == self.active)?;
        let n = self.open.len();
        Some(self.open[(index + if reverse { n - 1 } else { 1 }) % n].session)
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
        assert_eq!(tabs.next(false), Some(0));
        tabs.attach(0, || panic!("switching tabs must not attach again"));
        assert!(Rc::ptr_eq(&tabs.active().unwrap().view, &sessions[0]));
        assert_eq!(tabs.next(true), Some(1));
        tabs.close(0);
        assert_eq!(Rc::strong_count(&sessions[0]), 1);
        assert!(Rc::ptr_eq(&tabs.active().unwrap().view, &sessions[1]));
        tabs.close(1);
        assert!(tabs.active().is_none());
        assert_eq!(tabs.next(false), None);
    }
}
