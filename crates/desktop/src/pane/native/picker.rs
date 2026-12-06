use std::sync::{Arc, Weak};

use astynomux_client::surface::{self, Choice, PickerChrome, PickerEntry, PickerState, TreeInput};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, FontWeight, Pixels, ScrollStrategy, SharedString,
    Stateful, UniformList, UniformListScrollHandle, WeakEntity, Window, div, prelude::*, px, rgb,
    uniform_list,
};

use crate::{
    chrome::{BODY, CAPTION, Chrome, HAIR, Icon, LINE, MICRO, RADIUS, ROW, SM, XS, hint, icon},
    pane::TerminalPane,
};

const ENTRY_HEIGHT: Pixels = px(32.);

#[derive(Clone)]
struct Target {
    tree: u64,
    node: u64,
    pane: WeakEntity<TerminalPane>,
    palette: Chrome,
}

impl Target {
    fn on_click(
        &self,
        button: Stateful<Div>,
        input: impl Fn() -> TreeInput + 'static,
    ) -> Stateful<Div> {
        self.on_mouse_click(button, move |count| (count == 1).then(&input))
    }

    fn on_mouse_click(
        &self,
        button: Stateful<Div>,
        input: impl Fn(usize) -> Option<TreeInput> + 'static,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let target = self.clone();
        button
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(palette.selected)).text_color(rgb(palette.ink)))
            .on_click(move |click, window, cx| {
                if matches!(click, ClickEvent::Mouse(_)) && click.standard_click() {
                    cx.stop_propagation();
                    if let Some(input) = input(click.click_count()) {
                        let _ = target.pane.update(cx, |pane, cx| {
                            pane.tree_input(target.tree, target.node, input, window, cx);
                        });
                    }
                }
            })
    }
}

fn caption(text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(CAPTION)
        .text_color(rgb(color))
        .child(text.into())
}

fn key_hint(palette: Chrome, keys: &[String]) -> Div {
    caption(keys.join("+"), palette.muted)
        .flex_none()
        .px(XS)
        .rounded(XS)
        .bg(rgb(palette.canvas))
        .text_size(MICRO)
}

// Picker cursor positions, like editor offsets, are UTF-16 units, not UTF-8 bytes.
// Never split a Rust scalar, including if a producer cursor bisects a surrogate pair.
fn cursor_byte(text: &str, cursor: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > cursor {
            return byte;
        }
    }
    text.len()
}

fn search(palette: Chrome, chrome: &PickerChrome, focused: bool, enabled: bool) -> Div {
    let query = chrome.query.as_deref().unwrap_or_default();
    let mut field = div()
        .w_full()
        .min_w_0()
        .h(ROW)
        .flex_none()
        .px(SM)
        .flex()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .border_b_1()
        .border_color(rgb(if focused && enabled {
            palette.focus
        } else {
            palette.edge
        }))
        .child(div().pr(SM).child(icon(Icon::Search, palette.faint)));
    if let Some(cursor) = chrome.cursor.filter(|_| enabled) {
        let (before, after) = query.split_at(cursor_byte(query, cursor));
        if !before.is_empty() {
            field = field.child(div().min_w_0().truncate().child(before.to_owned()));
        }
        field = field.child(div().w(HAIR).h(LINE).flex_none().bg(rgb(palette.focus)));
        if !after.is_empty() {
            field = field.child(div().min_w_0().truncate().child(after.to_owned()));
        }
    } else if !query.is_empty() {
        field = field.child(div().min_w_0().truncate().child(query.to_owned()));
    }
    if query.is_empty()
        && let Some(placeholder) = &chrome.placeholder
    {
        field = field.child(caption(placeholder.clone(), palette.faint));
    }
    if let Some(total) = chrome.total {
        field = field.child(div().flex_1()).child(
            caption(
                match &chrome.noun {
                    Some(noun) => format!("{total} {noun}"),
                    None => total.to_string(),
                },
                palette.faint,
            )
            .pl(XS)
            .flex_none()
            .text_size(MICRO),
        );
    }
    field
}

