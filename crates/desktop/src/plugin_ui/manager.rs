use std::path::PathBuf;

use astynomux_plugins::{Action, Permission, PluginInfo, Shortcut};
use gpui::{
    Context, Div, ElementId, Focusable, FontWeight, PromptLevel, SharedString, Stateful, Window,
    div, prelude::*, rgb,
};
use serde_json::Value;

use super::{CloneSource, Manager, SpaceKind, Target};
use crate::{
    SessionWindow,
    chrome::{BODY, CAPTION, Chrome, MD, RADIUS, SM, XS},
    text_field::{FieldKind, Submit, TextField},
};

pub(super) fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    c: Chrome,
    cx: &mut Context<SessionWindow>,
    click: impl Fn(&mut SessionWindow, &mut Window, &mut Context<SessionWindow>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px(SM)
        .py(XS)
        .rounded(RADIUS)
        .bg(rgb(c.selected))
        .text_color(rgb(c.ink))
        .text_size(CAPTION)
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(c.edge)))
        .child(label.into())
        .on_click(cx.listener(move |this, _, w, cx| click(this, w, cx)))
}

pub(super) fn settings_control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    c: Chrome,
    cx: &mut Context<SessionWindow>,
    click: impl Fn(&mut SessionWindow, &mut Window, &mut Context<SessionWindow>) + 'static,
) -> Stateful<Div> {
    control(id, label, c, cx, click)
        .tab_index(0)
        .focus(move |s| s.bg(rgb(c.edge)).text_color(rgb(c.focus)))
}

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap(SM)
}
fn heading(text: impl Into<SharedString>, c: Chrome) -> Div {
    div()
        .text_size(BODY)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(c.ink))
        .child(text.into())
}

#[derive(Clone, Copy)]
enum Entry {
    Command,
    Pane,
    Space(SpaceKind),
}

impl SessionWindow {
    pub(crate) fn validation_notices(&self, c: Chrome, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut list = div()
            .id("validation-notices")
            .overflow_y_scroll()
            .px(MD)
            .py(XS)
            .text_size(CAPTION);
        for (i, notice) in self.plugins.snapshot.validation.iter().enumerate() {
            let mut row = div().flex().items_start().gap(SM).child(
                div()
                    .debug_selector(|| format!("validation-message:{i}"))
                    .min_w_0()
                    .flex_1()
                    .text_color(rgb(c.error))
                    .child(notice.message.clone()),
            );
            if notice.can_revert {
                let path = notice.path.clone();
                row = row.child(
                    control(("revert-file", i), "Revert", c, cx, move |this, _, cx| {
                        this.submit_plugin(Action::Revert(path.clone()), cx);
                    })
                    .debug_selector(|| format!("revert-file:{i}"))
                    .flex_none(),
                );
            }
            list = list.child(row);
        }
        list
    }

    pub(crate) fn start_plugin_settings(&mut self, cx: &mut Context<Self>) {
        let path = cx.new(|cx| TextField::new(FieldKind::PluginPath, Default::default(), cx));
        cx.subscribe(&path, |this, emitter, _: &Submit, cx| {
            if this
                .plugins
                .manager
                .as_ref()
                .is_some_and(|m| m.path == emitter)
            {
                this.install_plugin(cx);
            }
        })
        .detach();
        self.plugins.manager = Some(Manager {
            gallery: Default::default(),
            path,
            selected: None,
            command: None,
            shortcut: None,
            clone_file: None,
        });
    }

    pub(crate) fn end_plugin_settings(&mut self) {
        self.plugins.manager = None;
    }

    fn install_plugin(&mut self, cx: &mut Context<Self>) {
        let Some(manager) = &self.plugins.manager else {
            return;
        };
        let path = manager.path.read(cx).value();
        if path.is_empty() {
            self.plugins.diagnostic = Some("Enter a local package path.".into());
            cx.notify();
            return;
        }
        self.submit_plugin(Action::Install(PathBuf::from(path.as_ref())), cx);
    }

