//! Desktop design tokens, in logical pixels. Terminal applications retain control
//! of explicit RGB and xterm colors; only the terminal's own defaults live here.
mod icons;

use astynomux_client::AgentState;
use gpui::{
    AnyView, App, Context, Div, Pixels, Render, SharedString, Stateful, Window, div, prelude::*,
    px, rgb,
};
pub(crate) use icons::{Icon, IconAssets, icon};

pub(super) const HAIR: Pixels = px(1.);
pub(super) const XXS: Pixels = px(2.);
pub(super) const XS: Pixels = px(4.);
pub(super) const SM: Pixels = px(8.);
pub(super) const MD: Pixels = px(12.);
pub(super) const LG: Pixels = px(16.);
pub(super) const XL: Pixels = px(24.);

pub(super) const MICRO: Pixels = px(11.);
pub(super) const CAPTION: Pixels = px(12.);
pub(super) const BODY: Pixels = px(13.);
pub(super) const MONO: Pixels = px(14.);
pub(super) const LINE: Pixels = px(18.);
pub(super) const FAMILY: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(target_os = "windows") {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};

pub(super) const ROW: Pixels = px(30.);
pub(super) const HEADER: Pixels = ROW;
pub(super) const TABS: Pixels = px(42.);
pub(super) const FOOTER: Pixels = px(28.);
pub(super) const SIDEBAR: Pixels = px(172.);
pub(super) const RADIUS: Pixels = px(5.);
pub(super) const PANE_RADIUS: Pixels = px(9.);
pub(super) const DOT: Pixels = px(6.);
pub(super) const ICON: Pixels = px(14.);
pub(super) const TRAFFIC_LIGHT_GUTTER: Pixels = px(74.);
pub(super) const TAB_LABEL_MAX: Pixels = px(180.);
pub(super) const TASK_STACK_WIDTH: Pixels = px(560.);
pub(super) const FILES_WIDTH: Pixels = px(224.);
pub(super) const ADDRESS_BASIS: Pixels = SIDEBAR;
pub(super) const CONVERSATION_WIDTH: Pixels = px(800.);
pub(super) const USER_MESSAGE_WIDTH: f32 = 0.86;
pub(super) const ART_OPACITY: f32 = 0.18;
pub(super) const MODAL_SCRIM_OPACITY: f32 = 0.76;

#[derive(Clone, Copy)]
pub(super) struct Chrome {
    pub canvas: u32,
    pub strip: u32,
    pub surface: u32,
    pub selected: u32,
    pub edge: u32,
    pub ink: u32,
    pub muted: u32,
    pub focus: u32,
    pub faint: u32,
    pub accent: u32,
    pub teal: u32,
    working: u32,
    pub attention: u32,
    pub done: u32,
    blocked: u32,
    pub error: u32,
}

impl Chrome {
    pub(super) const DARK: Self = Self {
        strip: 0x0e1311,
        canvas: 0x121815,
        surface: 0x151d19,
        selected: 0x262c29,
        edge: 0x2a302d,
        ink: 0xdce4df,
        muted: 0x9ca59f,
        faint: 0x737d77,
        focus: 0x99b9cd,
        accent: 0xc28aef,
        teal: 0x269e90,
        working: 0x82b6c8,
        attention: 0xdcbe73,
        done: 0x83c6a1,
        blocked: 0xc28aef,
        error: 0xee9298,
    };

    pub(super) fn themed(theme: &astynomux_plugins::Theme) -> Self {
        let mut frame = Self::DARK;
        for (name, color) in &theme.colors {
            // The v1 API validates both the role and #rrggbb at registration.
            let role = match name.as_str() {
                "canvas" => &mut frame.canvas,
                "strip" => &mut frame.strip,
                "surface" => &mut frame.surface,
                "selected" => &mut frame.selected,
                "edge" => &mut frame.edge,
                "ink" => &mut frame.ink,
                "muted" => &mut frame.muted,
                "focus" => &mut frame.focus,
                "faint" => &mut frame.faint,
                "accent" => &mut frame.accent,
                "teal" => &mut frame.teal,
                "working" => &mut frame.working,
                "attention" => &mut frame.attention,
                "done" => &mut frame.done,
                "blocked" => &mut frame.blocked,
                "error" => &mut frame.error,
                _ => continue,
            };
            if let Some(rgb) = color
                .strip_prefix('#')
                .and_then(|s| u32::from_str_radix(s, 16).ok())
            {
                *role = rgb;
            }
        }
        frame
    }

    pub(super) fn activity(self, state: Option<AgentState>) -> (&'static str, u32) {
        match state {
            Some(AgentState::Working) => ("working", self.working),
            Some(AgentState::WaitingForInput) => ("waiting for input", self.attention),
            Some(AgentState::Done) => ("done", self.done),
            Some(AgentState::Blocked) => ("blocked", self.blocked),
            Some(AgentState::Error) => ("error", self.error),
            None => ("idle", self.muted),
        }
    }
}

pub(super) fn action(id: &'static str, c: Chrome) -> Stateful<Div> {
    div()
        .id(id)
        .h(XL)
        .px(SM)
        .gap(XS)
        .flex_none()
        .flex()
        .items_center()
        .rounded(RADIUS)
        .text_size(CAPTION)
        .text_color(rgb(c.muted))
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(c.selected)).text_color(rgb(c.ink)))
}

pub(super) fn button(label: &'static str, c: Chrome) -> Stateful<Div> {
    action(label, c).child(label)
}

struct Hint(SharedString);

impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let c = Chrome::DARK;
        div()
            .px(SM)
            .py(XS)
            .bg(rgb(c.selected))
            .border_1()
            .border_color(rgb(c.edge))
            .rounded(RADIUS)
            .text_size(CAPTION)
            .text_color(rgb(c.ink))
            .child(self.0.clone())
    }
}

pub(super) fn hint(text: impl Into<SharedString>, cx: &mut App) -> AnyView {
    cx.new(|_| Hint(text.into())).into()
}

// The base sixteen terminal slots are palette roles. Indexed 16–255 and
// explicit RGB remain wire colors, not application-theme overrides.
pub(super) const TERMINAL_INK: u32 = 0xcdd7ce;
pub(super) const TERMINAL_CURSOR: u32 = 0xcdd7ce;
pub(super) const ANSI: [u32; 16] = [
    0x29322d, 0xe68f93, 0x48db91, 0xdcbe73, 0x87b4e5, 0xbd85e8, 0x78c1bc, 0xcdd7ce, 0x87918c,
    0xffa0a5, 0x60eda7, 0xf5d583, 0xa6cefb, 0xd59dfc, 0x97d9cf, 0xf2f5f3,
];
