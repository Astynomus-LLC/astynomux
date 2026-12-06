//! The unattached workspace uses the same roster, representative panes, and
//! open targets as the sidebar. Its counts describe sessions, not agents.
use std::{rc::Rc, sync::Arc};

use astynomux_client::{AgentState, SessionSnapshot};
use gpui::{
    Context, Div, FontWeight, Pixels, Stateful, div, prelude::*, px, relative, rgb, uniform_list,
};

use super::{Entry, Group, directory, short_dir};
use crate::{
    SessionWindow,
    chrome::{
        self, BODY, CAPTION, Chrome, DISPLAY, HAIR, Icon, LG, MD, SM, TABS, TITLE, XL, XS,
        activity_dot, glass, hairline, icon, tint,
    },
};

const ROSTER_ROW_HEIGHT: Pixels = px(48.);

#[derive(Clone, Copy)]
pub(super) enum Status {
    Waiting,
    Working,
    Error,
    Blocked,
    Done,
    Idle,
    Unclassified,
    Stopped,
    Settled,
}

impl Status {
    const ALL: [Self; 9] = [
        Self::Waiting,
        Self::Working,
        Self::Error,
        Self::Blocked,
        Self::Done,
        Self::Idle,
        Self::Unclassified,
        Self::Stopped,
        Self::Settled,
    ];

    fn of(row: Entry, cut: &SessionSnapshot) -> Self {
        if cut.sessions[row.index].running == Some(false) {
            return Self::Stopped;
        }
        if row.group == Group::Settled {
            return Self::Settled;
        }
        match row.state {
            Some(AgentState::Working) => Self::Working,
            Some(AgentState::WaitingForInput) => Self::Waiting,
            Some(AgentState::Done) => Self::Done,
            Some(AgentState::Error) => Self::Error,
            Some(AgentState::Blocked) => Self::Blocked,
            None => {
                if cut
                    .pane_launches
                    .range((row.session, 0)..=(row.session, u64::MAX))
                    .any(|(_, launch)| launch.configured_agent)
                {
                    Self::Idle
                } else {
                    Self::Unclassified
                }
            }
        }
    }

    fn appearance(self, c: Chrome) -> (&'static str, u32) {
        match self {
            Self::Working => c.activity(Some(AgentState::Working)),
            Self::Waiting => c.activity(Some(AgentState::WaitingForInput)),
            Self::Done => c.activity(Some(AgentState::Done)),
            Self::Error => c.activity(Some(AgentState::Error)),
            Self::Blocked => c.activity(Some(AgentState::Blocked)),
            Self::Idle => c.activity(None),
            Self::Unclassified => ("unclassified", c.muted),
            Self::Stopped => ("stopped", c.muted),
            Self::Settled => ("settled", c.muted),
        }
    }

    fn indicator(self, c: Chrome) -> Div {
        let (label, color) = self.appearance(c);
        let quiet = matches!(
            self,
            Self::Idle | Self::Unclassified | Self::Stopped | Self::Settled
        );
        div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(XS)
            .text_size(CAPTION)
            .text_color(rgb(c.muted))
            .whitespace_nowrap()
            .child(activity_dot(color, !quiet))
            .child(div().min_w_0().truncate().child(label))
    }
}

pub(super) type StatusCounts = [usize; Status::ALL.len()];

pub(super) fn status_counts(cut: &SessionSnapshot, rows: &[Entry]) -> StatusCounts {
    let mut counts = [0; Status::ALL.len()];
    for &row in rows {
        counts[Status::of(row, cut) as usize] += 1;
    }
    counts
}

fn roster_row(row: Entry, cut: &SessionSnapshot, c: Chrome) -> Stateful<Div> {
    let status = Status::of(row, cut);
    let glyph = if row.state.is_some() || matches!(status, Status::Idle) {
        Icon::Agent
    } else {
        Icon::Terminal
    };
    let name = div()
        .truncate()
        .font_weight(FontWeight::MEDIUM)
        .child(cut.sessions[row.index].name.clone());
    let identity = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(name)
        .when_some(directory(cut, row.index, row.pane), |d, path| {
            d.child(
                div()
                    .truncate()
                    .text_size(CAPTION)
                    .text_color(rgb(c.muted))
                    .child(short_dir(path).into_owned()),
            )
        });
    div()
        .id(("overview-session", row.session))
        .w_full()
        .h(ROSTER_ROW_HEIGHT)
        .flex()
        .items_center()
        .gap(MD)
        .px(LG)
        .cursor_pointer()
        .hover(move |d| d.bg(tint(c.ink, 0.045)))
        .child(icon(glyph, c.muted))
        .child(identity)
        .child(status.indicator(c).max_w(relative(0.45)))
}

