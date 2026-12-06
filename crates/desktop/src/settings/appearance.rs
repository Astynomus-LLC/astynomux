use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context as _, Result, ensure};
use astynomux_client::theme::FrameRole;
use astynomux_plugins::{Snapshot, Theme};
use gpui::{Context, Div, Entity, Focusable, Window, WindowAppearance, div, prelude::*, rgb};
use serde::{Deserialize, Serialize};

use super::{
    Settings,
    dialog::{setting_button, settings_hint},
};
use crate::{
    SessionWindow,
    chrome::{CAPTION, Chrome, MD, SM, XS},
    text_field::{FieldKind, TextField},
};

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Light,
    Dark,
    System,
}

impl Mode {
    fn base(self, system: WindowAppearance) -> Chrome {
        match self {
            Self::Light => Chrome::LIGHT,
            Self::Dark => Chrome::DARK,
            Self::System => match system {
                WindowAppearance::Light | WindowAppearance::VibrantLight => Chrome::LIGHT,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Chrome::DARK,
            },
        }
    }
}

#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PluginTheme {
    plugin: String,
    theme: String,
}

impl PluginTheme {
    fn find<'a>(&self, snapshot: &'a Snapshot) -> Option<&'a Theme> {
        snapshot
            .plugins
            .get(&self.plugin)
            .filter(|p| p.loaded)
            .and_then(|p| p.ui.themes.get(&self.theme))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct HexColor(u32);

impl HexColor {
    fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| Self(u32::from_str_radix(hex, 16).expect("six hex digits")))
    }
}

impl TryFrom<String> for HexColor {
    type Error = &'static str;
    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        Self::parse(&text).ok_or("expected a frame color in #rrggbb format")
    }
}

impl From<HexColor> for String {
    fn from(color: HexColor) -> Self {
        format!("#{:06x}", color.0)
    }
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct FrameTheme {
    mode: Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin: Option<PluginTheme>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    colors: BTreeMap<FrameRole, HexColor>,
}

impl FrameTheme {
    pub(super) fn is_default(&self) -> bool {
        self.mode == Mode::default() && self.plugin.is_none() && self.colors.is_empty()
    }

    fn resolve(&self, system: WindowAppearance, snapshot: &Snapshot) -> Chrome {
        let mut frame = self.mode.base(system);
        // Save identities, not instance generations or a copy of guest colors. An
        // unload restores the base palette; a reload picks up the new contribution.
        if let Some(theme) = self.plugin.as_ref().and_then(|p| p.find(snapshot)) {
            for (name, color) in &theme.colors {
                if let (Some(role), Some(color)) = (FrameRole::named(name), HexColor::parse(color))
                {
                    role.set(&mut frame.0, color.0);
                }
            }
        }
        for (&role, &color) in &self.colors {
            role.set(&mut frame.0, color.0);
        }
        frame
    }
}

pub(super) struct AppearanceEditor {
    mode: Mode,
    plugin: Option<PluginTheme>,
    image: Entity<TextField>,
    colors: Vec<(FrameRole, Entity<TextField>)>,
    expanded: bool,
}

impl AppearanceEditor {
    pub(super) fn new(settings: &Settings, cx: &mut Context<SessionWindow>) -> Self {
        let prefs = &settings.prefs;
        Self {
            mode: prefs.theme.mode,
            plugin: prefs.theme.plugin.clone(),
            image: cx.new(|cx| {
                TextField::new(
                    FieldKind::BackgroundImage,
                    prefs
                        .background_image
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                        .into(),
                    cx,
                )
            }),
            colors: Vec::new(),
            expanded: false,
        }
    }

    fn toggle_colors(&mut self, saved: &FrameTheme, cx: &mut Context<SessionWindow>) {
        if self.colors.is_empty() {
            self.colors = FrameRole::ALL
                .iter()
                .map(|&role| {
                    let text = saved
                        .colors
                        .get(&role)
                        .copied()
                        .map(String::from)
                        .unwrap_or_default();
                    let field = cx.new(|cx| {
                        TextField::new(FieldKind::FrameColor(role.name()), text.into(), cx)
                    });
                    (role, field)
                })
                .collect();
        }
        self.expanded = !self.expanded;
    }

