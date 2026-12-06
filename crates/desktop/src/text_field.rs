use std::{borrow::Cow, cell::OnceCell, ops::Range};

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, ElementInputHandler,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, Hsla, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, Point, ShapedLine, SharedString, TextRun, UTF16Selection, Window,
    canvas, div, fill, point, prelude::*, px, rgb, size,
};

use crate::chrome::{CAPTION, Chrome, HAIR, LINE, MONO, RADIUS, SM, XL, XXS};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum FieldKind {
    Address,
    HostName,
    HostAddress,
    IdentityPath,
    RelayAddress,
    PeerPin,
    PluginPath,
    CommandSearch,
    PluginArgs,
    FileSlug,
    InactivityDays,
    CleanupDays,
    FrameColor(&'static str),
    BackgroundImage,
    #[default]
    Message,
}

pub(super) struct Submit;

/// Selection and composition use UTF-8 byte boundaries internally. Only the
/// platform input handler speaks UTF-16; composition selection is relative to
/// the *inserted* text, not the whole field.
#[derive(Default)]
struct Draft {
    kind: FieldKind,
    edit: u64,
    text: SharedString,
    display: OnceCell<SharedString>,
    committed: SharedString,
    anchor: usize,
    head: usize,
    marked: Option<Range<usize>>,
}

fn byte_offset(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units >= utf16 {
            return byte;
        }
        units += ch.len_utf16();
    }
    text.len()
}

fn byte_range(text: &str, range: Range<usize>) -> Range<usize> {
    byte_offset(text, range.start)..byte_offset(text, range.end)
}

impl Draft {
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    fn utf16_range(&self, bytes: Range<usize>) -> Range<usize> {
        let start = self.text[..bytes.start].encode_utf16().count();
        start..start + self.text[bytes].encode_utf16().count()
    }

    fn select(&mut self, to: usize, extend: bool) {
        if !extend {
            self.anchor = to;
        }
        self.head = to;
    }

