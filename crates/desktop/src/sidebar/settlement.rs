use anyhow::Context as _;
use astynomux_client::{SessionInfo, SessionView, Settlement, SettlementUndo};
use gpui::{Corner, Pixels, Point, Render, SharedString, anchored, deferred};

use super::*;
use crate::chrome::{action, button};

#[derive(Default)]
pub(super) struct SettlementControls {
    menu: Option<(u64, Point<Pixels>)>,
    requested_undo: HashMap<u64, u64>,
}

impl SettlementControls {
    pub(super) fn close_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    pub(super) fn project(&mut self, sessions: &[SessionInfo]) {
        if let Some((id, _)) = self.menu
            && !sessions.iter().any(|s| s.id == id)
        {
            self.menu = None;
        }
        self.requested_undo.retain(|&id, token| {
            sessions.iter().any(|s| {
                s.id == id && s.settlement.undo.is_some_and(|undo| undo.token == *token)
            })
        });
    }
}

#[derive(Clone)]
pub(super) struct SessionDrag {
    pub(super) session: u64,
    pub(super) settled: bool,
    pub(super) name: SharedString,
    pub(super) chrome: Chrome,
}

impl Render for SessionDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(crate::chrome::TAB_LABEL_MAX)
            .px(SM)
            .py(XS)
            .rounded(RADIUS)
            .border_1()
            .border_color(rgb(self.chrome.edge))
            .bg(rgb(self.chrome.selected))
            .text_size(CAPTION)
            .text_color(rgb(self.chrome.ink))
            .truncate()
            .child(self.name.clone())
    }
}

pub(super) fn drop_header(settle: bool, c: Chrome, cx: &Context<SessionWindow>) -> Stateful<Div> {
    let (id, name) = if settle {
        ("sidebar-settled", "Settled")
    } else {
        ("sidebar-active", "Active")
    };
    section(name, c)
        .id(id)
        .when(!settle, |header| header.child(icon(Icon::Clock, c.muted)))
        .drag_over::<SessionDrag>(move |s, drag, _, _| {
            if drag.settled != settle {
                s.bg(rgb(c.selected))
            } else {
                s
            }
        })
        .can_drop(move |drag, _, _| {
            drag.downcast_ref::<SessionDrag>()
                .is_some_and(|drag| drag.settled != settle)
        })
        .on_drop(cx.listener(move |this, drag: &SessionDrag, _, cx| {
            this.change_settlement(drag.session, Change::Settle(settle), cx);
        }))
}

pub(super) fn menu_button(session: u64, view: &WeakEntity<SessionWindow>, c: Chrome) -> Stateful<Div> {
    let view = view.clone();
    action("session-menu-button", c)
        .occlude()
        .w(LINE)
        .h(XL)
        .px_0()
        .justify_center()
        .child("⋯")
        .tooltip(move |_, cx| hint("Session actions", cx))
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            let _ = view.update(cx, |this, cx| {
                this.sidebar.settlement.menu = Some((session, w.mouse_position()));
                this.sidebar.cursor = Some(session);
                this.sidebar.focus.focus(w);
                cx.notify();
            });
        })
}

#[derive(Clone, Copy)]
enum Change {
    Settle(bool),
    Pin(bool),
    OptOut(bool),
    Undo(u64),
}

pub(super) fn unexpired_undo(settlement: Settlement, now: u64) -> Option<SettlementUndo> {
    settlement.undo.filter(|undo| now < undo.expires_at_ms)
}

impl SessionWindow {
    fn change_settlement(&mut self, id: u64, change: Change, cx: &mut Context<Self>) {
        let (Some(client), SessionView::Ready(cut)) = (&self.client, &self.view) else {
            return;
        };
        let Some(settlement) = cut.sessions.iter().find(|s| s.id == id).map(|s| s.settlement)
        else {
            return;
        };
        let settled = settlement.settled_at_ms.is_some();
        match change {
            Change::Settle(value) if value != settled => {}
            Change::Pin(value) if !settled && value != settlement.pinned => {}
            Change::OptOut(value) if value != settlement.auto_settle_disabled => {}
            Change::Undo(token)
                if now_ms()
                    .and_then(|now| unexpired_undo(settlement, now))
                    .is_some_and(|undo| undo.token == token)
                    && self.sidebar.settlement.requested_undo.get(&id) != Some(&token) =>
            {
                self.sidebar.settlement.requested_undo.insert(id, token);
            }
            _ => return,
        }
        self.error = None;
        cx.notify();
        let client = client.clone();
        let task = self.io.spawn(async move {
            match change {
                Change::Settle(value) => client.set_settled(id, value).await,
                Change::Pin(value) => client.set_pinned(id, value).await,
                Change::OptOut(value) => client.set_auto_settle_disabled(id, value).await,
                Change::Undo(token) => client.undo_settlement(id, token).await,
            }
        });
        cx.spawn(async move |this, cx| {
            if let Err(error) = task
                .await
                .context("session actions worker stopped")
                .and_then(|r| r)
            {
                let _ = this.update(cx, |this, cx| {
                    if let Change::Undo(token) = change {
                        let requested = &mut this.sidebar.settlement.requested_undo;
                        if requested.get(&id) != Some(&token) {
                            return;
                        }
                        requested.remove(&id);
                    }
                    this.error = Some(format!("Could not change session: {error:#}"));
                    cx.notify();
                });
            }
        })
        .detach();
        // The daemon roster, never the completion of this RPC, moves the row and
        // provides any undo token. Automatic and manual transitions use the same path.
    }

