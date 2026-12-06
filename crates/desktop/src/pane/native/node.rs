use astynomux_client::surface::{Choice, Region, TreeInput, UiKind, UiNode, UiTree};
use gpui::{
    AnyElement, Context, Div, FontWeight, SharedString, div, prelude::*, px, relative, rgb,
};

use super::{
    TerminalPane,
    layout::{self, BoxNode},
    picker, text,
};
use crate::chrome::{
    CAPTION, Chrome, FAMILY, Icon, MD, MICRO, PANE_RADIUS, RADIUS, SM, XXS, hint, icon,
};

pub(super) fn children<'a>(
    tree: &'a UiTree,
    parent: &'a UiNode,
) -> impl Iterator<Item = &'a UiNode> {
    parent
        .children
        .iter()
        .filter_map(|id| tree.nodes.get(id).map(AsRef::as_ref))
        .filter(|n| {
            n.content.hidden != Some(true)
                && (parent.content.collapsed != Some(true)
                    && !parent
                        .content
                        .layout
                        .as_deref()
                        .is_some_and(|l| l.folded == Some(true))
                    || parent.content.heading_child == Some(n.id))
        })
}

fn button(
    el: BoxNode,
    tree: u64,
    node: u64,
    input: TreeInput,
    cx: &Context<TerminalPane>,
) -> BoxNode {
    let palette = crate::chrome::TrustedChrome::current(cx);
    el.cursor_pointer()
        .hover(move |s| s.bg(rgb(palette.selected)))
        .on_click(cx.listener(move |pane, _, window, cx| {
            cx.stop_propagation();
            pane.tree_input(tree, node, input.clone(), window, cx);
        }))
}

fn gesture(node: &UiNode, parent: Option<&UiNode>) -> Option<(u64, TreeInput)> {
    if node.kind == UiKind::Item
        && let Some(list) = parent.filter(|p| p.kind == UiKind::List)
    {
        let item = node.id.to_string();
        return Some((
            list.id,
            if list.content.selected_child == Some(node.id) {
                TreeInput::Activate { item }
            } else {
                TreeInput::Select { item }
            },
        ));
    }
    if node
        .content
        .click
        .as_deref()
        .is_some_and(|a| !matches!(a, "" | "open" | "copy" | "zoom" | "annotate"))
    {
        return Some((node.id, TreeInput::Click));
    }
    (node.content.editor.is_some() || node.kind == UiKind::Preferences)
        .then_some((node.id, TreeInput::Focus))
}

pub(super) fn render(
    tree: &UiTree,
    node: &UiNode,
    parent: Option<&UiNode>,
    region: Region,
    inherited: bool,
    cx: &mut Context<TerminalPane>,
) -> AnyElement {
    let palette = crate::chrome::TrustedChrome::current(cx);
    let p = &node.content;
    let enabled = inherited && p.disabled != Some(true);
    let focused = enabled && tree.focus == Some(node.id);
    let mut el = layout::flow(layout::frame(node, region, palette), node, parent, tree);
    if node.kind == UiKind::Item
        && parent.is_some_and(|list| list.content.selected_child == Some(node.id))
    {
        el = el
            .bg(rgb(palette.selected))
            .border_l_2()
            .border_color(rgb(palette.focus));
    }
    if focused && p.editor.is_none() && node.kind != UiKind::Picker {
        el = el.border_1().border_color(rgb(palette.focus));
    }
    if node.kind != UiKind::Picker {
        el = content(el, tree.id, node, focused, enabled, cx);
    }
    let aside = p
        .picker
        .as_deref()
        .is_some_and(|p| p.chrome.preview.as_deref() == Some("aside"))
        && children(tree, node).next().is_some();
    if aside {
        let preview = div()
            .min_w_0()
            .flex_grow()
            .flex_basis(px(176.))
            .rounded(PANE_RADIUS)
            .bg(rgb(palette.surface))
            .border_1()
            .border_color(rgb(palette.edge))
            .p(MD)
            .flex()
            .flex_col()
            .gap(SM)
            .children(
                children(tree, node).map(|ch| render(tree, ch, Some(node), region, enabled, cx)),
            );
        let controls = div()
            .min_w_0()
            .flex_grow()
            .flex_basis(px(340.))
            .child(picker::render(tree.id, node, focused, enabled, cx));
        el = el
            .flex_row()
            .flex_wrap()
            .gap(SM)
            .child(controls)
            .child(preview);
    } else {
        for ch in children(tree, node) {
            el = el.child(render(tree, ch, Some(node), region, enabled, cx));
        }
        if node.kind == UiKind::Picker {
            el = el.child(picker::render(tree.id, node, focused, enabled, cx));
        }
    }
    if node.kind == UiKind::Preferences
        && p.rows.is_none()
        && p.table.is_none()
        && p.choices.is_none()
        && children(tree, node).all(|ch| preview_only(tree, ch))
    {
        el = el.child(secondary(
            palette,
            "The application hasn’t shared settings rows in this view.",
        ));
    }
    if p.disabled == Some(true) {
        el = el.opacity(0.52).on_click(|_, _, cx| cx.stop_propagation());
    } else if enabled && let Some((target, input)) = gesture(node, parent) {
        el = button(el, tree.id, target, input, cx);
    }
    if let Some(title) = p
        .title
        .as_deref()
        .or(p.accessible_name.as_deref())
        .filter(|s| !s.is_empty())
    {
        let title: SharedString = title.to_owned().into();
        el = el.tooltip(move |_, cx| hint(title.clone(), cx));
    }
    layout::finish(el, node, tree)
}

