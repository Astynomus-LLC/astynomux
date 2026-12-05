use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Weak},
};

use astynomux_client::{
    TreeCut, TreeView,
    surface::{Region, UiKind, UiNode, UiTree, ViewportHint},
};
use gpui::{
    AnyElement, Context, ListAlignment, ListOffset, ListState, Pixels, ScrollHandle, div, list,
    point, prelude::*, px, relative,
};

use super::{Row, TerminalPane, layout, node, within};
use crate::chrome::{CONVERSATION_WIDTH, HAIR, LG, LINE, SM, XL, XS};

const VIRTUAL_ROWS: usize = 48;
// GPUI caches the height of a measured list row. Track only the identities of
// nodes in rows it actually measured: an edit to a grandchild can change that
// height without changing the row's own Arc. No materialized text lives here.
type Measured = Rc<RefCell<HashMap<u64, Vec<(u64, Weak<UiNode>)>>>>;

pub(super) struct Transcript {
    rows: Rc<Vec<Row>>,
    measured: Measured,
    list: ListState,
    scroll: ScrollHandle,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            rows: Rc::default(),
            measured: Rc::default(),
            list: ListState::new(0, ListAlignment::Top, XL),
            scroll: ScrollHandle::new(),
        }
    }
}

fn identities(tree: &UiTree, arc: &Arc<UiNode>, out: &mut Vec<(u64, Weak<UiNode>)>) {
    out.push((arc.id, Arc::downgrade(arc)));
    if arc.content.hidden == Some(true) {
        return;
    }
    for child in &arc.children {
        if let Some(ch) = tree.nodes.get(child) {
            identities(tree, ch, out);
        }
    }
}

fn row(tree: &UiTree, r: Row, cx: &mut Context<TerminalPane>) -> AnyElement {
    let n = &tree.nodes[&r.id];
    let content = node::render(
        tree,
        n,
        tree.nodes.get(&r.parent).map(AsRef::as_ref),
        Region::Main,
        r.enabled,
        cx,
    );
    div()
        .id(("transcript-row", n.id))
        .w_full()
        .min_w_0()
        .flex_none()
        .px(LG)
        .py(XS)
        .child(content)
        .into_any_element()
}

impl Transcript {
    pub(super) fn welcome(&self, tree: &UiTree) -> bool {
        let mut welcome = false;
        for r in self.rows.iter() {
            let n = &tree.nodes[&r.id];
            if layout::role(n, "welcome") {
                welcome = true;
            } else if n.kind != UiKind::Spacer {
                return false;
            }
        }
        welcome
    }