    pub(super) fn settlement_menu(
        &self,
        snapshot: &SessionSnapshot,
        c: Chrome,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (id, anchor) = self.sidebar.settlement.menu?;
        let info = snapshot.sessions.iter().find(|s| s.id == id)?;
        let s = info.settlement;
        let settled = s.settled_at_ms.is_some();
        let item = |label, change| {
            button(label, c).w_full().on_click(cx.listener(move |this, _, _, cx| {
                this.sidebar.settlement.close_menu();
                this.change_settlement(id, change, cx);
                cx.notify();
            }))
        };
        let menu = div()
            .id("session-actions")
            .occlude()
            .flex()
            .flex_col()
            .p(XS)
            .bg(rgb(c.strip))
            .border_1()
            .border_color(rgb(c.edge))
            .rounded(RADIUS)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.sidebar.settlement.close_menu() {
                    cx.notify();
                }
            }))
            .child(item(
                if settled { "Un-settle" } else { "Settle" },
                Change::Settle(!settled),
            ))
            .when(!settled, |menu| {
                menu.child(item(
                    if s.pinned { "Unpin" } else { "Pin" },
                    Change::Pin(!s.pinned),
                ))
            })
            .child(item(
                if s.auto_settle_disabled { "Allow auto-settle" } else { "Disable auto-settle" },
                Change::OptOut(!s.auto_settle_disabled),
            ));
        Some(deferred(
            anchored()
                .anchor(Corner::TopRight)
                .offset(gpui::point(gpui::px(0.), XS))
                .position(anchor)
                .snap_to_window_with_margin(SM)
                .child(menu),
        ))
    }

    pub(super) fn settlement_undo(
        &self,
        snapshot: &SessionSnapshot,
        c: Chrome,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let now = now_ms()?;
        let requested = &self.sidebar.settlement.requested_undo;
        let mut notices: Vec<_> = snapshot
            .sessions
            .iter()
            .filter_map(|s| unexpired_undo(s.settlement, now).map(|undo| (s, undo)))
            .collect();
        let next = notices.iter().map(|(_, undo)| undo.expires_at_ms).min()?;
        self.sidebar.clock.observe(next, now, &cx.weak_entity(), cx);
        notices.sort_unstable_by_key(|(s, undo)| (Reverse(undo.expires_at_ms), s.id));
        Some(
            div()
                .id("sidebar-settlement-notices")
                .flex_none()
                .max_h(ROW * 2.)
                .overflow_y_scroll()
                .border_t_1()
                .border_color(rgb(c.edge))
                .children(notices.into_iter().map(|(s, undo)| {
                    let id = s.id;
                    let pending = requested.get(&id) == Some(&undo.token);
                    let summary = format!(
                        "{} {}",
                        if s.settlement.settled_at_ms.is_some() {
                            "Settled"
                        } else {
                            "Reactivated"
                        },
                        s.name,
                    );
                    let tooltip = summary.clone();
                    div()
                        .id(("settlement-notice", id))
                        .h(ROW)
                        .px(SM)
                        .gap(XS)
                        .flex()
                        .items_center()
                        .tooltip(move |_, cx| hint(tooltip.clone(), cx))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(CAPTION)
                                .text_color(rgb(c.ink))
                                .child(summary),
                        )
                        .child(button("Undo", c).map(|button| {
                            if pending {
                                button.opacity(0.5).cursor_default()
                            } else {
                                button.on_click(cx.listener(move |this, _, _, cx| {
                                    this.change_settlement(id, Change::Undo(undo.token), cx);
                                }))
                            }
                        }))
                })),
        )
    }
}
