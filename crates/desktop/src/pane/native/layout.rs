use std::{cell::LazyCell, sync::Arc};

use astynomux_client::surface::{Extent, Layout, Region, UiKind, UiNode, UiPurpose, Wrap};
use gpui::{
    AnyElement, App, Div, FontWeight, Length, Pixels, Refineable, Stateful, Window, div,
    prelude::*, px, relative, rgb,
};

use crate::chrome::{
    CAPTION, Chrome, FAMILY, HAIR, LG, LINE, MD, MICRO, PANE_RADIUS, RADIUS, SM, XL, XS, XXS,
};

pub(super) type BoxNode = Stateful<Div>;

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

fn extent(value: &Extent, ch: &impl Fn() -> Pixels) -> Option<Length> {
    match value {
        Extent::Fraction(n) if (0.0..=1.0).contains(n) => Some(relative(*n as f32).into()),
        Extent::Named(s) if s == "full" => Some(relative(1.).into()),
        Extent::Named(s) if s == "auto" => Some(Length::Auto),
        Extent::Named(s) if s.ends_with("ch") => s
            .strip_suffix("ch")?
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.)
            .map(|n| (ch() * n).into()),
        Extent::Named(s) => spacing(s).map(Into::into),
        _ => None,
    }
}

fn hints(mut el: BoxNode, l: &Layout) -> BoxNode {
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
    el = match &l.wrap {
        Some(Wrap::Enabled(true)) => el.flex_wrap(),
        Some(Wrap::Enabled(false)) => el.flex_nowrap(),
        Some(Wrap::Mode(m)) if m == "none" => el.whitespace_nowrap(),
        Some(Wrap::Mode(_)) => el.whitespace_normal().min_w_0().max_w_full(),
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

/// Inline controls move as units when the row is full. Prose with a soft-wrap
/// hint instead takes the remaining space next to its siblings and wraps there.
pub(super) fn flow(
    el: BoxNode,
    node: &UiNode,
    parent: Option<&UiNode>,
    tree: &astynomux_client::surface::UiTree,
) -> BoxNode {
    let l = node.content.layout.as_deref();
    if node.kind == UiKind::Row
        && l.is_none_or(|l| l.wrap.is_none())
        && super::node::children(tree, node).any(|ch| {
            matches!(ch.kind, UiKind::Markdown | UiKind::Input | UiKind::Editor)
                || matches!(ch.content.layout.as_deref().and_then(|l| l.wrap.as_ref()), Some(Wrap::Mode(w)) if w != "none")
        })
    {
        return el.flex_nowrap().min_w_0().max_w_full();
    }
    // Peer columns keep their natural bases. Share leftover row width instead
    // of bunching all their headings at the start of a wide pane.
    if node.kind == UiKind::Column
        && l.is_none_or(|l| l.grow.is_none())
        && parent.is_some_and(|p| {
            p.kind == UiKind::Row
                && matches!(
                    p.content.layout.as_deref().and_then(|l| l.wrap.as_ref()),
                    Some(Wrap::Enabled(true))
                )
        })
    {
        return el.flex_grow();
    }
    el
}

// Only font-relative dimensions need a window. Resolve them during layout,
// after ancestor text styles are on GPUI's stack, not while walking the tree.
#[derive(IntoElement)]
struct SizedNode {
    el: BoxNode,
    node: Arc<UiNode>,
}

impl RenderOnce for SizedNode {
    fn render(mut self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let l = self.node.content.layout.as_deref().unwrap();
        let style = self.el.text_style().as_ref();
        let ch = LazyCell::new(|| {
            let mut font = window.text_style();
            if let Some(style) = style {
                font.refine(style);
            }
            let size = font.font_size.to_pixels(window.rem_size());
            window
                .text_system()
                .shape_line("0".into(), size, &[font.to_run(1)], None)
                .width
        });
        let dim = |e: &Option<Extent>| e.as_ref().and_then(|v| extent(v, &|| *ch));
        let (basis, min_w, min_h, max_w, max_h) = (
            dim(&l.basis),
            dim(&l.min_width),
            dim(&l.min_height),
            dim(&l.max_width),
            dim(&l.max_height),
        );
        self.el
            .when_some(basis, |d, v| d.flex_basis(v))
            .when_some(min_w, |d, v| d.min_w(v))
            .when_some(min_h, |d, v| d.min_h(v))
            .when_some(max_w, |d, v| d.max_w(v))
            .when_some(max_h, |d, v| d.max_h(v))
    }
}

pub(super) fn finish(
    el: BoxNode,
    node: &UiNode,
    tree: &astynomux_client::surface::UiTree,
) -> AnyElement {
    if node.content.layout.as_deref().is_some_and(|l| {
        l.basis.is_some()
            || l.min_width.is_some()
            || l.max_width.is_some()
            || l.min_height.is_some()
            || l.max_height.is_some()
    }) {
        SizedNode {
            el,
            node: tree.nodes[&node.id].clone(),
        }
        .into_any_element()
    } else {
        el.into_any_element()
    }
}

pub(super) fn role(node: &UiNode, part: &str) -> bool {
    node.content
        .role
        .as_deref()
        .is_some_and(|r| r.split(['.', '-']).any(|s| s == part))
}

pub(super) fn tone(name: &str, palette: Chrome) -> Option<u32> {
    Some(match name {
        "danger" | "error" | "negative" | "removed" => palette.error,
        "warning" | "attention" | "warn" => palette.attention,
        "success" | "positive" | "added" => palette.done,
        "accent" => palette.accent,
        "info" | "link" => palette.focus,
        "muted" | "dim" | "secondary" => palette.muted,
        "subtle" | "faint" => palette.faint,
        _ => return None,
    })
}

pub(super) fn frame(node: &UiNode, region: Region, palette: Chrome) -> BoxNode {
    use UiKind::*;
    let p = &node.content;
    // Keep flex's intrinsic minimum. A zero minimum on every descendant
    // lets even an icon or a one-word action be assigned a sliver of a row.
    let el = div().id(("tree-node", node.id)).flex();
    let mut el = match node.kind {
        Row | Status | ButtonGroup | Tabs | Segment => el
            .flex_row()
            .flex_wrap()
            .whitespace_nowrap()
            .items_start()
            .gap(XS)
            .when(role(node, "welcome"), |row| row.max_w_full()),
        Divider => el.h(HAIR).bg(rgb(palette.edge)),
        Spacer => el.h(p
            .layout
            .as_deref()
            .and_then(|l| l.size.as_deref())
            .and_then(spacing)
            .unwrap_or(SM)),
        Icon | Effort | Elapsed | Rate => el.whitespace_nowrap().flex_shrink_0(),
        Editor | Input => el
            .flex_col()
            .min_w_0()
            .whitespace_normal()
            .flex_1()
            .min_h(if node.kind == Editor { LINE * 2. } else { LINE }),
        Code | Diff | TerminalText | Json | Shell | Rows => el
            .flex_col()
            .whitespace_normal()
            .p(SM)
            .rounded(RADIUS)
            .font_family(FAMILY)
            .text_size(CAPTION)
            .bg(rgb(palette.strip)),
        Card if role(node, "welcome") => el.flex_col().items_center().py(XL).gap(MD),
        Card if role(node, "user") => el
            .flex_col()
            .ml_auto()
            .max_w(relative(0.78))
            .bg(rgb(palette.selected))
            .rounded(PANE_RADIUS)
            .px(MD)
            .py(SM),
        Card | Tool | Toast | Overlay => el
            .flex_col()
            .gap(XS)
            .rounded(PANE_RADIUS)
            .px(MD)
            .py(SM)
            .bg(rgb(palette.surface)),
        Preferences => el
            .flex_col()
            .gap(MD)
            .bg(rgb(palette.surface))
            .rounded(PANE_RADIUS)
            .p(LG)
            .border_1()
            .border_color(rgb(palette.edge)),
        Section | Checklist | Agent | List | Table | Facts => el.flex_col().gap(XS),
        Badge | Button | Keys => el
            .flex_row()
            .whitespace_nowrap()
            .flex_shrink_0()
            .items_center()
            .gap(XXS)
            .rounded(RADIUS)
            .px(XS)
            .py(XXS)
            .bg(rgb(palette.selected))
            .text_size(CAPTION),
        Item => el.flex_col().gap(XXS).px(SM).py(XS).rounded(RADIUS),
        Chart => el
            .flex_col()
            .min_h(LG)
            .flex_grow()
            .ml(SM)
            .border_l_1()
            .border_b_1()
            .border_color(rgb(palette.edge)),
        Meter => el
            .flex_col()
            .gap(XXS)
            .text_size(MICRO)
            .text_color(rgb(palette.muted)),
        Picker => el.flex_col().min_h_0().w_full().gap(XS),
        Markdown | EditableDocument => el.flex_col().min_w_0().whitespace_normal(),
        _ => el.flex_col(),
    };
    el = match p.purpose {
        Some(UiPurpose::Composer) => el
            .gap(SM)
            .rounded(px(16.))
            .bg(rgb(palette.surface))
            .border_1()
            .border_color(rgb(palette.edge))
            .shadow_sm()
            .px(LG)
            .py(MD),
        Some(UiPurpose::ModelChip) => el
            .rounded(RADIUS)
            .bg(rgb(palette.selected))
            .px(SM)
            .py(XXS)
            .text_size(CAPTION),
        Some(UiPurpose::EffortChip) => el.text_size(MICRO).text_color(rgb(palette.accent)),
        Some(UiPurpose::Working) => el.text_color(rgb(palette.focus)).text_size(CAPTION),
        Some(UiPurpose::Question | UiPurpose::Approval) => {
            el.border_l_2().border_color(rgb(palette.attention)).pl(MD)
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
                other => match tone(other, palette) {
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
        el = el.text_size(MICRO).text_color(rgb(palette.muted));
    }
    if role(node, "title") || role(node, "heading") {
        el = el.font_weight(FontWeight::SEMIBOLD);
    }
    if role(node, "thought") || role(node, "thinking") {
        el = el.text_color(rgb(palette.muted));
    }
    if let Some(color) = p.tone.as_deref().and_then(|name| tone(name, palette)) {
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

#[cfg(test)]
mod tests;
