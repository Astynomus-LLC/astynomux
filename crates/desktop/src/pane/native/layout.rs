use astynomux_client::surface::{Extent, Layout, Region, UiKind, UiNode, UiPurpose, Wrap};
use gpui::{Div, FontWeight, Length, Pixels, Stateful, div, prelude::*, px, relative, rgb};

use crate::chrome::{
    CAPTION, Chrome, FAMILY, HAIR, LG, LINE, MD, MICRO, PANE_RADIUS, RADIUS, SM, XL, XS, XXS,
};

pub(super) type BoxNode = Stateful<Div>;
const C: Chrome = Chrome::DARK;

fn spacing(name: &str) -> Option<Pixels> {
    Some(match name {
        "none" | "0" => px(0.),
        "xs" => XXS,
        "sm" => XS,
        "md" => SM,
        "lg" => LG,
        "xl" => XL,
        _ => return None,
    })
}

fn extent(value: &Extent) -> Option<Length> {
    match value {
        Extent::Fraction(n) if (0.0..=1.0).contains(n) => Some(relative(*n as f32).into()),
        Extent::Named(s) if s == "full" => Some(relative(1.).into()),
        Extent::Named(s) if s == "auto" => Some(Length::Auto),
        Extent::Named(s) if s.ends_with("ch") => {
            // A character-column hint in a proportional desktop surface.
            s.strip_suffix("ch")?
                .parse::<f32>()
                .ok()
                .filter(|n| n.is_finite() && *n >= 0.)
                .map(|n| (crate::chrome::BODY * (0.6 * n)).into())
        }
        Extent::Named(s) => spacing(s).map(Into::into),
        _ => None,
    }
}

pub(super) fn hints(mut el: BoxNode, l: &Layout) -> BoxNode {
    if let Some(gap) = l.gap.as_deref().and_then(spacing) {
        el = el.gap(gap);
    }
    el = match l.align.as_deref() {
        Some("start") => el.items_start(),
        Some("center") => el.items_center(),
        Some("end") => el.items_end(),
        Some("baseline") => el.items_baseline(),
        Some("stretch") => {
            el.style().align_items = Some(gpui::AlignItems::Stretch);
            el
        }
        _ => el,
    };
    el = match l.justify.as_deref() {
        Some("start") => el.justify_start(),
        Some("center") => el.justify_center(),
        Some("end") => el.justify_end(),
        Some("between") => el.justify_between(),
        Some("around") => el.justify_around(),
        _ => el,
    };
    if let Some(n) = l.grow {
        el.style().flex_grow = Some(n.max(0.) as f32);
    }
    if let Some(n) = l.shrink {
        el.style().flex_shrink = Some(n.max(0.) as f32);
    }
    if let Some(v) = l.basis.as_ref().and_then(extent) {
        el = el.flex_basis(v);
    }
    if let Some(v) = l.min_width.as_ref().and_then(extent) {
        el = el.min_w(v);
    }
    if let Some(v) = l.min_height.as_ref().and_then(extent) {
        el = el.min_h(v);
    }
    if let Some(v) = l.max_width.as_ref().and_then(extent) {
        el = el.max_w(v);
    }
    if let Some(v) = l.max_height.as_ref().and_then(extent) {
        el = el.max_h(v);
    }
    el = match &l.wrap {
        Some(Wrap::Enabled(true)) => el.flex_wrap(),
        Some(Wrap::Enabled(false)) => el.flex_nowrap(),
        Some(Wrap::Mode(m)) if m == "none" => el.whitespace_nowrap(),
        Some(Wrap::Mode(_)) => el.whitespace_normal(),
        None => el,
    };
    if l.truncate.as_deref().is_some_and(|t| t != "none") {
        el = el.truncate();
    }
    if let Some(n) = l.lines.filter(|&n| n > 0) {
        el = el.line_clamp(n as usize);
    }
    el
}

pub(super) fn role(node: &UiNode, part: &str) -> bool {
    node.content
        .role
        .as_deref()
        .is_some_and(|r| r.split(['.', '-']).any(|s| s == part))
}

pub(super) fn tone(name: &str) -> Option<u32> {
    Some(match name {
        "danger" | "error" | "negative" | "removed" => C.error,
        "warning" | "attention" | "warn" => C.attention,
        "success" | "positive" | "added" => C.done,
        "accent" => C.accent,
        "info" | "link" => C.focus,
        "muted" | "dim" | "secondary" => C.muted,
        "subtle" | "faint" => C.faint,
        _ => return None,
    })
}

