use std::{collections::BTreeMap, fs, io, path::Path, sync::Arc};

use anyhow::{Context, Result, anyhow, bail, ensure};
use cap_std::{ambient_authority, fs::Dir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{DEFAULT, DEFAULT_JSON, WindowLayout, WindowLayouts, parse_document};
use crate::{api::valid_id, catalog::files};

const SELECTOR: &str = "window.json";
const SCHEMA: &str = "layout-v1.schema.json";
const RECEIPT: &str = "shipped-files.json";
const MAX_RECEIPT: usize = 128 * 1024;
const MAX_ENTRIES: usize = 128;
const MAX_LAYOUT: usize = 16 * 1024;
const MAX_MOD: usize = 256 * 1024;

#[derive(Copy, Clone, Eq, PartialEq)]
pub(super) enum Kind {
    Layout,
    Mod,
    Example,
}

impl Kind {
    fn directory(self) -> &'static str {
        match self {
            Self::Layout => "layouts",
            Self::Mod => "mods",
            Self::Example => "examples",
        }
    }
    fn extension(self) -> &'static str {
        match self {
            Self::Layout => "json",
            Self::Mod | Self::Example => "js",
        }
    }
    fn limit(self) -> usize {
        match self {
            Self::Layout => MAX_LAYOUT,
            Self::Mod | Self::Example => MAX_MOD,
        }
    }
    fn filename(self, id: &str) -> String {
        format!("{id}.{}", self.extension())
    }
    fn path(self, id: &str) -> String {
        format!("{}/{}", self.directory(), self.filename(id))
    }
}

pub(super) struct Asset(
    pub(super) Kind,
    pub(super) &'static str,
    pub(super) &'static str,
);
const SHIPPED: &[Asset] = &[
    Asset(Kind::Layout, DEFAULT, DEFAULT_JSON),
    Asset(
        Kind::Example,
        "agent-status",
        include_str!("../../examples/agent-status.js"),
    ),
];

pub fn is_shipped_mod(slug: &str) -> bool {
    SHIPPED.iter().any(|a| a.0 == Kind::Mod && a.1 == slug)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    layout: String,
}

pub(crate) struct ModScan {
    /// Raw slugs. A bad *present* file is not a removal: the host keeps its
    /// last working instance and reports this path-qualified read error.
    pub(crate) files: BTreeMap<String, Result<String>>,
    pub(crate) problems: Vec<String>,
}

/// The user chooses the config location (ancestors may include OS aliases),
/// but the config root itself and everything opened below it must not be links.
pub(crate) fn open_root(root: &Path) -> Result<Dir> {
    fs::create_dir_all(root)?;
    let path = std::path::absolute(root)?;
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            let parent = Dir::open_ambient_dir(parent, ambient_authority())?;
            files::open_dir(&parent, name)
        }
        _ => Ok(Dir::open_ambient_dir(path, ambient_authority())?),
    }
}

fn is_missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn create(dir: &Dir, name: &str, contents: &str) -> Result<()> {
    files::write_new(dir, name, contents.as_bytes())?;
    files::sync_dir(dir)?;
    Ok(())
}

/// The sole config writer owns the catalog lease. Only trusted basenames reach
/// this function; unlinking the reserved pending name never follows a link.
/// Readers see an atomic rename, and an identical document generates no event.
pub(crate) fn write_generated(dir: &Dir, name: &str, contents: &str) -> Result<()> {
    let result = (|| -> Result<()> {
        match files::matches_contents(dir, name, contents.as_bytes()) {
            Ok(true) => return Ok(()),
            Ok(false) => (),
            Err(e) if is_missing(&e) => (),
            Err(e) => return Err(e),
        }
        let pending = format!(".{name}.pending");
        match dir.remove_file(&pending) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        files::write_new(dir, &pending, contents.as_bytes())?;
        dir.rename(&pending, dir, name)?;
        files::sync_dir(dir)?;
        Ok(())
    })();
    result.with_context(|| format!("writing {name}"))
}

pub(crate) struct ConfigFiles {
    root: Dir,
    shipped: &'static [Asset],
    current: Arc<WindowLayouts>,
    // Only startup infrastructure errors (schema, receipts, creation). Errors
    // in user-authored bytes are rediscovered and clear on successful repair.
    startup: Vec<String>,
}

