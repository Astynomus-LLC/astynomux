//! Project a validated window document into chrome and slots. The document
//! positions the existing entities; it does not own sessions or terminal tiles.
use astynomux_plugins::window_config::{AgentBoard, Flow, Slot, TabEdge};
use gpui::{AnyElement, WindowControlArea};

use super::*;
use crate::{
    chrome::{FOOTER, TABS},
    geometry::{SlotSizes, sidebar_width},
};

type Extent = gpui::Size<gpui::Pixels>;
// Expected and actual, so a stale measurement can't size a new session
// against the previous window or a browser that's about to mount.
pub(super) type MeasuredSlot = std::rc::Rc<std::cell::Cell<Option<(Extent, Extent)>>>;

fn visible_slots(order: [Slot; 3], panels: bool, browser: bool) -> impl Iterator<Item = Slot> {
    order.into_iter().filter(move |slot| match slot {
        Slot::Grid => true,
        Slot::Panels => panels,
        Slot::Browser => browser,
    })
}

// The grid and every live client tile share the remaining axis equally.
// GPUI reports the final pixel-rounded session rectangle during prepaint.
fn session_extent(mut grid: Extent, axis: Flow, tiles: usize) -> Extent {
    let extent = match axis {
        Flow::Row => &mut grid.width,
        Flow::Column => &mut grid.height,
    };
    *extent = *extent / (1 + tiles) as f32;
    grid
}

impl SessionWindow {
    fn needs_titlebar(&self, w: &Window) -> bool {
        cfg!(target_os = "macos")
            && !w.is_fullscreen()
            && self.plugins.layout().tabs == TabEdge::Bottom
    }

    fn slot_sizes(&self, w: &Window, panels: bool, browser: bool) -> SlotSizes {
        let viewport = w.viewport_size();
        let mut chrome = TABS + FOOTER;
        if self.needs_titlebar(w) {
            chrome += TABS;
        }
        if self.plugins.issue().is_some() {
            chrome += FOOTER;
        }
        if !self.plugins.snapshot().validation.is_empty() {
            chrome += FOOTER * 2.;
        }
        let sidebar = self.plugins.has_space() || self.view.snapshot().is_some();
        let navigation = crate::geometry::rail_width(viewport.width)
            + if sidebar {
                sidebar_width(viewport.width)
            } else {
                px(0.)
            };
        SlotSizes::new(
            size(
                viewport.width - navigation,
                (viewport.height - chrome).max(px(0.)),
            ),
            self.plugins.layout().pane_grid.axis,
            panels,
            browser,
            if matches!(self.view, SessionView::Ready(_)) {
                self.plugins.layout().pane_grid.agent_board
            } else {
                AgentBoard::Hidden
            },
        )
    }

    pub(super) fn new_tab_viewport(&self, w: &Window) -> Extent {
        let expected = session_extent(
            self.slot_sizes(w, self.plugins.has_dock(), self.preview.open)
                .grid,
            self.plugins.layout().pane_grid.axis,
            self.plugins.tiled_panes().count(),
        );
        self.measured_slot
            .get()
            .filter(|(plan, _)| *plan == expected)
            .map_or(expected, |(_, actual)| actual)
    }