    pub(super) fn sync(
        &mut self,
        tree: &UiTree,
        rows: impl Iterator<Item = Row>,
        hints: &[ViewportHint],
    ) {
        let old = &self.rows;
        let large = old.len() >= VIRTUAL_ROWS;
        let tail = if large {
            self.list.scroll_px_offset_for_scrollbar().y
                + self.list.max_offset_for_scrollbar().height
                <= HAIR
        } else {
            self.scroll.offset().y + self.scroll.max_offset().height <= HAIR
        };
        // Unchanged row order is typical (a streaming line, or a dock/picker
        // edit). Don't copy that vector on every watched revision.
        let mut incoming = rows.enumerate();
        let mut prefix = 0;
        let mut replacement = None;
        while let Some((i, r)) = incoming.next() {
            if old.get(i) == Some(&r) {
                prefix += 1;
                continue;
            }
            let mut new = Vec::with_capacity(old.len().max(i + 1));
            new.extend_from_slice(&old[..i]);
            new.push(r);
            new.extend(incoming.map(|(_, r)| r));
            replacement = Some(new);
            break;
        }
        if replacement.is_none() && prefix < old.len() {
            replacement = Some(old[..prefix].to_vec());
        }
        if let Some(new) = replacement {
            let new_large = new.len() >= VIRTUAL_ROWS;
            if !new_large || !large {
                let first_visible = if large {
                    self.list.logical_scroll_top().item_ix
                } else {
                    self.scroll.top_item()
                };
                self.measured.borrow_mut().clear();
                self.list.reset(if new_large { new.len() } else { 0 });
                if large && !new_large {
                    self.scroll
                        .scroll_to_item(first_visible.min(new.len().saturating_sub(1)));
                }
                if new_large {
                    self.list.scroll_to(ListOffset {
                        item_ix: first_visible,
                        offset_in_item: Pixels::ZERO,
                    });
                }
            } else {
                let suffix = old[prefix..]
                    .iter()
                    .rev()
                    .zip(new[prefix..].iter().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                let end = old.len() - suffix;
                self.list.splice(prefix..end, new.len() - prefix - suffix);
                let mut measured = self.measured.borrow_mut();
                for r in &old[prefix..end] {
                    measured.remove(&r.id);
                }
            }
            self.rows = Rc::new(new);
        }
        if self.rows.len() >= VIRTUAL_ROWS {
            let anchor = self.list.logical_scroll_top();
            let mut measured = self.measured.borrow_mut();
            for (i, r) in self.rows.iter().enumerate() {
                let changed = measured.get(&r.id).is_some_and(|nodes| {
                    nodes.iter().any(|(id, old)| {
                        tree.nodes
                            .get(id)
                            .is_none_or(|new| old.as_ptr() != Arc::as_ptr(new))
                    })
                });
                if changed {
                    measured.remove(&r.id);
                    self.list.splice(i..i + 1, 1);
                    if anchor.item_ix == i {
                        self.list.scroll_to(anchor);
                    }
                }
            }
        }
        if tail && hints.is_empty() && tree.mode == "inline" {
            self.end();
        }
        for hint in hints {
            self.hint(tree, hint);
        }
    }

    fn end(&self) {
        if self.rows.len() >= VIRTUAL_ROWS {
            self.list.scroll_to(ListOffset {
                item_ix: self.rows.len(),
                offset_in_item: Pixels::ZERO,
            });
        } else {
            self.scroll.scroll_to_bottom();
        }
    }

    fn hint(&self, tree: &UiTree, hint: &ViewportHint) {
        let id = match hint {
            ViewportHint::Reveal { node, .. } | ViewportHint::Scroll { node, .. } => *node,
        };
        let index = self
            .rows
            .iter()
            .position(|r| within(tree, &tree.nodes[&r.id], &|n| n.id == id));
        if index.is_none() && id != tree.root && !self.rows.iter().any(|r| r.parent == id) {
            return;
        }
        let large = self.rows.len() >= VIRTUAL_ROWS;
        match hint {
            ViewportHint::Reveal { position, .. } => {
                let Some(i) = index else { return };
                if large {
                    if let Some(bounds) = self.list.bounds_for_item(i) {
                        let view = self.list.viewport_bounds();
                        match position.as_str() {
                            "start" => self.list.scroll_by(bounds.top() - view.top()),
                            "end" => self.list.scroll_by(bounds.bottom() - view.bottom()),
                            _ => self.list.scroll_to_reveal_item(i),
                        }
                    } else {
                        // An unmeasured row has no pixel offset yet.
                        self.list.scroll_to(ListOffset {
                            item_ix: i,
                            offset_in_item: Pixels::ZERO,
                        });
                    }
                } else if position == "start" {
                    self.scroll.scroll_to_top_of_item(i);
                } else if position == "end"
                    && let Some(bounds) = self.scroll.bounds_for_item(i)
                {
                    self.scroll.set_offset(point(
                        self.scroll.offset().x,
                        self.scroll.bounds().bottom() - bounds.bottom(),
                    ));
                } else {
                    self.scroll.scroll_to_item(i);
                }
            }
            ViewportHint::Scroll { direction, .. } => match direction.as_str() {
                "start" if large => self.list.scroll_to(ListOffset::default()),
                "start" => self.scroll.scroll_to_top_of_item(0),
                "end" => self.end(),
                dir => {
                    let page = if large {
                        self.list.viewport_bounds().size.height
                    } else {
                        self.scroll.bounds().size.height
                    };
                    let dy = match dir {
                        "line-up" => -LINE,
                        "line-down" => LINE,
                        "page-up" => -page,
                        "page-down" => page,
                        _ => return,
                    };
                    if large {
                        self.list.scroll_by(dy);
                    } else {
                        self.scroll
                            .set_offset(self.scroll.offset() - point(px(0.), dy));
                    }
                }
            },
        }
    }

    pub(super) fn render(
        &self,
        cut: &TreeCut,
        tree: &UiTree,
        welcome: bool,
        cx: &mut Context<TerminalPane>,
    ) -> AnyElement {
        if self.rows.len() < VIRTUAL_ROWS {
            let mut body = div()
                .id("main-transcript")
                .flex()
                .flex_col()
                .min_h_0()
                .min_w_0()
                .w_full()
                .when(tree.mode != "screen", |d| d.max_w(CONVERSATION_WIDTH))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .py(SM);
            if welcome {
                body = body.h(relative(0.4)).justify_center();
            } else {
                body = body.flex_1();
            }
            return body
                .children(self.rows.iter().map(|r| row(tree, *r, cx)))
                .into_any_element();
        }
        let scope = (cut.generation, cut.revision, tree.id);
        let pane = cx.weak_entity();
        let rows = self.rows.clone();
        let measured = self.measured.clone();
        list(self.list.clone(), move |i, _, cx| {
            pane.update(cx, |pane, cx| {
                let view = pane.tree_view()?.borrow();
                let TreeView::Ready(cut) = &*view else {
                    return None;
                };
                let tree = cut.tree.as_ref()?;
                if (cut.generation, cut.revision, tree.id) != scope {
                    return None;
                }
                let r = *rows.get(i)?;
                measured.borrow_mut().entry(r.id).or_insert_with(|| {
                    let mut stamps = Vec::new();
                    identities(tree, &tree.nodes[&r.id], &mut stamps);
                    stamps
                });
                Some(row(tree, r, cx))
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| div().into_any_element())
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .when(tree.mode != "screen", |d| d.max_w(CONVERSATION_WIDTH))
        .into_any_element()
    }
}
