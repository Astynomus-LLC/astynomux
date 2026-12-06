//! Blocking, explicitly invoked release checks and installs. Local selection never contacts GitHub.
mod archive;
mod network;
mod probe;
mod store;

use anyhow::{Context, Result, ensure};
use semver::Version;
use serde::{Deserialize, Serialize};

pub use network::{Release, check};
pub use probe::binary_info;
pub use store::{
    StagedCore, install, installed_core_version, installed_version, rollback, selected_binary,
    selected_core, staged_desktop_core,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Product {
    Core,
    Desktop,
}

impl Product {
    fn repo(self) -> &'static str {
        match self {
            Self::Core => "astynomux-core",
            Self::Desktop => "astynomux",
        }
    }

    fn names(self) -> &'static [&'static str] {
        if cfg!(windows) {
            match self {
                Self::Core => &["astynomux-core.exe"],
                Self::Desktop => &["astynomux.exe", "astynomux-core.exe", "astynomux-cli.exe"],
            }
        } else {
            match self {
                Self::Core => &["astynomux-core"],
                Self::Desktop => &["astynomux", "astynomux-core", "astynomux-cli"],
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReleaseInfo {
    pub version: String,
    pub protocol_major: u32,
    pub protocol_minor: u32,
}

impl ReleaseInfo {
    fn accepts(&self, core: &Self) -> bool {
        self.protocol_major == core.protocol_major && self.protocol_minor <= core.protocol_minor
    }
}

pub fn is_newer(candidate: &str, current: &str) -> Result<bool> {
    Ok(stable(candidate)? > stable(current)?)
}

fn stable(value: &str) -> Result<Version> {
    ensure!(value.len() <= 64, "release version is too long");
    let version = Version::parse(value).context("invalid release version")?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty(),
        "expected a stable release version"
    );
    Ok(version)
}

fn target() -> Result<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Ok("aarch64-apple-darwin")
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "gnu"
    )) {
        Ok("x86_64-unknown-linux-gnu")
    } else if cfg!(all(
        target_os = "windows",
        target_arch = "x86_64",
        target_env = "msvc"
    )) {
        Ok("x86_64-pc-windows-msvc")
    } else {
        anyhow::bail!("no release asset for this operating system and architecture")
    }
}

#[cfg(test)]
mod tests;
