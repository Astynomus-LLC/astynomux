use std::{
    collections::BTreeSet,
    ffi::OsStr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use cap_std::fs::Dir;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{CONTROL, PACKAGES, files};
use crate::api::{API_VERSION, Permission, valid_id};

const MANIFEST: &str = "manifest.json";
const MAX_MANIFEST: usize = 16 * 1024;
pub(super) const MAX_SOURCE: usize = 256 * 1024;

#[derive(Debug)]
pub(crate) struct Package {
    pub id: String,
    pub name: String,
    pub source: String,
    pub relative_path: PathBuf,
    pub fingerprint: String,
    pub permissions: BTreeSet<Permission>,
}

// Extra metadata has no authority; only the user-owned PolicyStore can grant
// or enable. Unsupported versions and unknown permission names are errors.
#[derive(Deserialize)]
struct Manifest {
    api_version: u32,
    id: String,
    name: String,
    entry: String,
    #[serde(default)]
    permissions: BTreeSet<Permission>,
}

pub(super) struct Input {
    dir: Dir,
    relative_path: PathBuf,
    manifest: Manifest,
    raw: Option<String>,
}

pub(super) struct Loaded {
    pub package: Package,
    entry: String,
    raw: Option<String>,
}

impl Input {
    pub(super) fn open(parent: &Dir, name: &OsStr) -> Result<Option<Self>> {
        let metadata = parent.symlink_metadata(name)?;
        files::check_not_link(&metadata)?;
        if metadata.is_dir() {
            let dir = files::open_dir(parent, name)?;
            let raw = files::text(&dir, MANIFEST.as_ref(), MAX_MANIFEST)
                .context("reading manifest.json")?;
            let manifest: Manifest = serde_json::from_str(&raw).context("invalid manifest.json")?;
            ensure!(
                manifest.api_version == API_VERSION,
                "unsupported plugin API version {}",
                manifest.api_version
            );
            ensure!(valid_id(&manifest.id), "invalid plugin id");
            ensure!(
                !manifest.name.trim().is_empty()
                    && manifest.name.len() <= 128
                    && !manifest.name.chars().any(char::is_control),
                "invalid plugin display name"
            );
            ensure!(
                manifest.entry.strip_suffix(".js").is_some_and(valid_id),
                "entry must be one portable lowercase slug ending in .js (no path components)"
            );
            Ok(Some(Self {
                dir,
                relative_path: Path::new(name).join(&manifest.entry),
                raw: Some(raw),
                manifest,
            }))
        } else {
            ensure!(
                metadata.is_file(),
                "not a regular file or package directory"
            );
            if Path::new(name).extension() != Some(OsStr::new("js")) {
                return Ok(None);
            }
            let entry = name
                .to_str()
                .context("script name must be a portable slug ending in .js")?;
            let id = entry
                .strip_suffix(".js")
                .filter(|id| valid_id(id))
                .context("invalid standalone script id")?;
            Ok(Some(Self {
                dir: parent.try_clone()?,
                relative_path: PathBuf::from(name),
                raw: None,
                manifest: Manifest {
                    api_version: API_VERSION,
                    id: id.to_owned(),
                    name: id.to_owned(),
                    entry: entry.to_owned(),
                    permissions: BTreeSet::new(),
                },
            }))
        }
    }

    pub(super) fn id(&self) -> &str {
        &self.manifest.id
    }

    pub(super) fn read(self) -> Result<Loaded> {
        let Manifest {
            id,
            name,
            entry,
            permissions,
            ..
        } = self.manifest;
        let source = files::text(&self.dir, entry.as_ref(), MAX_SOURCE)
            .with_context(|| format!("reading entry '{entry}'"))?;
        // Length framing keeps the boundary between ID, manifest and JS
        // unambiguous. Hash only the exact bytes this instance would evaluate.
        let mut hash = Sha256::new();
        hash.update(b"astynomux desktop plugin v1\0");
        for field in [
            id.as_str(),
            self.raw.as_deref().unwrap_or_default(),
            source.as_str(),
        ] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
        Ok(Loaded {
            entry,
            raw: self.raw,
            package: Package {
                id,
                name,
                source,
                relative_path: self.relative_path,
                fingerprint: format!("{:x}", hash.finalize()),
                permissions,
            },
        })
    }
}

impl Loaded {
    pub(super) fn publish(&self, control: &Dir, packages: &Dir, root: &Path) -> Result<()> {
        // V1 has no resource or module loader. Install only the bytes we just
        // validated, not an arbitrary tree (which might contain secrets, link
        // cycles, streams or a file made to look like host policy).
        let staging = tempfile::tempdir_in(root.join(CONTROL))?;
        let stage = files::open_dir(
            control,
            staging.path().file_name().context("missing staging name")?,
        )?;
        let dest = if let Some(raw) = &self.raw {
            let payload = files::directory(&stage, "payload", true)?;
            files::write_new(&payload, MANIFEST, raw.as_bytes())?;
            files::write_new(&payload, &self.entry, self.package.source.as_bytes())?;
            files::sync_dir(&payload)?;
            &self.package.id
        } else {
            files::write_new(&stage, "payload", self.package.source.as_bytes())?;
            &self.entry
        };
        files::publish(&stage, packages, staging.path(), &root.join(PACKAGES), dest)
    }
}
