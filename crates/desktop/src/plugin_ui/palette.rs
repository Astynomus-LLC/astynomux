use std::{path::PathBuf, rc::Rc};

use astynomux_plugins::{Action, Snapshot};
use gpui::{
    Context, Div, Entity, FocusHandle, Focusable, Hsla, KeyDownEvent, ScrollStrategy, SharedString,
    Stateful, Subscription, UniformListScrollHandle, Window, div, prelude::*, rgb, uniform_list,
};
use serde_json::Value;

use super::{MenuPage, Target, manager::control};
use crate::{
    SessionWindow,
    chrome::{
        BODY, CAPTION, Chrome, LG, LINE, MD, MODAL_SCRIM_OPACITY, PANE_RADIUS, ROW, SM,
        TASK_STACK_WIDTH,
    },
    text_field::{FieldKind, Submit, TextField},
};

#[derive(Clone, PartialEq, Eq)]
enum CommandTarget {
    Plugin(Target),
    Check,
}

// The rest is a path, not shell syntax: preserve case, spaces and backslashes.
fn check_argument(query: &str) -> Option<&str> {
    let (command, path) = query.split_once(' ')?;
    command.eq_ignore_ascii_case("check").then_some(path)
}

struct Command {
    target: CommandTarget,
    title: SharedString,
    qualified: SharedString,
    search: String,
}

fn catalog(cut: &Snapshot) -> Rc<Vec<Command>> {
    Rc::new(
        cut.plugins
            .iter()
            .filter(|(_, plugin)| plugin.loaded)
            .flat_map(|(owner, plugin)| {
                plugin.ui.commands.iter().map(move |(local, title)| {
                    let qualified = format!("{owner}.{local}");
                    Command {
                        target: CommandTarget::Plugin(Target::new(owner, plugin.generation, local)),
                        search: format!("{} {qualified}", title.to_lowercase()),
                        title: title.clone().into(),
                        qualified: qualified.into(),
                    }
                })
            })
            .chain(std::iter::once(Command {
                target: CommandTarget::Check,
                title: "Check <file>".into(),
                qualified: "Check".into(),
                search: "check file".into(),
            }))
            .collect(),
    )
}

// Registration metadata is fixed for an activation. Frequent status/panel cuts
// don't invalidate the index or disturb the keyboard selection.
fn generations(cut: &Snapshot) -> impl Iterator<Item = (&str, u64)> {
    cut.plugins
        .iter()
        .filter(|(_, p)| p.loaded && !p.ui.commands.is_empty())
        .map(|(id, p)| (id.as_str(), p.generation))
}

pub(super) struct Palette {
    field: Entity<TextField>,
    query: SharedString,
    check_submitted: bool,
    commands: Rc<Vec<Command>>,
    matches: Rc<Vec<usize>>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    previous_focus: Option<FocusHandle>,
    _subscriptions: [Subscription; 3],
}

impl Palette {
    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        let terms = query.split_whitespace();
        let checking = check_argument(&query).is_some();
        self.matches = Rc::new(
            self.commands
                .iter()
                .enumerate()
                .filter_map(|(index, command)| {
                    if checking {
                        return (command.target == CommandTarget::Check).then_some(index);
                    }
                    terms
                        .clone()
                        .all(|s| command.search.contains(s))
                        .then_some(index)
                })
                .collect(),
        );
    }

    fn select(&mut self, row: Option<usize>) {
        self.selected = row;
        if let Some(row) = row {
            self.scroll.scroll_to_item(row, ScrollStrategy::Top);
        }
    }

    fn selected_target(&self) -> Option<&CommandTarget> {
        Some(&self.commands[*self.matches.get(self.selected?)?].target)
    }

    pub(super) fn refresh(&mut self, previous: &Snapshot, next: &Snapshot) {
        if generations(previous).eq(generations(next)) {
            return;
        }
        let selected = self.selected_target().cloned();
        self.commands = catalog(next);
        self.filter();
        // Never retarget Return to a replacement instance or an unrelated row
        // when the selected command disappears. Arrows or a new search reselect.
        self.select(selected.and_then(|t| {
            self.matches
                .iter()
                .position(|&i| self.commands[i].target == t)
        }));
    }
}