// A local, inert provider monogram. The descriptor is never interpreted as an asset URL.
fn provider_mark(palette: Chrome, choice: &Choice) -> Option<Div> {
    let provider = choice.info.icon.as_deref()?.strip_prefix("provider:")?;
    let mut letters = provider.chars();
    let mut text = letters.next()?.to_uppercase().to_string();
    text.extend(letters.take(1));
    Some(
        div()
            .w(px(24.))
            .flex_none()
            .text_center()
            .whitespace_nowrap()
            .text_size(MICRO)
            .text_color(rgb(palette.teal))
            .child(text)
            .rounded(XS)
            .bg(rgb(palette.selected)),
    )
}

// None is an advertised named action, not a scope/tab/level with a missing value.
fn control(
    target: &Target,
    category: Option<&'static str>,
    choice: &Choice,
    active: bool,
    enabled: bool,
    rail: bool,
) -> Stateful<Div> {
    let palette = target.palette;
    let enabled = enabled && choice.info.disabled != Some(true);
    let id = SharedString::from(choice.id.clone());
    let button = div()
        .id(id.clone())
        .h(px(24.))
        .min_w_0()
        .px(XS)
        .gap(XS)
        .flex()
        .items_center()
        .rounded(RADIUS)
        .border_1()
        .border_color(rgb(if active { palette.focus } else { palette.edge }))
        .when(active, |d| d.bg(rgb(palette.selected)))
        .text_size(CAPTION)
        .text_color(rgb(if !enabled {
            palette.faint
        } else if active {
            palette.ink
        } else {
            palette.muted
        }))
        .when(rail, |d| {
            d.w_full()
                .h(ENTRY_HEIGHT)
                .gap_0()
                .flex_col()
                .justify_center()
        })
        .child(if rail {
            provider_mark(palette, choice).unwrap_or_else(|| {
                if choice.info.icon.as_deref() == Some("users") {
                    div().child(icon(Icon::Users, palette.muted))
                } else {
                    caption(choice.label.clone(), palette.muted)
                        .w_full()
                        .text_center()
                }
            })
        } else {
            div().min_w_0().truncate().child(choice.label.clone())
        })
        .when_some(choice.info.count.filter(|_| !rail), |d, n| {
            d.child(caption(n.to_string(), palette.faint))
        })
        .when_some(choice.info.keys.as_deref().filter(|_| !rail), |d, keys| {
            d.child(key_hint(palette, keys))
        })
        .when(rail || choice.info.reason.is_some(), |d| {
            let mut text = choice.label.clone();
            if let Some(count) = choice.info.count {
                text.push_str(&format!(" · {count}"));
            }
            if rail && let Some(keys) = &choice.info.keys {
                text.push_str(" · ");
                text.push_str(&keys.join("+"));
            }
            if let Some(reason) = &choice.info.reason {
                text.push_str(" · ");
                text.push_str(reason);
            }
            d.tooltip(move |_, cx| hint(text.clone(), cx))
        });
    if !enabled {
        return button;
    }
    target.on_click(button, move || match category {
        Some(action) => TreeInput::PickerAction {
            action: action.into(),
            value: Some(id.to_string()),
        },
        None => TreeInput::PickerAction {
            action: id.to_string(),
            value: None,
        },
    })
}

fn control_strip(
    target: &Target,
    category: Option<&'static str>,
    heading: Option<&str>,
    choices: &[Choice],
    active: Option<&str>,
    enabled: bool,
    rail: bool,
) -> Stateful<Div> {
    let palette = target.palette;
    div()
        .id(category.unwrap_or("actions"))
        .w_full()
        .min_w_0()
        .flex_none()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(XS)
        .when(rail, |d| d.flex_col())
        .when_some(heading, |d, title| {
            d.child(caption(title.to_owned(), palette.muted).pr(XS))
        })
        .children(choices.iter().map(|choice| {
            let active = if category.is_some() {
                Some(choice.id.as_str()) == active
            } else {
                choice.info.on == Some(true)
            };
            control(target, category, choice, active, enabled, rail)
        }))
}