pub(super) fn frame(node: &UiNode, region: Region) -> BoxNode {
    use UiKind::*;
    let p = &node.content;
    let el = div().id(("tree-node", node.id)).min_w_0().flex();
    let mut el = match node.kind {
        Row | Status | ButtonGroup | Tabs | Segment => el
            .flex_row()
            .items_center()
            .gap(XS)
            .when(role(node, "welcome"), |row| row.max_w_full()),
        Divider => el.h(HAIR).bg(rgb(C.edge)),
        Spacer => el.h(p
            .layout
            .as_deref()
            .and_then(|l| l.size.as_deref())
            .and_then(spacing)
            .unwrap_or(SM)),
        Editor | Input => {
            el.flex_col()
                .flex_1()
                .min_h(if node.kind == Editor { LINE * 2. } else { LINE })
        }
        Code | Diff | TerminalText | Json | Shell | Rows => el
            .flex_col()
            .p(SM)
            .rounded(RADIUS)
            .font_family(FAMILY)
            .text_size(CAPTION)
            .bg(rgb(C.strip)),
        Card if role(node, "welcome") => el.flex_col().items_center().py(XL).gap(MD),
        Card if role(node, "user") => el
            .flex_col()
            .ml_auto()
            .max_w(relative(0.78))
            .bg(rgb(C.selected))
            .rounded(PANE_RADIUS)
            .px(MD)
            .py(SM),
        Card | Tool | Toast | Overlay => el
            .flex_col()
            .gap(XS)
            .rounded(PANE_RADIUS)
            .px(MD)
            .py(SM)
            .bg(rgb(C.surface)),
        Preferences => el
            .flex_col()
            .gap(MD)
            .bg(rgb(C.surface))
            .rounded(PANE_RADIUS)
            .p(LG)
            .border_1()
            .border_color(rgb(C.edge)),
        Section | Checklist | Agent | List | Table | Facts => el.flex_col().gap(XS),
        Badge | Button | Keys => el
            .flex_row()
            .items_center()
            .gap(XXS)
            .rounded(RADIUS)
            .px(XS)
            .py(XXS)
            .bg(rgb(C.selected))
            .text_size(CAPTION),
        Item => el.flex_col().gap(XXS).px(SM).py(XS).rounded(RADIUS),
        Chart => el
            .flex_col()
            .min_h(LG)
            .flex_grow()
            .ml(SM)
            .border_l_1()
            .border_b_1()
            .border_color(rgb(C.edge)),
        Meter => el
            .flex_col()
            .gap(XXS)
            .text_size(MICRO)
            .text_color(rgb(C.muted)),
        Picker => el.flex_col().min_h_0().w_full().gap(XS),
        _ => el.flex_col(),
    };
    el = match p.purpose {
        Some(UiPurpose::Composer) => el
            .gap(SM)
            .rounded(px(16.))
            .bg(rgb(C.surface))
            .border_1()
            .border_color(rgb(C.edge))
            .shadow_sm()
            .px(LG)
            .py(MD),
        Some(UiPurpose::ModelChip) => el
            .rounded(RADIUS)
            .bg(rgb(C.selected))
            .px(SM)
            .py(XXS)
            .text_size(CAPTION),
        Some(UiPurpose::EffortChip) => el.text_size(MICRO).text_color(rgb(C.accent)),
        Some(UiPurpose::Working) => el.text_color(rgb(C.focus)).text_size(CAPTION),
        Some(UiPurpose::Question | UiPurpose::Approval) => {
            el.border_l_2().border_color(rgb(C.attention)).pl(MD)
        }
        Some(UiPurpose::Submit | UiPurpose::Interrupt) => el.rounded_full().px(SM).py(XS),
        None => el,
    };
    if let Some(style) = p.style.as_deref() {
        for token in style.split_whitespace() {
            el = match token {
                "mono" | "code" => el.font_family(FAMILY),
                "strong" | "bold" => el.font_weight(FontWeight::BOLD),
                "em" | "italic" => el.italic(),
                other => match tone(other) {
                    Some(c) => el.text_color(rgb(c)),
                    None => el,
                },
            };
        }
    }
    if role(node, "wordmark") {
        el = el
            .text_size(px(28.))
            .line_height(px(32.))
            .font_weight(FontWeight::BOLD);
    }
    if role(node, "version") || role(node, "tip") || role(node, "usage") {
        el = el.text_size(MICRO).text_color(rgb(C.muted));
    }
    if role(node, "title") || role(node, "heading") {
        el = el.font_weight(FontWeight::SEMIBOLD);
    }
    if role(node, "thought") || role(node, "thinking") {
        el = el.text_color(rgb(C.muted));
    }
    if let Some(color) = p.tone.as_deref().and_then(tone) {
        el = el.text_color(rgb(color));
    }
    if region == Region::Main && node.kind == Markdown {
        el = el.py(XS);
    }
    if let Some(l) = p.layout.as_deref() {
        el = hints(el, l);
    }
    el
}
