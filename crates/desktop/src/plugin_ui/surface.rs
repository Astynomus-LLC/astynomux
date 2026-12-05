//! Declarative guest output is projected into native elements, never interpreted as
//! markup. The only interactive leaf is an invocation on its emitting instance.
use astynomux_plugins::{Surface, View};
use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, SharedString, Stateful, div, prelude::*, px,
    rgb,
};

use super::{ResolvedPane, SpaceKind, Target, manager::control, resolve_pane};
use crate::{
    SessionWindow,
    chrome::{CAPTION, Chrome, FOOTER, LG, MD, MICRO, SM, XS, status_chip},
    tabs::OpenTab,
};

impl SessionWindow {
    pub(crate) fn plugin_sidebar(
        &self,
        c: Chrome,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (target, kind) = self.plugins.space.as_ref().expect("selected plugin space");
        let p = target
            .instance(&self.plugins.snapshot)
            .expect("selection reconciled with snapshot");
        let ui = &p.ui;
        let mut rail = div()
            .w(crate::geometry::sidebar_width(window.viewport_size().width))
            .h_full()
            .min_h_0()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(c.strip))
            .map(|r| {
                if self.plugins.sidebar_right() {
                    r.border_l_1()
                } else {
                    r.border_r_1()
                }
            })
            .border_color(rgb(c.edge))
            .overflow_hidden();
        let title = match kind {
            SpaceKind::Panel => &ui.panels[&target.local].title,
            SpaceKind::Layout => &ui.layouts[&target.local].title,
        };
        rail = rail.child(
            div()
                .px(SM)
                .py(XS)
                .flex()
                .flex_col()
                .gap(XS)
                .border_b_1()
                .border_color(rgb(c.edge))
                .child(
                    div()
                        .text_size(CAPTION)
                        .text_color(rgb(c.accent))
                        .child(target.plugin.clone()),
                )
                .child(div().truncate().child(title.clone()))
                .child(control(
                    "back-to-session",
                    "Back to workspace",
                    c,
                    cx,
                    Self::back_to_workspace,
                )),
        );

        let mut body = div()
            .id("plugin-panel-rail")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(SM);
        let mut index = 0;
        let mut card = |surface: &Surface| {
            panel_card(
                surface,
                &target.plugin,
                target.generation,
                c,
                &mut index,
                cx,
            )
        };
        match kind {
            SpaceKind::Panel => body = body.child(card(&ui.panels[&target.local])),
            SpaceKind::Layout => {
                let layout = &ui.layouts[&target.local];
                for panel in &layout.panels {
                    body = body.child(card(&ui.panels[panel]));
                }
            }
        }
        rail.child(body)
    }

    pub(crate) fn plugin_surface(
        &self,
        c: Chrome,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if let Some((target, surface)) = self.plugins.pane() {
            return Some(pane_card(
                "plugin-layout-pane",
                (&target.plugin, target.generation, surface),
                c,
                cx,
            ));
        }
        let OpenTab::Pane(id) = self.tabs.current()? else {
            return None;
        };
        let key = SharedString::new(id.clone());
        Some(match resolve_pane(&self.plugins.snapshot, id) {
            Some(pane) => pane_card(key, pane, c, cx),
            None => div().id(key).p(LG).text_color(rgb(c.muted)).child(format!(
                "Pane unavailable: {id}. Enable its provider in Settings → Plugins."
            )),
        })
    }

    pub(crate) fn plugin_status(&self) -> Option<Stateful<Div>> {
        let plugins = &self.plugins;
        if !plugins
            .snapshot
            .plugins
            .values()
            .any(|p| p.loaded && !p.ui.status.is_empty())
        {
            return None;
        }
        let mut items = div()
            .id("plugin-status")
            .min_w_0()
            .max_w(px(480.))
            .flex()
            .items_center()
            .whitespace_nowrap()
            .overflow_x_scroll()
            .gap(MD)
            .text_size(MICRO);
        for (plugin, p) in &plugins.snapshot.plugins {
            if !p.loaded {
                continue;
            }
            for s in p.ui.status.values() {
                items = items.child(
                    div()
                        .flex_none()
                        .child(format!("{plugin} · {}: {}", s.title, s.text)),
                );
            }
        }
        Some(items)
    }

    pub(crate) fn plugin_footer(&self, c: Chrome, cx: &mut Context<Self>) -> Div {
        if let Some(commands) = self.open_menu_bar(c, cx) {
            return commands;
        }
        let toggle = self.menu_toggle(c, cx);
        let status = self.plugin_status();
        let root = div();
        if toggle.is_some() || status.is_some() {
            root.h(FOOTER)
                .flex_none()
                .flex()
                .items_center()
                .px(MD)
                .bg(rgb(c.strip))
                .children(toggle)
                .children(status)
        } else {
            root
        }
    }
}

