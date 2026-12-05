mod surface;

use std::{collections::BTreeMap, rc::Rc, time::Duration};

use anyhow::Result;
use astynomux_client::{Axis, DaemonClient, PaneMode, Size};
use gpui::{
    Context, Corner, Div, EventEmitter, Focusable, MouseButton, Pixels, Point, PromptLevel,
    ScrollHandle, Task, Timer, Window, anchored, deferred, div, prelude::*, rgb,
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    time::{self, MissedTickBehavior},
};
use url::Url;

use crate::{
    chrome::{CAPTION, Chrome, HEADER, Icon, PANE_RADIUS, RADIUS, SM, XS, XXS, button, hint, icon},
    geometry::{Sheet, Tile, reveal_offset},
    settings::Appearance,
    terminal_paint::cell_size,
};
use surface::{Mounted, Surface};

#[derive(Clone, Copy)]
struct Interest {
    visible: bool,
    discover_app: bool,
    locate_after: u64,
}
pub(super) struct AppLocation(pub Option<Rc<Url>>);

#[derive(Clone, Copy)]
struct Target {
    pane: u64,
    revision: u64,
}

#[derive(Default)]
struct PaneFocus {
    selected: Option<u64>,
    pending: Option<u64>,
    revision: u64,
}

impl PaneFocus {
    fn request(&mut self, pane: u64, present: bool) {
        self.revision += 1;
        self.selected = present.then_some(pane);
        self.pending = (!present).then_some(pane);
    }

    fn split_result(&mut self, new: Target) {
        // A split initiated before another click must not override that click.
        if new.revision == self.revision {
            self.pending = Some(new.pane);
        }
    }

    fn reconcile(
        &mut self,
        inspected_after: u64,
        fallback: u64,
        present: impl Fn(u64) -> bool,
    ) -> bool {
        let requested = self.pending.filter(|&id| present(id));
        if self.pending.is_some() && requested.is_none() && inspected_after < self.revision {
            // An in-flight inspect can predate the event announcing this pane.
            return false;
        }
        self.pending = None;
        let next = requested
            .or_else(|| self.selected.filter(|&id| present(id)))
            .unwrap_or(fallback);
        self.selected.replace(next) != Some(next) || requested.is_some()
    }
}

enum Command {
    Inspect,
    Split(Target, Axis, bool),
    Close(u64),
    CloseForeground {
        pane: u64,
        launch: u64,
    },
    Resize(u64, Size),
    Fit {
        viewport: gpui::Size<Pixels>,
        cell: gpui::Size<Pixels>,
    },
}

struct Update {
    sheet: Result<Sheet>,
    inspected_after: u64,
    control: Option<Result<Option<Target>>>, // a successful split selects its new leaf
}

async fn inspect(client: &DaemonClient, session: u64) -> Result<Sheet> {
    Sheet::from_inspect(client.inspect(session).await?)
}

// Serialize topology reads with controls. Even an unsuccessful structural control
// can have changed memory before checkpointing failed: always inspect, never replay.
async fn follow(
    client: DaemonClient,
    session: u64,
    mut commands: mpsc::Receiver<Command>,
    mut interest: watch::Receiver<Interest>,
    publish: mpsc::Sender<Update>,
) {
    let mut refresh = time::interval(Duration::from_secs(1));
    refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut inspected_after = 0;
    loop {
        let command = tokio::select! {
            biased;
            _ = publish.closed() => return,
            command = commands.recv() => match command { Some(c) => c, None => return },
            changed = interest.changed() => {
                if changed.is_err() { return; }
                refresh.reset_immediately();
                continue;
            }
            _ = refresh.tick(), if { let i = interest.borrow(); i.visible || i.discover_app } => Command::Inspect,
        };
        let control = match command {
            Command::Inspect => None,
            Command::Split(target, axis, tsp) => Some(
                client
                    .split(session, target.pane, axis, tsp)
                    .await
                    .map(|s| {
                        Some(Target {
                            pane: s.pane,
                            ..target
                        })
                    }),
            ),
            Command::Close(pane) => Some(client.close_pane(session, pane).await.map(|()| None)),
            Command::CloseForeground { pane, launch } => Some(
                client
                    .close_foreground(session, pane, launch)
                    .await
                    .map(|()| None),
            ),
            Command::Resize(pane, size) => Some(
                client
                    .resize(session, pane, size.cols(), size.rows())
                    .await
                    .map(|()| None),
            ),
            Command::Fit { viewport, cell } => Some(
                async {
                    // Fit against the daemon's *current* topology, not stale drag geometry.
                    let sheet = inspect(&client, session).await?;
                    if sheet.stdio() {
                        return Ok(None);
                    }
                    let (pane, size) = sheet.fit_leaf(viewport, cell)?;
                    if sheet.tiles[0].rect.size != size {
                        client
                            .resize(session, pane, size.cols(), size.rows())
                            .await?;
                    }
                    Ok(None)
                }
                .await,
            ),
        };
        if let Some(Ok(Some(new))) = &control {
            inspected_after = inspected_after.max(new.revision);
        }
        // Stamp the read before it starts, not when its result reaches the UI.
        inspected_after = inspected_after.max(interest.borrow().locate_after);
        let sheet = inspect(&client, session).await;
        if publish
            .send(Update {
                sheet,
                inspected_after,
                control,
            })
            .await
            .is_err()
        {
            return;
        }
    }
}