impl SessionWindow {
    pub(crate) fn palette_toggle(&self, c: Chrome, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = if cfg!(target_os = "macos") {
            "Commands  ⌘⇧P"
        } else {
            "Commands  Ctrl Shift P"
        };
        control(
            "command-palette-toggle",
            label,
            c,
            cx,
            Self::open_command_palette,
        )
        .debug_selector(|| "open-command-palette".into())
        .flex_none()
    }

    pub(crate) fn open_command_palette(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.plugins.service.is_none()
            || self.settings_dialog.is_some()
            || self.plugins.palette.is_some()
        {
            return;
        }
        let field = cx.new(|cx| TextField::new(FieldKind::CommandSearch, Default::default(), cx));
        let focus = field.read(cx).focus_handle(cx);
        let edit = cx.observe(&field, |this, field, cx| {
            let Some(p) = &mut this.plugins.palette else {
                return;
            };
            let query = field.read(cx).value();
            if p.query != *query {
                p.query = query.clone();
                p.check_submitted = false;
                p.filter();
                p.select((!p.matches.is_empty()).then_some(0));
                cx.notify();
            }
        });
        let submit = cx.subscribe_in(&field, w, |this, _, _: &Submit, w, cx| {
            if let Some(t) = this
                .plugins
                .palette
                .as_ref()
                .and_then(Palette::selected_target)
                .cloned()
            {
                this.plugins.captured.insert("enter".into());
                this.invoke_palette(&t, w, cx);
            }
        });
        let contain = cx.on_focus_out(&focus, w, |this, _, w, cx| {
            if (this.focus.is_focused(w) || this.focus.contains_focused(w, cx))
                && let Some(p) = &this.plugins.palette
            {
                p.field.read(cx).focus_handle(cx).focus(w);
            }
        });
        let commands = catalog(&self.plugins.snapshot);
        let count = commands.len();
        self.plugins.menu = MenuPage::Closed;
        self.plugins.palette = Some(Palette {
            field,
            query: SharedString::default(),
            check_submitted: false,
            commands,
            matches: Rc::new((0..count).collect()),
            selected: (count != 0).then_some(0),
            scroll: UniformListScrollHandle::new(),
            previous_focus: w.focused(cx),
            _subscriptions: [edit, submit, contain],
        });
        self.sync_browser(cx);
        focus.focus(w);
        cx.notify();
    }

    fn close_palette(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.plugins.palette.take() else {
            return;
        };
        p.previous_focus
            .as_ref()
            .filter(|prior| self.focus == **prior || self.focus.contains(prior, w))
            .unwrap_or(&self.focus)
            .focus(w);
        self.sync_browser(cx);
        cx.notify();
    }

    fn invoke_palette(&mut self, target: &CommandTarget, w: &mut Window, cx: &mut Context<Self>) {
        let Some(palette) = &mut self.plugins.palette else {
            return;
        };
        match target {
            CommandTarget::Plugin(t) if t.instance(&self.plugins.snapshot).is_some() => {
                self.close_palette(w, cx);
                self.submit_plugin(t.invoke(Value::Null), cx);
            }
            CommandTarget::Check => {
                let field = &palette.field;
                if let Some(path) = check_argument(field.read(cx).value()).filter(|p| !p.is_empty())
                {
                    let action = Action::Check(PathBuf::from(path));
                    palette.check_submitted = true;
                    self.submit_plugin(action, cx);
                } else {
                    field.update(cx, |f, cx| f.set_value("Check ".into(), false, cx));
                    field.read(cx).focus_handle(cx).focus(w);
                }
            }
            CommandTarget::Plugin(_) => {}
        }
    }