impl ConfigFiles {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        Self::with_assets(root, SHIPPED)
    }

    pub(super) fn with_assets(root: &Path, shipped: &'static [Asset]) -> Result<Self> {
        let mut config = Self {
            root: open_root(root)
                .with_context(|| format!("opening config root {}", root.display()))?,
            shipped,
            current: Arc::default(),
            startup: Vec::new(),
        };
        for kind in [Kind::Layout, Kind::Mod, Kind::Example] {
            // An existing bad node is not an initialization failure: report
            // its current type on each scan, so replacing it clears the error.
            match config.root.symlink_metadata(kind.directory()) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if let Err(e) = files::directory(&config.root, kind.directory(), false) {
                        config
                            .startup
                            .push(format!("creating {}: {e:#}", kind.directory()));
                    }
                }
                Ok(_) | Err(_) => (),
            }
        }
        if let Err(e) = config.install_shipped() {
            config.startup.push(format!("plugin-host/{RECEIPT}: {e:#}"));
        }
        let schema = serde_json::to_string_pretty(&schemars::schema_for!(WindowLayout))? + "\n";
        if let Err(e) = write_generated(&config.root, SCHEMA, &schema) {
            config.startup.push(format!("{e:#}"));
        }
        // Never replace a malformed authored selector on startup; the clean
        // embedded snapshot works even when no authored document can parse.
        match config.root.symlink_metadata(SELECTOR) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Err(e) = create(&config.root, SELECTOR, "{\"layout\":\"default\"}\n") {
                    config.startup.push(format!("creating {SELECTOR}: {e:#}"));
                }
            }
            Err(e) => config.startup.push(format!("{SELECTOR}: {e}")),
            Ok(_) => (),
        }
        Ok(config)
    }

    fn dir(&self, kind: Kind) -> Result<Dir> {
        files::open_dir(&self.root, kind.directory().as_ref()).with_context(|| kind.directory())
    }

    fn asset(&self, kind: Kind, id: &str) -> Option<&'static str> {
        self.shipped
            .iter()
            .find(|a| a.0 == kind && a.1 == id)
            .map(|a| a.2)
    }

    // The receipt only recognizes an untouched *prior* app release. It has no
    // authority to supply a layout or executable bytes. An unrecognized copy
    // is left intact for inspection; all reads below enforce the embedded data.
    fn install_shipped(&mut self) -> Result<()> {
        let load = (|| -> Result<_> {
            let control = files::directory(&self.root, "plugin-host", true)?;
            let receipts = match files::text(&control, RECEIPT.as_ref(), MAX_RECEIPT) {
                Ok(s) => serde_json::from_str::<BTreeMap<String, String>>(&s)
                    .context("invalid shipped file receipts")?,
                Err(e) if is_missing(&e) => BTreeMap::new(),
                Err(e) => return Err(e),
            };
            Ok((control, receipts))
        })();
        let (control, receipts) = match load {
            Ok((control, receipts)) => (Some(control), receipts),
            Err(e) => {
                // No trusted baseline for upgrades. Still install missing
                // files and use embedded bytes, without masking this error.
                self.startup.push(format!("plugin-host/{RECEIPT}: {e:#}"));
                (None, BTreeMap::new())
            }
        };
        let mut next = BTreeMap::new();
        for Asset(kind, id, contents) in self.shipped {
            let path = kind.path(id);
            let previous = receipts.get(&path);
            let install = (|| -> Result<bool> {
                // A replaced or unreadable directory is diagnosed on scan.
                let Ok(dir) = self.dir(*kind) else {
                    return Ok(false);
                };
                let name = kind.filename(id);
                match files::text(&dir, name.as_ref(), kind.limit()) {
                    Ok(s) if s == *contents => (),
                    Ok(s) if previous.is_some_and(|hash| *hash == digest(&s)) => {
                        write_generated(&dir, &name, contents)?;
                    }
                    Err(e) if is_missing(&e) => create(&dir, &name, contents)?,
                    // The scan diagnoses the actual bad bytes/path and keeps
                    // doing so until fixed, without writing on every event.
                    Ok(_) | Err(_) => return Ok(false),
                }
                Ok(true)
            })();
            match install {
                Ok(true) => {
                    next.insert(path, digest(contents));
                }
                other => {
                    if let Err(e) = other {
                        self.startup.push(format!("installing {path}: {e:#}"));
                    }
                    if let Some(hash) = previous {
                        next.insert(path, hash.clone());
                    }
                }
            }
        }
        if let Some(control) = control
            && next != receipts
        {
            write_generated(
                &control,
                RECEIPT,
                &(serde_json::to_string_pretty(&next)? + "\n"),
            )?;
        }
        Ok(())
    }

    fn text(&self, dir: &Dir, kind: Kind, id: &str) -> Result<String> {
        let name = kind.filename(id);
        let shipped = self.asset(kind, id);
        let text = files::text(dir, name.as_ref(), kind.limit()).with_context(|| {
            if shipped.is_some() {
                format!(
                    "{}/{}: shipped file unavailable; clone first",
                    kind.directory(),
                    name
                )
            } else {
                format!("{}/{}", kind.directory(), name)
            }
        })?;
        ensure!(
            shipped.is_none_or(|canonical| text == canonical),
            "{}/{}: refused edit to shipped file; clone first",
            kind.directory(),
            name
        );
        Ok(text)
    }

    fn names(
        &self,
        dir: &Dir,
        kind: Kind,
        problems: &mut Vec<String>,
    ) -> Result<(Vec<String>, usize)> {
        let mut names = Vec::new();
        let mut count = 0;
        for (i, entry) in dir.entries()?.enumerate() {
            ensure!(i < MAX_ENTRIES, "directory exceeds {MAX_ENTRIES} entries");
            count = i + 1;
            let filename = entry?.file_name();
            let path = Path::new(&filename);
            if path.extension().and_then(|s| s.to_str()) != Some(kind.extension()) {
                continue;
            }
            if let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|id| valid_id(id))
            {
                names.push(id.to_owned());
            } else {
                problems.push(format!(
                    "{}/{filename:?}: invalid portable filename",
                    kind.directory()
                ));
            }
        }
        names.sort_unstable();
        for asset in self.shipped.iter().filter(|a| a.0 == kind) {
            if names.binary_search_by(|s| s.as_str().cmp(asset.1)).is_err() {
                problems.push(format!(
                    "{}: shipped file missing; restart to reinstall or clone first",
                    kind.path(asset.1)
                ));
            }
        }
        Ok((names, count))
    }

    fn cut(&self, id: &str, problems: &mut Vec<String>) -> Result<WindowLayouts> {
        ensure!(
            valid_id(id),
            "{SELECTOR}: invalid layout slug; expected a portable name"
        );
        let kind = Kind::Layout;
        let dir = self.dir(kind)?;
        let (names, _) = self.names(&dir, kind, problems).context("layouts")?;
        let mut active = None;
        let mut valid = Vec::new();
        for name in names {
            let doc = self
                .text(&dir, kind, &name)
                .and_then(|s| parse_document::<WindowLayout>(&s).with_context(|| kind.path(&name)));
            match doc {
                Ok(layout) => {
                    if name == id {
                        active = Some(Ok(layout));
                    }
                    valid.push(name);
                }
                Err(e) if name == id => active = Some(Err(e)),
                Err(e) => problems.push(format!("{e:#}")),
            }
        }
        let layout = active
            .ok_or_else(|| anyhow!("{SELECTOR}: selected {} does not exist", kind.path(id)))??;
        Ok(WindowLayouts {
            active: id.to_owned(),
            layout,
            names: valid,
            shipped: self
                .shipped
                .iter()
                .filter(|a| a.0 == kind)
                .map(|a| a.1.to_owned())
                .collect(),
        })
    }

    pub(crate) fn refresh_layouts(&mut self) -> Vec<String> {
        let mut problems = self.startup.clone();
        let selection = files::text(&self.root, SELECTOR.as_ref(), MAX_LAYOUT)
            .and_then(|s| Ok(parse_document::<Selection>(&s)?))
            .context(SELECTOR);
        match selection.and_then(|s| self.cut(&s.layout, &mut problems)) {
            Ok(cut) => self.commit(cut),
            Err(e) => problems.push(format!(
                "{e:#}; keeping last working layout '{}'",
                self.current.active
            )),
        }
        problems.sort_unstable();
        problems
    }

    fn commit(&mut self, cut: WindowLayouts) {
        if cut != *self.current {
            self.current = Arc::new(cut);
        }
    }

    pub(crate) fn layouts(&self) -> Arc<WindowLayouts> {
        Arc::clone(&self.current)
    }

    pub(crate) fn select_layout(&mut self, id: &str) -> Result<()> {
        let cut = self.cut(id, &mut Vec::new())?;
        let selection = Selection { layout: id.into() };
        write_generated(
            &self.root,
            SELECTOR,
            &(serde_json::to_string(&selection)? + "\n"),
        )?;
        self.commit(cut);
        Ok(())
    }

    pub(crate) fn scan_mods(&self) -> Result<ModScan> {
        let kind = Kind::Mod;
        let dir = self.dir(kind)?;
        let mut problems = Vec::new();
        let (names, _) = self.names(&dir, kind, &mut problems).context("mods")?;
        let files = names
            .into_iter()
            .map(|name| {
                let contents = self.text(&dir, kind, &name);
                (name, contents)
            })
            .collect();
        problems.sort_unstable();
        Ok(ModScan { files, problems })
    }

    pub(crate) fn clone_layout(&self, source: &str, name: &str) -> Result<()> {
        self.copy(Kind::Layout, source, name)
    }

    pub(crate) fn clone_mod(&self, source: &str, name: &str) -> Result<()> {
        self.copy(Kind::Mod, source, name)
    }

    fn copy(&self, kind: Kind, source: &str, dest: &str) -> Result<()> {
        ensure!(
            valid_id(source) && valid_id(dest),
            "clone requires two portable slugs"
        );
        ensure!(
            self.asset(kind, dest).is_none(),
            "{} is shipped; clone to a new slug",
            kind.path(dest)
        );
        let dir = self.dir(kind)?;
        let (names, count) = self
            .names(&dir, kind, &mut Vec::new())
            .with_context(|| kind.directory())?;
        ensure!(
            count < MAX_ENTRIES,
            "{} is full ({MAX_ENTRIES} entries)",
            kind.directory()
        );
        let authored;
        let contents = match self.asset(kind, source) {
            Some(canonical) => canonical,
            None => {
                if names.binary_search_by(|s| s.as_str().cmp(source)).is_err() {
                    bail!("{} does not exist", kind.path(source));
                }
                authored = self.text(&dir, kind, source)?;
                &authored
            }
        };
        create(&dir, &kind.filename(dest), contents)
            .with_context(|| format!("creating {} (clone needs a new filename)", kind.path(dest)))
    }
}

fn digest(contents: &str) -> String {
    format!("{:x}", Sha256::digest(contents.as_bytes()))
}
