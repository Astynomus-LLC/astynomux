use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashMap},
    ops::Bound::{Excluded, Unbounded},
    sync::Arc,
};

use astynomux_client::conversation::ConversationItem;
use gpui::{ListAlignment, ListState};

use super::cards::Card;
use crate::chrome::XL;

pub(super) struct Row {
    pub item: Arc<ConversationItem>,
    card: OnceCell<Box<Card>>,
    pub expanded: [bool; 3], // message, arguments, result
}

impl Row {
    fn new(item: &Arc<ConversationItem>) -> Self {
        Self {
            item: item.clone(),
            card: OnceCell::new(),
            expanded: [false; 3],
        }
    }

    pub fn card(&self) -> &Card {
        self.card
            .get_or_init(|| Box::new(Card::from(self.item.as_ref())))
    }
}

pub(super) struct Presentation {
    pub rows: Vec<Row>,
    pub list: ListState,
    cut: Option<(u64, u64)>,
    tools: HashMap<String, usize>,
    unanswered: HashMap<u64, usize>,
    pub requests: BTreeSet<usize>,
    pub selected: Option<usize>,
}

fn pending_key(item: &ConversationItem) -> Option<u64> {
    match item {
        ConversationItem::Permission {
            request_key,
            outcome: None,
            ..
        } => Some(*request_key),
        _ => None,
    }
}

