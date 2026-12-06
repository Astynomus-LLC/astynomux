//! Validation consumes exact candidate bytes; checking does not start a daemon,
//! evaluate guest code, enable a plugin or change a grant.
use std::{
    collections::BTreeSet,
    fmt, io,
    path::{Path, PathBuf},
};

use crate::{
    Permission,
    catalog::{self, files},
    reference::ApiReference,
};
use anyhow::{Context, Result, bail, ensure};
use cap_std::{ambient_authority, fs::Dir};

pub(crate) mod layout;
mod recovery;
pub(crate) mod script;
use layout::Providers;
pub(crate) use recovery::{Recovery, digest};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Diagnostic {
    pub path: PathBuf,
    pub line: usize,
    pub message: String,
}
impl Diagnostic {
    pub(crate) fn new(path: &Path, line: usize, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            line: line.max(1),
            message: message.into(),
        }
    }
}
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.path.display(), self.line, self.message)
    }
}
pub(crate) fn report(errors: Vec<Diagnostic>) -> anyhow::Error {
    anyhow::anyhow!(
        errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    )
}
fn missing(e: &anyhow::Error) -> bool {
    e.downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}
pub(crate) fn validate_script(
    root: &Path,
    path: &Path,
    text: &str,
    permissions: &BTreeSet<Permission>,
) -> Result<()> {
    let reference = ApiReference::load(root).with_context(|| {
        format!(
            "{}:1: Cannot read the generated API reference",
            root.join("AGENTS.md").display()
        )
    })?;
    let errors = script::validate(path, text, permissions, &reference);
    if !errors.is_empty() {
        return Err(report(errors));
    }
    Ok(())
}

/// Check a local file using the last published provider inventory. This path
/// is usable while the desktop owns its exclusive catalog lease.
pub fn check_file(root: &Path, path: &Path) -> Result<()> {
    let recovery = Recovery::existing(root)?;
    let providers = match &recovery {
        Some(r) if path.extension().is_some_and(|e| e == "json") => r.providers(root)?,
        _ => Providers::default(),
    };
    check(root, path, &providers, recovery.as_ref()).map(|_| ())
}

pub(crate) fn check(
    root: &Path,
    path: &Path,
    providers: &Providers,
    recovery: Option<&Recovery>,
) -> Result<PathBuf> {
    let full = std::path::absolute(path)?;
    let filename = full
        .file_name()
        .context("Specify a layout or plugin file")?;
    let parent = full.parent().unwrap();
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .with_context(|| format!("{}:1: Cannot open containing directory", path.display()))?;
    let located = |e: anyhow::Error| {
        let line = e
            .downcast_ref::<serde_json::Error>()
            .map_or(1, |e| e.line());
        anyhow::anyhow!("{}:{line}: {e:#}", path.display())
    };
    let base = root.canonicalize().ok();
    let directory = parent.canonicalize()?;
    let relative = base
        .as_ref()
        .and_then(|r| directory.strip_prefix(r).ok())
        .map(|p| p.join(filename));
    let manifest = filename == "manifest.json"
        && !relative
            .as_ref()
            .is_some_and(|p| p.parent() == Some(Path::new("layouts")));
    if full.extension().is_some_and(|e| e == "json") && !manifest {
        let text =
            files::text(&dir, filename, crate::window_config::MAX_LAYOUT).map_err(located)?;
        if let Some(key) = &relative {
            crate::window_config::check_managed(key, &text)?;
        }
        layout::validate(path, &text, providers).map_err(report)?;
        return Ok(full);
    }
    let entry = if manifest {
        parent.to_owned()
    } else {
        full.clone()
    };
    let packaged = manifest || entry.is_dir();
    ensure!(
        packaged || full.extension().is_some_and(|e| e == "js"),
        "{}:1: Expected a layout (.json) or JavaScript file (.js).",
        path.display()
    );
    // Standalone files in the real mods/ and plugins/ directories can never
    // inherit authority from a manifest accidentally placed next to them.
    let standalone = base
        .as_ref()
        .is_some_and(|r| directory == r.join("mods") || directory == r.join("plugins"));
    let adjacent = !standalone
        && match dir.symlink_metadata("manifest.json") {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(located(e.into())),
        };
    let (actual, text, permissions) = if packaged || adjacent {
        let folder = if packaged { entry.as_path() } else { parent };
        let manifest = folder.join("manifest.json");
        let package = catalog::check_package(folder).map_err(|e| {
            let line = e
                .downcast_ref::<serde_json::Error>()
                .map_or(1, |e| e.line());
            anyhow::anyhow!("{}:{line}: {e:#}", manifest.display())
        })?;
        let actual = folder
            .parent()
            .context("Missing package parent")?
            .join(package.relative_path);
        if !packaged && full != actual {
            bail!(
                "{}:1: This script is not the entry declared in {}.",
                path.display(),
                manifest.display()
            );
        }
        (actual, package.source, package.permissions)
    } else {
        let text = files::text(&dir, filename, 256 * 1024).map_err(located)?;
        if let Some(key) = &relative {
            crate::window_config::check_managed(key, &text)?;
        }
        (full, text, BTreeSet::new())
    };
    validate_script(root, &actual, &text, &permissions)?;
    if let (Some(r), Some(base)) = (recovery, base)
        && let Ok(key) = actual.canonicalize()?.strip_prefix(base)
    {
        r.checked(key, &text)
            .with_context(|| format!("{}:1", actual.display()))?;
    }
    Ok(actual)
}
