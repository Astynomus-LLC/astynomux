//! The board and the sidebar share one representative pane per session. No
//! event history is retained here: lane membership belongs to this roster cut.
use std::cell::OnceCell;

use gpui::{Pixels, px, uniform_list};

use super::*;

const STATES: [AgentState; 5] = [
    AgentState::Working,
    AgentState::WaitingForInput,
    AgentState::Done,
    AgentState::Blocked,
    AgentState::Error,
];

// Only pay for the index when a layout displays the board. A new row
// projection discards it; ordinary repaints reuse both it and the sidebar rows.
pub(super) type BoardIndex = OnceCell<Rc<[Vec<usize>; STATES.len()]>>;

impl SessionWindow {
    pub(crate) fn agent_board(
        &self,
        snapshot: &Arc<SessionSnapshot>,
        height: Pixels,
        c: Chrome,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let index = self.sidebar.board_index.get_or_init(|| {
            Rc::new(STATES.map(|state| {
                self.sidebar
                    .rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, row)| (row.state == Some(state)).then_some(i))
                    .collect()
            }))
        });
        let active = self.tabs.active().map(|tab| tab.session);
        let lanes = STATES.into_iter().enumerate().map(|(lane, state)| {
            let (label, color) = c.activity(Some(state));
            let count = index[lane].len();
            let index = Rc::clone(index);
            let rows = Rc::clone(&self.sidebar.rows);
            let cut = Arc::clone(snapshot);
            let shell = cx.weak_entity();
            let cards = uniform_list(("agent-board-list", lane), count, move |range, _, _| {
                range
                    .map(|i| {
                        let row = rows[index[lane][i]];
                        let shell = shell.clone();
                        let tip = Arc::clone(&cut);
                        div().w_full().pb(XS).child(
                            div()
                                .id(("board-card", row.session))
                                .debug_selector(|| {
                                    format!("board-card:{}:{}", row.session, row.pane)
                                })
                                .w_full()
                                .h(ROW)
                                .flex()
                                .items_center()
                                .px(SM)
                                .rounded(RADIUS)
                                .border_1()
                                .border_color(rgb(c.edge))
                                .bg(rgb(c.surface))
                                .when(active == Some(row.session), |d| d.bg(rgb(c.selected)))
                                .cursor_pointer()
                                .hover(move |d| d.border_color(rgb(c.focus)))
                                .text_size(CAPTION)
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .child(cut.sessions[row.index].name.clone()),
                                )
                                .tooltip(move |_, cx| {
                                    hint(
                                        format!(
                                            "{} · {} · pane {}",
                                            tip.sessions[row.index].name,
                                            row.harness(&tip),
                                            row.pane
                                        ),
                                        cx,
                                    )
                                })
                                .on_click(move |_, w, cx| {
                                    let _ = shell.update(cx, |this, cx| {
                                        this.task_open = false;
                                        this.open_session_pane(row.session, row.pane, w, cx);
                                    });
                                }),
                        )
                    })
                    .collect()
            })
            .w_full()
            .min_h_0()
            .flex_1();
            div()
                .debug_selector(|| format!("board-lane:{label}"))
                .min_w(px(128.))
                .h_full()
                .flex_1()
                .flex()
                .flex_col()
                .rounded(RADIUS)
                .bg(rgb(c.strip))
                .px(XS)
                .child(
                    div()
                        .debug_selector(|| format!("board-count:{label}:{count}"))
                        .h(HEADER)
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(XS)
                        .text_size(CAPTION)
                        .text_color(rgb(c.muted))
                        .child(activity_dot(color, true))
                        .child(label)
                        .child(count.to_string()),
                )
                .child(cards)
        });
        div()
            .id("agent-board")
            .debug_selector(|| "agent-board".into())
            .h(height)
            .w_full()
            .flex_none()
            .flex()
            .gap(XS)
            .p(SM)
            .overflow_x_scroll()
            .children(lanes)
    }
}
