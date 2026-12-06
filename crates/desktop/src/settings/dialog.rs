use anyhow::{Context as _, Result, ensure};
use astynomux_client::{SessionView, SettlingRules};
use gpui::{
    Context, Div, Entity, FocusHandle, Hsla, KeyDownEvent, SharedString, Stateful, Task, Window,
    div, prelude::*, px, relative, rgb,
};

use crate::{
    SessionWindow,
    chrome::{
        BODY, CAPTION, Chrome, LG, LINE, MD, MODAL_SCRIM_OPACITY, SM, TASK_STACK_WIDTH, action,
        glass, hairline,
    },
    text_field::{FieldKind, TextField},
};

use super::{Settings, appearance::AppearanceEditor};
use crate::browser::Device;

mod updates;

const MAX_DAYS: u32 = 3650;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Hosts,
    Appearance,
    Plugins,
    Settling,
    Updates,
}

pub(crate) struct SettingsDialog {
    pub(super) focus: FocusHandle,
    section: Section,
    pub(super) appearance: AppearanceEditor,
    pub(super) host_editor: Option<super::hosts::HostEditor>,
    close: FocusHandle,
    previous_focus: Option<FocusHandle>,
    _contain_focus: gpui::Subscription,
    _load: Option<Task<()>>,
    settling: SettlingEditor,
    updates: updates::Updates,
    pub(crate) saving: bool,
    pub(crate) feedback: Option<Result<&'static str, String>>,
}

enum SettlingEditor {
    NotLoaded,
    Loading,
    Unavailable(String),
    Ready(RulesDraft),
}

struct RulesDraft {
    rules: SettlingRules,
    inactivity: Entity<TextField>,
    cleanup: Entity<TextField>,
}

impl RulesDraft {
    fn new(rules: SettlingRules, cx: &mut Context<SessionWindow>) -> Self {
        Self {
            rules,
            inactivity: cx.new(|cx| {
                TextField::new(
                    FieldKind::InactivityDays,
                    rules.inactivity_days.to_string().into(),
                    cx,
                )
            }),
            cleanup: cx.new(|cx| {
                TextField::new(
                    FieldKind::CleanupDays,
                    rules
                        .cleanup_after_days
                        .map_or_else(String::new, |days| days.to_string())
                        .into(),
                    cx,
                )
            }),
        }
    }

    fn read(&self, cx: &Context<SessionWindow>) -> Result<SettlingRules> {
        let inactivity_days = parse_days(
            self.inactivity.read(cx).value(),
            Some(self.rules.inactivity_days),
        )
        .context("Inactivity")?
        .context("Enter inactivity days (0 to turn off).")?;
        let cleanup_after_days =
            parse_days(self.cleanup.read(cx).value(), self.rules.cleanup_after_days)
                .context("Cleanup after settling")?;
        Ok(SettlingRules {
            inactivity_days,
            cleanup_after_days,
            ..self.rules
        })
    }
}

fn parse_days(text: &str, original: Option<u32>) -> Result<Option<u32>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let days = text
        .parse::<u32>()
        .with_context(|| format!("Enter a whole number from 0 to {MAX_DAYS}."))?;
    // Preserve a valid hand-configured value larger than the editor's range.
    ensure!(
        days <= MAX_DAYS || Some(days) == original,
        "Enter a whole number from 0 to {MAX_DAYS}."
    );
    Ok(Some(days))
}