pub(crate) fn pane_card(
    id: impl Into<ElementId>,
    (owner, generation, pane): ResolvedPane<'_>,
    c: Chrome,
    cx: &mut Context<SessionWindow>,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(|| format!("pane-view:{owner}:{}", pane.title))
        // A click here must stop typing in a neighboring terminal. Native
        // session topology actions must not target the PTY behind this tile.
        .focusable()
        .border_1()
        .border_color(rgb(c.edge))
        .focus(move |s| s.border_color(rgb(c.focus)))
        .on_action(|_: &crate::ClosePane, _, cx| cx.stop_propagation())
        .on_action(|_: &crate::SplitRight, _, cx| cx.stop_propagation())
        .on_action(|_: &crate::SplitDown, _, cx| cx.stop_propagation())
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .bg(rgb(c.surface))
        .p(LG)
        .child(
            div()
                .mb(MD)
                .font_weight(FontWeight::SEMIBOLD)
                .child(pane.title.clone()),
        )
        .child(node(&pane.view, owner, generation, c, &mut 0, cx))
}

pub(super) fn panel_card(
    surface: &Surface,
    owner: &str,
    generation: u64,
    c: Chrome,
    index: &mut usize,
    cx: &mut Context<SessionWindow>,
) -> Div {
    div()
        .min_w_0()
        .mb(MD)
        .pb(SM)
        .border_b_1()
        .border_color(rgb(c.edge))
        .child(
            div()
                .mb(SM)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(c.muted))
                .child(surface.title.clone()),
        )
        .child(node(&surface.view, owner, generation, c, index, cx))
}

fn node(
    view: &View,
    owner: &str,
    generation: u64,
    c: Chrome,
    index: &mut usize,
    cx: &mut Context<SessionWindow>,
) -> AnyElement {
    match view {
        View::Text { text } => div().min_w_0().child(text.clone()).into_any_element(),
        View::StatusChip { state } => status_chip(c, *state).into_any_element(),
        View::RenderError { message } => div()
            .debug_selector(|| "pane-render-error".into())
            .p(SM)
            .border_1()
            .border_color(rgb(c.error))
            .text_color(rgb(c.error))
            .child("Pane render failed")
            .child(div().text_color(rgb(c.ink)).child(message.clone()))
            .into_any_element(),
        View::List { children } => {
            let mut list = div().w_full().min_w_0().flex().flex_col();
            for child in children {
                list = list.child(
                    div()
                        .w_full()
                        .py(XS)
                        .border_b_1()
                        .border_color(rgb(c.edge))
                        .child(node(child, owner, generation, c, index, cx)),
                );
            }
            list.into_any_element()
        }
        View::Button {
            label,
            command,
            args,
        } => {
            let t = Target::new(owner, generation, command);
            let args = args.clone();
            *index += 1;
            control(
                ("guest-command", *index),
                label.clone(),
                c,
                cx,
                move |this, _, cx| {
                    this.submit_plugin(t.invoke(args.clone()), cx);
                },
            )
            .into_any_element()
        }
        View::Row { children } | View::Column { children } => {
            let mut group = div().min_w_0().flex().gap(SM).text_size(CAPTION);
            if matches!(view, View::Column { .. }) {
                group = group.flex_col().items_start();
            } else {
                group = group.flex_row().flex_wrap().items_center();
            }
            for child in children {
                group = group.child(node(child, owner, generation, c, index, cx));
            }
            group.into_any_element()
        }
    }
}
