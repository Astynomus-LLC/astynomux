mod surface;

use std::{collections::BTreeMap, rc::Rc, time::Duration};

use anyhow::Result;
use astynomux_client::{Axis, DaemonClient, PaneMode, Size};
use gpui::{
    Context, Corner, Div, EventEmitter, Focusable, MouseButton, Pixels, Point, PromptLevel, Task,
    Window, anchored, deferred, div, prelude::*, relative, rgb,
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    time::{self, MissedTickBehavior},
};
use url::Url;

use crate::{
    chrome::{CAPTION, Chrome, HEADER, Icon, PANE_RADIUS, RADIUS, SM, XS, XXS, button, hint, icon},
    geometry::{FrameMetrics, Sheet, Tile},
    plugin_ui::StatusItems,
    settings::Appearance,
    terminal_paint::cell_size,
};
use surface::{Mounted, Surface};

#[derive(Clone, Copy)]
struct Interest {
    visible: bool,
    discover_app: bool,
    locate_after: u64,
    epoch: u64,
}

impl Interest {
    fn writable(self) -> Option<u64> {
        (self.epoch % 2 == 0).then_some(self.epoch)
    }
}

/// Changes on both loss and recovery of the parent roster. Queued input
/// belonging to an older cut cannot silently run when a new cut arrives.
#[derive(Clone)]
pub(super) struct GridAccess(watch::Receiver<Interest>);

impl GridAccess {
    pub(super) fn writable(&self) -> Option<u64> {
        self.0.borrow().writable()
    }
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
    CloseSplit {
        pane: u64,
        launch: Option<u64>,
    },
    CloseForeground {
        pane: u64,
        launch: u64,
    },
    Resize(u64, Size),
    Fit {
        viewport: gpui::Size<Pixels>,
        metrics: FrameMetrics,
    },
}