    pub(crate) fn plugin_page(&self, cx: &mut Context<Self>) -> Div {
        let manager = self.plugins.manager.as_ref().expect("Settings is open");
        // Do not let a guest theme obscure the user's grant or revoke controls.
        let c = crate::chrome::TrustedChrome::current(cx);
        let mut page = div()
            .min_w_0()
            .flex()
            .flex_col()
            .rounded(RADIUS)
            .p(MD)
            .bg(rgb(c.canvas))
            .text_color(rgb(c.ink));
        let mut body = div().min_w_0();
        if let Some((target, field)) = &manager.command {
            let p = target
                .instance(&self.plugins.snapshot)
                .expect("reconciled command editor");
            body = body
                .child(heading(p.ui.commands[&target.local].clone(), c))
                .child(div().mb(MD).text_color(rgb(c.muted)).child(format!(
                    "{} / {} · JSON argument (leave empty for null)",
                    target.plugin, target.local
                )))
                .child(field.clone())
                .child(
                    row()
                        .mt(SM)
                        .child(settings_control(
                            "invoke-plugin-command",
                            "Run command",
                            c,
                            cx,
                            Self::run_plugin_command,
                        ))
                        .child(settings_control(
                            "cancel-command",
                            "Cancel",
                            c,
                            cx,
                            |this, w, cx| {
                                if let Some(m) = &mut this.plugins.manager {
                                    m.command = None;
                                }
                                this.focus_settings(w);
                                cx.notify();
                            },
                        )),
                );
        } else if let Some(target) = &manager.shortcut {
            body = body.child(self.shortcut_editor(target, c, cx));
        } else if let Some((source, field)) = &manager.clone_file {
            let (dir, slug, ext) = match source {
                CloneSource::Layout(slug) => ("layouts", slug, "json"),
                CloneSource::Mod(slug) => ("mods", slug, "js"),
            };
            body = body.child(heading(format!("Clone {dir}/{slug}.{ext}"), c))
                .child(div().mb(SM).text_color(rgb(c.muted)).child(format!(
                    "Choose a new filename in {dir}/ without .{ext}. Use lowercase letters, digits and hyphens; start with a letter."
                )))
                .child(field.clone())
                .child(row().mt(SM)
                    .child(settings_control("save-file-clone", "Create copy", c, cx, Self::save_clone))
                    .child(settings_control("cancel-file-clone", "Cancel", c, cx, |this, w, cx| {
                        if let Some(m) = &mut this.plugins.manager { m.clone_file = None; }
                        this.focus_settings(w);
                        cx.notify();
                    })));
        } else {
            body = body.child(heading("Install from file", c))
                .child(div().text_color(rgb(c.muted)).mb(SM).child("Choose a layout (.json), mod (mods/<name>.js), plugin script or package folder. Layouts apply immediately; scripts install disabled."))
                .child(manager.path.clone())
                .child(row().mt(SM).mb(MD)
                    .child(settings_control("install-package", "Install", c, cx, |this, _, cx| this.install_plugin(cx)))
                    .child(settings_control("discover-packages", "Discover", c, cx, |this, _, cx| { this.submit_plugin(Action::Discover, cx); })))
                .child(self.gallery_browser(c, cx));
            if self.plugins.snapshot.plugins.is_empty() {
                body = body.child(
                    div()
                        .text_color(rgb(c.muted))
                        .child("No installed plugins or mods."),
                );
            }
            for (i, (id, p)) in self.plugins.snapshot.plugins.iter().enumerate() {
                let selected = manager.selected.as_ref() == Some(id)
                    || self.plugins.snapshot.plugins.len() == 1;
                let state = if p.error.is_some() && p.loaded {
                    "Running · edit refused"
                } else if p.error.is_some() {
                    "Error"
                } else if p.loaded {
                    "Enabled"
                } else if p.enabled {
                    "Not running"
                } else {
                    "Disabled"
                };
                let key = id.clone();
                let mut card = div()
                    .id(("package", i))
                    .mt(SM)
                    .p(MD)
                    .rounded(RADIUS)
                    .border_1()
                    .border_color(rgb(c.edge))
                    .bg(rgb(c.surface))
                    .child(
                        row()
                            .child(heading(p.name.clone(), c))
                            .child(
                                div()
                                    .text_color(rgb(c.muted))
                                    .child(format!("{id} · {state}")),
                            )
                            .when(!selected, |r| {
                                r.child(settings_control(
                                    "manage-package",
                                    "Manage",
                                    c,
                                    cx,
                                    move |this, _, cx| {
                                        if let Some(m) = &mut this.plugins.manager {
                                            m.selected = Some(key.clone());
                                        }
                                        cx.notify();
                                    },
                                ))
                            }),
                    );
                if selected {
                    card = card.child(self.package_controls(id, p, c, cx));
                }
                body = body.child(card);
            }
            body = body.child(self.layout_picker(c, cx));
        }
        // Show host diagnostics before package-authored content, including offline.
        let snapshot = &self.plugins.snapshot;
        if !snapshot.validation.is_empty() {
            page = page.child(self.validation_notices(c, cx).max_h(gpui::px(120.)));
        }
        let mut config_issues = self.plugins.configuration_issues().peekable();
        let mut package_issues = self.plugins.package_issues().peekable();
        if self.plugins.diagnostic.is_some()
            || snapshot.feedback.is_some()
            || config_issues.peek().is_some()
            || package_issues.peek().is_some()
        {
            let mut notices = div()
                .id("plugin-diagnostics")
                .max_h(gpui::px(100.))
                .overflow_y_scroll()
                .px(MD)
                .py(XS)
                .text_size(CAPTION);
            for issue in self
                .plugins
                .diagnostic
                .as_deref()
                .into_iter()
                .chain(config_issues)
            {
                notices = notices.child(div().text_color(rgb(c.error)).child(issue.to_owned()));
            }
            for (owner, issue) in package_issues {
                notices = notices.child(
                    div()
                        .text_color(rgb(c.error))
                        .child(format!("{owner}: {issue}")),
                );
            }
            if let Some(feedback) = &snapshot.feedback {
                notices = notices.child(div().child(feedback.clone()));
            }
            page = page.child(notices);
        }
        page.child(body)
    }

