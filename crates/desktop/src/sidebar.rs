//! Presentation only: row order and keyboard navigation over the window's current feed cut.
mod settlement;

use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::HashMap,
    path::Path,
    rc::Rc,
    sync::{Arc, LazyLock, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use astynomux_client::{AgentState, SessionSnapshot};
use gpui::{
    App, Context, Div, FocusHandle, KeyDownEvent, ListAlignment, ListState, Stateful, Task, Timer,
    WeakEntity, Window, div, list, prelude::*, rgb,
};

use crate::{
    SessionWindow,
    chrome::{
        CAPTION, Chrome, DOT, FAMILY, FOOTER, HEADER, Icon, LG, LINE, MD, MICRO, RADIUS, ROW, SM,
        XL, XS, hint, icon,
    },
    geometry::sidebar_width,
};
use settlement::{SessionDrag, SettlementControls, drop_header};

const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 60 * MINUTE_MS;
const DAY_MS: u64 = 24 * HOUR_MS;

#[derive(Clone, Copy)]
struct Entry {
    index: usize, // in the daemon roster, independent of sidebar position
    session: u64,
    pane: u64,
    state: Option<AgentState>,
    group: Group,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Pinned,
    Reactivated,
    Waiting,
    Reported,
    Unreported,
    Settled,
}

impl Group {
    fn for_session(settlement: astynomux_client::Settlement, state: Option<AgentState>) -> Self {
        match (
            settlement.settled_at_ms,
            settlement.pinned,
            settlement.reactivated_at_ms,
            state,
        ) {
            (Some(_), ..) => Self::Settled,
            (_, true, ..) => Self::Pinned,
            (_, _, Some(_), _) => Self::Reactivated,
            (_, _, _, Some(AgentState::WaitingForInput)) => Self::Waiting,
            (_, _, _, Some(_)) => Self::Reported,
            _ => Self::Unreported,
        }
    }
}

fn priority(state: Option<AgentState>) -> u8 {
    match state {
        Some(AgentState::WaitingForInput) => 0,
        Some(AgentState::Working) => 1,
        Some(AgentState::Error) => 2,
        Some(AgentState::Blocked) => 3,
        Some(AgentState::Done) => 4,
        None => 5,
    }
}

fn entries(snapshot: &SessionSnapshot) -> Vec<Entry> {
    let mut rows: Vec<_> = snapshot
        .sessions
        .iter()
        .enumerate()
        .map(|(index, session)| {
            // One row and one input target. A nonfocused pane asking for input
            // wins over its working siblings. Never order by wall-clock time.
            let event = snapshot
                .agents
                .range((session.id, 0)..=(session.id, u64::MAX))
                .map(|(_, e)| e)
                .min_by_key(|e| (priority(Some(e.state)), e.pane != session.pane, e.pane));
            let state = event.map(|e| e.state);
            Entry {
                index,
                session: session.id,
                pane: event.map_or(session.pane, |e| e.pane),
                state,
                group: Group::for_session(session.settlement, state),
            }
        })
        .collect();
    rows.sort_unstable_by_key(|r| {
        let s = snapshot.sessions[r.index].settlement;
        let (time, rank) = match r.group {
            Group::Reactivated => (s.reactivated_at_ms, 0),
            Group::Settled => (s.settled_at_ms, 0),
            _ => (None, priority(r.state)),
        };
        (r.group, Reverse(time), rank, r.index)
    });
    rows
}

#[derive(Default, PartialEq, Eq)]
struct Groups([usize; Group::Settled as usize + 1]);

impl Groups {
    fn from_rows(rows: &[Entry]) -> Self {
        let mut groups = Self::default();
        for row in rows {
            groups.0[row.group as usize] += 1;
        }
        groups
    }

    fn active_len(&self) -> usize {
        self.0[..Group::Settled as usize].iter().sum()
    }

    fn count(&self, group: Group) -> usize {
        self.0[group as usize]
    }
}

#[derive(Default)]
struct AgentCounts {
    panes: usize,
    idle_sessions: usize,
}

// A split session has one sidebar row but may contribute several footer agents.
// A shell without a classification or adapter belongs to neither agent count.
// The idle subheading counts only rows in that group, not pinned or recently woken rows.
fn agent_counts(s: &SessionSnapshot) -> AgentCounts {
    let mut counts = AgentCounts::default();
    for session in s.sessions.iter() {
        if session.settlement.settled_at_ms.is_some() {
            continue;
        }
        let panes = (session.id, 0)..=(session.id, u64::MAX);
        let observed = s.agents.range(panes.clone()).count();
        let quiet = s
            .pane_launches
            .range(panes)
            .filter(|(k, p)| p.configured_agent && !s.agents.contains_key(*k))
            .count();
        counts.panes += observed + quiet;
        counts.idle_sessions += usize::from(
            observed == 0
                && quiet > 0
                && Group::for_session(session.settlement, None) == Group::Unreported,
        );
    }
    counts
}

fn directory(s: &SessionSnapshot, index: usize, pane: u64) -> Option<&Path> {
    let session = &s.sessions[index];
    session
        .worktree
        .as_deref()
        .or_else(|| {
            s.pane_launches
                .get(&(session.id, pane))
                .map(|p| p.cwd.as_path())
        })
        .filter(|p| !p.as_os_str().is_empty())
}

fn short_dir(path: &Path) -> std::borrow::Cow<'_, str> {
    static HOME: LazyLock<Option<std::path::PathBuf>> = LazyLock::new(std::env::home_dir);
    if HOME.as_deref() == Some(path) {
        "~".into()
    } else {
        path.file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
    }
}

