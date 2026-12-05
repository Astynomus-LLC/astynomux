//! Native transcript and addressed input for one conversation pane.
mod cards;
mod composer;
mod diff;
mod input;
mod presentation;
mod text;

use std::sync::Arc;

use astynomux_client::{
    ConversationView, DaemonClient,
    conversation::{ConversationControls, TurnState},
};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, FontWeight, Render, SharedString, Subscription,
    Task, Window, div, list, prelude::*, rgb,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, watch},
};

use crate::{
    chrome::{BODY, CAPTION, CONVERSATION_WIDTH, Chrome, LG, LINE, MD, XS},
    text_field::{FieldKind, Submit, TextField},
};
use composer::ModelChip;
use input::Pending;
use presentation::Presentation;

pub(super) struct ConversationPane {
    session: u64,
    pane: u64,
    pub(super) launch: Option<u64>,
    client: DaemonClient,
    io: Handle,
    editor: Entity<TextField>,
    pending: Pending,
    controls: Option<Arc<ConversationControls>>,
    model_chip: Option<ModelChip>,
    picker: bool,
    error: Option<SharedString>,
    _editor_submit: Subscription,
    _editor_changes: Subscription,
    view: watch::Receiver<ConversationView>,
    scene: Presentation,
    rendered: Arc<Notify>,
    _redraw: Task<()>,
}

impl ConversationPane {
    pub(super) fn new(
        session: u64,
        pane: u64,
        launch: Option<u64>,
        client: DaemonClient,
        io: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        let (publish, view) = watch::channel(ConversationView::Connecting);
        let watcher = client.clone();
        io.spawn(async move {
            if let Err(error) = watcher.watch_conversation(session, pane, &publish).await {
                publish.send_replace(ConversationView::Unavailable(format!("{error:#}")));
            }
        });
        let rendered = Arc::new(Notify::new());
        let painted = rendered.clone();
        let mut changes = view.clone();
        let redraw = cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
                // Coalesce while hidden or waiting for the next display frame. Dropping
                // the pane cancels this task and drops the watch's last receiver.
                painted.notified().await;
            }
        });
        let editor = cx.new(|cx| TextField::new(FieldKind::Message, SharedString::default(), cx));
        let submit = cx.subscribe(&editor, |this, _, _: &Submit, cx| this.send_draft(cx));
        let mut sendable = false;
        let edits = cx.observe(&editor, move |_, field, cx| {
            let next = field.read(cx).sendable();
            if next != sendable {
                sendable = next;
                cx.notify();
            }
        });
        Self {
            session,
            pane,
            launch,
            client,
            io,
            editor,
            pending: Pending::default(),
            controls: None,
            model_chip: None,
            picker: false,
            error: None,
            _editor_submit: submit,
            _editor_changes: edits,
            view,
            scene: Presentation::new(),
            rendered,
            _redraw: redraw,
        }
    }

    pub(super) fn ended(&self) -> bool {
        matches!(&*self.view.borrow(), ConversationView::Ended)
    }
}

impl Focusable for ConversationPane {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl ConversationPane {
    fn sync(&mut self) -> Option<(&'static str, SharedString)> {
        let notice = {
            let view = self.view.borrow();
            if !matches!(&*view, ConversationView::Ready(_)) {
                self.controls = None;
                self.model_chip = None;
                self.scene.clear();
            }
            match &*view {
                ConversationView::Ready(cut) => {
                    self.scene.sync(
                        cut.generation,
                        cut.revision,
                        cut.items(),
                        cut.last_changed_index(),
                        cut.controls
                            .as_ref()
                            .and_then(|c| c.permission_keys.as_deref()),
                    );
                    let previous = self.controls.as_ref().and_then(|c| c.model.as_ref());
                    let next = cut.controls.as_ref().and_then(|c| c.model.as_ref());
                    match (previous, next) {
                        (_, None) => self.model_chip = None,
                        (Some(a), Some(b)) if Arc::ptr_eq(a, b) => {}
                        (_, Some(model)) => self.model_chip = Some(ModelChip::from(model.as_ref())),
                    }
                    self.controls.clone_from(&cut.controls);
                    cut.items()
                        .is_empty()
                        .then(|| ("Conversation ready", "No messages yet.".into()))
                }
                ConversationView::Connecting => {
                    Some(("Connecting", "Opening this conversation…".into()))
                }
                ConversationView::Ended => Some((
                    "Conversation ended",
                    "This pane is no longer attached.".into(),
                )),
                ConversationView::Unavailable(reason) => {
                    Some(("Conversation unavailable", reason.clone().into()))
                }
            }
        };
        self.pending.reconcile(&self.scene, self.controls.as_ref());
        if self.picker && (!self.can_pick() || self.scene.selected.is_some()) {
            self.picker = false;
        }
        notice
    }
}

impl Render for ConversationPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rendered.notify_one();
        let c = Chrome::DARK;
        let notice = self.sync();
        let mut content = div()
            .w_full()
            .max_w(CONVERSATION_WIDTH)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col();
        if let Some((title, detail)) = notice {
            content = content.justify_end().px(LG).pb(MD).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(XS)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(
                        div()
                            .text_size(CAPTION)
                            .text_color(rgb(c.muted))
                            .child(detail),
                    ),
            );
        } else {
            let pane = cx.weak_entity();
            content = content.child(
                list(self.scene.list.clone(), move |i, _, cx| {
                    pane.update(cx, |this, cx| this.row(i, c, cx).into_any_element())
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .w_full()
                .flex_1()
                .min_h_0(),
            );
        }
        let show_editor = !self.picker
            && self.scene.selected.is_none()
            && !matches!(self.turn(), None | Some(TurnState::Stopped));
        let mut root = div()
            .id(self.scene.attachment_id())
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when(!show_editor, |d| d.track_focus(&self.focus_handle(cx)))
            .flex()
            .flex_col()
            .items_center()
            .text_size(BODY)
            .text_color(rgb(c.ink))
            .line_height(LINE)
            .child(content)
            .child(self.composer(show_editor, c, cx));
        if let Some(i) = self.scene.selected {
            root = root.child(self.permission_dialog(i, c, cx));
        } else if self.picker {
            root = root.child(self.model_dialog(c, cx));
        }
        root
    }
}