    fn layout_picker(&self, c: Chrome, cx: &mut Context<Self>) -> Div {
        let window = &self.plugins.snapshot.window;
        let mut list = div().mt(MD).flex().flex_col().gap(XS)
            .child(heading(format!("Window layout · {}", window.active), c))
            .child(div().text_color(rgb(c.muted)).child(format!(
                "Edit layouts/ and mods/ in {}. Save to reload. Clone shipped files before editing.",
                self.settings.config_dir().display()
            )));
        // A protected file can fail discovery. Its bundled original remains
        // a valid clone source, never a reason to offer Use on rejected bytes.
        let choices = window.names.iter().map(|slug| (slug, true)).chain(
            window
                .shipped
                .iter()
                .filter(|slug| !window.names.contains(slug))
                .map(|slug| (slug, false)),
        );
        for (i, (slug, usable)) in choices.enumerate() {
            let active = *slug == window.active;
            let source = slug.clone();
            let mut choice = row().child(format!("layouts/{slug}.json"));
            if window.shipped.contains(slug) {
                choice = choice.child(div().text_color(rgb(c.muted)).child("Shipped"));
            }
            if active {
                choice = choice.child(div().text_color(rgb(c.accent)).child("Active"));
            }
            if !usable {
                choice = choice.child(
                    div()
                        .text_color(rgb(c.error))
                        .child("File refused · clone original"),
                );
            } else if !active {
                let name = slug.clone();
                choice = choice.child(settings_control(
                    ("select-window-layout", i),
                    "Use",
                    c,
                    cx,
                    move |this, _, cx| {
                        this.submit_plugin(Action::SelectLayout(name.clone()), cx);
                    },
                ));
            }
            list = list.child(choice.child(settings_control(
                ("clone-window-layout", i),
                "Clone…",
                c,
                cx,
                move |this, w, cx| {
                    this.start_clone(CloneSource::Layout(source.clone()), w, cx);
                },
            )));
        }
        list
    }

