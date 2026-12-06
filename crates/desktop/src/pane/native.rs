//! Renders the daemon's currently visible document. Only viewport measurements
//! live here: input, focus, selection and the document itself belong to the app.
mod layout;
mod node;
mod picker;
mod text;
mod transcript;

use astynomux_client::{
    TreeCut,
    surface::{Region, UiKind, UiNode, UiTree},
};
use gpui::{AnyElement, Context, Hsla, div, prelude::*, px, relative, rgb};

use super::TerminalPane;
use crate::chrome::{BODY, CAPTION, CONVERSATION_WIDTH, LG, LINE, MD, PANE_RADIUS, SM, XS};
use transcript::Transcript;

#[derive(Default)]
pub(super) struct NativeScene {
    transcript: Transcript,
    surface: Option<(u64, u64)>,
    revision: Option<(u64, bool)>,
}

/// A bare region column supplies the transcript's rows, not a single huge
/// list item. Keep dressed containers intact (including their own actions).
fn transparent_main(n: &UiNode) -> bool {
    use astynomux_client::surface::Presentation;
    n.kind == UiKind::Column
        && n.content
            == Presentation {
                region: Some(Region::Main),
                hidden: n.content.hidden,
                disabled: n.content.disabled,
                ..Default::default()
            }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Row {
    id: u64,
    parent: u64,
    enabled: bool,
}

fn main_rows<'a>(
    tree: &'a UiTree,
    root: &'a UiNode,
    enabled: bool,
) -> impl Iterator<Item = Row> + 'a {
    node::children(tree, root)
        .filter(|n| !matches!(n.content.region, Some(Region::Dock | Region::Layer)))
        .flat_map(move |n| {
            let (ids, parent, enabled) = if transparent_main(n) {
                (
                    n.children.as_slice(),
                    n.id,
                    enabled && n.content.disabled != Some(true),
                )
            } else {
                (std::slice::from_ref(&n.id), root.id, enabled)
            };
            ids.iter().filter_map(move |id| {
                tree.nodes
                    .get(id)
                    .filter(|v| v.content.hidden != Some(true))
                    .map(|_| Row {
                        id: *id,
                        parent,
                        enabled,
                    })
            })
        })
}

fn within(tree: &UiTree, n: &UiNode, test: &impl Fn(&UiNode) -> bool) -> bool {
    test(n) || node::children(tree, n).any(|ch| within(tree, ch, test))
}

