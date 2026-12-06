use astynomux_client::{Axis, SessionInfo};
use gpui::{Stateful, WindowControlArea};

use super::*;
use crate::{
    chrome::{
        CAPTION, FOOTER, ICON, Icon, MD, MICRO, RADIUS, ROW, SIDEBAR, SM, TAB_LABEL_MAX, TABS,
        TASK_STACK_WIDTH, TRAFFIC_LIGHT_GUTTER, XL, XS, XXS, action, hint, icon,
    },
    geometry::{FrameMetrics, new_session_size, rail_width, sidebar_width},
    tabs::{OpenTab, Tab},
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
        KeyBinding::new(key("cmd-shift-p", "ctrl-shift-p"), OpenCommandPalette, None),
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
                MenuItem::action("Command Palette…", OpenCommandPalette),
                MenuItem::action("Toggle Task / Panes", ToggleTask),
                MenuItem::action("Toggle Browser Preview", ToggleBrowser),
                MenuItem::action("Close Tab", CloseTab),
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

    pub(super) fn sync_plugin_selection(&mut self, cx: &App) {
        let selection = self
            .tabs
            .active()
            .filter(|_| {
                matches!(self.view, SessionView::Ready(_)) && !self.plugins.occupies_workspace()
            })
            .map(|tab| (tab.session, tab.view.grid.read(cx).selected_pane()));
        if let Some(worker) = &mut self.plugins.service {
            worker.select(selection);
        }
    }

    pub(super) fn hide_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.active() {
            tab.view
                .grid
                .update(cx, |grid, cx| grid.activate(false, window, cx));
            if let Some(task) = &tab.view.task {
                task.update(cx, |task, cx| task.hide(cx));
            }
        }
    }

    pub(super) fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(OpenTab::Session { session, pane }) = self.tabs.current()
            && let Some(tab) = self.tabs.tab(*session)
            && tab
                .view
                .grid
                .read(cx)
                .selected_pane()
                .is_some_and(|id| id != *pane)
        {
            tab.view
                .grid
                .update(cx, |g, cx| g.focus_pane(*pane, window, cx));
        }
        self.sync_plugin_selection(cx);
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
            if self.task_open
                && let Some(task) = &tab.view.task
            {
                task.update(cx, |task, cx| task.show(window, cx));
            }
        }
        if let Some(index) = self.tabs.selected {
            self.tab_scroll.scroll_to_item(index);
        }
        cx.notify();
    }

    pub(super) fn toggle_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.plugins.occupies_workspace()
            && self
                .tabs
                .active()
                .is_some_and(|tab| tab.view.task.is_some())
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
        self.tabs.attach(info.id, info.pane, || Tab {
            session: info.id,
            name: info.name.clone(),
            view: SessionViews {
                grid: {
                    let grid = cx.new(|cx| {
                        SessionGrid::new(
                            info.id,
                            client.clone(),
                            self.io.clone(),
                            self.settings.appearance(self.shell_tsp),
                            self.plugins.status.clone(),
                            window,
                            cx,
                        )
                    });
                    let session = info.id;
                    cx.observe(&grid, move |this, grid, cx| {
                        // A painted frame can retain the old grid after a detach/reattach.
                        if !this.tabs.tab(session).is_some_and(|t| t.view.grid == grid) {
                            return;
                        }
                        let g = grid.read(cx);
                        let previous = this.tabs.selected;
                        if let Some(tiles) = g.tab_tiles() {
                            this.tabs.sync_panes(
                                session,
                                tiles.iter().map(|t| t.id),
                                g.selected_pane(),
                            );
                        }
                        if previous != this.tabs.selected
                            && let Some(index) = this.tabs.selected
                        {
                            this.tab_scroll.scroll_to_item(index);
                        }
                        this.sync_plugin_selection(cx);
                        cx.notify();
                    })
                    .detach();
                    grid
                },
                task: client.is_local().then(|| {
                    cx.new(|cx| TaskSurface::new(info.id, client.clone(), self.io.clone(), cx))
                }),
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
            self.tabs.retain_sessions(|id| {
                new.sessions.iter().any(|s| s.id == id)
                    || old.is_some_and(|o| !o.sessions.iter().any(|s| s.id == id))
            });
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
        if let Some(tab) = self.tabs.tab(id) {
            let focused = tab.view.grid.read(cx).selected_pane();
            let handle = focused
                .map(|pane| OpenTab::Session { session: id, pane })
                .filter(|t| self.tabs.open.contains(t))
                .or_else(|| {
                    self.tabs
                        .open
                        .iter()
                        .find(|t| matches!(t, OpenTab::Session { session, .. } if *session == id))
                        .cloned()
                });
            if let Some(handle) = handle {
                self.switch_tab(&handle, window, cx);
            }
        } else if let SessionView::Ready(s) = &self.view {
            let snapshot = Arc::clone(s);
            if let Some(info) = snapshot.sessions.iter().find(|s| s.id == id) {
                self.attach(info, window, cx);
            }
        }
    }

    pub(super) fn open_session_pane(
        &mut self,
        session: u64,
        pane: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = OpenTab::Session { session, pane };
        if self.tabs.open.contains(&target) {
            self.switch_tab(&target, window, cx);
            return;
        }
        self.open_session(session, window, cx);
        if let Some(tab) = self.tabs.tab(session) {
            tab.view
                .grid
                .update(cx, |grid, cx| grid.focus_pane(pane, window, cx));
        }
    }

    pub(super) fn open_plugin_tab(&mut self, id: Arc<str>, w: &mut Window, cx: &mut Context<Self>) {
        self.hide_active(w, cx);
        self.plugins.leave_workspace();
        self.tabs.open_pane(id);
        self.error = None;
        self.plugin_workspace_changed(w, cx);
    }

    fn switch_tab(&mut self, id: &OpenTab, w: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.open.iter().position(|t| t == id) else {
            return;
        };
        let same_grid = matches!(id, OpenTab::Session { session, .. }
            if self.tabs.active().is_some_and(|t| t.session == *session));
        if !same_grid {
            self.hide_active(w, cx);
        }
        self.tabs.selected = Some(index);
        if let OpenTab::Session { session, pane } = id {
            self.tabs
                .tab(*session)
                .unwrap()
                .view
                .grid
                .update(cx, |g, cx| g.focus_pane(*pane, w, cx));
        }
        if self.plugins.occupies_workspace() {
            self.plugins.leave_workspace();
        }
        self.error = None;
        self.plugin_workspace_changed(w, cx);
    }

    pub(super) fn close_tab(&mut self, id: &OpenTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.open.contains(id) {
            return;
        }
        if let OpenTab::Session { session, pane } = id {
            let grid = &self.tabs.tab(*session).unwrap().view.grid;
            if let Some(tiles) = grid.read(cx).tab_tiles() {
                if !tiles.iter().any(|tile| tile.id == *pane) {
                    return; // The × belonged to a retired leaf, not the surviving session.
                }
                if tiles.len() > 1 {
                    let SessionView::Ready(s) = &self.view else {
                        return;
                    };
                    if !crate::daemon_notice::supports_split_tab_close(s.daemon_version) {
                        self.dismissed_daemon = None;
                        cx.notify();
                        return;
                    }
                    grid.update(cx, |g, cx| g.close_split_tab(*pane, window, cx));
                    return;
                }
            }
        }
        let selected = self.tabs.current() == Some(id);
        if selected {
            self.hide_active(window, cx);
        }
        self.tabs.detach(id);
        self.error = None;
        if selected {
            self.plugin_workspace_changed(window, cx);
        } else {
            cx.notify();
        }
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
        let metrics = FrameMetrics::new(cell_size(window), self.plugins.status.height());
        let (cols, rows) = new_session_size(self.new_tab_viewport(window), metrics);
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
                    Ok(info) if matches!(this.view, SessionView::Offline { .. }) => {
                        // The control succeeded, but its reply arrived after
                        // the roster was lost. Do not open an ungated grid.
                        this.error = Some(format!(
                            "Session {} created. Reconnect to open it.",
                            info.name
                        ));
                    }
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
        if let Some(task) = self.tabs.active().and_then(|tab| tab.view.task.as_ref()) {
            task.update(cx, |task, cx| {
                task.reveal_file();
                cx.notify();
            });
        }
    }

    fn can_choose_session(&self) -> bool {
        !self.plugins.occupies_workspace()
            && matches!(&self.view, SessionView::Ready(s) if !s.sessions.is_empty())
    }

    pub(super) fn navigation_rail(
        &self,
        c: Chrome,
        w: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        use crate::chrome::{glass, tint};

        let width = rail_width(w.viewport_size().width);
        let gutter = (width * 0.10).min(XS);
        let glyph_size = (width * 0.58).min(LG);
        let sessions = self.can_choose_session();
        let create = !self.plugins.occupies_workspace()
            && matches!(self.view, SessionView::Ready(_))
            && self.client.is_some()
            && !self.creating;
        let shortcut = |id: &'static str, glyph, label: &'static str, enabled: bool, selected| {
            div()
                .id(id)
                .w_full()
                .max_w(ROW)
                .h(ROW)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(SM)
                .when(selected, |b| b.bg(tint(c.rail_selected, 0.95)))
                .when(!enabled, |b| b.opacity(0.45))
                .when(enabled, |b| {
                    b.cursor_pointer()
                        .hover(move |s| s.bg(tint(c.rail_selected, 0.85)))
                })
                .child(icon(glyph, c.rail_ink).size(glyph_size))
                .tooltip(move |_, cx| hint(label, cx))
        };
        let actions = div()
            .id("rail-shortcuts")
            .w_full()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .gap(XS)
            .overflow_y_scroll()
            .child(
                shortcut(
                    "rail-sessions",
                    Icon::Users,
                    "Choose a session",
                    sessions,
                    self.sidebar.focus.is_focused(w),
                )
                .when(sessions, |b| {
                    b.on_click(cx.listener(|this, _, w, cx| this.focus_sidebar(w, cx)))
                }),
            )
            .child(
                shortcut(
                    "sidebar-new-space",
                    Icon::Plus,
                    "New session",
                    create,
                    false,
                )
                .when(create, |b| {
                    b.on_click(cx.listener(|this, _, w, cx| this.new_tab(w, cx)))
                }),
            )
            .when(self.plugins.service.is_some(), |rail| {
                rail.child(
                    shortcut(
                        "rail-commands",
                        Icon::Terminal,
                        "Command palette",
                        true,
                        self.plugins.palette_open(),
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.open_command_palette(w, cx))),
                )
            });
        let capsule = || {
            glass(c)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .bg(tint(c.rail, 0.95))
                .border_color(tint(c.rail_ink, 0.23))
                .overflow_hidden()
        };
        div()
            .id("navigation-rail")
            .debug_selector(|| "navigation-rail".into())
            .w(width)
            .px(gutter)
            .py(SM)
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div().flex_1().min_h_0().flex().flex_col().child(
                    capsule()
                        .debug_selector(|| "navigation-capsule".into())
                        .min_h_0()
                        .py(XS)
                        .child(actions),
                ),
            )
            .child(
                capsule().mt(XS).flex_none().h(width - gutter * 2.).child(
                    shortcut("desktop-settings", Icon::Settings, "Settings", true, false)
                        .debug_selector(|| "sidebar-settings".into())
                        // Preserve the prior pane's keyboard target when closing Settings.
                        .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
                        .on_click(cx.listener(|this, _, w, cx| this.show_settings(w, cx))),
                ),
            )
    }

    pub(super) fn tab_bar(&self, c: Chrome, window: &Window, cx: &mut Context<Self>) -> Div {
        let width = window.viewport_size().width;
        let navigation = rail_width(width) + sidebar_width(width);
        let snapshot = match &self.view {
            SessionView::Ready(s) => Some(s),
            _ => None,
        };
        let has_tabs = snapshot.is_some()
            && self.tabs.active().is_some()
            && !self.plugins.occupies_workspace();
        let local_tools = has_tabs && self.scope.host.is_none();
        let sessions = self.can_choose_session();
        let top = self.plugins.layout().tabs == astynomux_plugins::window_config::TabEdge::Top;
        let lights = top && cfg!(target_os = "macos") && !window.is_fullscreen();
        let brand = div()
            .w(if lights {
                navigation.max(TRAFFIC_LIGHT_GUTTER)
            } else {
                navigation
            })
            .h_full()
            .flex_none()
            .flex()
            .gap(XS)
            .pl(if lights { TRAFFIC_LIGHT_GUTTER } else { MD })
            .pr(XXS)
            .items_center()
            .overflow_hidden()
            .when(!lights || navigation >= SIDEBAR, |r| {
                r.child(icon(Icon::App, c.ink).size(CAPTION))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(CAPTION)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(c.ink))
                    .window_control_area(WindowControlArea::Drag)
                    .child("Astynomux"),
            )
            .child(
                tool("open-session", Icon::Search, None, false, sessions, c)
                    .px_0()
                    .tooltip(|_, cx| hint("Choose a session", cx))
                    .when(sessions, |b| {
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
        let mut group = (None, 0);
        for (i, t) in self.tabs.open.iter().enumerate() {
            let (title, glyph, tooltip) = match t {
                OpenTab::Session { session, pane } => {
                    let tab = self.tabs.tab(*session).unwrap();
                    let tiles = tab.view.grid.read(cx).tab_tiles().unwrap_or_default();
                    if group.0 != Some(*session) {
                        group = (Some(*session), i);
                    }
                    // The strip preserves each inspected sheet's leaf order.
                    let tile = tiles.get(i - group.1).filter(|t| t.id == *pane);
                    let agent = tile.is_some_and(|t| t.native_agent || t.state.is_some())
                        || snapshot.is_some_and(|s| s.agents.contains_key(&(*session, *pane)));
                    let name = tile
                        .filter(|t| t.native_agent)
                        .map_or(tab.name.as_str(), |t| t.title.as_ref());
                    let split = tiles.len() > 1;
                    (
                        if split {
                            format!("{name} · {pane}").into()
                        } else {
                            gpui::SharedString::new(name)
                        },
                        if agent { Icon::Agent } else { Icon::Terminal },
                        if !split {
                            "Detach tab · leaves the session running"
                        } else if snapshot.is_none() {
                            "Reconnect to close this pane"
                        } else {
                            "Close this pane…"
                        },
                    )
                }
                OpenTab::Pane(id) => (
                    gpui::SharedString::new(self.plugins.pane_title(id).unwrap_or(id)),
                    Icon::App,
                    "Close plugin pane tab",
                ),
            };
            let id = t.clone();
            let element_id: gpui::ElementId = match &id {
                OpenTab::Session { pane, .. } => ("tab", *pane).into(),
                OpenTab::Pane(id) => gpui::SharedString::new(id.clone()).into(),
            };
            let target = match t {
                OpenTab::Session { session, pane } => Some((*session, *pane)),
                OpenTab::Pane(_) => None,
            };
            let close = id.clone();
            let selected = self.tabs.selected == Some(i) && !self.plugins.occupies_workspace();
            let tab = div()
                .id(element_id)
                .when_some(target, |d, (session, pane)| {
                    d.debug_selector(move || format!("session-tab:{session}:{pane}"))
                })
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
                .child(div().max_w(TAB_LABEL_MAX).truncate().child(title))
                .child(
                    div()
                        .id("close-tab")
                        .when_some(target, |d, (session, pane)| {
                            d.debug_selector(move || format!("close-session-tab:{session}:{pane}"))
                        })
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
            .debug_selector(|| "workspace-tabs".into())
            .h(TABS)
            .w_full()
            .pr(SM)
            .flex_none()
            .flex()
            .items_center()
            .gap(XS)
            .whitespace_nowrap()
            .bg(chrome::tint(c.surface, 0.22))
            .child(brand)
            .child(strip)
            .when(snapshot.is_none() || self.plugins.has_space(), |bar| {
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
                    local_tools,
                    c,
                )
                .tooltip(move |_, cx| {
                    hint(
                        if local_tools || !has_tabs {
                            "Toggle browser preview"
                        } else {
                            "Browser preview is local-only"
                        },
                        cx,
                    )
                })
                .when(local_tools, |b| {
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
                    local_tools,
                    c,
                )
                .tooltip(move |_, cx| {
                    hint(
                        if local_tools || !has_tabs {
                            "Show changed files in this session’s worktree"
                        } else {
                            "Worktree files are local-only"
                        },
                        cx,
                    )
                })
                .when(local_tools, |b| {
                    b.on_click(cx.listener(|this, _, w, cx| this.show_files(w, cx)))
                }),
            )
            .child(
                tool(
                    "task-changes",
                    Icon::Branch,
                    labels.then_some("Changes"),
                    self.task_open,
                    local_tools,
                    c,
                )
                .tooltip(move |_, cx| {
                    hint(
                        if local_tools || !has_tabs {
                            "Toggle changes, review and CI / terminal panes"
                        } else {
                            "Worktree review is local-only"
                        },
                        cx,
                    )
                })
                .when(local_tools, |b| {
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
            .bg(chrome::tint(c.surface, 0.14))
            .text_size(MICRO)
            .text_color(rgb(c.muted))
            .whitespace_nowrap()
            .overflow_hidden()
            .when(self.plugins.service.is_some(), |d| {
                d.child(self.palette_toggle(c, cx))
            })
            .children(self.menu_toggle(c, cx))
            .child(self.host_button(c, cx))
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