    fn start_clone(&mut self, source: CloneSource, w: &mut Window, cx: &mut Context<Self>) {
        let Some(manager) = &mut self.plugins.manager else {
            return;
        };
        let field = cx.new(|cx| TextField::new(FieldKind::FileSlug, Default::default(), cx));
        cx.subscribe_in(&field, w, |this, emitter, _: &Submit, w, cx| {
            if this
                .plugins
                .manager
                .as_ref()
                .and_then(|m| m.clone_file.as_ref())
                .is_some_and(|(_, f)| f == emitter)
            {
                this.save_clone(w, cx);
            }
        })
        .detach();
        field.read(cx).focus_handle(cx).focus(w);
        manager.clone_file = Some((source, field));
        cx.notify();
    }

    fn save_clone(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((source, field)) = self
            .plugins
            .manager
            .as_ref()
            .and_then(|m| m.clone_file.as_ref())
        else {
            return;
        };
        let name = field.read(cx).value().trim();
        if name.is_empty() {
            field.update(cx, |f, cx| f.reject("Enter a new filename.".into(), cx));
            return;
        }
        let action = match source {
            CloneSource::Layout(source) => Action::CloneLayout {
                source: source.clone(),
                name: name.into(),
            },
            CloneSource::Mod(source) => Action::CloneMod {
                source: source.clone(),
                name: name.into(),
            },
        };
        if self.submit_plugin(action, cx) {
            self.plugins.manager.as_mut().unwrap().clone_file = None;
            self.focus_settings(w);
        }
    }

    fn shortcut_editor(&self, target: &Target, c: Chrome, cx: &mut Context<Self>) -> Div {
        let mut page = div()
            .flex()
            .flex_col()
            .gap(SM)
            .child(heading(
                format!("Shortcut · {}.{}", target.plugin, target.local),
                c,
            ))
            .child(settings_control(
                "back-from-shortcuts",
                "Back",
                c,
                cx,
                |this, w, cx| {
                    this.plugins.manager.as_mut().unwrap().shortcut = None;
                    this.focus_settings(w);
                    cx.notify();
                },
            ));
        let Some(p) = self
            .plugins
            .snapshot
            .plugins
            .get(&target.plugin)
            .filter(|p| p.generation == target.generation)
        else {
            return page.child("Plugin changed. Go back to select the current command.");
        };
        if p.loaded {
            let keys: Vec<_> =
                p.ui.keys
                    .iter()
                    .filter(|(_, command)| *command == &target.local)
                    .map(|(chord, _)| chord.as_str())
                    .collect();
            page = page.child(if keys.is_empty() {
                "Current: unbound".into()
            } else {
                format!("Current: {}", keys.join(", "))
            });
        } else {
            page = page
                .child("The plugin is not running. Choose a shortcut, then go back and Reload.");
        }
        page = page.child("Choose one Ctrl-Alt shortcut to replace this command’s defaults. W is reserved for Close pane.");
        let mut choices = row();
        let mut choice = |i: usize, label: String, shortcut: Shortcut, r: Div| {
            let target = target.clone();
            r.child(settings_control(
                ("choose-shortcut", i),
                label,
                c,
                cx,
                move |this, _, cx| {
                    this.submit_plugin(
                        Action::SetShortcut {
                            id: target.plugin.clone(),
                            generation: target.generation,
                            command: target.local.clone(),
                            shortcut: shortcut.clone(),
                        },
                        cx,
                    );
                },
            ))
        };
        for (i, key) in (b'a'..=b'z')
            .chain(b'0'..=b'9')
            .filter(|&c| c != b'w')
            .enumerate()
        {
            let chord = format!("ctrl-alt-{}", char::from(key));
            choices = choice(
                i,
                char::from(key).to_ascii_uppercase().to_string(),
                Shortcut::Bind(chord),
                choices,
            );
        }
        let actions = choice(36, "Unbind".into(), Shortcut::Unbound, row());
        page.child(choices).child(choice(
            37,
            "Use plugin defaults".into(),
            Shortcut::Default,
            actions,
        ))
    }

