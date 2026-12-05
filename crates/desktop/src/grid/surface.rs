use astynomux_client::{DaemonClient, PaneMode};
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, ObjectFit, Window, div, img,
    prelude::*, rgb,
};
use tokio::runtime::Handle;

use crate::{
    NewTab,
    chrome::{ART_OPACITY, CAPTION, Chrome, Icon, LG, MD, SM, button, icon},
    conversation::ConversationPane,
    geometry::Tile,
    pane::TerminalPane,
    settings::Appearance,
};

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Surface {
    Terminal,
    Conversation,
    Disabled,
    Stopped,
}

impl Surface {
    /// `mode: acp` is published only after the daemon completes the handshake.
    /// A PTY classifier (even a high-confidence one) has no transcript.
    pub(super) fn for_pane(mode: PaneMode, running: bool, native_ui: bool) -> Self {
        match mode {
            PaneMode::Terminal => Self::Terminal,
            PaneMode::Acp if !running => Self::Stopped,
            PaneMode::Acp if native_ui => Self::Conversation,
            PaneMode::Acp => Self::Disabled,
        }
    }
}

pub(super) enum Mounted {
    Terminal(Entity<TerminalPane>),
    Conversation(Entity<ConversationPane>),
    NoPty { stopped: bool, focus: FocusHandle },
}

impl Mounted {
    pub(super) fn new(
        kind: Surface,
        session: u64,
        tile: &Tile,
        appearance: &Appearance,
        client: &DaemonClient,
        io: &Handle,
        cx: &mut Context<super::SessionGrid>,
    ) -> Self {
        match kind {
            Surface::Terminal => Self::Terminal(cx.new(|cx| {
                TerminalPane::new(
                    session,
                    tile,
                    client.clone(),
                    io.clone(),
                    appearance.clone(),
                    cx,
                )
            })),
            Surface::Conversation => {
                Self::Conversation(cx.new(|cx| {
                    ConversationPane::new(session, tile.id, client.clone(), io.clone(), cx)
                }))
            }
            Surface::Disabled | Surface::Stopped => Self::NoPty {
                stopped: kind == Surface::Stopped,
                focus: cx.focus_handle(),
            },
        }
    }

    pub(super) fn matches(&self, expected: Surface) -> bool {
        match self {
            Self::Terminal(_) => expected == Surface::Terminal,
            Self::Conversation(_) => expected == Surface::Conversation,
            Self::NoPty { stopped: true, .. } => expected == Surface::Stopped,
            Self::NoPty { stopped: false, .. } => expected == Surface::Disabled,
        }
    }

    pub(super) fn ended(&self, cx: &App) -> bool {
        match self {
            Self::Terminal(t) => t.read(cx).ended(),
            Self::Conversation(c) => c.read(cx).ended(),
            Self::NoPty { .. } => false,
        }
    }

    pub(super) fn element(&self, appearance: &Appearance, c: Chrome) -> AnyElement {
        match self {
            Self::Terminal(t) => t.clone().into_any_element(),
            Self::Conversation(view) => div()
                .relative()
                .size_full()
                .bg(rgb(c.canvas))
                .when_some(appearance.background.as_ref(), |d, path| {
                    d.child(
                        img(path.clone())
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                            .opacity(ART_OPACITY),
                    )
                })
                .child(div().relative().size_full().child(view.clone()))
                .into_any_element(),
            Self::NoPty { stopped, focus } => {
                let (title, detail) = if *stopped {
                    ("Harness stopped", "There is no running agent in this pane.")
                } else {
                    (
                        "Native conversations are off",
                        "This agent uses stdio, not a terminal. Open a terminal tab to run its CLI, or turn native UI on in Settings.",
                    )
                };
                div()
                    .size_full()
                    .track_focus(focus)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(SM)
                    .p(LG)
                    .child(icon(Icon::Terminal, c.muted))
                    .child(title)
                    .child(
                        div()
                            .text_center()
                            .text_size(CAPTION)
                            .text_color(rgb(c.muted))
                            .child(detail),
                    )
                    .child(
                        button("New terminal tab", c)
                            .mt(MD)
                            .bg(rgb(c.selected))
                            .on_click(|_, window: &mut Window, cx| {
                                window.dispatch_action(Box::new(NewTab), cx)
                            }),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Focusable for Mounted {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Terminal(t) => t.focus_handle(cx),
            Self::Conversation(c) => c.focus_handle(cx),
            Self::NoPty { focus, .. } => focus.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_mounts_survive_settings_and_stdio_mounts_require_a_live_conversation() {
        for setting in [true, false] {
            for running in [true, false] {
                assert_eq!(
                    Surface::for_pane(PaneMode::Terminal, running, setting),
                    Surface::Terminal
                );
            }
            assert_eq!(
                Surface::for_pane(PaneMode::Acp, false, setting),
                Surface::Stopped
            );
        }
        assert_eq!(
            Surface::for_pane(PaneMode::Acp, true, true),
            Surface::Conversation
        );
        assert_eq!(
            Surface::for_pane(PaneMode::Acp, true, false),
            Surface::Disabled
        );
    }
}