fn row_hint(choice: &Choice) -> String {
    let mut text = choice.info.title.as_ref().unwrap_or(&choice.label).clone();
    if let Some(facts) = &choice.info.facts {
        for (key, value) in facts {
            text.push_str(&format!(" · {key}: {value}"));
        }
    }
    if let Some(badges) = &choice.info.badges {
        for badge in badges {
            text.push_str(" · ");
            text.push_str(badge);
        }
    }
    text
}

fn row_gesture(id: &str, highlighted: bool, count: usize) -> Option<TreeInput> {
    match count {
        1 if !highlighted => Some(TreeInput::Select {
            item: id.to_owned(),
        }),
        2 => Some(TreeInput::Activate {
            item: id.to_owned(),
        }),
        _ => None,
    }
}

fn row(
    target: &Target,
    ix: usize,
    choice: &Arc<Choice>,
    selected: bool,
    current: bool,
    enabled: bool,
) -> Stateful<Div> {
    let palette = target.palette;
    let enabled = enabled && choice.info.disabled != Some(true);
    let detail = choice.info.reason.as_ref().or(choice.info.detail.as_ref());
    let badges = choice.info.badges.as_deref().unwrap_or_default();
    let name = div()
        .min_w_0()
        .when(badges.is_empty(), |d| d.flex_1())
        .when(!badges.is_empty(), |d| d.max_w(gpui::relative(0.6)))
        .line_height(px(15.))
        .flex()
        .flex_col()
        .child(div().min_w_0().truncate().child(choice.label.clone()))
        .when_some(detail, |d, detail| {
            d.child(caption(detail.clone(), palette.muted).text_size(MICRO))
        });
    let button = div()
        // An order may repeat the same opaque choice in different groups. Include its
        // ID as well as the slot so a reorder can't retarget an in-flight mouse press.
        .id((SharedString::from(choice.id.clone()), ix))
        .w_full()
        .min_w_0()
        .h(ENTRY_HEIGHT)
        .flex()
        .items_center()
        .gap(SM)
        .px(SM)
        .border_l_2()
        .border_color(rgb(if selected {
            palette.focus
        } else {
            palette.surface
        }))
        .rounded(RADIUS)
        .when(selected, |d| d.bg(rgb(palette.selected)))
        .text_color(rgb(if enabled { palette.ink } else { palette.faint }))
        .children(provider_mark(palette, choice))
        .child(name)
        .when(!badges.is_empty(), |d| {
            d.child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(XS)
                    .overflow_hidden()
                    .children(badges.iter().take(4).map(|badge| {
                        caption(badge.clone(), palette.muted)
                            .flex_none()
                            .text_size(MICRO)
                            .px(XS)
                            .rounded(RADIUS)
                            .border_1()
                            .border_color(rgb(palette.edge))
                    }))
                    .when(badges.len() > 4, |d| {
                        d.child(caption(format!("+{}", badges.len() - 4), palette.faint))
                    }),
            )
        })
        .when_some(choice.info.keys.as_deref(), |d, keys| {
            d.child(key_hint(palette, keys))
        })
        .when(current, |d| {
            d.child(caption("Current", palette.teal).flex_none())
        })
        .when(selected && enabled, |d| {
            let choice = choice.clone();
            d.child(
                target.on_click(
                    div()
                        .id("choose")
                        .flex_none()
                        .rounded(RADIUS)
                        .px(XS)
                        .border_1()
                        .border_color(rgb(palette.focus))
                        .child(caption("Choose", palette.focus)),
                    move || TreeInput::Activate {
                        item: choice.id.clone(),
                    },
                ),
            )
        })
        .tooltip({
            let choice = choice.clone();
            move |_, cx| {
                let mut text = row_hint(&choice);
                if enabled {
                    text.push_str(" · Double-click to choose");
                }
                hint(text, cx)
            }
        });
    if !enabled {
        return button;
    }
    let choice = choice.clone();
    target.on_mouse_click(button, move |count| {
        row_gesture(&choice.id, selected, count)
    })
}

