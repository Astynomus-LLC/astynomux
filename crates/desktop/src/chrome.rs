//! Desktop metrics and the GPUI adapter for the shared client palette.
mod icons;

use astynomux_client::AgentState;
use astynomux_client::theme::FramePalette;
use gpui::{
    AnyView, App, Background, BoxShadow, Context, Div, Hsla, Pixels, Render, SharedString,
    Stateful, Window, div, linear_color_stop, linear_gradient, point, prelude::*, px, rgb,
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
pub(super) const TITLE: Pixels = px(22.);
pub(super) const DISPLAY: Pixels = px(48.);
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
pub(super) const RAIL: Pixels = px(44.);
pub(super) const SIDEBAR: Pixels = px(172.);
pub(super) const RADIUS: Pixels = px(7.);
pub(super) const PANE_RADIUS: Pixels = px(13.);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Chrome(pub(super) FramePalette);

impl std::ops::Deref for Chrome {
    type Target = FramePalette;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl gpui::Global for Chrome {}

impl Chrome {
    pub(super) const DARK: Self = Self(FramePalette::DARK);
    pub(super) const LIGHT: Self = Self(FramePalette::LIGHT);

    pub(crate) fn current(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or(Self::LIGHT)
    }
}

pub(crate) fn tint(role: u32, opacity: f32) -> Hsla {
    Hsla::from(rgb(role)).opacity(opacity)
}

pub(crate) fn hairline(c: Chrome) -> Hsla {
    tint(c.edge, 0.42)
}

/// A continuous light field across the window; transparent children share it
/// rather than restarting the gradient at every layout boundary.
pub(crate) fn backplate(c: Chrome) -> Background {
    let mist = Hsla::from(rgb(c.strip)).blend(tint(c.teal, 0.055));
    let sky = Hsla::from(rgb(c.canvas)).blend(tint(c.accent, 0.055));
    linear_gradient(
        125.,
        linear_color_stop(mist, 0.),
        linear_color_stop(sky, 1.),
    )
}

/// Two broad reflections *behind* the controls give clear surfaces something
/// to transmit. These are static analytic GPUI shadows, not captured pixels.
pub(crate) fn reflected_light(c: Chrome) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let width = bounds.size.width;
            let height = bounds.size.height;
            let radius = width.min(height) * 0.22;
            for (x, y, role, opacity) in [(0.87, 0.12, c.working, 0.16), (0.39, 0.94, c.teal, 0.12)]
            {
                let center = bounds.origin + point(width * x, height * y);
                window.paint_shadows(
                    gpui::Bounds::new(
                        center - point(radius, radius),
                        gpui::size(radius * 2., radius * 2.),
                    ),
                    radius.into(),
                    &[BoxShadow {
                        color: tint(role, opacity),
                        offset: point(px(0.), px(0.)),
                        blur_radius: radius * 0.75,
                        spread_radius: px(0.),
                    }],
                );
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// Transmit the backplate, not the text: pigment alpha applies to the fill
/// only. Popovers above text can replace the fill with an opaque surface.
pub(crate) fn glass(c: Chrome) -> Div {
    div()
        .rounded(PANE_RADIUS)
        .bg(linear_gradient(
            148.,
            linear_color_stop(tint(c.surface, 0.92), 0.),
            linear_color_stop(tint(c.surface, 0.43), 1.),
        ))
        .border_1()
        .border_color(tint(c.rail_ink, 0.22))
        .shadow(vec![BoxShadow {
            color: tint(c.rail, 0.19),
            offset: point(px(0.), px(5.)),
            blur_radius: px(15.),
            spread_radius: px(-4.),
        }])
}

/// Consent controls must remain legible even if a contributed theme deliberately
/// chooses indistinguishable foreground and background colors.
pub(super) struct TrustedChrome(pub(super) Chrome);

impl gpui::Global for TrustedChrome {}

impl TrustedChrome {
    pub(super) fn current(cx: &App) -> Chrome {
        cx.try_global::<Self>().map_or(Chrome::LIGHT, |c| c.0)
    }
}

pub(super) fn activity_dot(color: u32, filled: bool) -> Div {
    div()
        .flex_none()
        .size(DOT)
        .rounded_full()
        .border_1()
        .border_color(rgb(color))
        .when(filled, |dot| dot.bg(rgb(color)))
}

pub(super) fn status_chip(c: Chrome, state: AgentState) -> Div {
    let (label, color) = c.activity(Some(state));
    div()
        .debug_selector(|| format!("agent-chip:{label}"))
        .flex_none()
        .flex()
        .items_center()
        .gap(XS)
        .px(SM)
        .rounded_full()
        .bg(tint(color, 0.09))
        .text_color(rgb(color))
        .text_size(CAPTION)
        .child(activity_dot(color, true))
        .child(label)
}

pub(super) fn action(id: impl Into<gpui::ElementId>, c: Chrome) -> Stateful<Div> {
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Chrome::current(cx);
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