#[derive(Default)]
struct Spaces {
    // First session per *full* path, in daemon order; unknown paths stay separate.
    first: Vec<usize>,
    member: HashMap<u64, (usize, usize)>, // session -> (space index, roster index)
}

impl Spaces {
    fn from_snapshot(s: &SessionSnapshot) -> Self {
        let mut spaces = Self::default();
        let mut paths = HashMap::new();
        for (index, session) in s.sessions.iter().enumerate() {
            if session.settlement.settled_at_ms.is_some() {
                continue;
            }
            let next = spaces.first.len();
            let group = directory(s, index, session.pane)
                .map_or(next, |dir| *paths.entry(dir).or_insert(next));
            if group == next {
                spaces.first.push(index);
            }
            spaces.member.insert(session.id, (group, index));
        }
        spaces
    }

    fn representative(&self, group: usize, active: Option<u64>) -> (usize, bool) {
        match active.and_then(|id| self.member.get(&id)) {
            Some(&(g, index)) if g == group => (index, true),
            _ => (self.first[group], false),
        }
    }
}

// Do not display an invented age before inspect returns or for future times.
// The second result is when this particular visible label next needs painting.
fn age(timestamp: Option<u64>, now: u64) -> (Option<String>, Option<u64>) {
    let Some(stamp) = timestamp else {
        return (None, None);
    };
    let Some(elapsed) = now.checked_sub(stamp) else {
        return (None, Some(stamp));
    };
    let (unit, suffix) = if elapsed >= DAY_MS {
        (DAY_MS, "d")
    } else if elapsed >= HOUR_MS {
        (HOUR_MS, "h")
    } else {
        (MINUTE_MS, "m")
    };
    let label = if elapsed < MINUTE_MS {
        "<1m".into()
    } else {
        format!("{}{suffix}", elapsed / unit)
    };
    (Some(label), now.checked_add(unit - elapsed % unit))
}

fn now_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|t| u64::try_from(t.as_millis()).ok())
}

#[derive(Default, Clone)]
struct AgeClock(Rc<RefCell<Option<(u64, Task<()>)>>>);

impl AgeClock {
    // Just one timer per rail, for the earliest boundary among rendered rows.
    // Scrolling a newer row into view can bring the deadline forward.
    fn observe(&self, next: u64, now: u64, view: &WeakEntity<SessionWindow>, cx: &App) {
        let mut timer = self.0.borrow_mut();
        if timer.as_ref().is_some_and(|(when, _)| *when <= next) {
            return;
        }
        let view = view.clone();
        let delay = Duration::from_millis((next - now).min(DAY_MS));
        *timer = Some((
            next,
            cx.spawn(async move |cx| {
                Timer::after(delay).await;
                let _ = view.update(cx, |this, cx| {
                    *this.sidebar.clock.0.borrow_mut() = None;
                    cx.notify();
                });
            }),
        ));
    }
}

