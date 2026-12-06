mod keyboard;
mod native;
mod viewport;

use std::{rc::Rc, sync::Arc};

use astynomux_client::{DaemonClient, Input, PaneView, TreeCut, TreeView, surface::TreeInput};
use gpui::{
    App, Context, FocusHandle, Focusable, KeyDownEvent, KeyUpEvent, Keystroke,
    ModifiersChangedEvent, ObjectFit, Render, ScrollWheelEvent, SharedString, Subscription, Task,
    Window, canvas, div, img, prelude::*, rgb,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, mpsc, watch},
};
use url::Url;

use crate::{
    chrome::{ART_OPACITY, CAPTION, Chrome, RADIUS, SM, XXS},
    geometry::Tile,
    grid::GridAccess,
    settings::Appearance,
    terminal_paint::{self, BACKGROUND},
};
use keyboard::{Event, Gesture, Keyboard};
use native::NativeScene;
use viewport::Viewport;

enum Write {
    Input(Input),
    Tree {
        tree_id: u64,
        node: u64,
        input: TreeInput,
    },
    Resume,
}

enum Display<'a> {
    Native(&'a TreeCut),
    Rows(Option<SharedString>),
}

fn display(native_ui: bool, view: Option<&TreeView>) -> Display<'_> {
    let notice = match view {
        Some(TreeView::Offline {
            last: Some(cut), ..
        }) if native_ui && cut.tree.as_ref().is_some_and(|tree| !tree.suspended) => {
            return Display::Native(cut);
        }
        Some(TreeView::Ready(cut)) if cut.tree.as_ref().is_some_and(|tree| !tree.suspended) => {
            if native_ui {
                return Display::Native(cut);
            }
            "Native UI off · Turn it on in Settings to resume the native surface."
        }
        // Revision zero with no tree is an ordinary terminal, not a failure.
        Some(TreeView::Ready(cut)) if native_ui && (cut.handed_back() || cut.tree.is_some()) => {
            "Back to terminal rows · No active native surface"
        }
        Some(TreeView::Unavailable(error)) if native_ui => {
            return Display::Rows(Some(format!("Showing terminal rows · {error}").into()));
        }
        _ => return Display::Rows(None),
    };
    Display::Rows(Some(notice.into()))
}

