use anyhow::Context as _;
use astynomux_client::{SessionInfo, SessionView, Settlement, SettlementUndo};
use gpui::{Corner, Pixels, Point, Render, SharedString, anchored, deferred, uniform_list};

use super::*;
use crate::chrome::{action, button, glass};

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
            sessions
                .iter()
                .any(|s| s.id == id && s.settlement.undo.is_some_and(|undo| undo.token == *token))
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
        glass(self.chrome)
            .max_w(crate::chrome::TAB_LABEL_MAX)
            .px(SM)
            .py(XS)
            .text_size(CAPTION)
            .text_color(rgb(self.chrome.ink))
            .truncate()
            .child(self.name.clone())
    }
}

pub(super) fn drop_header(
    settle: bool,
    count: usize,
    c: Chrome,
    cx: &Context<SessionWindow>,
) -> Stateful<Div> {
    let (id, name) = if settle {
        ("sidebar-settled", "History")
    } else {
        ("sidebar-active", "Active sessions")
    };
    section(name, count, c)
        .id(id)
        .tooltip(move |_, cx| {
            hint(
                if settle {
                    "Settled sessions · Drop here to settle"
                } else {
                    "Active sessions · Drop here to reactivate"
                },
                cx,
            )
        })
        .drag_over::<SessionDrag>(move |s, drag, _, _| {
            if drag.settled != settle {
                s.bg(tint(c.selected, 0.85))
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

pub(super) fn menu_button(
    session: u64,
    view: &WeakEntity<SessionWindow>,
    c: Chrome,
) -> Stateful<Div> {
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
    Undo(u64),
}

pub(super) fn unexpired_undo(settlement: Settlement, now: u64) -> Option<SettlementUndo> {
    settlement.undo.filter(|undo| now < undo.expires_at_ms)
}

// A row can be clicked after its roster cut was replaced. Never retarget a
// stale click by list index or invert the daemon's new value a second time.
pub(super) fn needs_override(view: &SessionView, id: u64, disabled: bool) -> anyhow::Result<bool> {
    let SessionView::Ready(cut) = view else {
        anyhow::bail!("The session list is no longer connected.");
    };
    let session = cut
        .sessions
        .iter()
        .find(|s| s.id == id)
        .context("This session no longer exists.")?;
    Ok(session.settlement.auto_settle_disabled != disabled)
}

impl SessionWindow {
    fn change_settlement(&mut self, id: u64, change: Change, cx: &mut Context<Self>) {
        let (Some(client), SessionView::Ready(cut)) = (&self.client, &self.view) else {
            return;
        };
        let Some(settlement) = cut
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.settlement)
        else {
            return;
        };
        let settled = settlement.settled_at_ms.is_some();
        match change {
            Change::Settle(value) if value != settled => {}
            Change::Pin(value) if !settled && value != settlement.pinned => {}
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
            button(label, c)
                .w_full()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sidebar.settlement.close_menu();
                    this.change_settlement(id, change, cx);
                    cx.notify();
                }))
        };
        let menu = glass(c)
            .id("session-actions")
            .occlude()
            .flex()
            .flex_col()
            .p(XS)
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
            });
        Some(deferred(
            anchored()
                .anchor(Corner::TopRight)
                .offset(gpui::point(gpui::px(0.), XS))
                .position(anchor)
                .snap_to_window_with_margin(SM)
                .child(menu),
        ))
    }

    pub(crate) fn render_session_overrides(&self, c: Chrome, cx: &Context<Self>) -> Div {
        let section = div()
            .flex()
            .flex_col()
            .gap(SM)
            .border_t_1()
            .border_color(rgb(c.edge))
            .pt(MD)
            .child("Automatic settling by session");
        let hint = |text| {
            div()
                .text_size(CAPTION)
                .text_color(rgb(c.muted))
                .child(text)
        };
        let (SessionView::Ready(cut), Some(_)) = (&self.view, &self.client) else {
            return section.child(hint("Session overrides require a connected daemon."));
        };
        if cut.sessions.is_empty() {
            return section.child(hint("No sessions."));
        }
        let sessions = Arc::clone(&cut.sessions);
        let count = sessions.len();
        let enabled = self.settings_dialog.as_ref().is_some_and(|d| !d.saving);
        let view = cx.weak_entity();
        let rows = uniform_list("session-overrides", count, move |range, _, _| {
            range
                .map(|i| {
                    let session = &sessions[i];
                    let id = session.id;
                    let disabled = session.settlement.auto_settle_disabled;
                    let view = view.clone();
                    let toggle = button(if disabled { "Off" } else { "On" }, c)
                        .id(("session-auto-settle", id))
                        .bg(rgb(c.canvas))
                        .map(|b| {
                            if enabled {
                                b.tab_index(0)
                                    .focus(move |s| s.bg(rgb(c.selected)).text_color(rgb(c.ink)))
                                    .on_click(move |_, _, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            this.save_session_override(id, !disabled, cx)
                                        });
                                    })
                            } else {
                                b.opacity(0.6).cursor_default()
                            }
                        });
                    div()
                        .h(ROW)
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(SM)
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .child(format!("{} · #{id}", session.name)),
                        )
                        .child(toggle)
                })
                .collect()
        })
        .w_full()
        .h(ROW * count.min(6) as f32)
        .flex_none();
        section
            .child(hint("On follows the settling rules. Off prevents automatic settling, not manual settling or cleanup."))
            .child(rows)
    }

    fn save_session_override(&mut self, id: u64, disabled: bool, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        match needs_override(&self.view, id, disabled) {
            Ok(false) => return,
            Ok(true) => {}
            Err(e) => {
                dialog.feedback = Some(Err(format!("Could not change session #{id}: {e:#}")));
                cx.notify();
                return;
            }
        }
        let client = self
            .client
            .clone()
            .expect("session overrides require a connected daemon");
        dialog.saving = true;
        dialog.feedback = None;
        let save = self
            .io
            .spawn(async move { client.set_auto_settle_disabled(id, disabled).await });
        cx.spawn(async move |this, cx| {
            let result = save
                .await
                .context("settings worker stopped")
                .and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                let dialog = this.settings_dialog.as_mut().expect("settings saving");
                dialog.saving = false;
                dialog.feedback = Some(
                    result
                        .map(|()| "Session override saved.")
                        .map_err(|e| format!("Could not change session #{id}: {e:#}")),
                );
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
                .mx(XS)
                .rounded(SM)
                .bg(tint(c.surface, 0.64))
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