    fn package_controls(&self, id: &str, p: &PluginInfo, c: Chrome, cx: &mut Context<Self>) -> Div {
        let key = id.to_owned();
        let enabled = p.enabled;
        let mut lifecycle = row().child(settings_control(
            "change-enabled",
            if enabled { "Disable" } else { "Enable" },
            c,
            cx,
            move |this, _, cx| {
                this.submit_plugin(
                    if enabled {
                        Action::Disable(key.clone())
                    } else {
                        Action::Enable(key.clone())
                    },
                    cx,
                );
            },
        ));
        if enabled {
            let key = id.to_owned();
            lifecycle = lifecycle.child(settings_control(
                "reload-plugin",
                "Reload",
                c,
                cx,
                move |this, _, cx| {
                    this.submit_plugin(Action::Reload(key.clone()), cx);
                },
            ));
        }
        if let Some(slug) = id.strip_prefix("mod:") {
            let slug = slug.to_owned();
            lifecycle = lifecycle.child(settings_control(
                "clone-mod",
                "Clone mod…",
                c,
                cx,
                move |this, w, cx| {
                    this.start_clone(CloneSource::Mod(slug.clone()), w, cx);
                },
            ));
        }
        let mut out = div().mt(SM).flex().flex_col().gap(SM).child(lifecycle);
        if p.permissions.is_empty() {
            out = out.child(
                div()
                    .text_color(rgb(c.muted))
                    .child("Declared permissions: none"),
            );
        } else {
            let mut permissions = row().child("Declared permissions:");
            for &permission in &p.permissions {
                let key = id.to_owned();
                let generation = p.generation;
                let allow = !p.grants.contains(&permission);
                permissions = permissions.child(settings_control(
                    permission.as_str(),
                    format!(
                        "{} {}",
                        if allow { "Grant" } else { "Revoke" },
                        permission.as_str()
                    ),
                    c,
                    cx,
                    move |this, w, cx| {
                        this.plugin_permission(&key, generation, permission, allow, w, cx);
                    },
                ));
            }
            out = out.child(permissions);
        }
        for (i, command) in
            p.ui.commands
                .keys()
                .chain(p.blocked_shortcuts.iter())
                .enumerate()
        {
            let target = Target::new(id, p.generation, command);
            out = out.child(settings_control(
                ("edit-shortcut", i),
                format!("Shortcuts: {command}"),
                c,
                cx,
                move |this, w, cx| {
                    this.plugins.manager.as_mut().unwrap().shortcut = Some(target.clone());
                    this.focus_settings(w);
                    cx.notify();
                },
            ));
        }
        if !p.loaded {
            return out;
        }
        let ui = &p.ui;
        let mut entries = row();
        let mut i = 0usize;
        let mut entry = |kind: Entry, local: &str, title: &str, label: &str, group: Div| {
            i += 1;
            let target = Target::new(id, p.generation, local);
            group.child(settings_control(
                ("plugin-item", i),
                format!("{label}: {title}"),
                c,
                cx,
                move |this, w, cx| {
                    this.select_plugin_entry(kind, &target, w, cx);
                },
            ))
        };
        for (k, title) in &ui.commands {
            entries = entry(Entry::Command, k, title, "Command", entries);
        }
        for (k, s) in &ui.panels {
            entries = entry(
                Entry::Space(SpaceKind::Panel),
                k,
                &s.title,
                "Panel",
                entries,
            );
        }
        for (k, s) in &ui.panes {
            entries = entry(Entry::Pane, k, &s.title, "Pane", entries);
        }
        for (k, s) in &ui.layouts {
            entries = entry(
                Entry::Space(SpaceKind::Layout),
                k,
                &s.title,
                "Layout",
                entries,
            );
        }
        out = out.child(entries);
        for (chord, command) in &ui.keys {
            out = out.child(
                div()
                    .text_size(CAPTION)
                    .text_color(rgb(c.muted))
                    .child(format!(
                        "{chord} → {} (outside Settings)",
                        ui.commands[command]
                    )),
            );
        }
        out
    }