async fn next_cut<T>(stream: &mut Option<watch::Receiver<T>>) {
    let Some(receiver) = stream else {
        return std::future::pending().await;
    };
    if receiver.changed().await.is_err() {
        *stream = None;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WriteStamp {
    roster: u64,
    rows: u64,
    tree: Option<u64>,
}

impl WriteStamp {
    fn current(access: &GridAccess, rows: &PaneView, trees: Option<&TreeView>) -> Option<Self> {
        let PaneView::Ready(grid) = rows else {
            return None;
        };
        let tree = match trees {
            Some(TreeView::Offline { .. }) => return None,
            Some(TreeView::Ready(cut)) => Some(cut.generation),
            _ => None,
        };
        Some(Self {
            roster: access.writable()?,
            rows: grid.generation,
            tree,
        })
    }
}

pub(super) struct TerminalPane {
    pub(super) launch: Option<u64>,
    focus: FocusHandle,
    view: watch::Receiver<PaneView>,
    trees: Option<watch::Receiver<TreeView>>,
    appearance: Appearance,
    scene: Option<NativeScene>,
    access: GridAccess,
    painted: Option<WriteStamp>,
    keys: mpsc::Sender<(WriteStamp, Write)>,
    write_error: watch::Receiver<Option<String>>,
    keyboard: Keyboard,
    keyboard_focus: Option<[Subscription; 2]>,
    local_error: Option<&'static str>,
    viewport: Viewport,
    scanned_cut: Option<(u64, u64)>,
    app_url: Option<Rc<Url>>,
    rendered: Arc<Notify>,
    _redraw: Task<()>,
    _write_status: Task<()>,
}

impl TerminalPane {
    pub(super) fn new(
        session: u64,
        tile: &Tile,
        client: DaemonClient,
        io: Handle,
        access: GridAccess,
        appearance: Appearance,
        cx: &mut Context<Self>,
    ) -> Self {
        let pane = tile.id;
        let launch = tile.launch;
        let (publish, view) = watch::channel(PaneView::Connecting);
        let observer = client.clone();
        io.spawn(async move {
            let _ = observer.watch_pane(session, pane, &publish).await;
        });
        // The launch flag offers negotiation; only the live cut selects the view.
        // Old daemons and ordinary CLI-created panes have no host to subscribe to.
        let trees = tile.tsp.then(|| {
            let (publish, trees) = watch::channel(TreeView::Connecting);
            let observer = client.clone();
            io.spawn(async move {
                // watch_tree publishes its terminal error as well as recoverable outages.
                let _ = observer.watch_tree(session, pane, &publish).await;
            });
            trees
        });

        let (keys, mut pending) = mpsc::channel(256);
        let (failure, write_error) = watch::channel(None);
        let write_access = access.clone();
        let write_rows = view.clone();
        let write_trees = trees.clone();
        io.spawn(async move {
            // Only one outstanding write for this explicit destination. Never retry
            // an ambiguous RPC, nor execute the tail of a potentially partial line.
            let mut paused = false;
            while let Some((stamp, message)) = tokio::select! {
                biased;
                _ = failure.closed() => None,
                next = pending.recv() => next,
            } {
                let current = WriteStamp::current(
                    &write_access,
                    &write_rows.borrow(),
                    write_trees.as_ref().map(watch::Receiver::borrow).as_deref(),
                );
                if current != Some(stamp) {
                    continue;
                }
                let result = match message {
                    Write::Resume => {
                        paused = false;
                        failure.send_replace(None);
                        continue;
                    }
                    _ if paused => continue,
                    Write::Input(input) => match launch {
                        Some(id) => client.foreground_input(session, pane, id, input).await,
                        None => client.input(session, pane, input).await,
                    },
                    Write::Tree {
                        tree_id,
                        node,
                        input,
                    } => client.tree_input(session, pane, tree_id, node, input).await,
                };
                if let Err(error) = result {
                    paused = true;
                    failure.send_replace(Some(format!("{error:#}")));
                }
            }
        });

        let mut cells = Some(view.clone());
        let mut tree_changes = trees.clone();
        let rendered = Arc::new(Notify::new());
        let painted = rendered.clone();
        let redraw = cx.spawn(async move |this, cx| {
            while cells.is_some() || tree_changes.is_some() {
                tokio::select! {
                    _ = next_cut(&mut cells) => {},
                    _ = next_cut(&mut tree_changes) => {},
                }
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
                // While hidden or waiting for a frame, receive only the latest cut.
                painted.notified().await;
            }
        });
        let mut errors = write_error.clone();
        let write_status = cx.spawn(async move |this, cx| {
            while errors.changed().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            launch,
            focus: cx.focus_handle(),
            view,
            trees,
            appearance,
            scene: None,
            access,
            painted: None,
            keys,
            write_error,
            keyboard: Keyboard::default(),
            keyboard_focus: None,
            local_error: None,
            viewport: Viewport::default(),
            scanned_cut: None,
            app_url: None,
            rendered,
            _redraw: redraw,
            _write_status: write_status,
        }
    }

    pub(super) fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        self.appearance = appearance;
        cx.notify();
    }

    fn tree_view(&self) -> Option<&watch::Receiver<TreeView>> {
        self.trees.as_ref()
    }

    fn visible_tree_id(&self) -> Option<u64> {
        if !self.appearance.native_ui {
            return None;
        }
        let view = self.tree_view()?.borrow();
        let TreeView::Ready(cut) = &*view else {
            return None;
        };
        cut.tree
            .as_ref()
            .filter(|tree| !tree.suspended)
            .map(|tree| tree.id)
    }

    fn tree_input(
        &mut self,
        tree_id: u64,
        node: u64,
        input: TreeInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if self.visible_tree_id() == Some(tree_id) {
            self.focus.focus(window);
            self.enqueue(
                Write::Tree {
                    tree_id,
                    node,
                    input,
                },
                false,
                window,
                cx,
            );
        }
    }

    pub(super) fn read_only(&self) -> bool {
        self.access.writable().is_none()
            || matches!(*self.view.borrow(), PaneView::Offline { .. })
            || self
                .trees
                .as_ref()
                .is_some_and(|t| matches!(*t.borrow(), TreeView::Offline { .. }))
    }

    pub(super) fn ended(&self) -> bool {
        matches!(&*self.view.borrow(), PaneView::Ended)
    }

    pub(super) fn app_url(&mut self) -> Option<Rc<Url>> {
        let view = self.view.borrow();
        let PaneView::Ready(grid) = &*view else {
            self.scanned_cut = None;
            self.app_url = None;
            return None;
        };
        let cut = (grid.generation, grid.revision);
        if self.scanned_cut != Some(cut) {
            let url = crate::preview_url::announced_url(grid);
            // Keep an announcement after it scrolls away, but never borrow
            // one from a prior attachment after a reconnect or respawn.
            if url.is_some() || self.scanned_cut.is_none_or(|old| old.0 != cut.0) {
                self.app_url = url.map(Rc::new);
            }
            self.scanned_cut = Some(cut);
        }
        self.app_url.clone()
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.key(
            &event.keystroke,
            if event.is_held {
                Event::Repeat
            } else {
                Event::Press
            },
            window,
            cx,
        );
    }

    fn key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.key(&event.keystroke, Event::Release, window, cx);
    }

    fn key_mode(&mut self, window: &Window) -> Option<u8> {
        if !self.focus.is_focused(window) {
            return None;
        }
        let view = self.view.borrow();
        let Some(grid) = view.snapshot() else {
            return None;
        };
        self.keyboard.mode(grid.generation, grid.keyboard_flags);
        Some(grid.keyboard_flags)
    }

    fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.key_mode(window).is_some()
            && let Some(input) = self.keyboard.modifiers(event.modifiers, event.capslock.on)
        {
            self.enqueue(Write::Input(input), false, window, cx);
            cx.stop_propagation();
        }
    }

    fn key(
        &mut self,
        stroke: &Keystroke,
        event: Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(flags) = self.key_mode(window) else {
            return;
        };
        let shift = window.modifiers().shift;
        let us_layout = flags != 0
            && shift
            && matches!(
                cx.keyboard_layout().id(),
                "com.apple.keylayout.US"
                    | "com.apple.keylayout.ABC"
                    | "English (US)"
                    | "us"
                    | "00000409"
            );
        let Some(gesture) =
            self.keyboard
                .key(stroke, event, shift, window.capslock().on, us_layout)
        else {
            return;
        };
        match gesture {
            // Shift+Page normally pans terminal scrollback. In a native view it
            // is an application key, not a scroll of the hidden cell grid.
            Gesture::Page(direction) if self.visible_tree_id().is_some() => {
                let bytes = if direction > 0 {
                    b"\x1b[5;2~"
                } else {
                    b"\x1b[6;2~"
                };
                self.enqueue(
                    Write::Input(Input::Bytes {
                        bytes: bytes.to_vec(),
                    }),
                    false,
                    window,
                    cx,
                );
            }
            Gesture::Page(direction) => {
                if let Some(grid) = self.view.borrow().snapshot()
                    && self
                        .viewport
                        .scroll(f32::from(direction) * f32::from(grid.rows), grid.into())
                {
                    cx.notify();
                }
            }
            Gesture::Input(input) => {
                let resume = event != Event::Release
                    && (matches!(
                        input,
                        Input::Key {
                            key: astynomux_client::Key::Escape
                        }
                    ) || stroke.key == "escape"
                        && stroke.modifiers == gpui::Modifiers::default());
                self.enqueue(Write::Input(input), resume, window, cx);
            }
        }
        cx.stop_propagation();
    }

    fn enqueue(&mut self, write: Write, resume: bool, window: &Window, cx: &mut Context<Self>) {
        let stamp = WriteStamp::current(
            &self.access,
            &self.view.borrow(),
            self.trees.as_ref().map(watch::Receiver::borrow).as_deref(),
        );
        let Some(stamp) = stamp.filter(|stamp| Some(*stamp) == self.painted) else {
            return;
        };
        let remote_fault = self.write_error.borrow().is_some();
        if self.local_error.is_some() || remote_fault {
            self.keyboard.focus(window.modifiers());
            if resume && (!remote_fault || self.keys.try_send((stamp, Write::Resume)).is_ok()) {
                self.local_error = None;
                cx.notify();
            }
        } else if let Err(error) = self.keys.try_send((stamp, write)) {
            self.keyboard.focus(window.modifiers());
            self.local_error = Some(match error {
                mpsc::error::TrySendError::Full(_) => "Input queue full; input interrupted",
                mpsc::error::TrySendError::Closed(_) => "Input connection closed",
            });
            cx.notify();
        }
    }

    fn wheel(&mut self, event: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.view.borrow();
        let Some(grid) = view.snapshot() else {
            return;
        };
        let height = terminal_paint::cell_size(window).height;
        let lines = event.delta.pixel_delta(height).y / height;
        if lines != 0. {
            if self.viewport.scroll(lines, grid.into()) {
                cx.notify();
            }
            cx.stop_propagation();
        }
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.keyboard_focus.is_none() {
            self.keyboard.focus(window.modifiers());
            self.keyboard_focus = Some([
                cx.on_focus(&self.focus, window, |pane, window, _| {
                    pane.keyboard.focus(window.modifiers())
                }),
                cx.observe_window_activation(window, |pane, window, _| {
                    pane.keyboard.focus(window.modifiers())
                }),
            ]);
        }
        self.rendered.notify_one();
        let mut root = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed));
        let c = Chrome::current(cx);
        let view = self.view.borrow();
        let tree = self.trees.as_ref().map(watch::Receiver::borrow);
        let source = display(self.appearance.native_ui, tree.as_deref());
        self.painted = WriteStamp::current(&self.access, &view, tree.as_deref());
        match source {
            Display::Native(cut) => {
                let content = crate::chrome::TrustedChrome::current(cx);
                root = root
                    .bg(rgb(content.canvas))
                    .when_some(self.appearance.background.as_ref(), |d, path| {
                        d.child(
                            img(path.clone())
                                .absolute()
                                .inset_0()
                                .size_full()
                                .object_fit(ObjectFit::Cover)
                                .opacity(ART_OPACITY),
                        )
                    })
                    .child(div().relative().size_full().child(
                        self.scene.get_or_insert_with(NativeScene::default).render(
                            cut,
                            self.painted.is_some(),
                            cx,
                        ),
                    ));
            }
            Display::Rows(notice) => {
                self.scene = None;
                root = root
                    .bg(rgb(BACKGROUND))
                    .on_scroll_wheel(cx.listener(Self::wheel));
                if let Some(grid) = view.snapshot() {
                    self.keyboard.mode(grid.generation, grid.keyboard_flags);
                    self.viewport.top(grid.into());
                    let mut viewport = self.viewport;
                    let current = self.view.clone();
                    let focus = self.focus.clone();
                    root = root.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, cx| {
                                if let Some(grid) = current.borrow().snapshot() {
                                    terminal_paint::paint(
                                        grid,
                                        viewport.top(grid.into()),
                                        bounds,
                                        focus.is_focused(window),
                                        window,
                                        cx,
                                    );
                                }
                            },
                        )
                        .size_full(),
                    );
                }
                if let Some(notice) = notice {
                    root = root.child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .px(SM)
                            .py(XXS)
                            .rounded(RADIUS)
                            .bg(rgb(c.strip))
                            .text_color(rgb(c.muted))
                            .text_size(CAPTION)
                            .child(notice),
                    );
                }
            }
        }
        let message = match &*view {
            PaneView::Ready(_)
                if tree
                    .as_deref()
                    .is_some_and(|t| matches!(t, TreeView::Offline { .. })) =>
            {
                tree.as_deref().and_then(TreeView::offline_notice)
            }
            PaneView::Offline { .. } => view.offline_notice(),
            PaneView::Ready(_) => self
                .local_error
                .map(str::to_owned)
                .or_else(|| self.write_error.borrow().clone())
                .map(|e| format!("{e} · Esc to resume input")),
            PaneView::Connecting => Some("Connecting…".into()),
            PaneView::Ended => Some("Pane ended".into()),
            PaneView::Unavailable(reason) => Some(format!("Pane unavailable: {reason}")),
        };
        if let Some(message) = message {
            root = root.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .px(SM)
                    .py(XXS)
                    .border_t_1()
                    .border_color(rgb(c.edge))
                    .bg(rgb(c.strip))
                    .text_color(rgb(c.ink))
                    .text_size(CAPTION)
                    .child(message),
            );
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_client::surface::{Presentation, UiKind, UiNode, UiTree};

    #[test]
    fn rows_before_first_frame_and_after_handback_are_distinct() {
        let rows = |revision| {
            TreeView::Ready(TreeCut {
                generation: 1,
                revision,
                tree: None,
                hints: vec![],
            })
        };
        assert!(matches!(display(true, None), Display::Rows(None)));
        assert!(matches!(display(true, Some(&rows(0))), Display::Rows(None)));
        assert!(matches!(
            display(true, Some(&rows(3))),
            Display::Rows(Some(_))
        ));
        assert!(matches!(
            display(false, Some(&rows(3))),
            Display::Rows(None)
        ));
        let failed = TreeView::Unavailable("connection reset".into());
        assert!(
            matches!(display(true, Some(&failed)), Display::Rows(Some(why)) if why.contains("connection reset"))
        );
    }

    #[test]
    fn setting_and_suspension_gate_the_live_cut_without_destroying_it() {
        let doc = UiNode {
            id: 1,
            kind: UiKind::Document,
            children: vec![],
            settled: false,
            content: Presentation::default(),
        };
        let mut view = TreeView::Ready(TreeCut {
            generation: 1,
            revision: 7,
            hints: vec![],
            tree: Some(UiTree {
                id: 90,
                root: 1,
                nodes: [(1, Arc::new(doc))].into(),
                mode: "inline".into(),
                title: None,
                role: None,
                focus: None,
                suspended: false,
            }),
        });
        assert!(matches!(
            display(false, Some(&view)),
            Display::Rows(Some(_))
        ));
        assert!(matches!(display(true, Some(&view)), Display::Native(cut) if cut.revision == 7));
        let TreeView::Ready(cut) = &mut view else {
            unreachable!()
        };
        cut.tree.as_mut().unwrap().suspended = true;
        assert!(matches!(display(true, Some(&view)), Display::Rows(Some(_))));
    }
}