pub(super) struct SessionGrid {
    client: DaemonClient,
    io: Handle,
    session: u64,
    commands: mpsc::Sender<Command>,
    interest: watch::Sender<Interest>,
    sheet: Option<Sheet>,
    panes: BTreeMap<u64, Mounted>,
    appearance: Appearance,
    focus: PaneFocus,
    scroll: ScrollHandle,
    viewport: Option<gpui::Size<Pixels>>,
    app_location: Option<Rc<Url>>,
    controls: Option<(u64, Point<Pixels>)>,
    control_error: Option<String>,
    inspect_error: Option<String>,
    resize_timer: Option<Task<()>>,
    _updates: Task<()>,
}

impl EventEmitter<AppLocation> for SessionGrid {}

impl SessionGrid {
    pub fn new(
        session: u64,
        client: DaemonClient,
        io: Handle,
        appearance: Appearance,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (commands, queue) = mpsc::channel(32);
        let (interest, shown) = watch::channel(Interest {
            visible: true,
            discover_app: false,
            locate_after: 0,
        });
        let (publish, mut updates) = mpsc::channel(2);
        io.spawn(follow(client.clone(), session, queue, shown, publish));
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(update) = updates.recv().await {
                if this
                    .update_in(cx, |this, window, cx| this.apply(update, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            client,
            io,
            session,
            commands,
            interest,
            sheet: None,
            panes: BTreeMap::new(),
            appearance,
            focus: PaneFocus::default(),
            viewport: None,
            app_location: None,
            scroll: ScrollHandle::new(),
            controls: None,
            control_error: None,
            inspect_error: None,
            resize_timer: None,
            _updates: task,
        }
    }

    /// Discovery borrows existing terminal attachments; even a visible Task
    /// with a preview needs no new daemon operation or terminal subscriber.
    pub(super) fn preview(&mut self, discover: bool, cx: &mut Context<Self>) -> Option<Url> {
        self.interest.send_if_modified(|i| {
            let changed = i.discover_app != discover;
            i.discover_app = discover;
            changed
        });
        self.app_location = discover.then(|| self.read_app_location(cx)).flatten();
        self.app_location.as_deref().cloned()
    }

    fn read_app_location(&self, cx: &mut Context<Self>) -> Option<Rc<Url>> {
        let sheet = self.sheet.as_ref()?;
        let focused = self.focus.selected.and_then(|id| sheet.tile(id));
        focused
            .into_iter()
            .chain(
                sheet
                    .tiles
                    .iter()
                    .filter(|t| Some(t.id) != self.focus.selected),
            )
            .filter(|t| t.running)
            .find_map(|tile| match self.panes.get(&tile.id)? {
                Mounted::Terminal(t) => t.update(cx, |p, _| p.app_url()),
                _ => None,
            })
    }

    pub fn activate(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.interest.send_if_modified(|interest| {
            let changed = interest.visible != visible;
            interest.visible = visible;
            changed
        });
        if visible {
            self.focus_selected(true, window, cx);
        } else {
            self.controls = None;
            self.resize_timer = None;
            // Reveal inspects liveness again before reopening a transcript.
            self.panes
                .retain(|_, p| !matches!(p, Mounted::Conversation(_)));
        }
    }

    fn focus_selected(&self, reveal: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interest.borrow().visible {
            return;
        }
        let Some(id) = self.focus.selected else {
            return;
        };
        let Some(view) = self.panes.get(&id) else {
            return;
        };
        view.focus_handle(cx).focus(window);
        if reveal {
            self.reveal_tile(window, cx);
        }
    }

    fn reveal_tile(&self, window: &Window, cx: &mut Context<Self>) {
        if let (Some(room), Some(id), Some(sheet)) =
            (self.viewport, self.focus.selected, &self.sheet)
            && !sheet.stdio()
            && let Some(tile) = sheet.tile(id)
        {
            let offset = self.scroll.offset();
            let bounds = sheet.bounds(tile.rect, cell_size(window));
            let next = reveal_offset(room, bounds, offset);
            if next != offset {
                self.scroll.set_offset(next);
                cx.notify();
            }
        }
    }

    pub(super) fn focus_pane(&mut self, pane: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.controls = None;
        let present = self.panes.contains_key(&pane);
        if !present
            && self.interest.borrow().visible
            && let Some(old) = self.focus.selected.and_then(|id| self.panes.get(&id))
            && old.focus_handle(cx).is_focused(window)
        {
            // Don't deliver typing to the old terminal while locating the new one.
            window.blur();
        }
        self.focus.request(pane, present);
        if present {
            self.focus_selected(true, window, cx);
        } else {
            self.interest
                .send_modify(|interest| interest.locate_after = self.focus.revision);
        }
        cx.notify();
    }

    pub(super) fn set_appearance(
        &mut self,
        appearance: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance = appearance;
        for mounted in self.panes.values() {
            if let Mounted::Terminal(terminal) = mounted {
                terminal.update(cx, |pane, cx| {
                    pane.set_appearance(self.appearance.clone(), cx)
                });
            }
        }
        if self.sheet.is_some() {
            // Disable immediately. Enable only from a new, successful inspect.
            if self.sync_panes(false, cx) {
                self.focus_selected(false, window, cx);
            }
            if self.appearance.native_ui && self.interest.borrow().visible {
                self.send(Command::Inspect, cx);
            }
        }
        cx.notify();
    }

    /// Reuse every surviving terminal attachment. Never attach/input on a
    /// stdio primary, including when the native presentation is disabled.
    fn sync_panes(&mut self, allow_conversation: bool, cx: &mut Context<Self>) -> bool {
        let sheet = self.sheet.as_ref().unwrap();
        let surface = |tile: &Tile| {
            Surface::for_pane(
                tile.mode,
                tile.launch,
                tile.running,
                self.appearance.native_ui,
            )
        };
        self.panes.retain(|id, p| {
            sheet.tile(*id).is_some_and(|t| p.surface(cx) == surface(t)) && !p.ended(cx)
        });
        let refocus = self
            .focus
            .selected
            .is_some_and(|id| !self.panes.contains_key(&id));
        for tile in &sheet.tiles {
            let kind = surface(tile);
            if !matches!(kind, Surface::Conversation(_)) || allow_conversation {
                self.panes.entry(tile.id).or_insert_with(|| {
                    Mounted::new(
                        kind,
                        self.session,
                        tile,
                        &self.appearance,
                        &self.client,
                        &self.io,
                        cx,
                    )
                });
            }
        }
        refocus
    }

    fn apply(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;
        let inspected_after = update.inspected_after;
        if let Some(outcome) = update.control {
            let error = match outcome {
                Ok(new) => {
                    if let Some(new) = new {
                        self.focus.split_result(new);
                    }
                    None
                }
                Err(e) => Some(format!("{e:#}")),
            };
            changed |= error != self.control_error;
            self.control_error = error;
        }
        match update.sheet {
            Ok(sheet) => {
                changed |= self.inspect_error.take().is_some();
                let different = self.sheet.as_ref().is_none_or(|old| !old.same_view(&sheet));
                // An external respawn retains the ID and can leave the topology identical.
                let ended = self.panes.values().any(|p| p.ended(cx));
                let visible = self.interest.borrow().visible;
                let missing = visible && self.panes.len() != sheet.tiles.len();
                let mut refocus = false;
                let fallback = sheet.daemon_focus;
                if different || ended || missing {
                    self.sheet = Some(sheet);
                    refocus = self.sync_panes(visible, cx);
                    changed = true;
                }
                let sheet = self.sheet.as_ref().unwrap();
                if self
                    .focus
                    .reconcile(inspected_after, fallback, |id| sheet.tile(id).is_some())
                    || refocus
                {
                    self.focus_selected(true, window, cx);
                    changed = true;
                }
                if self.interest.borrow().discover_app {
                    let latest = self.read_app_location(cx);
                    if latest != self.app_location {
                        self.app_location = latest.clone();
                        cx.emit(AppLocation(latest));
                    }
                }
            }
            Err(e) => {
                let reason = format!("{e:#}");
                changed |= self.inspect_error.as_ref() != Some(&reason);
                self.inspect_error = Some(reason);
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        if let Err(e) = self.commands.try_send(command) {
            self.control_error = Some(format!("Layout request not sent: {e}"));
            cx.notify();
        }
    }

    pub fn split(&mut self, axis: Axis, cx: &mut Context<Self>) {
        if let Some(pane) = self.focus.selected
            && matches!(self.panes.get(&pane), Some(Mounted::Terminal(_)))
        {
            let target = Target {
                pane,
                revision: self.focus.revision,
            };
            self.send(Command::Split(target, axis, self.appearance.shell_tsp), cx);
        }
    }

    pub fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tile) = self
            .focus
            .selected
            .and_then(|id| self.sheet.as_ref()?.tile(id))
        else {
            return;
        };
        self.close(tile.id, tile.launch, window, cx);
    }

    fn close(
        &mut self,
        pane: u64,
        launch: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(launch) = launch {
            // A stale foreground close must only fail; it is never a request to
            // close its waiting shell or the next agent launched in this tile.
            self.send(Command::CloseForeground { pane, launch }, cx);
            return;
        }
        let last = self
            .sheet
            .as_ref()
            .is_some_and(|sheet| sheet.tiles.len() == 1);
        let reason = if last {
            "Closing the last pane removes its session. To leave it running, close the tab instead."
        } else {
            "This terminates the process in this pane. Closing a tab instead leaves all panes running."
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Close pane {pane}?"),
            Some(reason),
            &["Close pane", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| this.send(Command::Close(pane), cx));
            }
        })
        .detach();
    }