struct Update {
    epoch: u64,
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
    mut commands: mpsc::Receiver<(u64, Command)>,
    mut interest: watch::Receiver<Interest>,
    publish: mpsc::Sender<Update>,
) {
    // Hidden attachments still have visible tab handles; refresh their topology
    // less often, without opening streams for newly discovered hidden panes.
    let refresh_for = |i: Interest| {
        let seconds = if i.visible || i.discover_app { 1 } else { 5 };
        let mut timer = time::interval(Duration::from_secs(seconds));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        timer
    };
    let mut refresh = refresh_for(*interest.borrow());
    let mut inspected_after = 0;
    loop {
        let (epoch, command) = tokio::select! {
            biased;
            _ = publish.closed() => return,
            command = commands.recv() => match command { Some(c) => c, None => return },
            changed = interest.changed() => {
                if changed.is_err() { return; }
                refresh = refresh_for(*interest.borrow());
                continue;
            }
            _ = refresh.tick(), if interest.borrow().writable().is_some() => (interest.borrow().epoch, Command::Inspect),
        };
        if interest.borrow().writable() != Some(epoch) {
            continue;
        }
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
            Command::CloseSplit { pane, launch } => Some(
                client
                    .close_split_pane(session, pane, launch)
                    .await
                    .map(|()| None),
            ),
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
            Command::Fit { viewport, metrics } => Some(
                async {
                    // Fit against the daemon's *current* topology, not stale drag geometry.
                    let sheet = inspect(&client, session).await?;
                    if sheet.stdio() || !interest.borrow().visible {
                        return Ok(None);
                    }
                    let (pane, size) = sheet.fit_leaf(viewport, metrics)?;
                    if sheet.tiles[0].rect.size != size
                        && interest.borrow().writable() == Some(epoch)
                        && interest.borrow().visible
                    {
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
        if interest.borrow().writable() != Some(epoch) {
            continue;
        }
        let sheet = inspect(&client, session).await;
        if publish
            .send(Update {
                epoch,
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
    commands: mpsc::Sender<(u64, Command)>,
    interest: watch::Sender<Interest>,
    sheet: Option<Sheet>,
    panes: BTreeMap<u64, Mounted>,
    appearance: Appearance,
    plugin_status: StatusItems,
    focus: PaneFocus,
    fit_pending: bool,
    viewport: Option<(gpui::Size<Pixels>, f32)>, // measured slot and display scale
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
        plugin_status: StatusItems,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (commands, queue) = mpsc::channel(32);
        let (interest, shown) = watch::channel(Interest {
            visible: true,
            discover_app: false,
            locate_after: 0,
            epoch: 0,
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
            plugin_status,
            focus: PaneFocus::default(),
            viewport: None,
            app_location: None,
            fit_pending: true,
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

    pub(super) fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        if self.interest.send_if_modified(|i| {
            if i.writable().is_none() == read_only {
                return false;
            }
            i.epoch += 1;
            true
        }) {
            self.controls = None;
            self.resize_timer = None;
            self.fit_pending = true;
            for pane in self.panes.values() {
                match pane {
                    Mounted::Terminal(t) => t.update(cx, |_, cx| cx.notify()),
                    Mounted::Conversation(c) => c.update(cx, |_, cx| cx.notify()),
                    Mounted::NoPty { .. } => {}
                }
            }
            cx.notify();
        }
    }

    pub fn activate(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.interest.send_if_modified(|interest| {
            let changed = interest.visible != visible;
            interest.visible = visible;
            changed
        });
        if visible {
            self.focus_selected(window, cx);
        } else {
            self.controls = None;
            self.resize_timer = None;
            self.viewport = None;
            // Reveal inspects liveness again before reopening a transcript.
            if self.interest.borrow().writable().is_some() {
                self.panes.retain(|_, p| match p {
                    Mounted::Conversation(c) => c.read(cx).read_only(),
                    _ => true,
                });
            }
        }
    }

    pub(super) fn selected_pane(&self) -> Option<u64> {
        self.focus.selected
    }

    pub(super) fn tab_tiles(&self) -> Option<&[Tile]> {
        self.sheet.as_ref().map(|s| s.tiles.as_slice())
    }

    pub(super) fn has_pane(&self, pane: u64) -> bool {
        self.sheet.as_ref().is_some_and(|s| s.tile(pane).is_some())
    }

    fn focus_selected(&self, window: &mut Window, cx: &mut Context<Self>) {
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
    }

    pub(super) fn focus_pane(&mut self, pane: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.controls = None;
        let present = self.has_pane(pane);
        if !present && self.interest.borrow().writable().is_none() {
            return; // No fresh inspect can locate a pane outside the retained grid.
        }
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
            self.focus_selected(window, cx);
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
                self.focus_selected(window, cx);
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
        if !self.interest.borrow().visible && !self.interest.borrow().discover_app {
            return false;
        }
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
                        GridAccess(self.interest.subscribe()),
                        cx,
                    )
                });
            }
        }
        refocus
    }

    fn apply(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        if self.interest.borrow().writable() != Some(update.epoch) {
            return;
        }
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
                // Identity/order changes come from topology edits, unlike a
                // manual cell resize, which must survive ordinary inspections.
                self.fit_pending |= different
                    && self.sheet.as_ref().is_none_or(|old| {
                        old.stdio() != sheet.stdio()
                            || old
                                .tiles
                                .iter()
                                .map(|t| t.id)
                                .ne(sheet.tiles.iter().map(|t| t.id))
                    });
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
                    self.focus_selected(window, cx);
                    changed = true;
                }
                self.schedule_fit(window, cx);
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
        let Some(epoch) = self.interest.borrow().writable() else {
            return;
        };
        let target = match &command {
            Command::Close(pane)
            | Command::CloseSplit { pane, .. }
            | Command::CloseForeground { pane, .. }
            | Command::Resize(pane, _) => Some(*pane),
            Command::Split(t, ..) => Some(t.pane),
            Command::Fit { .. } => self.focus.selected,
            Command::Inspect => None,
        };
        if !self.controls_available(target, cx) {
            return;
        }
        if matches!(&command, Command::Resize(..)) {
            self.resize_timer = None;
            self.fit_pending = false;
        }
        if let Err(e) = self.commands.try_send((epoch, command)) {
            self.control_error = Some(format!("Layout request not sent: {e}"));
            cx.notify();
        }
    }

    fn controls_available(&self, pane: Option<u64>, cx: &gpui::App) -> bool {
        self.interest.borrow().writable().is_some()
            && match pane.and_then(|id| self.panes.get(&id)) {
                Some(Mounted::Terminal(t)) => !t.read(cx).read_only(),
                Some(Mounted::Conversation(c)) => !c.read(cx).read_only(),
                _ => true,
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

    pub(super) fn close_split_tab(
        &mut self,
        pane: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tile) = self.sheet.as_ref().and_then(|s| s.tile(pane)) else {
            return;
        };
        self.confirm_close(
            pane,
            Command::CloseSplit {
                pane,
                launch: tile.launch,
            },
            "This terminates this pane and its process. Other panes stay open.",
            window,
            cx,
        );
    }

    fn close(
        &mut self,
        pane: u64,
        launch: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Returning from a foreground is not a request to remove its shell.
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
            "This terminates the process in this pane."
        };
        self.confirm_close(pane, Command::Close(pane), reason, window, cx);
    }

    fn confirm_close(
        &mut self,
        pane: u64,
        command: Command,
        reason: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(epoch) = self.interest.borrow().writable() else {
            return;
        };
        if !self.controls_available(Some(pane), cx) {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Close pane {pane}?"),
            Some(reason),
            &["Close pane", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| {
                    if this.interest.borrow().writable() == Some(epoch) && this.has_pane(pane) {
                        this.send(command, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn frame_metrics(&self, window: &Window) -> FrameMetrics {
        FrameMetrics::new(cell_size(window), self.plugin_status.height())
    }

    pub(super) fn set_plugin_status(
        &mut self,
        status: StatusItems,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let resized = self.plugin_status.height() != status.height();
        self.plugin_status = status;
        if resized {
            self.fit_pending = true;
            self.schedule_fit(window, cx);
        }
        cx.notify();
    }

    fn set_viewport(
        &mut self,
        viewport: gpui::Size<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let measured = (viewport, window.scale_factor());
        if !self.interest.borrow().visible || self.viewport == Some(measured) {
            return;
        }
        self.viewport = Some(measured);
        self.fit_pending = true;
        self.schedule_fit(window, cx);
    }

    fn schedule_fit(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some((viewport, _)) = self.viewport else {
            return;
        };
        if !self.fit_pending
            || !self.interest.borrow().visible
            || !self.controls_available(self.focus.selected, cx)
            || !self.sheet.as_ref().is_some_and(|sheet| !sheet.stdio())
        {
            return;
        }
        self.fit_pending = false;
        let metrics = self.frame_metrics(window);
        self.resize_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.controls_available(this.focus.selected, cx) {
                    this.send(Command::Fit { viewport, metrics }, cx);
                } else {
                    this.fit_pending = true;
                }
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
        let can_control = selected && self.controls_available(Some(id), cx);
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
            .when_some(tile.launch.filter(|_| can_control), |row, launch| {
                row.child(button("Return to shell", c).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.send(Command::CloseForeground { pane: id, launch }, cx);
                    },
                )))
            })
            .when(can_control, |row| {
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
                    this.fit_pending = true;
                    this.schedule_fit(window, cx);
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
        let mut page = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden();
        if let Some(sheet) = &self.sheet {
            let stdio = sheet.stdio();
            let content = crate::chrome::TrustedChrome::current(cx);
            let mut area = div().relative().size_full().overflow_hidden();
            for tile in &sheet.tiles {
                let id = tile.id;
                let share = sheet.shares(tile.rect);
                let selected = self.focus.selected == Some(id);
                // Let GPUI resolve the shared edges *in the current slot*,
                // including the frame before a resize is acknowledged. Content
                // can clip at the daemon minimum; it never widens the grid.
                let slot = div()
                    .absolute()
                    .left(relative(share.left()))
                    .top(relative(share.top()))
                    .right(relative((1. - share.right()).max(0.)))
                    .bottom(relative((1. - share.bottom()).max(0.)))
                    .overflow_hidden();
                let card = div()
                    .id(("tile", id))
                    .debug_selector(|| format!("session-tile:{id}"))
                    .absolute()
                    .left(SM / 2.)
                    .right(SM / 2.)
                    .top(SM / 2.)
                    .bottom(SM / 2.)
                    .flex()
                    .flex_col()
                    .border_1()
                    .rounded(PANE_RADIUS)
                    .border_color(if selected {
                        crate::chrome::tint(c.focus, 0.8)
                    } else {
                        crate::chrome::hairline(c)
                    })
                    .bg(crate::chrome::tint(c.surface, 0.74))
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.focus.request(id, true);
                            this.focus_selected(window, cx);
                            cx.notify();
                        }),
                    )
                    .child(self.header(tile, selected, c, cx))
                    .child(
                        div()
                            .debug_selector(|| format!("pane-body:{id}"))
                            .flex_1()
                            .min_h_0()
                            .when(!stdio, |d| d.p(SM))
                            .children(
                                self.panes
                                    .get(&id)
                                    .map(|p| p.element(&self.appearance, content)),
                            ),
                    )
                    .children(self.plugin_status.pane_bar(id, c));
                area = area.child(slot.child(card));
            }
            page = page.child(div().id("pane-canvas").size_full().p(SM / 2.).child(area));
            if !stdio && self.interest.borrow().visible {
                let weak = cx.weak_entity();
                let last = std::cell::Cell::new(self.viewport);
                page = page.on_children_prepainted(move |bounds, w, _| {
                    let actual = bounds[0].size;
                    let measured = Some((actual, w.scale_factor()));
                    if last.replace(measured) != measured {
                        let weak = weak.clone();
                        w.on_next_frame(move |w, cx| {
                            let _ = weak.update(cx, |g, cx| g.set_viewport(actual, w, cx));
                        });
                    }
                });
            }
            if let Some((id, anchor)) = self.controls
                && self.focus.selected == Some(id)
                && self.controls_available(Some(id), cx)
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

    impl SessionGrid {
        /// Visual tests supply the same input as the inspect worker, without
        /// depending on socket delivery or running a shell.
        pub(crate) fn present_inspect(
            &mut self,
            details: astynomux_client::SessionDetails,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let epoch = self.interest.borrow().epoch;
            self.apply(
                Update {
                    epoch,
                    sheet: Sheet::from_inspect(details),
                    inspected_after: 0,
                    control: None,
                },
                window,
                cx,
            );
        }
    }

    #[gpui::test]
    fn first_inspect_and_new_split_refit_the_latest_slot_without_a_window_resize(
        cx: &mut gpui::TestAppContext,
    ) {
        use astynomux_client::{Layout, PaneId};
        use gpui::{px, size};
        use serde_json::json;

        // Drive exactly the same inspect and measured-slot inputs as the window.
        // No socket or PTY runs; GPUI's test clock drives the resize debounce.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cx = cx.add_empty_window();
        let (commands, mut received) = mpsc::channel(4);
        let grid = cx.update(|w, cx| {
            cx.new(|cx| {
                let mut grid = SessionGrid::new(
                    1,
                    DaemonClient::new(dir.path().join("unused")),
                    runtime.handle().clone(),
                    Appearance {
                        native_ui: false,
                        shell_tsp: false,
                        background: None,
                    },
                    StatusItems::default(),
                    w,
                    cx,
                );
                grid.commands = commands;
                grid
            })
        });
        let room = size(px(480.), px(360.));
        let layout = Layout::new(PaneId(1));
        cx.update(|w, cx| grid.update(cx, |grid, cx| grid.set_viewport(room, w, cx)));
        for (tree, ids) in [
            (layout.clone(), vec![1]),
            (
                layout
                    .split(PaneId(1), Axis::Horizontal, PaneId(2))
                    .unwrap(),
                vec![1, 2],
            ),
        ] {
            let panes: Vec<_> = ids
                .iter()
                .map(|id| {
                    json!({
                        "id": id, "command": [], "default_shell": true, "cwd": "/",
                        "created_at_ms": 0, "running": true
                    })
                })
                .collect();
            let details = serde_json::from_value(json!({
                "id": 1, "name": "test", "pane": 1, "created_at_ms": 0,
                "cols": 200, "rows": 120, "layout": tree, "panes": panes
            }))
            .unwrap();
            cx.update(|w, cx| grid.update(cx, |grid, cx| grid.present_inspect(details, w, cx)));
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            let (_, Command::Fit { viewport, metrics }) = received.try_recv().unwrap() else {
                panic!("inspect did not fit the PTY");
            };
            assert_eq!(viewport, room);
            let actual = cx.update(|_, cx| {
                grid.read(cx)
                    .sheet
                    .as_ref()
                    .unwrap()
                    .fit_leaf(viewport, metrics)
                    .unwrap()
                    .1
            });
            let (cols, rows) = crate::geometry::new_session_size(room, metrics);
            assert_eq!(actual.rows(), rows);
            if ids.len() == 1 {
                assert_eq!(actual.cols(), cols);
            } else {
                assert!(actual.cols() < cols / 2); // both cards also need their own trim
            }
        }
    }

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

    #[gpui::test]
    fn offline_workspace_keeps_selected_leaf_but_cannot_split_until_recovery(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{SessionWindow, hosts::HostScope, settings::Settings};
        use astynomux_client::{
            DesktopPolicy, Layout, PaneId, RecoveryStatus, SessionSnapshot, SessionView,
        };
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(Some(&dir.path().join("config.toml"))).unwrap();
        // Drive the window from immutable cuts; the current-thread runtime is
        // never driven, so neither a daemon nor a relay is required.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_available, client) = tokio::sync::oneshot::channel();
        let (_updates, feed) = watch::channel(SessionView::Connecting);
        let (policy, _preference) = watch::channel(settings.native_ui());
        let layout = Layout::new(PaneId(12))
            .split(PaneId(12), Axis::Horizontal, PaneId(13))
            .unwrap();
        let panes = [12, 13].map(|id| serde_json::json!({
            "id": id, "command": [], "default_shell": true, "cwd": "/", "running": true, "created_at_ms": 0
        }));
        let details: astynomux_client::SessionDetails = serde_json::from_value(serde_json::json!({
            "id": 7, "name": "Split", "pane": 12, "running": true, "created_at_ms": 0,
            "cols": 80, "rows": 8, "layout": layout, "panes": panes
        }))
        .unwrap();
        let cut = Arc::new(SessionSnapshot {
            daemon_version: astynomux_client::VERSION,
            desktop_policy: Some(DesktopPolicy {
                enabled: settings.native_ui(),
                shell_tsp: false,
            }),
            sessions: [details.info.clone()].into(),
            agents: Default::default(),
            pane_labels: Default::default(),
            pane_launches: Default::default(),
        });
        let scope = HostScope {
            host: Some(serde_json::from_value(serde_json::json!({
                "name": "Build", "transport": "relay", "relay": {
                    "address":"localhost:8422", "identity":"ab".repeat(32), "peer_key_file":"peer"
                }
            })).unwrap()),
            ..Default::default()
        };
        let (window, cx) = cx.add_window_view(|w, cx| {
            let mut window = SessionWindow::new(
                scope,
                feed,
                client,
                rt.handle().clone(),
                settings,
                policy,
                w,
                cx,
            );
            window.client = Some(DaemonClient::new(dir.path().join("unused")));
            window.set_view(SessionView::Ready(cut.clone()), w, cx);
            window.visible_grid().unwrap().update(cx, |g, cx| {
                g.present_inspect(details, w, cx);
                g.focus_pane(13, w, cx);
            });
            window
        });
        let leaf = |pane| crate::tabs::OpenTab::Session { session: 7, pane };
        let mut received = cx.update(|w, cx| {
            window.update(cx, |window, cx| {
                let grid = window.visible_grid().unwrap();
                let (commands, mut received) = mpsc::channel(4);
                grid.update(cx, |g, _| g.commands = commands);
                assert_eq!(window.tabs.open, [leaf(12), leaf(13)]);
                assert_eq!(window.tabs.current(), Some(&leaf(13)));
                window.cycle(false, w, cx);
                assert_eq!(grid.read(cx).selected_pane(), Some(12));
                window.split(Axis::Vertical, cx);
                assert!(matches!(
                    received.try_recv(),
                    Ok((
                        _,
                        Command::Split(Target { pane: 12, .. }, Axis::Vertical, _)
                    ))
                ));
                window.open_session_pane(7, 13, w, cx);
                let old = Arc::new(SessionSnapshot {
                    daemon_version: astynomux_client::Version {
                        major: 1,
                        minor: 10,
                    },
                    ..cut.as_ref().clone()
                });
                window.set_view(SessionView::Ready(old.clone()), w, cx);
                assert_eq!(window.daemon_notice_version(), Some(old.daemon_version));
                window.dismissed_daemon = Some(old.daemon_version);
                window.set_view(SessionView::Ready(old.clone()), w, cx);
                assert_eq!(window.daemon_notice_version(), None);
                window.close_tab(&leaf(12), w, cx);
                assert_eq!(window.daemon_notice_version(), Some(old.daemon_version));
                assert_eq!(window.tabs.open, [leaf(12), leaf(13)]);
                assert!(matches!(
                    received.try_recv(),
                    Err(mpsc::error::TryRecvError::Empty)
                ));
                for status in [RecoveryStatus::Reconnecting(1), RecoveryStatus::Exhausted] {
                    window.set_view(
                        SessionView::Offline {
                            last: Some(cut.clone()),
                            status,
                            reason: "disconnected".into(),
                        },
                        w,
                        cx,
                    );
                    assert_eq!(window.tabs.active().unwrap().session, 7);
                    assert_eq!(grid.read(cx).selected_pane(), Some(13));
                    grid.update(cx, |g, cx| g.split(Axis::Horizontal, cx));
                    window.close_tab(&leaf(12), w, cx);
                    assert_eq!(window.tabs.current(), Some(&leaf(13)));
                    assert!(matches!(
                        received.try_recv(),
                        Err(mpsc::error::TryRecvError::Empty)
                    ));
                }
                window.set_view(SessionView::Ready(cut.clone()), w, cx);
                assert!(window.visible_grid().unwrap() == grid);
                window.split(Axis::Horizontal, cx);
                assert!(matches!(
                    received.try_recv(),
                    Ok((_, Command::Split(Target { pane: 13, .. }, _, _)))
                ));
                window.close_tab(&leaf(12), w, cx);
                received
            })
        });
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Close pane");
        cx.run_until_parked();
        assert!(matches!(
            std::iter::from_fn(|| received.try_recv().ok())
                .find(|(_, command)| !matches!(command, Command::Fit { .. })),
            Some((
                _,
                Command::CloseSplit {
                    pane: 12,
                    launch: None
                }
            ))
        ));
        cx.update(|w, cx| {
            let grid = window.read(cx).visible_grid().unwrap();
            assert_eq!(grid.read(cx).selected_pane(), Some(13));
            let survivor = serde_json::from_value(serde_json::json!({
                "id": 7, "name": "Split", "pane": 13, "running": true, "created_at_ms": 0,
                "cols": 80, "rows": 8, "layout": Layout::new(PaneId(13)), "panes": [panes[1]]
            }))
            .unwrap();
            grid.update(cx, |g, cx| g.present_inspect(survivor, w, cx));
        });
        cx.update(|w, cx| {
            window.update(cx, |window, cx| {
                assert_eq!(window.tabs.open, [leaf(13)]);
                // The session list still names the old focused pane. Only the
                // grid's inspect is authoritative for the handles within it.
                window.set_view(SessionView::Ready(cut.clone()), w, cx);
                assert_eq!(window.tabs.current(), Some(&leaf(13)));
                window.close_tab(&leaf(13), w, cx);
                assert!(window.tabs.open.is_empty());
            });
        });
        assert!(!cx.has_pending_prompt());
        assert!(
            std::iter::from_fn(|| received.try_recv().ok())
                .all(|(_, command)| matches!(command, Command::Fit { .. }))
        );
    }
}