    fn plugin_permission(
        &mut self,
        id: &str,
        generation: u64,
        permission: Permission,
        allow: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(manager) = &self.plugins.manager else {
            return;
        };
        let action = Action::Grant {
            id: id.to_owned(),
            generation,
            permission,
            allow,
        };
        if !allow {
            self.submit_plugin(action, cx);
            return;
        }
        let detail = match permission {
            Permission::Network => {
                "Allow network requests.\nWith exec, this also allows arbitrary\nnative programs to run as your user\nwith network access."
            }
            Permission::Exec => {
                "Allow audited offline commands.\nWith network, this also allows arbitrary\nnative programs to run as your user\nwith network access."
            }
        };
        let choice = w.prompt(
            PromptLevel::Warning,
            &format!("Grant {} to {id}?", permission.as_str()),
            Some(detail),
            &["Cancel", "Grant"],
            cx,
        );
        let session = manager.path.entity_id();
        cx.spawn_in(w, async move |this, cx| {
            if choice.await == Ok(1) {
                let _ = this.update(cx, |this, cx| {
                    if this
                        .plugins
                        .manager
                        .as_ref()
                        .is_some_and(|m| m.path.entity_id() == session)
                    {
                        this.submit_plugin(action, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn select_plugin_entry(
        &mut self,
        kind: Entry,
        target: &Target,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target.instance(&self.plugins.snapshot).is_none() {
            return;
        }
        let Some(manager) = &mut self.plugins.manager else {
            return;
        };
        match kind {
            Entry::Command => {
                let field =
                    cx.new(|cx| TextField::new(FieldKind::PluginArgs, Default::default(), cx));
                cx.subscribe_in(&field, w, |this, emitter, _: &Submit, w, cx| {
                    if this
                        .plugins
                        .manager
                        .as_ref()
                        .and_then(|m| m.command.as_ref())
                        .is_some_and(|(_, f)| f == emitter)
                    {
                        this.run_plugin_command(w, cx);
                    }
                })
                .detach();
                field.read(cx).focus_handle(cx).focus(w);
                manager.command = Some((target.clone(), field));
                cx.notify();
            }
            Entry::Pane => {
                self.close_settings(w, cx);
                self.open_plugin_tab(format!("{}.{}", target.plugin, target.local).into(), w, cx);
            }
            Entry::Space(kind) => {
                self.plugins.space = Some((target.clone(), kind));
                self.close_settings(w, cx);
                self.plugin_workspace_changed(w, cx);
            }
        }
    }

    fn run_plugin_command(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((t, field)) = self
            .plugins
            .manager
            .as_ref()
            .and_then(|m| m.command.as_ref())
        else {
            return;
        };
        let args = match command_args(field.read(cx).value()) {
            Ok(args) => args,
            Err(error) => {
                field.update(cx, |f, cx| f.reject(error.into(), cx));
                return;
            }
        };
        if self.submit_plugin(t.invoke(args), cx) {
            // Do not carry JSON (including enrollment tokens) into another command.
            self.plugins.manager.as_mut().unwrap().command = None;
            self.focus_settings(w);
        }
    }
}

fn command_args(text: &str) -> Result<Value, String> {
    let text = text.trim();
    if text.len() > 64 * 1024 {
        return Err("Argument exceeds 64 KiB".into());
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text).map_err(|e| format!("Invalid JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_editor_accepts_optional_json_and_rejects_invalid_or_excessive_input() {
        assert_eq!(command_args(" \n "), Ok(Value::Null));
        let text = r#"{"note":"a quoted argument","count":2}"#;
        assert_eq!(
            command_args(text),
            Ok(serde_json::json!({"note":"a quoted argument","count":2}))
        );
        assert!(command_args("not JSON").is_err());
        let mut at_limit = format!("\"{}\"", "x".repeat(64 * 1024 - 2));
        assert!(
            matches!(command_args(&at_limit), Ok(Value::String(s)) if s.len() == 64 * 1024 - 2)
        );
        at_limit.insert(1, 'x');
        assert!(command_args(&at_limit).is_err());
    }
}