impl SessionWindow {
    pub(crate) fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_dialog.is_some() {
            return;
        }
        let previous_focus = window.focused(cx);
        let focus = cx.focus_handle().tab_index(-1);
        // A pane inspection can finish while editing. Don't route the next
        // keystroke behind the modal, but leave native prompts alone.
        let contain_focus = cx.on_focus_out(&focus, window, |this, _, w, cx| {
            if this.focus.contains_focused(w, cx) || this.focus.is_focused(w) {
                this.focus_settings(w);
            }
        });
        focus.focus(window);
        if self.plugins.service.is_some() {
            self.start_plugin_settings(cx);
        }
        self.settings_dialog = Some(SettingsDialog {
            focus,
            section: Section::General,
            appearance: AppearanceEditor::new(&self.settings, cx),
            host_editor: None,
            close: cx.focus_handle().tab_index(1).tab_stop(true),
            previous_focus,
            _contain_focus: contain_focus,
            _load: None,
            settling: SettlingEditor::NotLoaded,
            updates: Default::default(),
            saving: false,
            feedback: None,
        });
        self.sync_browser(cx);
        cx.notify();
    }

    pub(crate) fn show_hosts(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.show_settings(w, cx);
        self.select_section(Section::Hosts, w, cx);
    }

    pub(crate) fn show_updates(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.show_settings(w, cx);
        self.select_section(Section::Updates, w, cx);
    }

    pub(crate) fn focus_settings(&self, window: &mut Window) {
        if let Some(dialog) = &self.settings_dialog {
            dialog.focus.focus(window);
        }
    }

    pub(crate) fn keep_settings_focus(&self, window: &mut Window, cx: &Context<Self>) {
        if let Some(dialog) = &self.settings_dialog
            && !dialog.focus.is_focused(window)
            && !dialog.focus.contains_focused(window, cx)
        {
            dialog.focus.focus(window);
        }
    }

    pub(crate) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard_exported_key(true, window, cx) {
            return;
        }
        let Some(dialog) = self.settings_dialog.take_if(|dialog| !dialog.saving) else {
            return;
        };
        self.end_plugin_settings();
        let focus = dialog
            .previous_focus
            .as_ref()
            .filter(|prior| self.focus == **prior || self.focus.contains(prior, window))
            .unwrap_or(&self.focus);
        focus.focus(window);
        self.sync_browser(cx);
        cx.notify();
    }

    fn load_settling_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut() else {
            return;
        };
        let Some(client) = self
            .client
            .clone()
            .filter(|_| !matches!(self.view, SessionView::Offline { .. }))
        else {
            dialog.settling =
                SettlingEditor::Unavailable(format!("{} is not connected.", self.scope.label()));
            cx.notify();
            return;
        };
        dialog.settling = SettlingEditor::Loading;
        let load = self.io.spawn(async move { client.settling_rules().await });
        dialog._load = Some(cx.spawn_in(window, async move |this, cx| {
            let rules = load
                .await
                .context("settings worker stopped")
                .and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Some(dialog) = &mut this.settings_dialog {
                    dialog.settling = match rules {
                        Ok(rules) => SettlingEditor::Ready(RulesDraft::new(rules, cx)),
                        Err(e) => SettlingEditor::Unavailable(format!(
                            "Could not load settling rules: {e:#}"
                        )),
                    };
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(crate) fn apply_desktop_settings(
        &mut self,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let native_changed = settings.native_ui() != self.settings.native_ui();
        let preview_changed = settings.preview_device() != self.settings.preview_device();
        let art_changed = settings.prefs.background_image != self.settings.prefs.background_image;
        self.settings = settings;
        if native_changed
            && self.policy.send(self.settings.native_ui()).is_ok()
            && !matches!(self.view, SessionView::Offline { .. })
        {
            self.set_view(SessionView::Connecting, window, cx);
        } else if art_changed {
            let appearance = self.settings.appearance(self.shell_tsp);
            for tab in self.tabs.sessions() {
                tab.view.grid.update(cx, |grid, cx| {
                    grid.set_appearance(appearance.clone(), window, cx)
                });
            }
        }
        if preview_changed {
            self.sync_browser(cx);
        }
        self.keep_settings_focus(window, cx);
        cx.notify();
    }

    fn save_general(
        &mut self,
        device: Option<Device>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if device.is_none() && matches!(self.view, SessionView::Offline { .. }) {
            return;
        }
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        dialog.saving = true;
        dialog.feedback = None;
        dialog.focus.focus(window);
        let enabled = !self.settings.native_ui();
        let path = self.settings.path.clone();
        let save = self.io.spawn_blocking(move || match device {
            Some(device) => Settings::save_preview_device(path, device),
            None => Settings::save_native_ui(path, enabled),
        });
        cx.spawn_in(window, async move |this, cx| {
            let saved = save
                .await
                .context("desktop settings worker stopped")
                .and_then(|r| r);
            let _ = this.update_in(cx, |this, window, cx| {
                let feedback = match saved {
                    Ok(settings) => {
                        this.apply_desktop_settings(settings, window, cx);
                        Ok(if device.is_some() {
                            "Preview size saved."
                        } else {
                            "Native agent UI preference saved."
                        })
                    }
                    Err(e) => Err(format!("Could not save preference: {e:#}")),
                };
                let dialog = this.settings_dialog.as_mut().expect("settings saving");
                dialog.saving = false;
                dialog.feedback = Some(feedback);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn edit_rules(&mut self, edit: impl FnOnce(&mut SettlingRules), cx: &mut Context<Self>) {
        if let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving)
            && let SettlingEditor::Ready(draft) = &mut dialog.settling
        {
            edit(&mut draft.rules);
            dialog.feedback = None;
            cx.notify();
        }
    }

    fn save_settling_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        let SettlingEditor::Ready(draft) = &dialog.settling else {
            return;
        };
        let rules = match draft.read(cx) {
            Ok(rules) => rules,
            Err(e) => {
                dialog.feedback = Some(Err(format!("{e:#}")));
                cx.notify();
                return;
            }
        };
        let Some(client) = self
            .client
            .clone()
            .filter(|_| !matches!(self.view, SessionView::Offline { .. }))
        else {
            dialog.feedback = Some(Err(format!("{} is not connected.", self.scope.label())));
            cx.notify();
            return;
        };
        dialog.saving = true;
        dialog.feedback = None;
        dialog.focus.focus(window);
        let save = self
            .io
            .spawn(async move { client.set_settling_rules(rules).await });
        cx.spawn(async move |this, cx| {
            let saved = save
                .await
                .context("settings worker stopped")
                .and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                let dialog = this.settings_dialog.as_mut().expect("settings saving");
                dialog.saving = false;
                dialog.feedback = Some(match saved {
                    Ok(()) => {
                        if let SettlingEditor::Ready(draft) = &mut dialog.settling {
                            draft.rules = rules;
                        }
                        Ok("Settling rules saved.")
                    }
                    Err(e) => Err(format!("Could not save settling rules: {e:#}")),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn settings_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let mods = stroke.modifiers;
        if mods.platform || mods.control || mods.alt {
            return;
        }
        match stroke.key.as_str() {
            "escape" => self.close_settings(window, cx),
            "tab" => {
                let Some(dialog) = &self.settings_dialog else {
                    return;
                };
                if !dialog.saving {
                    if mods.shift {
                        window.focus_prev();
                        if !dialog.focus.contains_focused(window, cx) {
                            dialog.close.focus(window);
                        }
                    } else {
                        window.focus_next();
                        if !dialog.focus.contains_focused(window, cx) {
                            dialog.focus.focus(window);
                            window.focus_next();
                        }
                    }
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn select_section(&mut self, section: Section, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        if dialog.section != section {
            let leaving_plugins = dialog.section == Section::Plugins;
            dialog.section = section;
            dialog.feedback = None;
            dialog.focus.focus(w);
            if section == Section::Settling && matches!(dialog.settling, SettlingEditor::NotLoaded)
            {
                self.load_settling_rules(w, cx);
            }
            if section == Section::Updates {
                self.load_update_inventory(cx);
            }
            if leaving_plugins {
                self.close_gallery();
            }
            cx.notify();
        }
    }

    pub(crate) fn render_settings(&self, c: Chrome, cx: &mut Context<Self>) -> Option<Div> {
        let dialog = self.settings_dialog.as_ref()?;
        let enabled = !dialog.saving;
        let mut navigation = div().flex_none().flex().flex_wrap().gap(SM);
        for (section, label) in [
            (Section::General, "General"),
            (Section::Hosts, "Hosts"),
            (Section::Appearance, "Appearance"),
            (Section::Plugins, "Plugins"),
            (Section::Settling, "Settling"),
            (Section::Updates, "Updates"),
        ] {
            if section == Section::Plugins && self.plugins.service.is_none() {
                continue;
            }
            navigation = navigation.child(
                setting_button(label, label, enabled, c)
                    .debug_selector(move || format!("settings-section:{label}"))
                    .when(section == dialog.section, |d| {
                        d.bg(rgb(c.selected)).text_color(rgb(c.ink))
                    })
                    .when(enabled, |d| {
                        d.on_click(
                            cx.listener(move |this, _, w, cx| this.select_section(section, w, cx)),
                        )
                    }),
            );
        }
        let body = match dialog.section {
            Section::General => {
                let mut devices = div().flex().flex_wrap().gap(SM);
                for device in [Device::Phone, Device::Tablet, Device::Desktop] {
                    devices = devices.child(
                        setting_button(device.label(), device.label(), enabled, c)
                            .when(self.settings.preview_device() == device, |d| {
                                d.bg(rgb(c.selected)).text_color(rgb(c.ink))
                            })
                            .when(enabled && self.settings.preview_device() != device, |d| {
                                d.on_click(cx.listener(move |this, _, w, cx| {
                                    this.save_general(Some(device), w, cx)
                                }))
                            }),
                    );
                }
                let native_enabled = enabled && !matches!(self.view, SessionView::Offline { .. });
                div().flex().flex_col().gap(MD)
                    .child(settings_row("Native agent UI", "Use native conversations and supported terminal surfaces. Turn off for plain terminal launches.",
                        setting_button("native-ui", on_off(self.settings.native_ui()), native_enabled, c)
                            .when(native_enabled, |d| d.on_click(cx.listener(|this, _, w, cx| this.save_general(None, w, cx)))), c))
                    .child(settings_row("Browser preview size", "Layout width for browser previews.", devices, c))
            }
            Section::Hosts => self.host_page(dialog, c, cx),
            Section::Appearance => self.render_appearance(c, cx),
            Section::Plugins => self.plugin_page(cx),
            Section::Updates => self.updates_page(dialog, c, cx),
            Section::Settling => div()
                .flex()
                .flex_col()
                .gap(MD)
                .child(self.render_settling_editor(dialog, c, cx))
                .child(self.render_session_overrides(c, cx)),
        };
        let close = setting_button("close-settings", "Close", enabled, c)
            .debug_selector(|| "settings-close".into())
            .track_focus(&dialog.close)
            .tab_index(1)
            .when(enabled, |d| {
                d.on_click(cx.listener(|this, _, w, cx| this.close_settings(w, cx)))
            });
        let card = glass(c)
            .id("settings-card")
            .w_full()
            .max_w(TASK_STACK_WIDTH)
            .h(px(490.))
            .max_h(relative(1.))
            .overflow_hidden()
            .bg(rgb(c.surface))
            .p(LG)
            .flex()
            .flex_col()
            .gap(MD)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child("Settings")
                    .child(close),
            )
            .child(navigation)
            .child(
                div()
                    .id(("settings-section", dialog.section as usize))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(hairline(c))
                    .pt(MD)
                    .child(body),
            )
            .when(dialog.saving, |d| d.child(settings_hint("Working…", c)))
            .when_some(dialog.feedback.as_ref(), |d, status| {
                d.child(
                    div()
                        .text_size(CAPTION)
                        .text_color(rgb(if status.is_ok() { c.done } else { c.error }))
                        .child(match status {
                            Ok(message) => (*message).into(),
                            Err(message) => SharedString::from(message.clone()),
                        }),
                )
            });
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
                .track_focus(&dialog.focus)
                .tab_group()
                .tab_index(-1)
                .tab_stop(false)
                .capture_key_down(cx.listener(Self::settings_key))
                .child(card),
        )
    }

    fn render_settling_editor(
        &self,
        dialog: &SettingsDialog,
        c: Chrome,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = !dialog.saving && !matches!(self.view, SessionView::Offline { .. });
        let draft = match &dialog.settling {
            SettlingEditor::NotLoaded | SettlingEditor::Loading => {
                return settings_hint("Loading settling rules…", c);
            }
            SettlingEditor::Unavailable(error) => {
                return div()
                    .flex()
                    .items_center()
                    .gap(SM)
                    .child(
                        div()
                            .flex_1()
                            .text_size(CAPTION)
                            .text_color(rgb(c.error))
                            .child(error.clone()),
                    )
                    .child(setting_button("reload-settling", "Retry", enabled, c).when(
                        enabled,
                        |d| {
                            d.on_click(
                                cx.listener(|this, _, w, cx| this.load_settling_rules(w, cx)),
                            )
                        },
                    ));
            }
            SettlingEditor::Ready(draft) => draft,
        };
        let toggle_closed = setting_button(
            "settle-closed-pr",
            on_off(draft.rules.settle_closed_pr),
            enabled,
            c,
        )
        .when(enabled, |d| {
            d.on_click(cx.listener(|this, _, _, cx| {
                this.edit_rules(|r| r.settle_closed_pr = !r.settle_closed_pr, cx)
            }))
        });
        let toggle_merged = setting_button(
            "cleanup-merged-pr",
            on_off(draft.rules.cleanup_merged_pr),
            enabled,
            c,
        )
        .when(enabled, |d| {
            d.on_click(cx.listener(|this, _, _, cx| {
                this.edit_rules(|r| r.cleanup_merged_pr = !r.cleanup_merged_pr, cx)
            }))
        });
        div()
            .flex()
            .flex_col()
            .gap(SM)
            .child(settings_row(
                "Settle after inactivity",
                "Days (0 = off).",
                day_editor(&draft.inactivity, enabled, c, cx),
                c,
            ))
            .child(settings_row(
                "Settle when a PR closes",
                "Applies to both closed and merged pull requests.",
                toggle_closed,
                c,
            ))
            .child(settings_row(
                "Clean up when a PR merges",
                "Remove the worktree only when safe; keep the branch and conversation.",
                toggle_merged,
                c,
            ))
            .child(settings_row(
                "Clean up after settling",
                "Days (blank = off, 0 = after Undo expires).",
                day_editor(&draft.cleanup, enabled, c, cx),
                c,
            ))
            .child(
                div().flex().justify_end().child(
                    setting_button("save-settling", "Save settling rules", enabled, c).when(
                        enabled,
                        |d| {
                            d.on_click(
                                cx.listener(|this, _, w, cx| this.save_settling_rules(w, cx)),
                            )
                        },
                    ),
                ),
            )
    }
}

pub(super) fn settings_hint(text: &'static str, c: Chrome) -> Div {
    div()
        .text_size(CAPTION)
        .text_color(rgb(c.muted))
        .child(text)
}

fn settings_row(
    label: &'static str,
    detail: &'static str,
    control: impl IntoElement,
    c: Chrome,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(MD)
        .child(div().min_w_0().child(label).child(settings_hint(detail, c)))
        .child(control)
}

pub(super) fn setting_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    c: Chrome,
) -> Stateful<Div> {
    action(id, c)
        .child(label.into())
        .bg(rgb(c.canvas))
        .when(enabled, |d| {
            d.tab_index(0)
                .focus(move |style| style.bg(rgb(c.selected)).text_color(rgb(c.ink)))
        })
        .when(!enabled, |d| d.opacity(0.6))
}

fn on_off(value: bool) -> &'static str {
    if value { "On" } else { "Off" }
}

fn day_editor(
    field: &Entity<TextField>,
    enabled: bool,
    c: Chrome,
    cx: &Context<SessionWindow>,
) -> Div {
    div().w(px(88.)).flex_none().when_else(
        enabled,
        |d| d.child(field.clone()),
        |d| {
            let value = field.read(cx).value();
            d.px(SM)
                .text_color(rgb(c.muted))
                .child(if value.trim().is_empty() {
                    "Off".into()
                } else {
                    value.clone()
                })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::parse_days;

    #[test]
    fn cleanup_off_is_distinct_from_cleanup_after_undo_and_days_are_bounded() {
        assert_eq!(parse_days(" ", Some(2)).unwrap(), None);
        assert_eq!(parse_days("0", None).unwrap(), Some(0));
        assert_eq!(parse_days("3650", None).unwrap(), Some(3650));
        assert!(parse_days("3651", None).is_err());
        assert_eq!(parse_days("3651", Some(3651)).unwrap(), Some(3651));
        assert!(parse_days("1.5", None).is_err());
    }
}

#[cfg(test)]
mod interaction;
