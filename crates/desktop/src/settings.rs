//! Desktop-only preferences. The daemon's TOML rejects unknown keys; never
//! rewrite it to change a local view, or put artwork in a session checkpoint.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::browser::Device;
use appearance::FrameTheme;

mod appearance;
mod dialog;
mod hosts;
pub(super) use dialog::SettingsDialog;

#[derive(Clone)]
pub(super) struct Appearance {
    pub native_ui: bool,
    pub shell_tsp: bool,
    pub background: Option<Arc<Path>>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Preferences {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    hosts: Vec<crate::hosts::Host>,
    native_ui: bool,
    preview_device: Device,
    #[serde(skip_serializing_if = "FrameTheme::is_default")]
    theme: FrameTheme,
    #[serde(skip_serializing_if = "Option::is_none")]
    background_image: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            native_ui: true,
            preview_device: Device::Desktop,
            theme: FrameTheme::default(),
            background_image: None,
        }
    }
}

#[derive(Clone)]
pub(super) struct Settings {
    path: PathBuf,
    prefs: Preferences,
}

impl Settings {
    pub(super) fn config_file(config: Option<&Path>) -> Result<PathBuf> {
        Ok(match config {
            Some(path) => std::path::absolute(path)?,
            None => std::env::home_dir()
                .context("cannot locate the user's home directory")?
                .join(".config/astynomux/config.toml"),
        })
    }

    pub(super) fn load(config: Option<&Path>) -> Result<Self> {
        let mut path = Self::config_file(config)?.into_os_string();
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

    pub fn appearance(&self, shell_tsp: bool) -> Appearance {
        Appearance {
            native_ui: self.prefs.native_ui,
            shell_tsp,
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

    pub(crate) fn preview_device(&self) -> Device {
        self.prefs.preview_device
    }

    pub(crate) fn save_preview_device(path: PathBuf, device: Device) -> Result<Self> {
        Self::update(path, |prefs| {
            prefs.preview_device = device;
            Ok(())
        })
    }

    fn save_native_ui(path: PathBuf, native_ui: bool) -> Result<Self> {
        Self::update(path, |prefs| {
            prefs.native_ui = native_ui;
            Ok(())
        })
    }

    fn update(path: PathBuf, apply: impl FnOnce(&mut Preferences) -> Result<()>) -> Result<Self> {
        let mut settings = Self::read(path)?;
        apply(&mut settings.prefs)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn toggle_is_durable_and_preserves_local_art_and_daemon_config() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("my.toml");
        fs::write(&config, "scrollback_lines = 0\n").unwrap();
        let settings = Settings::load(Some(&config)).unwrap();
        assert!(settings.appearance(false).native_ui && !settings.path.exists());
        fs::write(&settings.path, r#"{"background_image":"art/night.png"}"#).unwrap();
        Settings::save_native_ui(settings.path, false).unwrap();
        let restored = Settings::load(Some(&config)).unwrap().appearance(false);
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
