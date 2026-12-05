use anyhow::{Context as _, Result, ensure};
use astynomux_client::{SessionView, SettlingRules};
use gpui::{
    Context, Div, Entity, FocusHandle, Hsla, KeyDownEvent, SharedString, Stateful, Task, Window,
    div, prelude::*, px, relative, rgb,
};

use crate::{
    SessionWindow,
    chrome::{
        BODY, CAPTION, Chrome, LG, LINE, MD, MODAL_SCRIM_OPACITY, PANE_RADIUS, SM, TASK_STACK_WIDTH,
        action,
    },
    text_field::{FieldKind, TextField},
};

use super::Settings;

const MAX_DAYS: u32 = 3650;

pub(crate) struct SettingsDialog {
    focus: FocusHandle,
    close: FocusHandle,
    previous_focus: Option<FocusHandle>,
    _load: Option<Task<()>>,
    settling: SettlingEditor,
    saving: bool,
    feedback: Option<Result<&'static str, String>>,
}

enum SettlingEditor {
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
                    rules.cleanup_after_days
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
        let cleanup_after_days = parse_days(
            self.cleanup.read(cx).value(),
            self.rules.cleanup_after_days,
        )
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
        focus.focus(window);
        self.settings_dialog = Some(SettingsDialog {
            focus,
            close: cx.focus_handle().tab_index(1).tab_stop(true),
            previous_focus,
            _load: None,
            settling: SettlingEditor::Loading,
            saving: false,
            feedback: None,
        });
        self.sync_browser(cx);
        self.load_settling_rules(window, cx);
    }

    pub(crate) fn keep_settings_focus(&self, window: &mut Window, cx: &Context<Self>) {
        if let Some(dialog) = &self.settings_dialog
            && !dialog.focus.is_focused(window)
            && !dialog.focus.contains_focused(window, cx)
        {
            dialog.focus.focus(window);
        }
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.take_if(|dialog| !dialog.saving) else {
            return;
        };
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
        let Some(client) = self.client.clone() else {
            dialog.settling =
                SettlingEditor::Unavailable("The local daemon is not connected yet.".into());
            cx.notify();
            return;
        };
        dialog.settling = SettlingEditor::Loading;
        let load = self.io.spawn(async move { client.settling_rules().await });
        dialog._load = Some(cx.spawn_in(window, async move |this, cx| {
            let rules = load.await.context("settings worker stopped").and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Some(dialog) = &mut this.settings_dialog {
                    dialog.settling = match rules {
                        Ok(rules) => SettlingEditor::Ready(RulesDraft::new(rules, cx)),
                        Err(e) => SettlingEditor::Unavailable(format!("Could not load settling rules: {e:#}")),
                    };
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn toggle_native_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        dialog.saving = true;
        dialog.feedback = None;
        dialog.focus.focus(window);
        let enabled = !self.settings.native_ui();
        let path = self.settings.path.clone();
        let save = self.io.spawn_blocking(move || Settings::save_native_ui(path, enabled));
        cx.spawn_in(window, async move |this, cx| {
            let saved = save.await.context("desktop settings worker stopped").and_then(|r| r);
            let _ = this.update_in(cx, |this, window, cx| {
                let dialog = this.settings_dialog.as_mut().expect("settings saving");
                dialog.saving = false;
                dialog.feedback = Some(match saved {
                    Ok(settings) => {
                        this.settings = settings;
                        this.error = None;
                        Ok("Native agent UI preference saved.")
                    }
                    Err(e) => Err(format!("Could not change native UI: {e:#}")),
                });
                if matches!(dialog.feedback, Some(Ok(_))) && this.policy.send(enabled).is_ok() {
                    this.set_view(SessionView::Connecting, window, cx);
                }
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
        let client = self
            .client
            .clone()
            .expect("settling rules loaded from the daemon");
        dialog.saving = true;
        dialog.feedback = None;
        dialog.focus.focus(window);
        let save = self.io.spawn(async move { client.set_settling_rules(rules).await });
        cx.spawn(async move |this, cx| {
            let saved = save.await.context("settings worker stopped").and_then(|r| r);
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

    pub(crate) fn render_settings(&self, c: Chrome, cx: &mut Context<Self>) -> Option<Div> {
        let dialog = self.settings_dialog.as_ref()?;
        let enabled = !dialog.saving;
        let native_ui = self.settings.native_ui();
        let close = setting_button("close-settings", "Close", enabled, c)
            .track_focus(&dialog.close)
            .tab_index(1)
            .when(enabled, |d| {
                d.on_click(cx.listener(|this, _, w, cx| this.close_settings(w, cx)))
            });
        let card = div()
            .id("settings-card")
            .w_full()
            .max_w(TASK_STACK_WIDTH)
            .max_h(relative(1.))
            .overflow_y_scroll()
            .rounded(PANE_RADIUS)
            .border_1()
            .border_color(rgb(c.edge))
            .bg(rgb(c.surface))
            .p(LG)
            .flex()
            .flex_col()
            .gap(MD)
            .child(
                div().flex().justify_between().items_center().child("Settings").child(close),
            )
            .child(settings_row(
                "Native agent UI",
                "Applies to new harness launches; running agents stay open.",
                setting_button("native-ui", on_off(native_ui), enabled, c).when(enabled, |d| {
                    d.on_click(cx.listener(|this, _, w, cx| this.toggle_native_ui(w, cx)))
                }),
                c,
            ))
            .child(div().border_t_1().border_color(rgb(c.edge)).pt(MD).child("Session settling"))
            .child(self.render_settling_editor(dialog, c, cx))
            .when(dialog.saving, |d| d.child(settings_hint("Saving…", c)))
            .when_some(dialog.feedback.as_ref(), |d, status| {
                d.child(
                    div().text_size(CAPTION).text_color(rgb(if status.is_ok() { c.done } else { c.error }))
                        .child(match status {
                            Ok(message) => (*message).into(),
                            Err(message) => SharedString::from(message.clone()),
                        }),
                )
            });
        Some(
            div()
                .absolute()
                .inset_0()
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
        let enabled = !dialog.saving;
        let draft = match &dialog.settling {
            SettlingEditor::Loading => return settings_hint("Loading settling rules…", c),
            SettlingEditor::Unavailable(error) => {
                return div()
                    .flex()
                    .items_center()
                    .gap(SM)
                    .child(div().flex_1().text_size(CAPTION).text_color(rgb(c.error)).child(error.clone()))
                    .child(setting_button("reload-settling", "Retry", enabled, c).when(enabled, |d| {
                        d.on_click(cx.listener(|this, _, w, cx| this.load_settling_rules(w, cx)))
                    }));
            }
            SettlingEditor::Ready(draft) => draft,
        };
        let toggle_closed = setting_button("settle-closed-pr", on_off(draft.rules.settle_closed_pr), enabled, c)
            .when(enabled, |d| {
                d.on_click(cx.listener(|this, _, _, cx| {
                    this.edit_rules(|r| r.settle_closed_pr = !r.settle_closed_pr, cx)
                }))
            });
        let toggle_merged = setting_button("cleanup-merged-pr", on_off(draft.rules.cleanup_merged_pr), enabled, c)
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
                    setting_button("save-settling", "Save settling rules", enabled, c)
                        .when(enabled, |d| {
                            d.on_click(cx.listener(|this, _, w, cx| this.save_settling_rules(w, cx)))
                        }),
                ),
            )
    }
}

fn settings_hint(text: &'static str, c: Chrome) -> Div {
    div().text_size(CAPTION).text_color(rgb(c.muted)).child(text)
}

fn settings_row(label: &'static str, detail: &'static str, control: impl IntoElement, c: Chrome) -> Div {
    div().flex().items_center().justify_between().gap(MD)
        .child(div().min_w_0().child(label).child(settings_hint(detail, c)))
        .child(control)
}

fn setting_button(id: &'static str, label: &'static str, enabled: bool, c: Chrome) -> Stateful<Div> {
    action(id, c)
        .child(label)
        .bg(rgb(c.canvas))
        .when(enabled, |d| d.tab_index(0).focus(move |style| style.bg(rgb(c.selected)).text_color(rgb(c.ink))))
        .when(!enabled, |d| d.opacity(0.6))
}

fn on_off(value: bool) -> &'static str {
    if value { "On" } else { "Off" }
}

fn day_editor(field: &Entity<TextField>, enabled: bool, c: Chrome, cx: &Context<SessionWindow>) -> Div {
    div().w(px(88.)).flex_none().when_else(
        enabled,
        |d| d.child(field.clone()),
        |d| {
            let value = field.read(cx).value();
            d.px(SM).text_color(rgb(c.muted)).child(if value.trim().is_empty() {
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