    fn horizontal(&mut self, right: bool, extend: bool) {
        let selection = self.selection();
        let to = if !extend && !selection.is_empty() {
            if right {
                selection.end
            } else {
                selection.start
            }
        } else if right {
            self.head
                + self.text[self.head..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
        } else {
            self.text[..self.head]
                .char_indices()
                .next_back()
                .map_or(0, |(idx, _)| idx)
        };
        self.select(to, extend);
    }

    fn revert(&mut self) {
        self.text = self.committed.clone();
        self.display.take();
        self.marked = None;
        self.select(self.text.len(), false);
    }

    fn set_committed(&mut self, text: SharedString, preserve_edits: bool) {
        let editing = preserve_edits && (self.text != self.committed || self.marked.is_some());
        self.committed = text;
        if !editing {
            self.revert();
        }
    }

    fn replace(&mut self, range_utf16: Option<Range<usize>>, text: &str) -> Range<usize> {
        let range = range_utf16
            .map(|r| byte_range(&self.text, r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        // Addresses are one line. Message text stays byte-for-byte intact,
        // including pasted line breaks and tabs; only its presentation flattens.
        let text: Cow<'_, str> =
            if self.kind == FieldKind::Address && text.contains(['\n', '\r', '\t']) {
                text.replace(['\n', '\r', '\t'], " ").into()
            } else {
                text.into()
            };
        let mut full = String::with_capacity(self.text.len() - range.len() + text.len());
        full.push_str(&self.text[..range.start]);
        full.push_str(&text);
        full.push_str(&self.text[range.end..]);
        let inserted = range.start..range.start + text.len();
        self.text = full.into();
        self.display.take();
        self.edit += 1;
        self.marked = None;
        self.select(inserted.end, false);
        inserted
    }

    fn display(&self) -> &SharedString {
        self.display.get_or_init(|| {
            if self.kind != FieldKind::Address && self.text.contains(['\n', '\r', '\t']) {
                // A space per control byte preserves shaping/hit-test offsets.
                self.text.replace(['\n', '\r', '\t'], " ").into()
            } else {
                self.text.clone()
            }
        })
    }

    fn submitted(&mut self, edit: u64) -> bool {
        if self.edit != edit {
            return false;
        }
        self.set_committed(SharedString::default(), false);
        true
    }

    fn compose(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
    ) {
        let inserted = self.replace(range, text);
        if !inserted.is_empty() {
            if let Some(selection) = selection {
                let relative = byte_range(&self.text[inserted.clone()], selection);
                self.anchor = inserted.start + relative.start;
                self.head = inserted.start + relative.end;
            }
            self.marked = Some(inserted);
        }
    }
}

struct FieldLayout {
    line: ShapedLine,
    bounds: Bounds<Pixels>,
    left: Pixels,
}

pub(super) struct TextField {
    draft: Draft,
    focus: FocusHandle,
    error: Option<SharedString>,
    layout: Option<FieldLayout>,
    scroll: Pixels,
    dragging: bool,
}

impl EventEmitter<Submit> for TextField {}

impl Focusable for TextField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextField {
    pub(super) fn new(kind: FieldKind, value: SharedString, cx: &mut Context<Self>) -> Self {
        let mut draft = Draft {
            kind,
            ..Default::default()
        };
        draft.set_committed(value, false);
        Self {
            draft,
            focus: cx.focus_handle().tab_stop(true),
            error: None,
            layout: None,
            scroll: px(0.),
            dragging: false,
        }
    }

    pub(super) fn set_value(
        &mut self,
        value: SharedString,
        preserve_edits: bool,
        cx: &mut Context<Self>,
    ) {
        self.draft.set_committed(value, preserve_edits);
        self.layout = None;
        if !preserve_edits {
            self.error = None;
        }
        cx.notify();
    }

    pub(super) fn value(&self) -> &SharedString {
        &self.draft.text
    }

    pub(super) fn sendable(&self) -> bool {
        self.draft.marked.is_none() && !self.value().trim().is_empty()
    }

    pub(super) fn edit_id(&self) -> u64 {
        self.draft.edit
    }

    pub(super) fn submitted(&mut self, edit: u64, cx: &mut Context<Self>) {
        if self.draft.submitted(edit) {
            self.edited();
            cx.notify();
        }
    }

    pub(super) fn reject(&mut self, reason: SharedString, cx: &mut Context<Self>) {
        self.error = Some(reason);
        cx.notify();
    }

    fn edited(&mut self) {
        self.error = None;
        self.layout = None;
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        let primary = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        let key = stroke.key.as_str();
        if primary && !modifiers.alt && !modifiers.shift {
            match key {
                "a" => {
                    self.draft.anchor = 0;
                    self.draft.head = self.draft.text.len();
                }
                "c" | "x" => {
                    let selection = self.draft.selection();
                    if !selection.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            self.draft.text[selection].to_owned(),
                        ));
                        if key == "x" {
                            self.draft.replace(None, "");
                            self.edited();
                        }
                    }
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.draft.replace(None, &text);
                        self.edited();
                    }
                }
                "left" if modifiers.platform => self.draft.select(0, false),
                "right" if modifiers.platform => self.draft.select(self.draft.text.len(), false),
                _ => return,
            }
        } else if !modifiers.platform && !modifiers.control && !modifiers.alt {
            match key {
                "enter" if self.draft.marked.is_some() => return, // let the IME commit
                "enter" => {
                    if !event.is_held {
                        cx.emit(Submit);
                    }
                }
                "escape" if self.draft.kind == FieldKind::Address => {
                    self.draft.revert();
                    self.edited();
                }
                "home" => self.draft.select(0, modifiers.shift),
                "end" => self.draft.select(self.draft.text.len(), modifiers.shift),
                "left" | "right" => self.draft.horizontal(key == "right", modifiers.shift),
                "delete" | "backspace" => {
                    if self.draft.selection().is_empty() {
                        self.draft.horizontal(key == "delete", true);
                    }
                    self.draft.replace(None, "");
                    self.edited();
                }
                _ => return,
            }
        } else {
            return;
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn index_at(&self, pos: Point<Pixels>) -> usize {
        if self.draft.text.is_empty() {
            return 0;
        }
        self.layout.as_ref().map_or(self.draft.head, |layout| {
            layout.line.closest_index_for_x(pos.x - layout.left)
        })
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window);
        self.dragging = true;
        if event.click_count >= 2 {
            self.draft.anchor = 0;
            self.draft.head = self.draft.text.len();
        } else {
            self.draft
                .select(self.index_at(event.position), event.modifiers.shift);
        }
        cx.notify();
    }