impl Entry {
    fn timestamp(self, snapshot: &SessionSnapshot) -> Option<u64> {
        let key = (self.session, self.pane);
        snapshot
            .agents
            .get(&key)
            .map(|e| e.timestamp_ms)
            .or_else(|| snapshot.pane_launches.get(&key).map(|p| p.created_at_ms))
    }

    fn harness(self, snapshot: &SessionSnapshot) -> &str {
        let key = (self.session, self.pane);
        // Native source names are open identifiers. `screen` identifies an
        // observer, not the program being observed; use the launch recipe there.
        snapshot
            .agents
            .get(&key)
            .filter(|e| e.source != "screen")
            .map(|e| e.source.as_str())
            .or_else(|| snapshot.pane_labels.get(&key).map(String::as_str))
            .unwrap_or("Unknown harness")
    }
}

pub(super) struct Sidebar {
    rows: Rc<Vec<Entry>>,
    groups: Groups,
    counts: AgentCounts,
    spaces: Rc<Spaces>,
    previous_cut: Weak<SessionSnapshot>,
    space_list: ListState,
    clock: AgeClock,
    list: ListState,
    settled_list: ListState,
    settlement: SettlementControls,
    focus: FocusHandle,
    cursor: Option<u64>, // session identity survives promotion/demotion
}

impl Sidebar {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self {
            rows: Rc::default(),
            groups: Groups::default(),
            counts: AgentCounts::default(),
            spaces: Rc::default(),
            previous_cut: Weak::new(),
            space_list: ListState::new(0, ListAlignment::Top, ROW),
            clock: AgeClock::default(),
            list: ListState::new(0, ListAlignment::Top, ROW),
            settled_list: ListState::new(0, ListAlignment::Top, ROW),
            settlement: SettlementControls::default(),
            focus,
            cursor: None,
        }
    }

    pub(super) fn agent_count(&self) -> usize {
        self.counts.panes
    }

    fn project_rows(&mut self, snapshot: &SessionSnapshot) {
        let previous = self
            .cursor
            .and_then(|id| self.rows.iter().position(|r| r.session == id));
        let previous_end = self.groups.active_len();
        let rows = entries(snapshot);
        let groups = Groups::from_rows(&rows);
        // Only a section boundary or count change invalidates measured row heights.
        if groups.0[..Group::Settled as usize] != self.groups.0[..Group::Settled as usize] {
            reset_list(&self.list, groups.active_len());
        }
        if groups.count(Group::Settled) != self.groups.count(Group::Settled) {
            reset_list(&self.settled_list, groups.count(Group::Settled));
        }
        let cursor = self.cursor.and_then(|id| {
            rows.iter()
                .position(|r| r.session == id)
                .or_else(|| (!rows.is_empty()).then_some(0))
        });
        self.cursor = cursor.map(|index| rows[index].session);
        self.rows = Rc::new(rows);
        self.groups = groups;
        // A highlighted row may move to the other list without changing its identity.
        if let Some(index) = cursor
            && (previous != Some(index)
                || (index < previous_end) != (index < self.groups.active_len()))
        {
            self.reveal_row(index);
        }
    }

    pub(super) fn project(&mut self, snapshot: &Arc<SessionSnapshot>) {
        let old = self.previous_cut.upgrade();
        let same_roster = old
            .as_deref()
            .filter(|s| Arc::ptr_eq(&s.sessions, &snapshot.sessions));
        if !same_roster.is_some_and(|s| Arc::ptr_eq(&s.agents, &snapshot.agents)) {
            self.project_rows(snapshot);
        }
        if same_roster.is_none() {
            self.settlement.project(&snapshot.sessions);
        }
        self.counts = agent_counts(snapshot);
        // Agent promotions do not move spaces. Do not rebuild the directory
        // index on the hot event path when the roster and launch cache survived.
        if !same_roster.is_some_and(|s| Arc::ptr_eq(&s.pane_launches, &snapshot.pane_launches)) {
            let spaces = Spaces::from_snapshot(snapshot);
            if spaces.first.len() != self.spaces.first.len() {
                reset_list(&self.space_list, spaces.first.len());
            }
            self.spaces = Rc::new(spaces);
        }
        self.previous_cut = Arc::downgrade(snapshot);
    }

    fn highlight(&mut self, index: usize) {
        self.cursor = Some(self.rows[index].session);
        self.reveal_row(index);
    }

    fn reveal_row(&self, index: usize) {
        let end = self.groups.active_len();
        if index < end {
            self.list.scroll_to_reveal_item(index);
        } else {
            self.settled_list.scroll_to_reveal_item(index - end);
        }
    }
}