impl Presentation {
    pub fn new() -> Self {
        Self {
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Bottom, XL),
            cut: None,
            tools: HashMap::new(),
            unanswered: HashMap::new(),
            requests: BTreeSet::new(),
            selected: None,
        }
    }

    pub fn clear(&mut self) {
        if self.cut.take().is_some() {
            self.rows.clear();
            self.tools.clear();
            self.unanswered.clear();
            self.requests.clear();
            self.selected = None;
            self.list.reset(0);
        }
    }

    pub fn sync(
        &mut self,
        generation: u64,
        revision: u64,
        items: &[Arc<ConversationItem>],
        changed: Option<usize>,
        permission_keys: Option<&[u64]>,
    ) {
        let previous = self.cut;
        if previous == Some((generation, revision)) {
            if permission_keys.is_some() {
                self.sync_permissions(permission_keys);
            }
            return;
        }
        let fresh = previous.is_none_or(|(g, _)| g != generation);
        if fresh {
            self.clear();
        }
        let old_len = self.rows.len();
        // A watch may skip revisions between paints. Across a skipped revision,
        // test Arc identity, not deep equality (files and tool output can be large).
        if let Some(i) = changed
            .filter(|_| !fresh && previous.and_then(|(_, r)| r.checked_add(1)) == Some(revision))
        {
            if i < old_len {
                self.replace(i, &items[i]);
            }
        } else {
            for (i, item) in items[..old_len].iter().enumerate() {
                if !Arc::ptr_eq(&self.rows[i].item, item) {
                    self.replace(i, item);
                }
            }
        }
        for (i, item) in items.iter().enumerate().skip(old_len) {
            self.register(i, item);
            self.rows.push(Row::new(item));
        }
        if items.len() > old_len {
            self.list.splice(old_len..old_len, items.len() - old_len);
        }
        self.cut = Some((generation, revision));
        self.sync_permissions(permission_keys);
    }

    fn register(&mut self, i: usize, item: &ConversationItem) {
        match item {
            ConversationItem::Tool { call, .. } => {
                self.tools.insert(call.tool_id.clone(), i);
            }
            ConversationItem::Permission {
                request_key,
                outcome: None,
                ..
            } => {
                self.unanswered.insert(*request_key, i);
            }
            _ => {}
        }
    }

    fn replace(&mut self, i: usize, item: &Arc<ConversationItem>) {
        let old = &self.rows[i].item;
        if let Some(key) = pending_key(old) {
            self.unanswered.remove(&key);
        }
        if let ConversationItem::Tool { call, .. } = old.as_ref() {
            self.tools.remove(&call.tool_id);
        }
        self.register(i, item);
        self.rows[i].item = item.clone();
        self.rows[i].card.take();
        self.remeasure(i);
    }

    fn sync_permissions(&mut self, live_keys: Option<&[u64]>) {
        // Old daemons deduced pending controls from unanswered rows. New
        // daemons can retire a request without adding a transcript decision.
        let listed = live_keys.map(|keys| {
            keys.iter()
                .filter_map(|key| self.unanswered.get(key))
                .copied()
        });
        let unchanged = if let Some(mut listed) = listed.clone() {
            listed.clone().count() == self.requests.len()
                && listed.all(|i| self.requests.contains(&i))
        } else {
            self.unanswered.len() == self.requests.len()
                && self.unanswered.values().all(|i| self.requests.contains(i))
        };
        if unchanged {
            return;
        }
        let current: BTreeSet<_> = if let Some(listed) = listed {
            listed.collect()
        } else {
            self.unanswered.values().copied().collect()
        };
        self.selected = match self.selected {
            Some(i) if current.contains(&i) => Some(i),
            Some(i) => current.range(i..).next().or(current.first()).copied(),
            None => current.difference(&self.requests).next().copied(),
        };
        for &i in current.symmetric_difference(&self.requests) {
            self.remeasure(i);
        }
        self.requests = current;
    }

    pub fn remeasure(&self, i: usize) {
        // splice resets the offset within a replaced row. Preserve a reader's
        // anchor, especially when they scroll inside a long streaming message.
        let anchor = self.list.logical_scroll_top();
        self.list.splice(i..i + 1, 1);
        if anchor.item_ix == i {
            self.list.scroll_to(anchor);
        }
    }

    pub fn generation(&self) -> Option<u64> {
        self.cut.map(|(g, _)| g)
    }

    pub fn request_key(&self, index: usize) -> Option<u64> {
        pending_key(&self.rows.get(index)?.item)
    }

    pub fn pending_request(&self, key: u64) -> Option<usize> {
        self.requests
            .iter()
            .copied()
            .find(|&i| self.request_key(i) == Some(key))
    }

    pub fn attachment_id(&self) -> gpui::ElementId {
        match self.cut {
            Some((generation, _)) => ("conversation", generation).into(),
            None => "conversation-status".into(),
        }
    }

    pub fn tool(&self, tool_id: &str) -> Option<usize> {
        self.tools.get(tool_id).copied()
    }

    pub fn neighbors(&self, i: usize) -> (Option<usize>, Option<usize>) {
        (
            self.requests.range(..i).next_back().copied(),
            self.requests
                .range((Excluded(i), Unbounded))
                .next()
                .copied(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_client::conversation::{Role, ToolCall};

    fn request(id: u64, tool_id: &str) -> Arc<ConversationItem> {
        Arc::new(ConversationItem::Permission {
            id,
            request_key: id,
            tool_id: tool_id.into(),
            options: vec![],
            outcome: None,
        })
    }
    fn tool(id: u64, tool_id: &str) -> Arc<ConversationItem> {
        Arc::new(ConversationItem::Tool {
            id,
            call: Arc::new(ToolCall {
                tool_id: tool_id.into(),
                name: None,
                title: None,
                kind: None,
                arguments: None,
                status: None,
                result: None,
                locations: vec![],
            }),
        })
    }
    fn message(id: u64) -> Arc<ConversationItem> {
        Arc::new(ConversationItem::Message {
            id,
            role: Role::Agent,
            text: "hello".into(),
        })
    }

    #[test]
    fn streaming_keeps_a_readers_offset_inside_the_changed_message() {
        let mut scene = Presentation::new();
        let long_message = |tail: &str| {
            Arc::new(ConversationItem::Message {
                id: 1,
                role: Role::Agent,
                text: format!("{}{tail}", "line\n".repeat(32)),
            })
        };
        let mut items = vec![long_message("")];
        scene.sync(1, 1, &items, None, None);
        scene.list.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: XL,
        });
        items[0] = long_message("next line");
        items.push(message(2));
        scene.sync(1, 3, &items, Some(1), None);
        let anchor = scene.list.logical_scroll_top();
        assert_eq!(anchor.item_ix, 0);
        assert_eq!(anchor.offset_in_item, XL);
        scene.sync(2, 3, &items, None, None);
        assert_eq!(scene.list.logical_scroll_top().item_ix, items.len());
    }

    #[test]
    fn permits_late_tool_details_and_independent_requests() {
        let mut scene = Presentation::new();
        let mut items = vec![tool(1, "unrelated"), request(2, "target")];
        scene.sync(1, 5, &items, None, None);
        assert_eq!(scene.selected, Some(1));
        assert_eq!(scene.tool("target"), None);
        scene.selected = None; // closed locally, not approved
        items.push(tool(3, "target"));
        scene.sync(1, 6, &items, Some(2), None);
        assert_eq!(scene.tool("target"), Some(2));
        assert_eq!(scene.selected, None);
        items.push(request(4, "unrelated"));
        scene.sync(1, 7, &items, Some(3), None);
        assert_eq!(scene.selected, Some(3));
        assert_eq!(scene.neighbors(3), (Some(1), None));
        assert_eq!(scene.neighbors(1), (None, Some(3)));
    }

    fn decide(
        item: &mut Arc<ConversationItem>,
        decision: astynomux_client::conversation::PermissionOutcome,
    ) {
        let ConversationItem::Permission { outcome, .. } = Arc::make_mut(item) else {
            unreachable!()
        };
        *outcome = Some(decision);
    }

    #[test]
    fn decisions_advance_only_live_requests_and_do_not_reopen_on_reattach() {
        use astynomux_client::conversation::PermissionOutcome;
        let mut scene = Presentation::new();
        let mut items = vec![request(7, "a"), request(8, "b"), request(9, "c")];
        decide(
            &mut items[0],
            PermissionOutcome::Selected {
                option_id: "opaque".into(),
            },
        );
        scene.sync(1, 4, &items, None, None);
        assert_eq!(scene.selected.and_then(|i| scene.request_key(i)), Some(8));
        decide(&mut items[1], PermissionOutcome::Cancelled);
        scene.sync(1, 5, &items, Some(1), None);
        assert_eq!(scene.selected.and_then(|i| scene.request_key(i)), Some(9));
        decide(&mut items[2], PermissionOutcome::Cancelled);
        scene.sync(1, 6, &items, Some(2), None);
        assert_eq!(scene.selected, None);
        scene.sync(2, 6, &items, None, None);
        assert_eq!(scene.selected, None);
        assert!(scene.pending_request(7).is_none());
    }

    #[test]
    fn coalesced_changes_replace_indexes_and_reattach_drops_old_requests() {
        let mut scene = Presentation::new();
        let mut items = vec![tool(1, "old"), request(2, "old"), request(3, "next")];
        scene.sync(1, 3, &items, None, None);
        items[0] = tool(1, "next");
        items[1] = message(2);
        scene.sync(1, 5, &items, Some(1), None);
        assert_eq!(scene.tool("old"), None);
        assert_eq!(scene.tool("next"), Some(0));
        assert_eq!(scene.selected, Some(2));
        scene.sync(2, 5, &[message(1)], None, None);
        assert_eq!(scene.selected, None);
        assert!(scene.requests.is_empty());
        assert_eq!(scene.tool("next"), None);
    }

    #[test]
    fn dismissing_live_permissions_closes_approvals_without_removing_history() {
        let mut scene = Presentation::new();
        let items = [request(2, "edit")];
        scene.sync(1, 3, &items, None, Some(&[2]));
        assert_eq!(scene.selected, Some(0));
        // A controls-only update keeps exactly the same transcript revision.
        scene.sync(1, 3, &items, None, Some(&[]));
        assert_eq!(scene.selected, None);
        assert!(scene.pending_request(2).is_none());
        assert_eq!(scene.rows[0].item, items[0]);
        scene.sync(2, 3, &items, None, Some(&[]));
        assert!(scene.pending_request(2).is_none());
    }
}