fn preview_only(tree: &UiTree, n: &UiNode) -> bool {
    match n.kind {
        UiKind::Status | UiKind::Segment | UiKind::Input => true,
        UiKind::Column | UiKind::Row if n.content.label.is_none() && n.content.text.is_none() => {
            children(tree, n).all(|ch| preview_only(tree, ch))
        }
        _ => false,
    }
}

fn secondary(palette: Chrome, s: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .text_size(CAPTION)
        .text_color(rgb(palette.muted))
        .child(s.into())
}

fn key_name(k: &str) -> &str {
    match k {
        "enter" | "return" => "↵",
        "escape" | "esc" => "Esc",
        "tab" => "⇥",
        "up" => "↑",
        "down" => "↓",
        "left" => "←",
        "right" => "→",
        _ => k,
    }
}

fn content(
    mut el: BoxNode,
    tree: u64,
    node: &UiNode,
    focused: bool,
    enabled: bool,
    cx: &Context<TerminalPane>,
) -> BoxNode {
    use UiKind::*;
    let palette = crate::chrome::TrustedChrome::current(cx);
    let p = &node.content;
    let logo = node.kind == Image && layout::role(node, "logo");
    let has_label = p.label.as_deref().is_some_and(|s| !s.is_empty())
        || p.label_spans.as_ref().is_some_and(|s| !s.is_empty());
    if logo {
        // A remote image is not a resource. Use an inert local mark, exposing
        // the supplied alternative text without drawing the wordmark twice.
        el = el.child(icon(crate::chrome::Icon::Agent, palette.accent).size(px(34.)));
        if let Some(label) = p
            .label
            .as_ref()
            .filter(|_| p.title.is_none() && p.accessible_name.is_none())
        {
            let label: SharedString = label.clone().into();
            el = el.tooltip(move |_, cx| hint(label.clone(), cx));
        }
    } else {
        if let Some(icon_name) = p.icon.as_deref() {
            el = el.child(symbol(icon_name, palette));
        }
        if let Some(label) = text::rich(palette, p.label.as_deref(), p.label_spans.as_deref(), None)
        {
            el = el.child(label);
        }
    }
    // Titles on controls are help text, often including shortcuts. Show them
    // inline only when there is no better label, or as an actual card heading.
    let heading = matches!(
        node.kind,
        Card | Section | Tool | Overlay | Toast | Agent | Attachment | Preferences
    ) && p.heading_child.is_none();
    let untitled_leaf = node.children.is_empty()
        && !has_label
        && p.text.is_none()
        && p.editor.is_none()
        && p.keys.is_none()
        && p.icon.is_none()
        && !matches!(node.kind, Effort | Meter | Progress | Spacer | Divider);
    if (heading || untitled_leaf)
        && !has_label
        && let Some(title) = p.title.as_ref().or(p.accessible_name.as_ref())
    {
        el = el.child(div().font_weight(FontWeight::SEMIBOLD).child(title.clone()));
    }
    if let Some(editor) = p.editor.as_deref() {
        el = el.child(text::editor(palette, node, editor, focused));
    } else if let Some(body) = text::rich(
        palette,
        p.text.as_deref(),
        p.spans.as_deref(),
        p.marks.as_deref(),
    ) {
        el = el.child(body);
    }
    if let Some(target) = &p.target {
        el = el.child(div().font_family(FAMILY).child(target.clone()));
    }
    if let Some(path) = &p.path {
        el = el.child(secondary(palette, path.clone()).font_family(FAMILY));
    }
    if let Some(link) = &p.link
        && !has_label
        && p.text.is_none()
    {
        el = el.child(secondary(palette, link.clone()));
    }
    if let Some(keys) = &p.keys {
        for key in keys {
            el = el.child(secondary(palette, key_name(key).to_owned()).text_size(MICRO));
        }
    }
    match node.kind {
        Spinner | Shimmer => el = el.child(div().size(px(7.)).rounded_full().bg(rgb(palette.teal))),
        Effort if !has_label => {
            if let Some(level) = &p.style {
                el = el.child(level.clone());
            }
        }
        Meter | Progress => {
            let mut track = div()
                .relative()
                .min_w(MD)
                .w_full()
                .h(XXS)
                .bg(rgb(palette.edge))
                .rounded_full();
            if let Some(value) = p.meter {
                if (0.0..=1.0).contains(&value) {
                    track = track.child(
                        div()
                            .h_full()
                            .w(relative(value as f32))
                            .bg(rgb(palette.teal)),
                    );
                }
                if !has_label && p.text.is_none() {
                    let value = if (0.0..=1.0).contains(&value) && p.unit.is_none() {
                        format!("{:.0}%", value * 100.)
                    } else {
                        format!("{value}{}", p.unit.as_deref().unwrap_or_default())
                    };
                    el = el.child(secondary(palette, value).text_size(MICRO));
                }
            }
            el = el.child(track);
        }
        Rate => {
            if let Some(n) = p.meter {
                el = el.child(format!("{n}{}", p.unit.as_deref().unwrap_or_default()));
            }
        }
        _ => (),
    }
    if let Some(ms) = p.duration_ms.or(p.age_ms) {
        el = el.child(secondary(palette, format!("{:.1} s", ms as f64 / 1000.)).text_size(MICRO));
    }
    for s in [&p.status, &p.detail, &p.note]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
    {
        el = el.child(secondary(palette, s.clone()));
    }
    if let Some(rows) = &p.rows {
        for row in rows {
            let mut line = div().flex().gap(SM).min_w_0();
            for cell in row {
                line = line.child(div().min_w_0().child(cell.clone()));
            }
            el = el.child(line);
        }
    }
    if let Some(table) = &p.table {
        let positions: std::collections::HashMap<_, _> = table
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| (column.id.as_str(), index))
            .collect();
        let fraction = 1. / table.columns.len().max(1) as f32;
        let cell = |s: &str| {
            div()
                .min_w_0()
                .w(relative(fraction))
                .pr(SM)
                .child(s.to_owned())
        };
        el = el.child(
            div()
                .flex()
                .font_weight(FontWeight::SEMIBOLD)
                .children(table.columns.iter().map(|c| cell(&c.label))),
        );
        for row in &table.rows {
            // Lay out only the supplied cells, grouping any skipped columns
            // into one spacer. A sparse table must not cost rows × columns.
            let mut cells = Vec::with_capacity(row.cells.len());
            let mut extra = Vec::new();
            for (key, value) in &row.cells {
                if let Some(&index) = positions.get(key.as_str()) {
                    cells.push((index, value));
                } else {
                    extra.push((key, value));
                }
            }
            cells.sort_unstable_by_key(|&(index, _)| index);
            let mut line = div().flex().min_h(super::LINE);
            let mut next = 0;
            for (index, value) in cells {
                if index > next {
                    line = line.child(div().w(relative((index - next) as f32 * fraction)));
                }
                line = line.child(cell(value));
                next = index + 1;
            }
            el = el.child(line);
            for (key, value) in extra {
                el = el.child(
                    div()
                        .flex()
                        .gap(SM)
                        .child(secondary(palette, key.clone()))
                        .child(value.clone()),
                );
            }
        }
    }
    if let Some(choices) = &p.choices {
        for c in choices {
            el = el.child(choice(tree, node, c, enabled, cx));
        }
    }
    el
}