    fn paint_field(
        &mut self,
        bounds: Bounds<Pixels>,
        c: Chrome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self.focus.is_focused(window);
        let empty = self.draft.text.is_empty();
        let text = if empty {
            match self.draft.kind {
                FieldKind::Address => "Enter preview URL…",
                FieldKind::HostName => "e.g. Build server",
                FieldKind::HostAddress => "user@host:port",
                FieldKind::IdentityPath => "ssh-agent (default)",
                FieldKind::RelayAddress => "relay.example:8422",
                FieldKind::PeerPin => "Absolute path to the host’s DER public key",
                FieldKind::PluginPath => "Local package folder or .js file…",
                FieldKind::CommandSearch => "Search commands by name or ID…",
                FieldKind::PluginArgs => "null",
                FieldKind::FileSlug => "New filename without extension…",
                FieldKind::InactivityDays => "Days",
                FieldKind::CleanupDays => "Off",
                FieldKind::FrameColor(_) => "Inherit",
                FieldKind::BackgroundImage => "No artwork",
                FieldKind::Message => "Message the agent…",
            }
            .into()
        } else {
            self.draft.display().clone()
        };
        let run = TextRun {
            len: text.len(),
            font: window.text_style().font(),
            color: rgb(if empty { c.muted } else { c.ink }).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let font_size = if self.draft.kind == FieldKind::Message {
            MONO
        } else {
            CAPTION
        };
        let line = window
            .text_system()
            .shape_line(text, font_size, &[run], None);
        let caret = line.x_for_index(self.draft.head);
        self.scroll = if focused {
            let available = (bounds.size.width - HAIR).max(Pixels::ZERO);
            self.scroll
                .min(caret)
                .max(caret - available)
                .min(line.width - available)
                .max(px(0.))
        } else {
            px(0.)
        };
        let left = bounds.left() - self.scroll;
        let x = |i| left + line.x_for_index(i);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if focused {
                let selection = self.draft.selection();
                if !selection.is_empty() {
                    window.paint_quad(fill(
                        Bounds::from_corners(
                            point(x(selection.start), bounds.top()),
                            point(x(selection.end), bounds.bottom()),
                        ),
                        Hsla::from(rgb(c.focus)).opacity(0.35),
                    ));
                }
                if let Some(mark) = &self.draft.marked {
                    window.paint_quad(fill(
                        Bounds::from_corners(
                            point(x(mark.start), bounds.bottom() - XXS),
                            point(x(mark.end), bounds.bottom() - HAIR),
                        ),
                        rgb(c.focus),
                    ));
                }
            }
            let _ = line.paint(point(left, bounds.top()), bounds.size.height, window, cx);
            if focused && self.draft.selection().is_empty() {
                let height = bounds.size.height.min(LINE);
                window.paint_quad(fill(
                    Bounds::new(
                        point(
                            left + caret,
                            bounds.top() + (bounds.size.height - height) / 2.,
                        ),
                        size(HAIR, height),
                    ),
                    rgb(c.ink),
                ));
            }
        });
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, cx.entity()),
            cx,
        );
        self.layout = Some(FieldLayout { line, bounds, left });
    }
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = byte_range(&self.draft.text, range);
        *actual = Some(self.draft.utf16_range(bytes.clone()));
        Some(self.draft.text[bytes].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.draft.utf16_range(self.draft.selection()),
            reversed: self.draft.head < self.draft.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.draft.marked.clone().map(|r| self.draft.utf16_range(r))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.draft.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.replace(range, text);
        self.edited();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.compose(range, text, selection);
        self.edited();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let bytes = byte_range(&self.draft.text, range);
        let x = |idx| {
            (layout.left + layout.line.x_for_index(idx))
                .clamp(layout.bounds.left(), layout.bounds.right())
        };
        Some(Bounds::from_corners(
            point(x(bytes.start), layout.bounds.top()),
            point(x(bytes.end), layout.bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        pos: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.layout
            .as_ref()?
            .bounds
            .contains(&pos)
            .then(|| self.draft.text[..self.index_at(pos)].encode_utf16().count())
    }
}

impl Render for TextField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = match self.draft.kind {
            FieldKind::PluginPath
            | FieldKind::PluginArgs
            | FieldKind::FileSlug
            | FieldKind::Message => crate::chrome::TrustedChrome::current(cx),
            _ => Chrome::current(cx),
        };
        let field = cx.entity();
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(
                div()
                    .id(match self.draft.kind {
                        FieldKind::Address => "preview-address",
                        FieldKind::HostName => "ssh-host-name",
                        FieldKind::HostAddress => "ssh-host-address",
                        FieldKind::IdentityPath => "ssh-host-identity",
                        FieldKind::RelayAddress => "relay-address",
                        FieldKind::PeerPin => "relay-peer-pin",
                        FieldKind::PluginPath => "plugin-package-path",
                        FieldKind::CommandSearch => "command-palette-search",
                        FieldKind::PluginArgs => "plugin-command-args",
                        FieldKind::FileSlug => "clone-file-name",
                        FieldKind::InactivityDays => "settings-inactivity-days",
                        FieldKind::CleanupDays => "settings-cleanup-days",
                        FieldKind::FrameColor(role) => role,
                        FieldKind::BackgroundImage => "settings-background-image",
                        FieldKind::Message => "conversation-message",
                    })
                    .h(XL)
                    .px(SM)
                    .rounded(RADIUS)
                    .bg(rgb(c.surface))
                    .border_1()
                    .border_color(rgb(c.edge))
                    .track_focus(&self.focus)
                    .focus(move |style| style.border_color(rgb(c.focus)))
                    .cursor(CursorStyle::IBeam)
                    .on_key_down(cx.listener(Self::key_down))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                    .on_mouse_move(cx.listener(|bar, event: &gpui::MouseMoveEvent, _, cx| {
                        if bar.dragging {
                            bar.draft.select(bar.index_at(event.position), true);
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|bar, _, _, _| bar.dragging = false),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|bar, _, _, _| bar.dragging = false),
                    )
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, cx| {
                                field.update(cx, |field, cx| {
                                    field.paint_field(bounds, c, window, cx)
                                });
                            },
                        )
                        .size_full(),
                    ),
            )
            .when_some(self.error.clone(), |root, error| {
                root.child(div().text_color(rgb(c.error)).child(error))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_during_a_selection_replacement_preserves_the_draft_and_updates_escape() {
        let mut draft = Draft::default();
        draft.set_committed("localhost:8000".into(), false);
        draft.select(10, true); // backwards selection of the original port
        draft.replace(None, "3000");
        draft.set_committed("localhost:4000".into(), true);
        assert_eq!(draft.text.as_ref(), "localhost:3000");
        assert_eq!(draft.selection(), 14..14);
        draft.revert();
        assert_eq!(draft.text.as_ref(), "localhost:4000");
    }

    #[test]
    fn replacing_ime_composition_uses_utf16_relative_to_the_insertion() {
        let mut draft = Draft::default();
        draft.set_committed("http://host/末".into(), false);
        draft.compose(Some(12..13), "🦀é", Some(2..3));
        assert_eq!(&draft.text[draft.selection()], "é");
        assert_eq!(draft.utf16_range(draft.marked.clone().unwrap()), 12..15);
        draft.replace(None, "確");
        assert_eq!(draft.text.as_ref(), "http://host/確");
        assert_eq!(draft.selection(), draft.text.len()..draft.text.len());
    }

    #[test]
    fn late_acceptance_preserves_the_next_draft_and_multiline_unicode() {
        let mut draft = Draft::default();
        draft.replace(None, "  夕暮れ🦀\r\n\t");
        let sent = draft.edit;
        assert_eq!(draft.text.as_ref(), "  夕暮れ🦀\r\n\t");
        draft.replace(None, "more");
        assert!(!draft.submitted(sent));
        assert_eq!(draft.text.as_ref(), "  夕暮れ🦀\r\n\tmore");
        assert!(draft.submitted(draft.edit));
        assert!(draft.text.is_empty());
    }
}