    fn read(
        &mut self,
        saved: &FrameTheme,
        window: &mut Window,
        cx: &Context<SessionWindow>,
    ) -> Result<(FrameTheme, Option<PathBuf>)> {
        let mut colors = if self.colors.is_empty() {
            saved.colors.clone()
        } else {
            BTreeMap::new()
        };
        for (role, field) in &self.colors {
            let text = field.read(cx).value().trim();
            if !text.is_empty() {
                let Some(color) = HexColor::parse(text) else {
                    self.expanded = true;
                    field.read(cx).focus_handle(cx).focus(window);
                    anyhow::bail!("{}: use #rrggbb or leave it blank.", role.name());
                };
                colors.insert(*role, color);
            }
        }
        let image = self.image.read(cx).value().as_ref();
        if image.contains("://") || image.chars().any(char::is_control) {
            self.image.read(cx).focus_handle(cx).focus(window);
            anyhow::bail!(
                "Background image must be a local file path, not a URL or multi-line value."
            );
        }
        let image = (!image.trim().is_empty()).then(|| PathBuf::from(image));
        Ok((
            FrameTheme {
                mode: self.mode,
                plugin: self.plugin.clone(),
                colors,
            },
            image,
        ))
    }
}

impl Settings {
    fn save_appearance(path: PathBuf, theme: FrameTheme, image: Option<PathBuf>) -> Result<Self> {
        Self::update(path, |prefs| {
            prefs.theme = theme;
            prefs.background_image = image;
            Ok(())
        })
    }
}

impl SessionWindow {
    pub(crate) fn trusted_chrome(&self, window: &Window) -> Chrome {
        self.settings.prefs.theme.mode.base(window.appearance())
    }

    pub(crate) fn frame_chrome(&self, window: &Window) -> Chrome {
        self.settings
            .prefs
            .theme
            .resolve(window.appearance(), self.plugins.snapshot())
    }

    fn change_appearance(
        &mut self,
        edit: impl FnOnce(&mut AppearanceEditor),
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) {
            edit(&mut dialog.appearance);
            dialog.feedback = None;
            cx.notify();
        }
    }