    pub fn viewport(&self) -> Option<gpui::Size<Pixels>> {
        self.viewport
    }

    pub fn set_viewport(
        &mut self,
        viewport: gpui::Size<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.interest.borrow().visible || self.viewport == Some(viewport) {
            return;
        }
        let previous = self.viewport.replace(viewport);
        self.reveal_tile(window, cx);
        // Attaching an existing session must not resize it on first paint.
        if previous.is_none() || self.sheet.as_ref().is_some_and(Sheet::stdio) {
            return;
        }
        let cell = cell_size(window);
        self.resize_timer = Some(cx.spawn(async move |this, cx| {
            Timer::after(Duration::from_millis(80)).await;
            let _ = this.update(cx, |this, cx| {
                this.send(Command::Fit { viewport, cell }, cx)
            });
        }));
    }

    fn header(&self, tile: &Tile, selected: bool, c: Chrome, cx: &mut Context<Self>) -> Div {
        let id = tile.id;
        let tile_mode = tile.mode;
        let title = tile.title.clone();
        let cwd = tile.cwd.clone();
        let dimensions = tile.rect.size;
        let stopped = if tile.running { "" } else { " · stopped" };
        let (_, color) = c.activity(tile.state);
        let mark = if tile.native_agent {
            Icon::Agent
        } else {
            Icon::Terminal
        };
        div()
            .h(HEADER)
            .flex_none()
            .flex()
            .items_center()
            .gap(SM)
            .px(SM)
            .border_b_1()
            .border_color(rgb(c.edge))
            .text_size(CAPTION)
            .whitespace_nowrap()
            .child(
                div()
                    .id(("pane-title", id))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(SM)
                    .overflow_hidden()
                    .child(icon(mark, if tile.running { color } else { c.faint }))
                    .child(
                        div()
                            .text_color(rgb(c.ink))
                            .flex_none()
                            .child(tile.title.clone()),
                    )
                    .when(!tile.running, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text_color(rgb(c.attention))
                                .child("stopped"),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(c.muted))
                            .child(tile.cwd.clone()),
                    )
                    .tooltip(move |_, cx| {
                        if tile_mode == PaneMode::Acp {
                            hint(format!("{title} · {cwd}\nPane {id} · ACP{stopped}"), cx)
                        } else {
                            hint(
                                format!(
                                    "{title} · {cwd}\nPane {id} · {} × {}{stopped}",
                                    dimensions.cols(),
                                    dimensions.rows()
                                ),
                                cx,
                            )
                        }
                    }),
            )
            .when_some(tile.launch.filter(|_| selected), |row, launch| {
                row.child(button("Return to shell", c).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.send(Command::CloseForeground { pane: id, launch }, cx);
                    },
                )))
            })
            .when(selected, |row| {
                row.child(
                    button("Pane…", c)
                        .tooltip(move |_, cx| {
                            hint(
                                if tile_mode == PaneMode::Acp {
                                    "Conversation pane controls"
                                } else {
                                    "Split, resize, fit or close this pane"
                                },
                                cx,
                            )
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.controls = Some((id, window.mouse_position()));
                            cx.notify();
                        })),
                )
            })
    }

    /// Keep controls out of the cell budget. The menu can extend beyond a
    /// minimum-width tile and snaps inside the window; no unlabeled mini-buttons.
    fn controls(
        &self,
        tile: &Tile,
        c: Chrome,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = tile.id;
        let launch = tile.launch;
        let mut menu = div()
            .id("pane-controls")
            .occlude()
            .flex()
            .flex_col()
            .gap(XXS)
            .p(XS)
            .max_h(window.viewport_size().height - SM * 2.)
            .overflow_y_scroll()
            .bg(rgb(c.strip))
            .border_1()
            .border_color(rgb(c.edge))
            .rounded(RADIUS)
            .text_size(CAPTION)
            .text_color(rgb(c.muted))
            .whitespace_nowrap()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.controls = None;
                cx.notify();
            }))
            .child(div().px(SM).py(XS).child(if tile.mode == PaneMode::Acp {
                format!("Pane {id} · ACP")
            } else {
                format!(
                    "Pane {id} · {} × {}{}",
                    tile.rect.size.cols(),
                    tile.rect.size.rows(),
                    if tile.running { "" } else { " · stopped" }
                )
            }));
        if tile.mode == PaneMode::Terminal {
            for (label, axis) in [
                ("Split right", Axis::Horizontal),
                ("Split down", Axis::Vertical),
            ] {
                menu = menu.child(
                    button(label, c).on_click(cx.listener(move |this, _, _, cx| {
                        this.controls = None;
                        this.split(axis, cx);
                        cx.notify();
                    })),
                );
            }
            for (label_a, label_b, horizontal) in
                [("Cols −", "Cols +", true), ("Rows −", "Rows +", false)]
            {
                let mut row = div().flex().gap(XXS);
                for (label, delta) in [(label_a, -1), (label_b, 1)] {
                    let cols =
                        i32::from(tile.rect.size.cols()) + if horizontal { delta } else { 0 };
                    let rows =
                        i32::from(tile.rect.size.rows()) + if horizontal { 0 } else { delta };
                    row = row.child(button(label, c).on_click(cx.listener(
                        move |this, _, _, cx| match Size::for_pane(cols as u16, rows as u16) {
                            Ok(s) => this.send(Command::Resize(id, s), cx),
                            Err(e) => {
                                this.control_error = Some(e.to_string());
                                cx.notify();
                            }
                        },
                    )));
                }
                menu = menu.child(row);
            }
            menu = menu.child(button("Fit window", c).on_click(cx.listener(
                |this, _, window, cx| {
                    this.controls = None;
                    this.send(
                        Command::Fit {
                            viewport: this.scroll.bounds().size,
                            cell: cell_size(window),
                        },
                        cx,
                    );
                    cx.notify();
                },
            )));
        }
        let close_label = if launch.is_some() {
            "Return to shell"
        } else {
            "Close pane…"
        };
        menu.child(
            button(close_label, c).on_click(cx.listener(move |this, _, window, cx| {
                this.controls = None;
                this.close(id, launch, window, cx);
                cx.notify();
            })),
        )
    }
}