    fn palette_key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.plugins.palette else {
            return;
        };
        let m = e.keystroke.modifiers;
        if m.platform || m.control || m.alt || m.function {
            return;
        }
        let last = p.matches.len().checked_sub(1);
        match e.keystroke.key.as_str() {
            "escape" => {
                self.plugins.captured.insert("escape".into());
                self.close_palette(w, cx);
            }
            "up" | "tab" if e.keystroke.key == "up" || m.shift => {
                p.select(last.map(|last| p.selected.map_or(last, |i| i.saturating_sub(1))));
            }
            "down" | "tab" => {
                p.select(last.map(|last| p.selected.map_or(0, |i| (i + 1).min(last))));
            }
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(crate) fn render_palette(&self, c: Chrome, cx: &mut Context<Self>) -> Option<Div> {
        let palette = self.plugins.palette.as_ref()?;
        let commands = palette.commands.clone();
        let matches = palette.matches.clone();
        let selected = palette.selected;
        let count = matches.len();
        let shell = cx.weak_entity();
        let rows = uniform_list("command-palette-results", count, move |range, _, _| {
            range
                .map(|row| {
                    let command = &commands[matches[row]];
                    let target = command.target.clone();
                    let shell = shell.clone();
                    div()
                        .id(SharedString::from(match &target {
                            CommandTarget::Plugin(t) => {
                                format!("palette:{}:{}", command.qualified, t.generation)
                            }
                            CommandTarget::Check => "palette:check".into(),
                        }))
                        .debug_selector(|| format!("palette-command:{}", command.qualified))
                        .h(ROW)
                        .w_full()
                        .px(SM)
                        .gap(SM)
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgb(c.edge)))
                        .when(selected == Some(row), |d| d.bg(rgb(c.selected)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(command.title.clone()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(CAPTION)
                                .text_color(rgb(c.muted))
                                .child(command.qualified.clone()),
                        )
                        .on_click(move |_, w, cx| {
                            let _ =
                                shell.update(cx, |this, cx| this.invoke_palette(&target, w, cx));
                        })
                })
                .collect()
        })
        .track_scroll(palette.scroll.clone())
        .min_h_0()
        .w_full()
        .h(ROW * count.min(8) as f32);
        let card = div()
            .w_full()
            .max_w(TASK_STACK_WIDTH)
            .max_h_full()
            .min_h_0()
            .overflow_hidden()
            .rounded(PANE_RADIUS)
            .border_1()
            .border_color(rgb(c.edge))
            .bg(rgb(c.surface))
            .flex()
            .flex_col()
            .gap(SM)
            .p(LG)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Commands")
                    .child(control(
                        "close-command-palette",
                        "Close",
                        c,
                        cx,
                        Self::close_palette,
                    )),
            )
            .child(palette.field.clone())
            .map(|card| {
                if count == 0 {
                    card.child(
                        div()
                            .px(SM)
                            .text_color(rgb(c.muted))
                            .child("No matching commands"),
                    )
                } else {
                    card.child(rows)
                }
            })
            .when(palette.check_submitted, |card| {
                let feedback = self.plugins.diagnostic.as_ref().or(self
                    .plugins
                    .snapshot
                    .feedback
                    .as_ref());
                card.children(feedback.map(|message| {
                    div()
                        .id("check-result")
                        .debug_selector(|| "check-result".into())
                        .max_h(ROW * 5.)
                        .overflow_y_scroll()
                        .child(message.clone())
                }))
            })
            .child(
                div()
                    .text_size(CAPTION)
                    .text_color(rgb(c.muted))
                    .child("↑ ↓  Select     Enter  Run     Esc  Close"),
            );
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(MD)
                .bg(Hsla::from(rgb(c.strip)).opacity(MODAL_SCRIM_OPACITY))
                .text_size(BODY)
                .line_height(LINE)
                .text_color(rgb(c.ink))
                .capture_key_down(cx.listener(Self::palette_key))
                .child(card),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use astynomux_plugins::{CommandMenu, Contributions, PluginInfo};
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use tokio::sync::{oneshot, watch};

    use super::*;
    use crate::{OpenCommandPalette, OpenSettings, SessionView, settings::Settings, workspace};

    fn cut(generation: u64) -> Arc<Snapshot> {
        let mut snapshot = Snapshot::default();
        let ui = Contributions {
            commands: [
                ("archive".into(), "Archive pane".into()),
                ("next".into(), "Next waiting agent".into()),
                ("prev".into(), "Previous waiting agent".into()),
            ]
            .into(),
            menus: [(
                "file".into(),
                CommandMenu {
                    title: "File".into(),
                    commands: vec!["archive".into()],
                },
            )]
            .into(),
            ..Default::default()
        };
        snapshot.plugins.insert(
            "desk".into(),
            PluginInfo {
                name: "My desk".into(),
                enabled: true,
                loaded: true,
                generation,
                permissions: Default::default(),
                grants: Default::default(),
                blocked_shortcuts: Default::default(),
                ui: Arc::new(ui),
                error: None,
            },
        );
        Arc::new(snapshot)
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Modifiers::none());
    }