fn reset_list(list: &ListState, size: usize) {
    let top = list.logical_scroll_top();
    list.reset(size);
    list.scroll_to(top);
}

impl SessionWindow {
    fn open_entry(&mut self, row: Entry, window: &mut Window, cx: &mut Context<Self>) {
        // An attention row is a request for input, even in the task view.
        if row.group != Group::Settled && row.state == Some(AgentState::WaitingForInput) {
            self.task_open = false;
        }
        self.open_session(row.session, window, cx);
        if let Some(tab) = self.tabs.tab(row.session) {
            tab.view
                .grid
                .update(cx, |grid, cx| grid.focus_pane(row.pane, window, cx));
        }
    }

    pub(super) fn focus_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.plugins.occupies_workspace()
            && matches!(self.view, super::SessionView::Ready(_))
            && !self.sidebar.rows.is_empty()
        {
            self.plugins.leave_workspace();
            self.sidebar.focus.focus(window);
            self.sidebar.highlight(0);
            cx.notify();
        }
    }

    fn sidebar_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let sidebar = &mut self.sidebar;
        if !sidebar.focus.is_focused(window) || event.keystroke.modifiers != Default::default() {
            return;
        }
        if event.keystroke.key == "escape" && sidebar.settlement.close_menu() {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let Some(i) = sidebar
            .rows
            .iter()
            .position(|r| Some(r.session) == sidebar.cursor)
        else {
            return;
        };
        match event.keystroke.key.as_str() {
            "down" => sidebar.highlight((i + 1).min(sidebar.rows.len() - 1)),
            "up" => sidebar.highlight(i.saturating_sub(1)),
            "enter" => {
                let row = sidebar.rows[i];
                self.open_entry(row, window, cx);
            }
            "escape" => {
                if let Some(id) = self.tabs.active {
                    self.open_session(id, window, cx);
                } else {
                    self.focus.focus(window);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn session_sidebar(
        &self,
        snapshot: &Arc<SessionSnapshot>,
        c: Chrome,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rail = div()
            .id("session-sidebar")
            .track_focus(&self.sidebar.focus)
            .on_key_down(cx.listener(Self::sidebar_key))
            .w(sidebar_width(window.viewport_size().width))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(c.strip))
            .map(|r| {
                if self.plugins.sidebar_right() {
                    r.border_l_1()
                } else {
                    r.border_r_1()
                }
            })
            .border_color(rgb(c.edge));
        let new_enabled = !self.creating && self.client.is_some();
        let new = div()
            .id("sidebar-new-space")
            .size(XL)
            .flex()
            .items_center()
            .justify_center()
            .rounded(RADIUS)
            .child(icon(
                Icon::Plus,
                if new_enabled { c.muted } else { c.faint },
            ))
            .when(new_enabled, |b| {
                b.cursor_pointer()
                    .hover(move |s| s.bg(rgb(c.selected)))
                    .tooltip(move |_, cx| hint("New session", cx))
                    .on_click(cx.listener(|this, _, w, cx| this.new_tab(w, cx)))
            });
        let active = self.tabs.active;
        let spaces = Rc::clone(&self.sidebar.spaces);
        let cut = Arc::clone(snapshot);
        let this = cx.weak_entity();
        let space_list = list(self.sidebar.space_list.clone(), move |i, _, _| {
            let (index, selected) = spaces.representative(i, active);
            let id = cut.sessions[index].id;
            let this = this.clone();
            div()
                .px(SM)
                .child(
                    space_row(&cut, index, selected, c).on_click(move |_, w, cx| {
                        let _ = this.update(cx, |this, cx| this.open_session(id, w, cx));
                    }),
                )
                .into_any_element()
        })
        .flex_1()
        .min_h_0();
        let active_end = self.sidebar.groups.active_len();
        let settled_count = self.sidebar.groups.count(Group::Settled);
        let unreported = self.sidebar.groups.count(Group::Unreported);
        let idle = self.sidebar.counts.idle_sessions;
        let cursor = self
            .sidebar
            .focus
            .is_focused(window)
            .then_some(self.sidebar.cursor)
            .flatten();
        let make_list = |state, settled| {
            let snapshot = Arc::clone(snapshot);
            let rows = Rc::clone(&self.sidebar.rows);
            let clock = self.sidebar.clock.clone();
            let this = cx.weak_entity();
            let start = if settled { active_end } else { 0 };
            list(state, move |offset, _, cx| {
                let index = start + offset;
                let row = rows[index];
                let mut item = div().w_full().px(SM);
                if !settled && (index == 0 || rows[index - 1].group != row.group) {
                    let label = match row.group {
                        Group::Pinned => Some("Pinned".into()),
                        Group::Waiting => Some("Needs you".into()),
                        Group::Unreported if unreported == idle => Some(format!("Idle  {idle}")),
                        Group::Unreported => Some(format!(
                            "Idle  {idle}  ·  Unclassified  {}",
                            unreported - idle
                        )),
                        _ => None,
                    };
                    if let Some(label) = label {
                        item = item.child(group_label(label, c));
                    }
                }
                let now = now_ms();
                let timestamp = if settled {
                    snapshot.sessions[row.index].settlement.settled_at_ms
                } else {
                    row.timestamp(&snapshot)
                };
                let (label, next) = now.map(|now| age(timestamp, now)).unwrap_or_default();
                if let Some((next, now)) = next.zip(now) {
                    clock.observe(next, now, &this, cx);
                }
                item.child(session_row(row, &snapshot, c, active, cursor, label, &this))
                    .into_any_element()
            })
            .flex_1()
            .min_h_0()
        };
        let active_rows = make_list(self.sidebar.list.clone(), false);
        let settled_rows = make_list(self.sidebar.settled_list.clone(), true);
        let half = || div().flex_1().min_h_0().flex().flex_col().overflow_hidden();
        rail.child(
            half()
                .child(section("Spaces", c).child(new))
                .child(space_list),
        )
        .child(
            half()
                .border_t_1()
                .border_color(rgb(c.edge))
                .child(drop_header(false, c, cx))
                .child(active_rows),
        )
        .child(
            div()
                .flex_none()
                .border_t_1()
                .border_color(rgb(c.edge))
                .child(drop_header(true, c, cx))
                .when(settled_count > 0, |area| {
                    area.child(
                        div()
                            .flex()
                            .flex_col()
                            .h((ROW * settled_count.min(4) as f32)
                                .min(window.viewport_size().height * 0.2))
                            .child(settled_rows),
                    )
                }),
        )
        .children(self.settlement_undo(snapshot, c, cx))
        .children(self.settlement_menu(snapshot, c, cx))
        .child(
            div()
                .flex_none()
                .py(XS)
                .border_t_1()
                .border_color(rgb(c.edge))
                .child(
                    crate::chrome::action("desktop-settings", c)
                        .w_full()
                        .h(FOOTER)
                        .px(LG)
                        .gap(SM)
                        .child(icon(Icon::Settings, c.muted))
                        .child("Settings")
                        .on_click(cx.listener(|this, _, w, cx| this.show_settings(w, cx))),
                )
                .child(inactive(Icon::Plus, "Add machine", c)),
        )
    }
}

fn section(label: &'static str, c: Chrome) -> Div {
    div()
        .h(HEADER)
        .flex_none()
        .pl(LG)
        .pr(MD)
        .flex()
        .items_center()
        .justify_between()
        .text_size(MICRO)
        .text_color(rgb(c.muted))
        .child(label)
}

fn group_label(label: impl IntoElement, c: Chrome) -> Div {
    div()
        .h(ROW)
        .px(SM)
        .flex()
        .items_center()
        .text_size(MICRO)
        .text_color(rgb(c.muted))
        .child(label)
}

fn inactive(glyph: Icon, label: &'static str, c: Chrome) -> Div {
    div()
        .h(FOOTER)
        .px(LG)
        .flex()
        .items_center()
        .gap(SM)
        .text_size(CAPTION)
        .text_color(rgb(c.faint))
        .child(icon(glyph, c.faint))
        .child(label)
}

fn space_row(cut: &Arc<SessionSnapshot>, index: usize, selected: bool, c: Chrome) -> Stateful<Div> {
    let session = &cut.sessions[index];
    let dir = directory(cut, index, session.pane);
    let tip = Arc::clone(cut);
    div()
        .id(("sidebar-space", session.id))
        .h(ROW)
        .px(SM)
        .gap(SM)
        .flex()
        .items_center()
        .rounded(RADIUS)
        .cursor_pointer()
        .when(selected, |r| r.bg(rgb(c.selected)))
        .hover(move |r| r.bg(rgb(c.selected)))
        .child(
            div()
                .size(LINE)
                .flex_none()
                .rounded(RADIUS)
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(c.teal))
                .child(icon(Icon::Folder, c.strip)),
        )
        .when_some(dir, |r, path| {
            r.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(CAPTION)
                    .text_color(rgb(c.ink))
                    .child(short_dir(path).into_owned()),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(MICRO)
                .text_color(rgb(c.muted))
                .child(session.name.clone()),
        )
        .tooltip(move |_, cx| {
            let s = &tip.sessions[index];
            hint(
                match directory(&tip, index, s.pane) {
                    Some(dir) => format!("{} · {}", s.name, dir.display()),
                    None => s.name.clone(),
                },
                cx,
            )
        })
}

fn session_row(
    row: Entry,
    snapshot: &Arc<SessionSnapshot>,
    c: Chrome,
    active: Option<u64>,
    cursor: Option<u64>,
    age: Option<String>,
    view: &WeakEntity<SessionWindow>,
) -> Stateful<Div> {
    let (status, color) = c.activity(row.state);
    let session = &snapshot.sessions[row.index];
    let path = directory(snapshot, row.index, row.pane);
    let title = gpui::SharedString::from(match path {
        Some(dir) => format!("{} · {}", short_dir(dir), session.name),
        None => session.name.clone(),
    });
    let tip = Arc::clone(snapshot);
    let configured = snapshot
        .pane_launches
        .get(&(row.session, row.pane))
        .is_some_and(|p| p.configured_agent);
    let settled = row.group == Group::Settled;
    let status = if settled {
        "Settled"
    } else if !configured && row.state.is_none() {
        "no reported agent state"
    } else {
        status
    };
    let open = view.clone();
    div()
        .id(("sidebar-session", row.session))
        .h(ROW)
        .w_full()
        .px(SM)
        .flex()
        .items_center()
        .gap(XS)
        .rounded(RADIUS)
        .cursor_pointer()
        .when(active == Some(row.session), |r| r.bg(rgb(c.selected)))
        .when(cursor == Some(row.session), |r| {
            r.border_1().border_color(rgb(c.focus))
        })
        .hover(move |r| r.bg(rgb(c.selected)))
        .on_click(move |_, w, cx| {
            let _ = open.update(cx, |this, cx| this.open_entry(row, w, cx));
        })
        .on_drag(
            SessionDrag {
                session: row.session,
                settled,
                name: title.clone(),
                chrome: c,
            },
            |drag, _, _, cx| cx.new(|_| drag.clone()),
        )
        .tooltip(move |_, cx| {
            let mut text = format!(
                "{} · {} · {status}",
                tip.sessions[row.index].name,
                row.harness(&tip)
            );
            if let Some(path) = directory(&tip, row.index, row.pane) {
                text.push_str(&format!("\n{}", path.display()));
            }
            hint(text, cx)
        })
        .child(icon(
            if configured || row.state.is_some() {
                Icon::Agent
            } else {
                Icon::Terminal
            },
            c.ink,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(CAPTION)
                .text_color(rgb(c.ink))
                .child(title),
        )
        .when_some(age, |r, age| {
            r.child(
                div()
                    .flex_none()
                    .font_family(FAMILY)
                    .text_size(MICRO)
                    .text_color(rgb(c.muted))
                    .child(age),
            )
        })
        .when(!settled, |r| {
            r.child(
                div()
                    .flex_none()
                    .size(DOT)
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(color))
                    .when(row.state.is_some(), |dot| dot.bg(rgb(color))),
            )
        })
        .child(settlement::menu_button(row.session, view, c))
}

#[cfg(test)]
mod tests;