fn choice(
    tree: u64,
    node: &UiNode,
    c: &Choice,
    enabled: bool,
    cx: &Context<TerminalPane>,
) -> AnyElement {
    let palette = crate::chrome::TrustedChrome::current(cx);
    let active = node.content.active.as_ref() == Some(&c.id);
    let mut el = div()
        .id(SharedString::from(c.id.clone()))
        .min_w_0()
        .px(SM)
        .py(XXS)
        .rounded(RADIUS)
        .when(active, |d| {
            d.bg(rgb(palette.selected)).text_color(rgb(palette.focus))
        });
    if let Some(label) = text::rich(palette, Some(&c.label), c.info.spans.as_deref(), None) {
        el = el.child(label);
    }
    if let Some(detail) = &c.info.detail {
        el = el.child(secondary(palette, detail.clone()));
    }
    if c.info.disabled == Some(true) {
        el = el.opacity(0.5).on_click(|_, _, cx| cx.stop_propagation());
    } else if enabled && matches!(node.kind, UiKind::Tabs | UiKind::Chart) {
        let item = c.id.clone();
        let gesture = if active && node.kind == UiKind::Tabs {
            TreeInput::Activate { item }
        } else {
            TreeInput::Select { item }
        };
        el = button(el, tree, node.id, gesture, cx);
    }
    el.into_any_element()
}

