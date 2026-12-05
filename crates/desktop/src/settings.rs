//! Desktop-only preferences. The daemon's TOML rejects unknown keys; never
//! rewrite it to change a local view, or put artwork in a session checkpoint.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use gpui::{Context, PromptLevel, Window};
use serde::{Deserialize, Serialize};

use crate::SessionWindow;

#[derive(Clone)]
pub(super) struct Appearance {
    pub native_ui: bool,
    pub background: Option<Arc<Path>>,
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Preferences {
    native_ui: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    background_image: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            native_ui: true,
            background_image: None,
        }
    }
}

pub(super) struct Settings {
    path: PathBuf,
    prefs: Preferences,
}

impl Settings {
    pub(super) fn load(config: Option<&Path>) -> Result<Self> {
        let file = match config {
            Some(path) => std::path::absolute(path)?,
            None => std::env::home_dir()
                .context("cannot locate the user's home directory")?
                .join(".config/astynomux/config.toml"),
        };
        let mut path = file.into_os_string();
        path.push(".desktop.json");
        Self::read(path.into())
    }

    pub(super) fn config_dir(&self) -> &Path {
        // load resolves an absolute config path and appends the desktop suffix.
        self.path
            .parent()
            .expect("absolute desktop preferences path")
    }

    fn read(path: PathBuf) -> Result<Self> {
        let prefs = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("invalid desktop settings {}", path.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Preferences::default(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        Ok(Self { path, prefs })
    }

    pub fn appearance(&self) -> Appearance {
        Appearance {
            native_ui: self.prefs.native_ui,
            // A typed filesystem path, never a GPUI URI or an agent-supplied URL.
            background: self
                .prefs
                .background_image
                .as_ref()
                .map(|p| Arc::from(self.path.with_file_name(p).into_boxed_path())),
        }
    }

    pub fn native_ui(&self) -> bool {
        self.prefs.native_ui
    }

    fn save_native_ui(path: PathBuf, native_ui: bool) -> Result<Self> {
        let mut settings = Self::read(path)?;
        settings.prefs.native_ui = native_ui;
        let dir = settings
            .path
            .parent()
            .context("settings path has no parent")?;
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(tmp.as_file_mut(), &settings.prefs)?;
        tmp.persist(&settings.path)
            .with_context(|| format!("save desktop settings {}", settings.path.display()))?;
        Ok(settings)
    }
}

impl SessionWindow {
    pub(super) fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_busy {
            return;
        }
        let on = self.settings.prefs.native_ui;
        let (state, change) = if on {
            ("on", "Turn off")
        } else {
            ("off", "Turn on")
        };
        let choice = window.prompt(
            PromptLevel::Info,
            &format!("Native agent UI is {state}"),
            Some("Plain omp: turn off, then open a tab."),
            &[change, "Cancel"],
            cx,
        );
        self.settings_busy = true;
        let path = self.settings.path.clone();
        let io = self.io.clone();
        cx.spawn_in(window, async move |this, cx| {
            let saved = if choice.await == Ok(0) {
                Some(
                    io.spawn_blocking(move || Settings::save_native_ui(path, !on))
                        .await
                        .context("desktop settings worker stopped")
                        .and_then(|r| r),
                )
            } else {
                None
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.settings_busy = false;
                match saved {
                    Some(Ok(settings)) => {
                        this.settings = settings;
                        let appearance = this.settings.appearance();
                        for tab in &this.tabs.open {
                            tab.view.grid.update(cx, |grid, cx| {
                                grid.set_appearance(appearance.clone(), window, cx)
                            });
                        }
                        this.error = None;
                    }
                    Some(Err(e)) => this.error = Some(format!("Could not change native UI: {e:#}")),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn toggle_is_durable_and_preserves_local_art_and_daemon_config() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("my.toml");
        fs::write(&config, "scrollback_lines = 0\n").unwrap();
        let settings = Settings::load(Some(&config)).unwrap();
        assert!(settings.appearance().native_ui && !settings.path.exists());
        fs::write(&settings.path, r#"{"background_image":"art/night.png"}"#).unwrap();
        Settings::save_native_ui(settings.path, false).unwrap();
        let restored = Settings::load(Some(&config)).unwrap().appearance();
        assert!(!restored.native_ui);
        assert_eq!(
            restored.background.as_deref(),
            Some(dir.path().join("art/night.png").as_path())
        );
        assert_eq!(
            fs::read_to_string(config).unwrap(),
            "scrollback_lines = 0\n"
        );
    }
}