// Retain only viewport bookkeeping in GPUI element state. Pinning this to a new
// UniformListScrollHandle every frame resets wheel scrolling; revealing the highlight
// every frame also prevents the reader from scrolling away to inspect other choices.
#[derive(Default)]
struct Viewport {
    scroll: UniformListScrollHandle,
    order: Weak<Vec<PickerEntry>>,
    last_selected: Option<String>,
    index: Option<usize>,
}

impl Viewport {
    fn reveal(&mut self, order: &Arc<Vec<PickerEntry>>, selected: Option<&str>) -> Option<usize> {
        let previous = self.index;
        let changed = self.last_selected.as_deref() != selected;
        let order_key = Arc::downgrade(order);
        if !changed && self.order.ptr_eq(&order_key) {
            return None;
        }
        self.index = selected.and_then(|id| {
            let is_selected =
                |entry: &PickerEntry| matches!(entry, PickerEntry::Item(item) if item == id);
            // Keyboard movement usually stays within a few entries. Check the old
            // neighborhood before scanning a newly received order of thousands of IDs.
            if let Some(old) = previous {
                let start = old.saturating_sub(2).min(order.len());
                let end = (old + 3).min(order.len());
                if let Some(i) = order[start..end].iter().position(is_selected) {
                    return Some(start + i);
                }
            }
            order.iter().position(is_selected)
        });
        self.order = order_key;
        if changed {
            self.last_selected = selected.map(str::to_owned);
        }
        if changed || self.index != previous {
            self.index
        } else {
            None
        }
    }
}

#[derive(IntoElement)]
struct Rows {
    list: UniformList,
    order: Arc<Vec<PickerEntry>>,
    selected: Option<Arc<Choice>>,
}

impl RenderOnce for Rows {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state("catalog-viewport", cx, |_, _| Viewport::default());
        let handle = state.update(cx, |viewport, _| {
            if let Some(ix) =
                viewport.reveal(&self.order, self.selected.as_ref().map(|c| c.id.as_str()))
            {
                viewport.scroll.scroll_to_item(ix, ScrollStrategy::Center);
            }
            viewport.scroll.clone()
        });
        self.list.track_scroll(handle)
    }
}

fn rows(target: Target, picker: &PickerState, enabled: bool) -> Rows {
    let palette = target.palette;
    let order = picker.order.clone();
    let items = picker.items.clone();
    let selected = picker
        .selected
        .as_deref()
        .and_then(|id| items.get(id))
        .cloned();
    let highlight = selected.clone();
    let current = picker.current.clone();
    let n = order.len();
    let list = uniform_list("catalog", n, move |range, _, _| {
        range
            .map(|ix| match &order[ix] {
                PickerEntry::Group { label, count, .. } => div()
                    .w_full()
                    .min_w_0()
                    .h(ENTRY_HEIGHT)
                    .px(SM)
                    .gap(SM)
                    .flex()
                    .items_center()
                    .child(caption(label.clone(), palette.muted).font_weight(FontWeight::SEMIBOLD))
                    .when_some(*count, |d, n| {
                        d.child(caption(n.to_string(), palette.faint))
                    })
                    .into_any_element(),
                PickerEntry::Item(id) => row(
                    &target,
                    ix,
                    &items[id],
                    highlight.as_ref().is_some_and(|ch| ch.id == *id),
                    current.contains(id),
                    enabled,
                )
                .into_any_element(),
            })
            .collect()
    })
    .w_full()
    .min_h(ENTRY_HEIGHT)
    .h(ENTRY_HEIGHT * n.clamp(6, 8) as f32);
    Rows {
        list,
        order: picker.order.clone(),
        selected,
    }
}