fn symbol(name: &str, palette: Chrome) -> gpui::Svg {
    let glyph = match name {
        "chev" | "chevron-down" => Icon::ChevronDown,
        "folder" | "scratch-folder" => Icon::Folder,
        "file" => Icon::File,
        "copy" => Icon::Copy,
        "edit" => Icon::Edit,
        "cpu" | "model" => Icon::Agent,
        "context" => Icon::Monitor,
        "search" => Icon::Search,
        "clock" | "history" => Icon::Clock,
        "terminal" => Icon::Terminal,
        "close" => Icon::Close,
        "settings" | "gear" => Icon::Settings,
        "lightbulb" => Icon::Lightbulb,
        "users" | "agents" => Icon::Users,
        // A descriptor is not a label or a glyph in the inherited font.
        // Reserve the normal hit target without painting an unknown symbol.
        _ => return gpui::svg().size(crate::chrome::ICON).flex_none(),
    };
    icon(glyph, palette.muted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_client::surface::Presentation;

    fn node(id: u64, kind: UiKind) -> UiNode {
        UiNode {
            id,
            kind,
            children: Vec::new(),
            settled: false,
            content: Presentation::default(),
        }
    }

    #[gpui::test]
    fn message_action_icons_and_unknown_descriptors_occupy_one_icon_slot(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AvailableSpace::MaxContent, size};

        let space = size(MaxContent, MaxContent);
        cx.add_empty_window()
            .draw(Default::default(), space, |window, cx| {
                let slot = size(crate::chrome::ICON, crate::chrome::ICON);
                for name in ["copy", "edit", "unavailable-provider-icon", "\u{f013}"] {
                    assert_eq!(
                        symbol(name, crate::chrome::TrustedChrome::current(cx))
                            .into_any_element()
                            .layout_as_root(space, window, cx),
                        slot,
                        "{name}"
                    );
                }
                gpui::Empty
            });
    }

    #[test]
    fn list_gestures_name_the_parent_and_only_commit_a_highlighted_item() {
        let mut list = node(49, UiKind::List);
        let item = node(23, UiKind::Item);
        assert_eq!(
            gesture(&item, Some(&list)),
            Some((49, TreeInput::Select { item: "23".into() }))
        );
        list.content.selected_child = Some(23);
        assert_eq!(
            gesture(&item, Some(&list)),
            Some((49, TreeInput::Activate { item: "23".into() }))
        );
    }
}