    #[gpui::test]
    fn palette_filters_navigates_and_never_retargets_enter_across_reload(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(Some(&dir.path().join("config.toml"))).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (_available, client) = oneshot::channel();
        let (_updates, feed) = watch::channel(SessionView::Connecting);
        let (policy, _rx) = watch::channel(true);
        cx.update(workspace::bind_actions);
        let (shell, cx) = cx.add_window_view(|w, cx| {
            let mut shell = SessionWindow::new(
                Default::default(),
                feed,
                client,
                runtime.handle().clone(),
                settings,
                policy,
                w,
                cx,
            );
            // Drive renderer snapshots deterministically; the host's normal
            // invocation and effects are exercised by the sample integration.
            shell.plugins._updates = None;
            shell.plugin_snapshot(cut(1), w, cx);
            shell
        });
        let shortcut = if cfg!(target_os = "macos") {
            "cmd-shift-p"
        } else {
            "ctrl-shift-p"
        };
        cx.simulate_keystrokes(shortcut);
        cx.simulate_input("waiting");
        cx.simulate_keystrokes("down");
        cx.update(|w, cx| {
            let p = shell.read(cx).plugins.palette.as_ref().unwrap();
            assert!(p.field.read(cx).focus_handle(cx).is_focused(w));
            assert_eq!(p.matches.len(), 2);
            assert!(
                matches!(p.selected_target(), Some(CommandTarget::Plugin(t)) if t.local == "prev")
            );
            shell.update(cx, |shell, cx| shell.plugin_snapshot(cut(2), w, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| {
            let p = shell
                .read(cx)
                .plugins
                .palette
                .as_ref()
                .expect("no retargeted invocation");
            assert!(p.selected_target().is_none());
        });
        cx.simulate_keystrokes("down enter");
        cx.update(|w, cx| {
            assert!(!shell.read(cx).plugins.palette_open());
            assert!(shell.read(cx).focus.is_focused(w));
        });
        click(cx, "open-command-palette");
        cx.simulate_input("missing");
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| assert!(shell.read(cx).plugins.palette_open()));
        cx.simulate_keystrokes("escape");
        cx.dispatch_action(OpenSettings);
        cx.dispatch_action(OpenCommandPalette);
        cx.update(|_, cx| {
            assert!(shell.read(cx).settings_dialog.is_some());
            assert!(!shell.read(cx).plugins.palette_open());
        });
        cx.simulate_keystrokes("escape");
        // Ungrouped commands need no explicit menu registration. Existing
        // menu registrations still open a separate, ordered page.
        click(cx, "open-plugin-menu");
        click(cx, "menu-command:desk.next");
        cx.update(|_, cx| assert!(matches!(shell.read(cx).plugins.menu, MenuPage::Closed)));
        click(cx, "open-plugin-menu");
        click(cx, "command-menu:desk.file");
        cx.update(|_, cx| assert!(matches!(shell.read(cx).plugins.menu, MenuPage::Commands(_))));
        click(cx, "menu-command:desk.archive");
        cx.update(|_, cx| assert!(matches!(shell.read(cx).plugins.menu, MenuPage::Closed)));
    }
}