pub(super) fn render(
    tree_id: u64,
    node: &surface::UiNode,
    focused: bool,
    enabled: bool,
    cx: &mut Context<TerminalPane>,
) -> AnyElement {
    let Some(picker) = node.content.picker.as_deref() else {
        return div().into_any_element();
    };
    let chrome = &picker.chrome;
    let enabled = enabled && node.content.disabled != Some(true);
    let palette = crate::chrome::TrustedChrome::current(cx);
    let target = Target {
        palette,
        tree: tree_id,
        node: node.id,
        pane: cx.weak_entity(),
    };
    let mut panel = div()
        .id(SharedString::from(format!("picker:{tree_id}:{}", node.id)))
        .w_full()
        .min_w_0()
        .min_h_0()
        .max_h_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(XS)
        .px(SM)
        .py(XS)
        .text_color(rgb(palette.ink))
        .rounded(crate::chrome::PANE_RADIUS)
        .border_1()
        .border_color(rgb(palette.edge))
        .text_size(BODY)
        .bg(rgb(palette.surface));
    if let Some(title) = node.content.title.as_ref().or(node.content.label.as_ref()) {
        panel = panel.child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.clone()),
        );
    }
    if let Some(subtitle) = &chrome.subtitle {
        panel = panel.child(caption(subtitle.clone(), palette.muted));
    }
    if let Some(tabs) = chrome.tabs.as_deref().filter(|c| !c.is_empty()) {
        panel = panel.child(control_strip(
            &target,
            Some("tab"),
            None,
            tabs,
            chrome.tab.as_deref(),
            enabled,
            false,
        ));
    }
    let actions = chrome.actions.as_deref().unwrap_or_default();
    let scopes = chrome.scopes.as_deref().unwrap_or_default();
    let rail =
        chrome.scope_style.as_deref() == Some("rail") && !(actions.is_empty() && scopes.is_empty());
    let mut body = div()
        .min_w_0()
        .min_h_0()
        .when(rail, |d| d.flex_1())
        .flex()
        .flex_col()
        .gap(XS);
    if chrome.search.as_deref() != Some("none")
        && (chrome.search.is_some() || chrome.query.is_some() || chrome.placeholder.is_some())
    {
        body = body.child(search(palette, chrome, focused, enabled));
    }
    if !rail && !scopes.is_empty() {
        body = body.child(control_strip(
            &target,
            Some("scope"),
            Some("Scope"),
            scopes,
            chrome.scope.as_deref(),
            enabled,
            false,
        ));
    }
    if !picker.order.is_empty() {
        body = body.child(rows(target.clone(), picker, enabled));
    }
    if !picker
        .order
        .iter()
        .any(|e| matches!(e, PickerEntry::Item(_)))
    {
        let empty = chrome.empty.as_deref().unwrap_or("No choices");
        body = body.child(caption(empty.to_owned(), palette.muted).px(SM).py(SM));
    }
    if let Some(message) = &chrome.message {
        body = body.child(caption(message.clone(), palette.muted));
    }
    if rail {
        let side = div()
            .w(px(60.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(XS)
            .border_r_1()
            .border_color(rgb(palette.edge))
            .pr(XS)
            .when(!actions.is_empty(), |d| {
                d.child(control_strip(
                    &target, None, None, actions, None, enabled, true,
                ))
            })
            .when(!scopes.is_empty(), |d| {
                d.child(control_strip(
                    &target,
                    Some("scope"),
                    None,
                    scopes,
                    chrome.scope.as_deref(),
                    enabled,
                    true,
                ))
            });
        panel = panel.child(
            div()
                .min_w_0()
                .min_h(ENTRY_HEIGHT)
                .flex()
                .gap(XS)
                .child(side)
                .child(body),
        );
    } else {
        panel = panel.child(body);
    }
    if let Some(level) = &chrome.level {
        panel = panel.child(
            control_strip(
                &target,
                Some("level"),
                Some(&level.label),
                &level.steps,
                Some(&level.value),
                enabled && !level.disabled,
                false,
            )
            .pt(XS)
            .border_t_1()
            .border_color(rgb(palette.edge)),
        );
        if let Some(detail) = &level.detail {
            panel = panel.child(
                div()
                    .w_full()
                    .px(XS)
                    .text_color(rgb(palette.muted))
                    .text_size(MICRO)
                    .child(detail.clone()),
            );
        }
    }
    if !rail && !actions.is_empty() {
        panel = panel.child(control_strip(
            &target, None, None, actions, None, enabled, false,
        ));
    }
    if let Some(keys) = node.content.keys.as_deref().filter(|k| !k.is_empty()) {
        panel = panel.child(key_hint(palette, keys));
    }
    panel.into_any_element()
}

#[cfg(test)]
mod tests;
