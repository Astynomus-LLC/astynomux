//! Package bytes are untrusted. The desktop owns policy and storage in a sibling
//! directory that is never searched for plugins. Nothing here evaluates script.

pub(crate) mod files;
mod package;
mod policy;
#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use cap_std::{ambient_authority, fs::Dir};

use self::{
    package::Input,
    policy::{ModPolicy, PolicyStore, Shortcuts},
};
use crate::api::Permission;

pub(crate) use package::Package;
pub(crate) use policy::{Overrides, Policy};

const MAX_ENTRIES: usize = 128;
const PACKAGES: &str = "plugins";
const CONTROL: &str = "plugin-host";

pub(crate) fn check_package(folder: &Path) -> Result<Package> {
    let parent = Dir::open_ambient_dir(
        folder.parent().context("missing package parent")?,
        ambient_authority(),
    )?;
    Ok(
        Input::open(&parent, folder.file_name().context("missing package name")?)?
            .context("not a package")?
            .read()?
            .package,
    )
}

/// Inspect the same no-follow inputs as discovery, without reconciling
/// policy or running guest code. A deleted/edited package cannot supply old
/// registrations to an offline layout check.
pub(crate) fn provider_generation(root: &Dir, id: &str, path: &Path) -> Result<String> {
    if let Some(slug) = id.strip_prefix("mod:") {
        ensure!(crate::api::valid_id(slug), "invalid mod id");
        let dir = files::open_dir(root, "mods".as_ref())?;
        let text = files::text(&dir, format!("{slug}.js").as_ref(), package::MAX_SOURCE)?;
        return Ok(crate::validation::digest(text.as_bytes()));
    }
    let Some(std::path::Component::Normal(name)) = path.components().next() else {
        bail!("invalid package path");
    };
    let dir = files::open_dir(root, PACKAGES.as_ref())?;
    let package = Input::open(&dir, name)?
        .context("missing provider")?
        .read()?
        .package;
    ensure!(
        package.id == id && package.relative_path == path,
        "provider changed"
    );
    Ok(package.fingerprint)
}

pub(crate) struct Discovery {
    pub packages: BTreeMap<String, Package>,
    pub errors: Vec<String>,
}

pub(crate) struct Catalog {
    root: PathBuf,
    config: Dir,
    control: Dir,
    store: PathBuf,
    policy: PolicyStore,
    mod_policy: Option<ModPolicy>,
    shortcuts: Shortcuts,
    _lease: fs::File,
}

impl Catalog {
    pub(crate) fn open(config_dir: &Path) -> Result<Self> {
        fs::create_dir_all(config_dir)?;
        let root = config_dir.canonicalize()?;
        let config = Dir::open_ambient_dir(&root, ambient_authority())?;
        let control = files::directory(&config, CONTROL, true)?;
        // Never unlink a lock file: a later opener must lock the same inode.
        let lease = files::lock(&control)?;
        files::directory(&config, PACKAGES, false)?;
        files::directory(&control, "storage", true)?;
        let store = root.join(CONTROL).join("storage");
        let policy = PolicyStore::open(&control)?;
        let shortcuts = Shortcuts::open(&control)?;
        Ok(Self {
            root,
            config,
            control,
            store,
            policy,
            shortcuts,
            mod_policy: None,
            _lease: lease,
        })
    }

    pub(crate) fn control(&self) -> &Dir {
        &self.control
    }

    pub(crate) fn root_dir(&self) -> &Dir {
        &self.config
    }

    pub(crate) fn state_dir(&self) -> &Path {
        &self.store
    }

    pub(crate) fn shortcuts(&self, id: &str) -> Option<&Overrides> {
        self.shortcuts.get(id)
    }

    pub(crate) fn shortcut_owner(&self, key: &str) -> Option<&str> {
        self.shortcuts.owner(key)
    }

    pub(crate) fn publish_shortcuts(
        &mut self,
        id: &str,
        prefs: Option<Overrides>,
        keys: Option<&BTreeMap<String, String>>,
    ) -> Result<()> {
        self.shortcuts.publish(&self.control, id, prefs, keys)
    }

    pub(crate) fn reconcile_mods(&mut self, present: impl Fn(&str) -> bool) -> Result<()> {
        if self.mod_policy.is_none() {
            self.mod_policy = Some(ModPolicy::open(&self.control)?);
        }
        self.mod_policy
            .as_mut()
            .unwrap()
            .reconcile(&self.control, present)
    }

    pub(crate) fn mod_enabled(&self, slug: &str) -> bool {
        self.mod_policy
            .as_ref()
            .is_some_and(|p| p.enabled.contains(slug))
    }