    fn save_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        let (theme, image) = match dialog
            .appearance
            .read(&self.settings.prefs.theme, window, cx)
        {
            Ok(prefs) => prefs,
            Err(err) => {
                dialog.feedback = Some(Err(err.to_string()));
                cx.notify();
                return;
            }
        };
        let path = self.settings.path.clone();
        let check_image = image != self.settings.prefs.background_image;
        dialog.saving = true;
        dialog.feedback = None;
        dialog.focus.focus(window);
        let save = self.io.spawn_blocking(move || {
            if check_image && let Some(file) = &image {
                let resolved = path.with_file_name(file);
                ensure!(
                    resolved.is_file(),
                    "Background image not found: {}",
                    resolved.display()
                );
            }
            Settings::save_appearance(path, theme, image)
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
                        Ok("Appearance saved.")
                    }
                    Err(e) => Err(format!("Could not save appearance: {e:#}")),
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

    pub(super) fn render_appearance(&self, c: Chrome, cx: &mut Context<Self>) -> Div {
        let dialog = self
            .settings_dialog
            .as_ref()
            .expect("appearance tab in open dialog");
        let draft = &dialog.appearance;
        let enabled = !dialog.saving;
        let choices = div().flex().gap(XS).children(
            [
                (Mode::Light, "Light"),
                (Mode::Dark, "Dark"),
                (Mode::System, "System"),
            ]
            .into_iter()
            .map(|(mode, label)| {
                setting_button(label, label, enabled, c)
                    .when(mode == draft.mode, |d| {
                        d.bg(rgb(c.selected)).text_color(rgb(c.ink))
                    })
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.change_appearance(|draft| draft.mode = mode, cx)
                        }))
                    })
            }),
        );
        let snapshot = self.plugins.snapshot();
        let mut plugin_choices = div().flex().flex_wrap().gap(XS).child(
            setting_button("appearance-base-only", "None", enabled, c)
                .when(draft.plugin.is_none(), |d| {
                    d.bg(rgb(c.selected)).text_color(rgb(c.ink))
                })
                .when(enabled, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| {
                        this.change_appearance(|draft| draft.plugin = None, cx)
                    }))
                }),
        );
        let mut count = 0;
        for (id, info) in &snapshot.plugins {
            if !info.loaded {
                continue;
            }
            for (name, theme) in &info.ui.themes {
                let target = PluginTheme {
                    plugin: id.clone(),
                    theme: name.clone(),
                };
                let selected = draft.plugin.as_ref() == Some(&target);
                plugin_choices = plugin_choices.child(
                    setting_button(
                        ("appearance-plugin", count),
                        format!("{} · {}", info.name, theme.title),
                        enabled,
                        c,
                    )
                    .when(selected, |d| d.bg(rgb(c.selected)).text_color(rgb(c.ink)))
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.change_appearance(|draft| draft.plugin = Some(target.clone()), cx)
                        }))
                    }),
                );
                count += 1_usize;
            }
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap(MD)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Frame palette")
                    .child(choices),
            )
            .child(settings_hint(
                "System follows your window appearance. Pane content keeps its own colors.",
                c,
            ));
        if count > 0 || draft.plugin.is_some() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(XS)
                    .child("Plugin theme")
                    .child(plugin_choices),
            );
            if let Some(target) = &draft.plugin
                && target.find(snapshot).is_none()
            {
                body = body.child(div().text_size(CAPTION).text_color(rgb(c.muted)).child(
                    format!(
                        "{} / {} is unavailable. Using the base palette until it returns.",
                        target.plugin, target.theme
                    ),
                ));
            }
        }
        body.child(div().flex().flex_col().gap(XS)
            .child("Background image")
            .child(settings_hint("Local artwork for native panes. Relative paths start in your configuration folder; blank removes it.", c))
            .child(input(&draft.image, enabled, c, cx)))
            .child(div().flex().items_center().justify_between().child("Frame color overrides")
                .child(setting_button("appearance-colors", if draft.expanded { "Hide colors" } else { "Edit colors" }, enabled, c)
                    .when(enabled, |d| d.on_click(cx.listener(|this, _, _, cx| {
                        if let Some(dialog) = this.settings_dialog.as_mut().filter(|d| !d.saving) {
                            dialog.appearance.toggle_colors(&this.settings.prefs.theme, cx);
                            cx.notify();
                        }
                    })))))
            .when(draft.expanded, |body| {
                body.child(settings_hint("Use #rrggbb or leave blank to inherit the palette.", c))
                    .children(draft.colors.chunks(2).map(|row| {
                        div().flex().gap(MD).children(row.iter().map(|(role, field)| {
                            div().flex_1().min_w_0().flex().flex_col().gap(XS)
                                .child(div().text_size(CAPTION).child(role.name()))
                                .child(input(field, enabled, c, cx))
                        }))
                    }))
            })
            .child(div().flex().justify_end().child(setting_button("save-appearance", "Apply appearance", enabled, c)
                .when(enabled, |d| d.on_click(cx.listener(|this, _, w, cx| this.save_appearance(w, cx))))))
    }
}