impl NativeScene {
    pub(super) fn render(
        &mut self,
        cut: &TreeCut,
        writable: bool,
        cx: &mut Context<TerminalPane>,
    ) -> AnyElement {
        let tree = cut
            .tree
            .as_ref()
            .expect("native scene requires a visible tree");
        let key = (cut.generation, tree.id);
        if self.surface != Some(key) {
            *self = Self {
                surface: Some(key),
                ..Self::default()
            };
        }
        let previous = self.revision.replace((cut.revision, writable));
        let c = crate::chrome::TrustedChrome::current(cx);
        let mut scene = div()
            .id(("native-tree", tree.id))
            .relative()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .text_size(BODY)
            .text_color(rgb(c.ink))
            .line_height(LINE);
        let Some(root) = tree
            .nodes
            .get(&tree.root)
            .filter(|n| n.content.hidden != Some(true))
        else {
            return scene.into_any_element();
        };
        let enabled = writable && !tree.suspended && root.content.disabled != Some(true);
        let screen = tree.mode == "screen";
        if screen && let Some(title) = tree.title.as_ref().filter(|s| !s.is_empty()) {
            scene = scene.child(
                div()
                    .w_full()
                    .flex_none()
                    .px(MD)
                    .py(XS)
                    .text_size(CAPTION)
                    .text_color(rgb(c.muted))
                    .child(title.clone()),
            );
        }
        if previous != self.revision {
            // Changing input availability is not another daemon viewport event.
            let hints = if writable && previous.is_none_or(|(rev, _)| rev != cut.revision) {
                cut.hints.as_slice()
            } else {
                &[]
            };
            self.transcript
                .sync(tree, main_rows(tree, root, enabled), hints);
        }
        let welcome = !screen && self.transcript.welcome(tree);
        scene = scene.child(self.transcript.render(cut, tree, welcome, cx));
        for dock in node::children(tree, root).filter(|n| n.content.region == Some(Region::Dock)) {
            scene = scene.child(
                div()
                    .id(("tree-dock", dock.id))
                    .w_full()
                    .when(!screen, |d| d.max_w(px(760.)))
                    .max_h(relative(0.6))
                    .flex_none()
                    .min_w_0()
                    .overflow_y_scroll()
                    .px(LG)
                    .pb(MD)
                    .child(node::render(
                        tree,
                        dock,
                        Some(root),
                        Region::Dock,
                        enabled,
                        cx,
                    )),
            );
        }
        for layer in node::children(tree, root).filter(|n| n.content.region == Some(Region::Layer))
        {
            if node::children(tree, layer).next().is_none() && layer.kind == UiKind::Column {
                continue;
            }
            let modal = within(tree, layer, &|n| {
                matches!(n.kind, UiKind::Picker | UiKind::Preferences)
                    || n.content
                        .layout
                        .as_deref()
                        .is_some_and(|l| l.modal == Some(true))
            });
            let anchored = within(tree, layer, &|n| {
                n.content
                    .picker
                    .as_deref()
                    .is_some_and(|p| p.chrome.anchor.as_deref() == Some("composer"))
            });
            let widget = node::render(tree, layer, Some(root), Region::Layer, enabled, cx);
            let panel = div()
                .id(("layer-content", layer.id))
                .w_full()
                .max_w(if anchored {
                    px(936.)
                } else {
                    CONVERSATION_WIDTH
                })
                .max_h(relative(if anchored { 0.5 } else { 1. }))
                .min_h_0()
                .overflow_y_scroll()
                .rounded(PANE_RADIUS)
                .child(widget);
            // A composer-anchored picker shares the column with its anchor.
            // An absolute panel can cover the chip (and, in a split, the editor)
            // even when the transcript could give up enough space for both.
            if anchored {
                if modal {
                    scene = scene.child(
                        div()
                            .absolute()
                            .inset_0()
                            .occlude()
                            .bg(Hsla::from(rgb(c.strip)).opacity(0.58)),
                    );
                }
                scene = scene.child(panel.relative().flex_none().mt_auto().mb(SM).occlude());
                continue;
            }
            let mut overlay = div()
                .absolute()
                .inset_0()
                .p(SM)
                .flex()
                .flex_col()
                .items_center();
            if modal {
                overlay = overlay.occlude().bg(Hsla::from(rgb(c.strip)).opacity(0.58));
            }
            overlay = if !modal {
                overlay.justify_end()
            } else {
                overlay.justify_center()
            };
            scene = scene.child(overlay.child(panel));
        }
        scene.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_client::surface::Presentation;
    use std::{collections::BTreeMap, sync::Arc};

    #[test]
    fn transcript_projection_preserves_order_and_disabled_ancestry_without_leaking_hidden_or_dock_nodes()
     {
        let mut nodes = BTreeMap::new();
        let mut put = |id, kind, children, content| {
            nodes.insert(
                id,
                Arc::new(UiNode {
                    id,
                    kind,
                    children,
                    content,
                    settled: false,
                }),
            );
        };
        put(10, UiKind::Document, vec![3, 2, 7], Presentation::default());
        put(
            3,
            UiKind::Column,
            vec![8, 9, 5],
            Presentation {
                region: Some(Region::Main),
                disabled: Some(true),
                ..Default::default()
            },
        );
        put(
            2,
            UiKind::Column,
            vec![],
            Presentation {
                region: Some(Region::Dock),
                ..Default::default()
            },
        );
        put(7, UiKind::Text, vec![], Presentation::default());
        put(8, UiKind::Button, vec![], Presentation::default());
        put(
            9,
            UiKind::Button,
            vec![],
            Presentation {
                hidden: Some(true),
                ..Default::default()
            },
        );
        put(5, UiKind::Button, vec![], Presentation::default());
        let tree = UiTree {
            id: 4,
            mode: "inline".into(),
            title: None,
            role: None,
            root: 10,
            focus: Some(9),
            suspended: false,
            nodes,
        };
        let visible: Vec<_> = main_rows(&tree, &tree.nodes[&10], true)
            .map(|r| (r.id, r.enabled))
            .collect();
        assert_eq!(visible, [(8, false), (5, false), (7, true)]);
    }
}
