use std::{fmt::Display, rc::Rc};

use astynomux_plugins::{Snapshot, Status};
use gpui::{Div, Pixels, SharedString, Stateful, div, prelude::*, px, rgb};

use crate::chrome::{Chrome, FOOTER, MD, MICRO, SM};

/// Format once per changed provider cut, not per tile on every terminal repaint.
#[derive(Clone, Default)]
pub(crate) struct StatusItems(Rc<[SharedString]>);

fn providers(cut: &Snapshot) -> impl Iterator<Item = (&str, &Status)> {
    cut.plugins
        .iter()
        .filter(|(_, p)| p.loaded)
        .flat_map(|(owner, p)| p.ui.status.values().map(move |s| (owner.as_str(), s)))
}

impl StatusItems {
    pub(crate) fn from_cut(cut: &Snapshot) -> Self {
        Self(
            providers(cut)
                .map(|(owner, s)| SharedString::from(format!("{owner} · {}: {}", s.title, s.text)))
                .collect(),
        )
    }

    pub(super) fn changed(old: &Snapshot, new: &Snapshot) -> bool {
        !providers(old).eq(providers(new))
    }

    pub(crate) fn height(&self) -> Pixels {
        if self.0.is_empty() { px(0.) } else { FOOTER }
    }

    pub(super) fn bar(&self, pane: Option<&dyn Display>) -> Option<Stateful<Div>> {
        (!self.0.is_empty()).then(|| {
            div()
                .id("plugin-status")
                .min_w_0()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .overflow_x_scroll()
                .gap(MD)
                .text_size(MICRO)
                .children(self.0.iter().map(|text| {
                    div()
                        .debug_selector(|| match pane {
                            Some(id) => format!("pane-status:{id}:{text}"),
                            None => format!("app-status:{text}"),
                        })
                        .flex_none()
                        .child(text.clone())
                }))
        })
    }

    pub(crate) fn pane_bar(&self, id: impl Display, c: Chrome) -> Option<Stateful<Div>> {
        self.bar(Some(&id)).map(|bar| {
            bar.h(FOOTER)
                .flex_none()
                .px(SM)
                .border_t_1()
                .border_color(rgb(c.edge))
                .bg(rgb(c.strip))
                .text_color(rgb(c.muted))
        })
    }
}