fn input(field: &Entity<TextField>, enabled: bool, c: Chrome, cx: &Context<SessionWindow>) -> Div {
    div().min_w_0().when_else(
        enabled,
        |d| d.child(field.clone()),
        |d| {
            d.px(SM)
                .text_color(rgb(c.muted))
                .child(field.read(cx).value().clone())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_plugins::{Contributions, PluginInfo};
    use std::sync::Arc;

    #[test]
    fn system_palette_recomposes_from_live_plugin_and_stored_override() {
        let mut cut = Snapshot::default();
        let mut ui = Contributions::default();
        ui.themes.insert(
            "ink".into(),
            Theme {
                title: "Ink".into(),
                colors: [
                    ("ink".into(), "#aabbcc".into()),
                    ("accent".into(), "#000000".into()),
                    ("rail".into(), "#121314".into()),
                    ("rail_ink".into(), "#cccccc".into()),
                ]
                .into(),
            },
        );
        cut.plugins.insert(
            "desk".into(),
            PluginInfo {
                name: "Desk".into(),
                enabled: true,
                loaded: true,
                permissions: Default::default(),
                grants: Default::default(),
                generation: 1,
                ui: Arc::new(ui),
                blocked_shortcuts: Default::default(),
                error: None,
            },
        );
        let prefs: FrameTheme = serde_json::from_str(
            r##"{"mode":"system","plugin":{"plugin":"desk","theme":"ink"},"colors":{"accent":"#Aa00Ff","rail_ink":"#f8f9fa","rail_selected":"#444546"}}"##,
        )
        .unwrap();
        let light = prefs.resolve(WindowAppearance::VibrantLight, &cut);
        assert_eq!(
            (light.ink, light.accent, light.surface),
            (0xaabbcc, 0xaa00ff, Chrome::LIGHT.surface)
        );
        assert_eq!(
            (light.rail, light.rail_ink, light.rail_selected),
            (0x121314, 0xf8f9fa, 0x444546)
        );
        assert_eq!(prefs.mode.base(WindowAppearance::Light), Chrome::LIGHT);
        let info = cut.plugins.get_mut("desk").unwrap();
        info.generation += 1;
        Arc::make_mut(&mut info.ui)
            .themes
            .get_mut("ink")
            .unwrap()
            .colors
            .remove("ink");
        let dark = prefs.resolve(WindowAppearance::VibrantDark, &cut);
        assert_eq!(dark.ink, Chrome::DARK.ink);
        cut.plugins.clear();
        let fallback = prefs.resolve(WindowAppearance::Light, &cut);
        assert_eq!(
            (fallback.ink, fallback.accent),
            (Chrome::LIGHT.ink, 0xaa00ff)
        );
        assert_eq!(
            (fallback.rail, fallback.rail_ink),
            (Chrome::LIGHT.rail, 0xf8f9fa)
        );
    }

    #[test]
    fn missing_theme_uses_light_but_an_explicit_dark_choice_survives_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let snapshot = Snapshot::default();
        let initial = Settings::read(path.clone()).unwrap();
        assert_eq!(
            initial
                .prefs
                .theme
                .resolve(WindowAppearance::Dark, &snapshot),
            Chrome::LIGHT
        );
        let dark: FrameTheme = serde_json::from_str(r#"{"mode":"dark"}"#).unwrap();
        Settings::save_appearance(path.clone(), dark, None).unwrap();
        Settings::save_native_ui(path.clone(), false).unwrap();
        let saved = Settings::read(path).unwrap();
        assert_eq!(
            saved
                .prefs
                .theme
                .resolve(WindowAppearance::Light, &snapshot),
            Chrome::DARK
        );
    }

    #[test]
    fn appearance_and_native_saves_preserve_each_other_and_artwork() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        Settings::save_native_ui(path.clone(), false).unwrap();
        Settings::save_preview_device(path.clone(), crate::browser::Device::Phone).unwrap();
        let theme = serde_json::from_str(
            r##"{"mode":"light","colors":{"strip":"#123456","rail_selected":"#38393a"}}"##,
        )
        .unwrap();
        Settings::save_appearance(path.clone(), theme, Some("art/bg.png".into())).unwrap();
        assert!(!Settings::read(path.clone()).unwrap().native_ui());
        Settings::save_native_ui(path.clone(), true).unwrap();
        let settings = Settings::read(path).unwrap();
        assert!(settings.preview_device() == crate::browser::Device::Phone);
        let frame = settings
            .prefs
            .theme
            .resolve(WindowAppearance::Dark, &Snapshot::default());
        assert_eq!(
            (frame.strip, frame.rail_selected, frame.canvas),
            (0x123456, 0x38393a, Chrome::LIGHT.canvas)
        );
        assert_eq!(
            settings.appearance(false).background.as_deref(),
            Some(dir.path().join("art/bg.png").as_path())
        );
    }

    #[test]
    fn invalid_overrides_do_not_overwrite_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        for colors in [
            r##"{"accent":"#+12345"}"##,
            r##"{"accent":"#abcdef00"}"##,
            r##"{"terminal":"#000000"}"##,
        ] {
            let bad = format!(r#"{{"theme":{{"colors":{colors}}}}}"#);
            std::fs::write(&path, &bad).unwrap();
            assert!(Settings::save_native_ui(path.clone(), false).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
    }
}