impl Render for SessionGrid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Chrome::current(cx);
        let cell = cell_size(window);
        let mut page = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(c.canvas));
        if let Some(sheet) = &self.sheet {
            let stdio = sheet.stdio();
            let mut area = if stdio {
                // There is no cell geometry: keep the composer inside this pane.
                div().relative().size_full().p(SM)
            } else {
                let canvas = sheet.canvas(cell);
                div()
                    .relative()
                    .flex_none()
                    .w(canvas.width + SM * 2.)
                    .h(canvas.height + SM * 2.)
            };
            for tile in &sheet.tiles {
                let id = tile.id;
                let bounds = (!stdio).then(|| sheet.bounds(tile.rect, cell));
                let selected = self.focus.selected == Some(id);
                area =
                    area.child(
                        div()
                            .id(("tile", id))
                            .when(stdio, |d| d.size_full())
                            .when_some(bounds, |d, b| {
                                d.absolute()
                                    .left(b.origin.x + SM)
                                    .top(b.origin.y + SM)
                                    .w(b.size.width)
                                    .h(b.size.height)
                            })
                            .flex()
                            .flex_col()
                            .border_1()
                            .rounded(PANE_RADIUS)
                            .border_color(rgb(if selected { c.focus } else { c.edge }))
                            .bg(rgb(c.surface))
                            .overflow_hidden()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    this.focus.request(id, true);
                                    this.focus_selected(false, window, cx);
                                    cx.notify();
                                }),
                            )
                            .child(self.header(tile, selected, c, cx))
                            .child(div().flex_1().min_h_0().when(!stdio, |d| d.p(SM)).children(
                                self.panes.get(&id).map(|p| p.element(&self.appearance, c)),
                            )),
                    );
            }
            page = if stdio {
                page.child(area)
            } else {
                page.child(
                    div()
                        .id("pane-canvas")
                        .flex_1()
                        .min_h_0()
                        .overflow_scroll()
                        .track_scroll(&self.scroll)
                        .child(area),
                )
            };
            if let Some((id, anchor)) = self.controls
                && self.focus.selected == Some(id)
                && let Some(tile) = sheet.tile(id)
            {
                page = page.child(deferred(
                    anchored()
                        .anchor(Corner::TopRight)
                        .position(anchor)
                        .snap_to_window_with_margin(SM)
                        .child(self.controls(tile, c, window, cx)),
                ));
            }
        } else if self.inspect_error.is_none() {
            page = page.child(
                div()
                    .p(SM)
                    .text_size(CAPTION)
                    .text_color(rgb(c.muted))
                    .child("Opening pane…"),
            );
        }
        if let Some(error) = self.control_error.as_ref().or(self.inspect_error.as_ref()) {
            page = page.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .px(SM)
                    .py(XS)
                    .text_size(CAPTION)
                    .bg(rgb(c.strip))
                    .text_color(rgb(c.error))
                    .child(error.clone()),
            );
        }
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_inspect_and_split_cannot_supplant_a_newer_click() {
        let mut focus = PaneFocus::default();
        focus.request(1, true);
        let split = Target {
            pane: 2,
            revision: focus.revision,
        };
        focus.request(3, false);
        focus.split_result(split);
        assert!(!focus.reconcile(split.revision, 1, |id| id <= 2));
        assert_eq!(focus.selected, None);
        assert!(focus.reconcile(focus.revision, 1, |id| id <= 3));
        assert_eq!(focus.selected, Some(3));
        assert!(!focus.reconcile(focus.revision, 1, |id| id <= 3));
        assert!(focus.reconcile(focus.revision, 1, |id| id <= 2));
        assert_eq!(focus.selected, Some(1));
    }

    #[test]
    fn missing_target_falls_back_only_after_a_fresh_inspect() {
        let mut focus = PaneFocus::default();
        focus.request(9, false);
        assert!(!focus.reconcile(0, 4, |id| id == 4));
        assert!(focus.reconcile(focus.revision, 4, |id| id == 4));
        assert_eq!(focus.selected, Some(4));
        assert!(!focus.reconcile(focus.revision, 4, |id| id == 4 || id == 9));
    }
}
