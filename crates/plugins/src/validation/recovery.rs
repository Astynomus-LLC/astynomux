use super::{Providers, files, missing};
use crate::window_config::write_generated;
use anyhow::{Context, Result, bail, ensure};
use cap_std::{ambient_authority, fs::Dir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{io, path::Path};

/// The host is the only writer of backups, inventory and failure records. A CLI
/// check can only create a ticket for the exact failed generation + new bytes.
pub(crate) struct Recovery(Dir);
#[derive(Serialize, Deserialize)]
struct Fault {
    digest: String,
    message: String,
}
pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn name(path: &Path) -> String {
    digest(path.as_os_str().as_encoded_bytes())
}
fn ticket(path: &Path, bad: &str, good: &str) -> String {
    format!("{}.{}.{}.ok", name(path), bad, good)
}

impl Recovery {
    pub(crate) fn open(control: &Dir) -> Result<Self> {
        Ok(Self(files::directory(control, "validation", true)?))
    }
    pub(crate) fn existing(root: &Path) -> Result<Option<Self>> {
        let open = || -> Result<Self> {
            let root = Dir::open_ambient_dir(root, ambient_authority())?;
            let control = files::open_dir(&root, "plugin-host".as_ref())?;
            Ok(Self(files::open_dir(&control, "validation".as_ref())?))
        };
        match open() {
            Err(e) if missing(&e) => Ok(None),
            other => other.map(Some),
        }
    }
    pub(crate) fn providers(&self, root: &Path) -> Result<Providers> {
        match files::text(&self.0, "providers.json".as_ref(), 8 << 20) {
            Ok(text) => {
                let mut cut: Providers = serde_json::from_str(&text)?;
                if cut.panes.is_empty() && cut.panels.is_empty() {
                    return Ok(cut);
                }
                let root = Dir::open_ambient_dir(root, ambient_authority())?;
                let control = files::open_dir(&root, "plugin-host".as_ref())?;
                if !files::host_active(&control)? {
                    cut.sources.retain(|owner, (path, fingerprint)| {
                        crate::catalog::provider_generation(&root, owner, path)
                            .is_ok_and(|hash| hash == *fingerprint)
                    });
                    let current = |name: &String| {
                        name.split_once('.')
                            .is_some_and(|(owner, _)| cut.sources.contains_key(owner))
                    };
                    cut.panes.retain(current);
                    cut.panels.retain(current);
                }
                Ok(cut)
            }
            Err(e) if missing(&e) => Ok(Providers::default()),
            Err(e) => Err(e),
        }
    }

    /// Fail before committing a candidate's staged storage if its recovery
    /// copy cannot be written. Restore the previous copy on activation failure.
    pub(crate) fn with_working_mod(
        &self,
        update: Option<(&str, &str)>,
        publish: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let Some((slug, source)) = update else {
            return publish();
        };
        let prior = self.last_mod(slug)?;
        if prior.as_deref() == Some(source) {
            return publish();
        }
        self.save_mod(slug, source)?;
        if let Err(error) = publish() {
            match prior {
                Some(old) => self.save_mod(slug, &old),
                None => self.forget_mod(slug),
            }
            .context("Restoring the previous mod checkpoint")?;
            return Err(error);
        }
        Ok(())
    }
    pub(crate) fn publish_providers(&self, providers: &Providers) -> Result<()> {
        write_generated(
            &self.0,
            "providers.json",
            &serde_json::to_string(providers)?,
        )
    }
    pub(crate) fn save_mod(&self, slug: &str, source: &str) -> Result<()> {
        write_generated(&self.0, &format!("mod-{slug}.js"), source)
    }
    pub(crate) fn last_mod(&self, slug: &str) -> Result<Option<String>> {
        match files::text(&self.0, format!("mod-{slug}.js").as_ref(), 256 << 10) {
            Err(e) if missing(&e) => Ok(None),
            other => other.map(Some),
        }
    }
    pub(crate) fn forget_mod(&self, slug: &str) -> Result<()> {
        self.remove(&format!("mod-{slug}.js"))
    }
    fn remove(&self, name: &str) -> Result<()> {
        match self.0.remove_file(name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }
    fn fault(&self, path: &Path) -> Result<Option<Fault>> {
        match files::text(&self.0, format!("{}.fault", name(path)).as_ref(), 8192) {
            Ok(text) => Ok(Some(serde_json::from_str(&text)?)),
            Err(e) if missing(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub(crate) fn record(&self, key: &Path, digest: &str, message: &str) -> Result<()> {
        let fault = Fault {
            digest: digest.into(),
            message: message.into(),
        };
        write_generated(
            &self.0,
            &format!("{}.fault", name(key)),
            &serde_json::to_string(&fault)?,
        )
    }
    pub(super) fn checked(&self, key: &Path, source: &str) -> Result<()> {
        let Some(fault) = self.fault(key)? else {
            return Ok(());
        };
        let good = digest(source.as_bytes());
        ensure!(
            good != fault.digest,
            "{}. Edit the failed renderer before checking again.",
            fault.message
        );
        let ticket = ticket(key, &fault.digest, &good);
        match files::write_new(&self.0, &ticket, b"checked") {
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists) =>
            {
                ()
            }
            result => result?,
        }
        Ok(())
    }
    /// True means this is the explicitly checked repair of a quarantined source.
    pub(crate) fn admitted(&self, key: &Path, candidate: &str) -> Result<bool> {
        if let Some(fault) = self.fault(key)? {
            let diagnostic = || {
                format!(
                    "{}. Run check on the repaired file before reloading.",
                    fault.message
                )
            };
            if candidate == fault.digest {
                bail!("{}", diagnostic())
            }
            let ok = files::text(&self.0, ticket(key, &fault.digest, candidate).as_ref(), 7)
                .context(diagnostic())?;
            ensure!(ok == "checked", "{}", diagnostic());
            return Ok(true);
        }
        Ok(false)
    }
    pub(crate) fn applied(&self, key: &Path, candidate: &str) -> Result<()> {
        if let Some(fault) = self.fault(key)? {
            self.remove(&ticket(key, &fault.digest, candidate))?;
            self.remove(&format!("{}.fault", name(key)))?;
        }
        Ok(())
    }
}
