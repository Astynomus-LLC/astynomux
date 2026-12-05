use astynomux_client::{Axis, SessionInfo};
use gpui::{Stateful, WindowControlArea};

use super::*;
use crate::{
    chrome::{
        CAPTION, FOOTER, ICON, Icon, MD, MICRO, RADIUS, ROW, SIDEBAR, SM, TAB_LABEL_MAX, TABS,
        TASK_STACK_WIDTH, TRAFFIC_LIGHT_GUTTER, XL, XS, XXS, action, hint, icon,
    },
    geometry::{new_session_size, sidebar_width},
    tabs::{OpenTab, Tab, TabId},
    terminal_paint::cell_size,
};

pub(super) fn bind_actions(cx: &mut App) {
    let key = |mac, other| {
        if cfg!(target_os = "macos") {
            mac
        } else {
            other
        }
    };
    cx.bind_keys([
        KeyBinding::new(key("cmd-q", "ctrl-shift-q"), Quit, None),
        KeyBinding::new(key("cmd-,", "ctrl-,"), OpenSettings, None),
        KeyBinding::new(key("cmd-t", "ctrl-shift-t"), NewTab, None),
        KeyBinding::new(key("cmd-w", "ctrl-shift-w"), CloseTab, None),
        KeyBinding::new(key("cmd-shift-o", "ctrl-shift-o"), OpenSession, None),
        KeyBinding::new(key("cmd-shift-j", "ctrl-shift-j"), ToggleTask, None),
        KeyBinding::new(key("cmd-shift-b", "ctrl-shift-b"), ToggleBrowser, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new(key("cmd-d", "ctrl-shift-d"), SplitRight, None),
        KeyBinding::new(key("cmd-shift-d", "ctrl-shift-e"), SplitDown, None),
        KeyBinding::new(key("cmd-shift-w", "ctrl-alt-w"), ClosePane, None),
    ]);
    cx.set_menus(vec![
        Menu {
            name: "Astynomux".into(),
            items: vec![
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Quit Astynomux", Quit),
            ],
        },
        Menu {
            name: "Session".into(),
            items: vec![
                MenuItem::action("New Tab", NewTab),
                MenuItem::action("Open Session…", OpenSession),
                MenuItem::action("Toggle Task / Panes", ToggleTask),
                MenuItem::action("Toggle Browser Preview", ToggleBrowser),
                MenuItem::action("Close Tab (Detach)", CloseTab),
                MenuItem::separator(),
                MenuItem::action("Next Tab", NextTab),
                MenuItem::action("Previous Tab", PreviousTab),
            ],
        },
        Menu {
            name: "Pane".into(),
            items: vec![
                MenuItem::action("Split Right", SplitRight),
                MenuItem::action("Split Down", SplitDown),
                MenuItem::action("Close Pane…", ClosePane),
            ],
        },
    ]);
}

impl SessionWindow {
    pub(super) fn visible_grid(&self) -> Option<Entity<SessionGrid>> {
        (matches!(self.view, SessionView::Ready(_))
            && !self.task_open
            && !self.plugins.occupies_workspace())
        .then(|| self.tabs.active().map(|t| t.view.grid.clone()))
        .flatten()
    }

    pub(super) fn hide_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.active() {
            tab.view
                .grid
                .update(cx, |grid, cx| grid.activate(false, window, cx));
            tab.view.task.update(cx, |task, cx| task.hide(cx));
        }
    }

    pub(super) fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plugins.occupies_workspace() {
            self.hide_active(window, cx);
            self.sync_browser(cx);
            cx.notify();
            return;
        }
        self.focus.focus(window);
        self.sync_browser(cx);
        if let Some(tab) = self.tabs.active() {
            tab.view
                .grid
                .update(cx, |grid, cx| grid.activate(!self.task_open, window, cx));
            if self.task_open {
                tab.view.task.update(cx, |task, cx| task.show(window, cx));
            }
        }
        if let Some(index) = self.tabs.selected {
            self.tab_scroll.scroll_to_item(index);
        }
        cx.notify();
    }

    pub(super) fn toggle_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.plugins.occupies_workspace()
            && self.tabs.active().is_some()
            && matches!(self.view, SessionView::Ready(_))
        {
            self.hide_active(window, cx);
            self.task_open = !self.task_open;
            self.reveal(window, cx);
        }
    }

    pub(super) fn split(&self, axis: Axis, cx: &mut Context<Self>) {
        if let Some(grid) = self.visible_grid() {
            grid.update(cx, |g, cx| g.split(axis, cx));
        }
    }

    fn attach(&mut self, info: &SessionInfo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = &self.client else { return };
        self.hide_active(window, cx);
        self.tabs.attach(info.id, || Tab {
            session: info.id,
            name: info.name.clone(),
            view: SessionViews {
                grid: cx.new(|cx| {
                    SessionGrid::new(
                        info.id,
                        client.clone(),
                        self.io.clone(),
                        self.settings.appearance(self.shell_tsp),
                        window,
                        cx,
                    )
                }),
                task: cx.new(|cx| TaskSurface::new(info.id, client.clone(), self.io.clone(), cx)),
            },
        });
        self.error = None;
        self.reveal(window, cx);
    }

    pub(super) fn reconcile(
        &mut self,
        new: &SessionSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An agent transition can redisplay an old list while a newly created tab
        // awaits discovery. Only disappearance *from* the roster is a removal.
        let previous = self.tabs.active().map(|t| t.session);
        let old = match &self.view {
            SessionView::Ready(old) => Some(old),
            _ => None,
        };
        if !old.is_some_and(|o| Arc::ptr_eq(&o.sessions, &new.sessions)) {
            self.preview
                .retain_sessions(old.map(|s| s.sessions.as_ref()), &new.sessions);
            for index in (0..self.tabs.open.len()).rev() {
                let Some(id) = self.tabs.open[index].session().map(|t| t.session) else {
                    continue;
                };
                if !new.sessions.iter().any(|s| s.id == id)
                    && old.is_none_or(|o| o.sessions.iter().any(|s| s.id == id))
                {
                    self.tabs.close(&TabId::Session(id));
                }
            }
        }
        if self.first_roster {
            self.first_roster = false;
            // Reopen a running workspace before a saved, stopped one. Other
            // sessions remain reachable in Sessions, without opening idle streams.
            if self.tabs.current().is_none()
                && let Some(info) = new
                    .sessions
                    .iter()
                    .find(|s| s.running == Some(true))
                    .or_else(|| new.sessions.first())
            {
                self.attach(info, window, cx);
            }
        } else if previous != self.tabs.active().map(|t| t.session) || old.is_none() {
            self.reveal(window, cx);
        }
    }

    pub(super) fn open_session(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.plugins.occupies_workspace() {
            self.plugins.leave_workspace();
        }
        if self.tabs.tab(id).is_some() {
            self.hide_active(window, cx);
            self.tabs.select(&TabId::Session(id));
            self.error = None;
            self.reveal(window, cx);
        } else if let SessionView::Ready(s) = &self.view {
            let snapshot = Arc::clone(s);
            if let Some(info) = snapshot.sessions.iter().find(|s| s.id == id) {
                self.attach(info, window, cx);
            }
        }
    }

    pub(super) fn open_plugin_tab(&mut self, id: Arc<str>, w: &mut Window, cx: &mut Context<Self>) {
        self.hide_active(w, cx);
        self.plugins.leave_workspace();
        self.tabs.open_pane(id);
        self.error = None;
        self.plugin_workspace_changed(w, cx);
    }

    fn switch_tab(&mut self, id: &TabId, w: &mut Window, cx: &mut Context<Self>) {
        self.hide_active(w, cx);
        self.tabs.select(id);
        if self.plugins.occupies_workspace() {
            self.plugins.leave_workspace();
        }
        self.error = None;
        self.plugin_workspace_changed(w, cx);
    }

    pub(super) fn close_tab(&mut self, id: &TabId, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.close(id); // Only local views, never a daemon close request.
        self.error = None;
        self.plugin_workspace_changed(window, cx);
    }

    pub(super) fn cycle(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.tabs.next(reverse) {
            self.switch_tab(&id, window, cx);
        }
    }

    pub(super) fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plugins.occupies_workspace() {
            return;
        }
        let (Some(client), SessionView::Ready(snapshot)) = (&self.client, &self.view) else {
            return;
        };
        if self.creating {
            return;
        }
        let name = (1u64..)
            .map(|n| format!("terminal-{n}"))
            .find(|name| {
                !snapshot.sessions.iter().any(|s| &s.name == name)
                    && !self.tabs.sessions().any(|t| &t.name == name)
            })
            .unwrap();
        let (cols, rows) = new_session_size(self.new_tab_viewport(window), cell_size(window));
        self.creating = true;
        self.error = None;
        let client = client.clone();
        let tsp = self.shell_tsp;
        let task = self
            .io
            .spawn(async move { client.create(name, cols, rows, tsp).await });
        cx.spawn_in(window, async move |this, cx| {
            let created = task.await.context("create task stopped").and_then(|r| r);
            let _ = this.update_in(cx, |this, window, cx| {
                this.creating = false;
                match created {
                    Ok(info) => {
                        this.task_open = false;
                        this.attach(&info, window, cx);
                    }
                    Err(e) => this.error = Some(format!("Could not create session: {e:#}")),
                }
                this.keep_settings_focus(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn show_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.task_open {
            self.toggle_task(window, cx);
        }
        if let Some(tab) = self.tabs.active() {
            tab.view.task.update(cx, |task, cx| {
                task.reveal_file();
                cx.notify();
            });
        }
    }

    pub(super) fn tab_bar(&self, c: Chrome, window: &Window, cx: &mut Context<Self>) -> Div {
        let width = window.viewport_size().width;
        let rail = sidebar_width(width);
        let snapshot = match &self.view {
            SessionView::Ready(s) => Some(s),
            _ => None,
        };
        let has_tabs = snapshot.is_some()
            && self.tabs.active().is_some()
            && !self.plugins.occupies_workspace();
        let has_sessions = snapshot.is_some_and(|s| !s.sessions.is_empty());
        let top = self.plugins.layout().tabs == astynomux_plugins::window_config::TabEdge::Top;
        let lights = top && cfg!(target_os = "macos") && !window.is_fullscreen();
        let brand = div()
            .w(rail)
            .h_full()
            .flex_none()
            .flex()
            .gap(XXS)
            .pl(if lights { TRAFFIC_LIGHT_GUTTER } else { MD })
            .pr(XXS)
            .items_center()
            .overflow_hidden()
            .border_r_1()
            .border_color(rgb(c.edge))
            .when(!lights || rail >= SIDEBAR, |r| {
                r.child(icon(Icon::App, c.ink).size(CAPTION))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(CAPTION)
                    .font_weight(FontWeight::SEMIBOLD)
                    .window_control_area(WindowControlArea::Drag)
                    .child("Astynomux"),
            )
            .child(
                tool(
                    "open-session",
                    Icon::Search,
                    None,
                    false,
                    has_sessions && !self.plugins.occupies_workspace(),
                    c,
                )
                .px_0()
                .tooltip(|_, cx| hint("Choose a session", cx))
                .when(has_sessions && !self.plugins.occupies_workspace(), |b| {
                    b.on_click(cx.listener(|this, _, w, cx| this.focus_sidebar(w, cx)))
                }),
            );
        let mut strip = div()
            .id("tab-strip")
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .h_full()
            .pl(XS)
            .gap(XXS)
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll);
        for (i, t) in self.tabs.open.iter().enumerate() {
            let (title, glyph, tooltip) = match t {
                OpenTab::Session(t) => {
                    let agent = snapshot.is_some_and(|s| {
                        let panes = (t.session, 0)..=(t.session, u64::MAX);
                        s.agents.range(panes.clone()).next().is_some()
                            || s.pane_launches
                                .range(panes)
                                .any(|(_, p)| p.configured_agent)
                    });
                    (
                        t.name.as_str(),
                        if agent { Icon::Agent } else { Icon::Terminal },
                        "Detach tab · leaves the session running",
                    )
                }
                OpenTab::Pane(id) => (
                    self.plugins.pane_title(id).unwrap_or(id),
                    Icon::App,
                    "Close plugin pane tab",
                ),
            };
            let id = t.id();
            let element_id: gpui::ElementId = match &id {
                TabId::Session(id) => ("tab", *id).into(),
                TabId::Pane(id) => gpui::SharedString::new(id.clone()).into(),
            };
            let close = id.clone();
            let selected = self.tabs.selected == Some(i) && !self.plugins.occupies_workspace();
            let tab = div()
                .id(element_id)
                .flex_none()
                .h(ROW)
                .px(SM)
                .flex()
                .items_center()
                .gap(XS)
                .rounded(RADIUS)
                .cursor_pointer()
                .text_size(CAPTION)
                .text_color(rgb(c.muted))
                .when(selected, |t| t.bg(rgb(c.selected)).text_color(rgb(c.ink)))
                .hover(move |t| t.bg(rgb(c.selected)))
                .on_click(cx.listener(move |this, _, w, cx| this.switch_tab(&id, w, cx)))
                .child(icon(glyph, c.muted))
                .child(
                    div()
                        .max_w(TAB_LABEL_MAX)
                        .truncate()
                        .child(gpui::SharedString::new(title)),
                )
                .child(
                    div()
                        .id("close-tab")
                        .flex_none()
                        .size(ICON)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(RADIUS)
                        .hover(move |s| s.bg(rgb(c.edge)))
                        .tooltip(move |_, cx| hint(tooltip, cx))
                        .child(icon(Icon::Close, c.muted))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            this.close_tab(&close, w, cx);
                        })),
                );
            strip = strip.child(tab);
        }
        let can_create = snapshot.is_some() && !self.creating && !self.plugins.occupies_workspace();
        let labels = width >= TASK_STACK_WIDTH;
        div()
            .h(TABS)
            .w_full()
            .pr(SM)
            .flex_none()
            .flex()
            .items_center()
            .gap(XS)
            .whitespace_nowrap()
            .bg(rgb(c.strip))
            .map(|d| if top { d.border_b_1() } else { d.border_t_1() })
            .border_color(rgb(c.edge))
            .child(brand)
            .child(strip)
            .when(snapshot.is_none() || self.plugins.has_space(), |bar| {
                // Offline and guest workspaces have no session sidebar.
                bar.child(
                    tool(
                        "open-settings",
                        Icon::Settings,
                        Some("Settings"),
                        false,
                        true,
                        c,
                    )
                    .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
                    .on_click(cx.listener(|this, _, w, cx| this.show_settings(w, cx))),
                )
            })
            .child(
                tool(
                    "browser",
                    Icon::Browser,
                    None,
                    self.preview.open,
                    has_tabs,
                    c,
                )
                .tooltip(|_, cx| hint("Toggle browser preview", cx))
                .when(has_tabs, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| this.toggle_browser(cx)))
                }),
            )
            .child(
                tool("new-tab", Icon::Plus, None, false, can_create, c)
                    .tooltip(|_, cx| hint("New terminal tab", cx))
                    .when(can_create, |b| {
                        b.on_click(cx.listener(|this, _, w, cx| this.new_tab(w, cx)))
                    }),
            )
            .child(
                tool(
                    "task-files",
                    Icon::File,
                    labels.then_some("Files"),
                    false,
                    has_tabs,
                    c,
                )
                .tooltip(|_, cx| hint("Show changed files in this session’s worktree", cx))
                .when(has_tabs, |b| {
                    b.on_click(cx.listener(|this, _, w, cx| this.show_files(w, cx)))
                }),
            )
            .child(
                tool(
                    "task-changes",
                    Icon::Branch,
                    labels.then_some("Changes"),
                    self.task_open,
                    has_tabs,
                    c,
                )
                .tooltip(|_, cx| hint("Toggle changes, review and CI / terminal panes", cx))
                .when(has_tabs, |b| {
                    b.on_click(cx.listener(|this, _, w, cx| this.toggle_task(w, cx)))
                }),
            )
    }

    pub(super) fn app_bar(&self, c: Chrome, cx: &mut Context<Self>) -> Div {
        if let Some(commands) = self.open_menu_bar(c, cx) {
            return commands;
        }
        let agents = self.sidebar.agent_count();
        div()
            .h(FOOTER)
            .px(MD)
            .flex_none()
            .flex()
            .items_center()
            .gap(SM)
            .bg(rgb(c.strip))
            .border_t_1()
            .border_color(rgb(c.edge))
            .text_size(MICRO)
            .text_color(rgb(c.muted))
            .whitespace_nowrap()
            .overflow_hidden()
            .children(self.menu_toggle(c, cx))
            .child(icon(Icon::Monitor, c.faint))
            .child("This computer")
            .child("·")
            .child(format!(
                "{agents} agent{}",
                if agents == 1 { "" } else { "s" }
            ))
            .child(div().flex_1())
            .children(self.plugin_status())
            .child(if cfg!(target_os = "macos") {
                "⌘T  New tab"
            } else {
                "Ctrl Shift T  New tab"
            })
    }
}

fn tool(
    id: &'static str,
    glyph: Icon,
    label: Option<&'static str>,
    selected: bool,
    enabled: bool,
    c: Chrome,
) -> Stateful<Div> {
    let color = if enabled { c.muted } else { c.faint };
    let base = if enabled {
        action(id, c)
    } else {
        div()
            .id(id)
            .h(XL)
            .px(SM)
            .gap(XS)
            .flex_none()
            .flex()
            .items_center()
            .text_size(CAPTION)
    };
    base.text_color(rgb(color))
        .when(selected && enabled, |b| {
            b.bg(rgb(c.selected)).text_color(rgb(c.ink))
        })
        .child(icon(glyph, color))
        .children(label)
}