    pub(crate) fn set_mod_enabled(&mut self, slug: &str, on: bool) -> Result<()> {
        self.mod_policy
            .as_mut()
            .context("Mod preferences unavailable")?
            .set(&self.control, slug, on)
    }

    // Do not run an arbitrary prefix of a truncated listing: an unseen entry
    // may be a duplicate of one we would otherwise activate. Sort only names.
    fn names(packages: &Dir) -> Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in packages.entries()? {
            ensure!(
                names.len() < MAX_ENTRIES,
                "plugin directory exceeds {MAX_ENTRIES} entries"
            );
            names.push(entry?.file_name());
        }
        names.sort_unstable();
        Ok(names)
    }

    pub(crate) fn discover(&self) -> Result<Discovery> {
        let mut discovery = Discovery {
            packages: BTreeMap::new(),
            errors: Vec::new(),
        };
        let mut seen = BTreeSet::new();
        let packages = files::open_dir(&self.config, PACKAGES.as_ref())?;
        for name in Self::names(&packages)? {
            let inspect = (|| -> Result<()> {
                let Some(input) = Input::open(&packages, &name)? else {
                    return Ok(());
                };
                // Reserve the ID even if this descriptor's entry cannot be read.
                // No first/last-wins behavior, including for a third claimant.
                if !seen.insert(input.id().to_owned()) {
                    discovery.packages.remove(input.id());
                    bail!("duplicate plugin id '{}' (all copies excluded)", input.id());
                }
                let package = input.read()?.package;
                discovery.packages.insert(package.id.clone(), package);
                Ok(())
            })();
            if let Err(error) = inspect {
                discovery.errors.push(format!("{name:?}: {error:#}"));
            }
        }
        self.policy.reconcile(&self.control, &discovery.packages)?;
        Ok(discovery)
    }

    pub(crate) fn install(&self, path: &Path) -> Result<String> {
        let absolute = std::path::absolute(path)?;
        let name = absolute
            .file_name()
            .context("select a package folder or a .js file")?;
        // The user selects the parent; lookup of the selected final component
        // and every package-provided filename uses a no-follow directory handle.
        let parent = absolute
            .parent()
            .context("missing source parent")?
            .canonicalize()?;
        let source = parent.join(name);
        let parent = Dir::open_ambient_dir(parent, ambient_authority())?;
        files::check_not_link(&parent.symlink_metadata(name)?)?;
        // Canonical spelling also catches aliases of the config path. Do not
        // use this string to open manifest or entry bytes after the check.
        let canonical = source.canonicalize()?;
        for protected in [self.root.join(PACKAGES), self.root.join(CONTROL)] {
            ensure!(
                !canonical.starts_with(&protected) && !protected.starts_with(&canonical),
                "install source overlaps the plugin catalog"
            );
        }
        let input = Input::open(&parent, name)?.context("select a package folder or a .js file")?;
        let id = input.id();
        let packages = files::open_dir(&self.config, PACKAGES.as_ref())?;
        let names = Self::names(&packages)?;
        ensure!(names.len() < MAX_ENTRIES, "plugin directory is full");
        // Reserve both standard installation names, including dangling links,
        // and detect manually installed folders whose basename isn't their id.
        let script_name = format!("{id}.js");
        for dest in [id, script_name.as_str()] {
            match packages.symlink_metadata(dest) {
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
                Ok(_) => bail!("plugin install destination '{dest}' already exists"),
            }
        }
        for existing in names {
            if let Ok(Some(other)) = Input::open(&packages, &existing) {
                ensure!(other.id() != id, "plugin id '{id}' is already installed");
            }
        }
        let loaded = input.read()?;
        // Important even for a byte-identical reinstall: the prior installation
        // could have been removed manually since the last discovery. Clear its
        // authority *before* publishing any bytes, including across a crash.
        self.policy.forget(&self.control, &loaded.package.id)?;
        loaded.publish(&self.control, &packages, &self.root)?;
        Ok(loaded.package.id)
    }

    pub(crate) fn policy(&self, package: &Package) -> Policy {
        self.policy.get(package)
    }

    pub(crate) fn set_enabled(&mut self, package: &Package, on: bool) -> Result<()> {
        self.policy
            .update(&self.control, package, |policy| policy.enabled = on)
    }

    pub(crate) fn set_grant(
        &mut self,
        package: &Package,
        perm: Permission,
        allow: bool,
    ) -> Result<()> {
        ensure!(
            !allow || package.permissions.contains(&perm),
            "plugin did not declare {}",
            perm.as_str()
        );
        self.policy.update(&self.control, package, |policy| {
            if allow {
                policy.grants.insert(perm);
            } else {
                policy.grants.remove(&perm);
            }
        })
    }
}