    pub(super) fn arrange_window(
        &self,
        mut page: Div,
        c: Chrome,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let top = self.plugins.layout().tabs == TabEdge::Top;
        if top {
            page = page.child(self.tab_bar(c, w, cx));
        } else if self.needs_titlebar(w) {
            page = page.child(
                div()
                    .h(TABS)
                    .w_full()
                    .flex_none()
                    .bg(rgb(c.strip))
                    .window_control_area(WindowControlArea::Drag),
            );
        }
        if let Some((source, message)) = self.plugins.issue() {
            page = page.child(
                div()
                    .id("window-diagnostic")
                    .h(FOOTER)
                    .w_full()
                    .flex_none()
                    .px(MD)
                    .flex()
                    .items_center()
                    .gap(SM)
                    .bg(rgb(c.strip))
                    .text_size(CAPTION)
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_color(rgb(c.error))
                            .child(format!("{source}: {message}")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(c.muted))
                            .child("See Settings"),
                    ),
            );
        }
        if !self.plugins.snapshot().validation.is_empty() {
            page = page.child(
                self.validation_notices(c, cx)
                    .h(FOOTER * 2.)
                    .flex_none()
                    .bg(rgb(c.strip)),
            );
        }
        page = page.child(self.live_workspace(c, w, cx));
        if !top {
            page = page.child(self.tab_bar(c, w, cx));
        }
        page
    }

    fn live_workspace(&self, c: Chrome, w: &Window, cx: &mut Context<Self>) -> Div {
        let pane_grid = &self.plugins.layout().pane_grid;
        let column = pane_grid.axis == Flow::Column;
        let mut panels = self.panel_dock(c, cx);
        let browser = self.preview.pane();
        let sizes = self.slot_sizes(w, panels.is_some(), browser.is_some());
        let dock = |extent| {
            div()
                .flex_none()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .map(|d| {
                    if column {
                        d.h(extent).w_full()
                    } else {
                        d.w(extent).h_full()
                    }
                })
        };
        let mut body = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .when(column, |d| d.flex_col());
        let visible = visible_slots(pane_grid.order, panels.is_some(), browser.is_some());
        let mut grid_index = 0;
        let mut tile_count = 0;
        for (index, slot) in visible.enumerate() {
            body = match slot {
                Slot::Grid => {
                    grid_index = index;
                    let frame = || {
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                    };
                    let session_workspace = !self.plugins.occupies_workspace()
                        && !matches!(self.tabs.current(), Some(tabs::OpenTab::Pane(_)));
                    let mut group = body.child(
                        frame()
                            .when(self.task_open && session_workspace, |d| d.p(SM))
                            .child(self.session_surface(c, cx)),
                    );
                    if session_workspace {
                        for (spec, pane) in self.plugins.tiled_panes() {
                            let card = plugin_ui::pane_card(
                                gpui::SharedString::new(spec),
                                pane,
                                &self.plugins.status,
                                c,
                                cx,
                            );
                            group = group.child(frame().child(card));
                            tile_count += 1;
                        }
                    }
                    group
                }
                Slot::Panels => {
                    body.children(panels.take().map(|panels| dock(sizes.panels).child(panels)))
                }
                Slot::Browser => body.children(
                    browser.map(|pane| dock(sizes.browser).py(SM).pr(SM).child(pane.clone())),
                ),
            };
        }
        let measured = self.measured_slot.clone();
        let expected = session_extent(sizes.grid, pane_grid.axis, tile_count);
        let body = body.on_children_prepainted(move |bounds, _, _| {
            let actual = bounds[grid_index].size;
            measured.set(Some((expected, actual)));
        });
        let body = match (&self.view, pane_grid.agent_board) {
            (SessionView::Ready(snapshot), position @ (AgentBoard::Above | AgentBoard::Below)) => {
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(position == AgentBoard::Below, |d| d.flex_col_reverse())
                    .child(self.agent_board(snapshot, sizes.board, c, cx))
                    .child(body)
            }
            _ => body,
        };
        let ready = matches!(self.view, SessionView::Ready(_));
        let footer = if ready || self.plugins.has_space() {
            self.app_bar(c, cx)
        } else {
            self.plugin_footer(c, cx)
        };
        let mut workspace = div()
            .relative()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(body)
            .child(footer);
        if let Some(error) = &self.error {
            workspace = workspace.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .px(MD)
                    .py(XS)
                    .text_size(CAPTION)
                    .bg(rgb(c.strip))
                    .text_color(rgb(c.error))
                    .child(error.clone()),
            );
        }
        let mut row = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .when(self.plugins.sidebar_right(), |r| r.flex_row_reverse());
        if self.plugins.has_space() {
            row = row.child(self.plugin_sidebar(c, w, cx));
        } else if let Some(snapshot) = self.view.snapshot() {
            row = row.child(self.session_sidebar(snapshot, c, w, cx));
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(self.navigation_rail(c, w, cx))
            .child(row.child(workspace))
    }

    fn session_surface(&self, c: Chrome, cx: &mut Context<Self>) -> AnyElement {
        if let Some(pane) = self.plugin_surface(c, cx) {
            return pane.into_any_element();
        }
        let snapshot = match &self.view {
            SessionView::Offline { status, .. } => {
                let mut history = div().size_full().min_h_0().flex().flex_col().child(
                    div()
                        .px(MD)
                        .py(XS)
                        .text_size(CAPTION)
                        .text_color(rgb(c.attention))
                        .child(self.view.offline_notice().unwrap())
                        .when(!status.retrying(), |notice| {
                            notice.child(self.reconnect_button("Retry", c, cx))
                        }),
                );
                if let Some(tab) = self.tabs.active() {
                    history = history.child(div().flex_1().min_h_0().child(tab.view.grid.clone()));
                }
                return history.into_any_element();
            }
            SessionView::Ended => {
                return div()
                    .m_auto()
                    .child("Session stream ended")
                    .into_any_element();
            }
            SessionView::Connecting => {
                if let Some(prompt) = &self.trust {
                    return self.host_key_prompt(prompt, c, cx).into_any_element();
                }
                return div()
                    .m_auto()
                    .text_color(rgb(c.muted))
                    .child(format!("Connecting to {}…", self.scope.label()))
                    .into_any_element();
            }
            SessionView::Unavailable(message) => {
                return div()
                    .id("connection-error")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(LG)
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(c.error))
                            .child(format!("{} unavailable", self.scope.label())),
                    )
                    .child(div().mt(XS).text_color(rgb(c.muted)).child(message.clone()))
                    .child(
                        div()
                            .mt(SM)
                            .flex()
                            .flex_wrap()
                            .gap(SM)
                            .child(self.reconnect_button("Retry", c, cx))
                            .child(
                                chrome::button("Choose host", c)
                                    .on_click(cx.listener(|this, _, w, cx| this.show_hosts(w, cx))),
                            ),
                    )
                    .into_any_element();
            }
            SessionView::Ready(snapshot) => snapshot,
        };
        if let Some(task) = self
            .tabs
            .active()
            .filter(|_| self.task_open)
            .and_then(|tab| tab.view.task.as_ref())
        {
            task.clone().into_any_element()
        } else if let Some(grid) = self.visible_grid() {
            grid.into_any_element()
        } else {
            self.session_overview(snapshot, c, cx).into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_slot_before_the_grid_changes_its_measured_child_index() {
        let order = [Slot::Browser, Slot::Grid, Slot::Panels];
        assert!(visible_slots(order, true, false).eq([Slot::Grid, Slot::Panels]));
        assert!(visible_slots(order, false, true).eq([Slot::Browser, Slot::Grid]));
        assert!(visible_slots(order, false, false).eq([Slot::Grid]));
    }

    #[test]
    fn client_tiles_leave_the_session_only_its_share_of_the_dock_free_axis() {
        let room = size(px(600.), px(450.));
        assert_eq!(session_extent(room, Flow::Row, 2), size(px(200.), px(450.)));
        assert_eq!(
            session_extent(room, Flow::Column, 1),
            size(px(600.), px(225.))
        );
        assert_eq!(session_extent(room, Flow::Row, 0), room);
    }
}