impl SessionWindow {
    pub(crate) fn session_overview(
        &self,
        snapshot: &Arc<SessionSnapshot>,
        c: Chrome,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rows = Rc::clone(&self.sidebar.rows);
        let total = rows.len();
        let counts = self
            .sidebar
            .overview_counts
            .get_or_init(|| status_counts(snapshot, &rows));
        let breakdown = Status::ALL.into_iter().filter_map(|status| {
            let n = counts[status as usize];
            (n > 0).then(|| {
                div()
                    .flex()
                    .items_center()
                    .max_w_full()
                    .gap(XS)
                    .pr(XS)
                    .child(status.indicator(c))
                    .child(
                        div()
                            .flex_none()
                            .text_size(CAPTION)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(n.to_string()),
                    )
            })
        });
        let summary = glass(c)
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(XL)
            .px(XL)
            .py(LG)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .min_w(TABS * 2.)
                    .child(
                        div()
                            .text_size(CAPTION)
                            .text_color(rgb(c.muted))
                            .child("Total sessions"),
                    )
                    .child(
                        div()
                            .text_size(DISPLAY + SM)
                            .line_height(DISPLAY + MD)
                            .font_weight(FontWeight::LIGHT)
                            .child(total.to_string()),
                    ),
            )
            .when(total != 0, |d| {
                let ribbon = div()
                    .w_full()
                    .max_w(TABS * 13.)
                    .h(XS)
                    .flex()
                    .gap(HAIR)
                    .rounded_full()
                    .overflow_hidden()
                    .children(Status::ALL.into_iter().filter_map(|status| {
                        let n = counts[status as usize];
                        (n != 0).then(|| {
                            div()
                                .w(relative(n as f32 / total as f32))
                                .h_full()
                                .bg(tint(status.appearance(c).1, 0.54))
                        })
                    }));
                d.child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex_basis(TABS * 5.)
                        .flex()
                        .flex_col()
                        .gap(SM)
                        .child(
                            div()
                                .text_size(CAPTION)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(c.muted))
                                .child("By status"),
                        )
                        .child(ribbon)
                        .child(div().flex().flex_wrap().gap(SM).children(breakdown)),
                )
            });
        let overview = div()
            .id("session-overview")
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .px(LG)
            .py(XL)
            .gap(LG)
            .text_color(rgb(c.ink))
            .text_size(BODY)
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(XS)
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(CAPTION)
                            .text_color(rgb(c.muted))
                            .child(self.scope.label()),
                    )
                    .child(
                        div()
                            .text_size(TITLE + XS)
                            .line_height(TITLE + MD)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Overview"),
                    ),
            )
            .child(summary);
        let sheet = glass(c)
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .h(TABS)
                    .px(LG)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(hairline(c))
                    .child(
                        div()
                            .text_size(LG)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Sessions"),
                    )
                    .when(total != 0, |d| {
                        d.child(
                            div()
                                .text_size(CAPTION)
                                .text_color(rgb(c.muted))
                                .child("Status"),
                        )
                    }),
            );
        if total == 0 {
            return overview.child(
                sheet.flex_none().child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(SM)
                        .p(LG)
                        .text_color(rgb(c.muted))
                        .child("No sessions yet")
                        .child(
                            chrome::button("New terminal tab", c)
                                .bg(tint(c.ink, 0.065))
                                .text_color(rgb(c.ink))
                                .on_click(cx.listener(|this, _, w, cx| this.new_tab(w, cx))),
                        ),
                ),
            );
        }
        let cut = Arc::clone(snapshot);
        let shell = cx.weak_entity();
        let sessions = uniform_list("overview-sessions", total, move |range, _, _| {
            range
                .map(|i| {
                    let row = rows[i];
                    let shell = shell.clone();
                    roster_row(row, &cut, c).on_click(move |_, w, cx| {
                        let _ = shell.update(cx, |this, cx| this.open_entry(row, w, cx));
                    })
                })
                .collect()
        })
        .w_full()
        .flex_1();
        // Hug short rosters. Long rosters scroll inside the sheet, with room for
        // at least one clickable row when the wrapped summary fills the viewport.
        let frame = TABS + HAIR * 2.;
        overview.child(
            sheet
                .flex_1()
                .min_h(frame + ROSTER_ROW_HEIGHT)
                .max_h(frame + ROSTER_ROW_HEIGHT * total as f32)
                .child(sessions),
        )
    }
}
