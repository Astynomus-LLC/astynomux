use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use cap_std::{ambient_authority, fs::Dir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    DEFAULT, DEFAULT_JSON, LAYOUT_SCHEMA, MAX_LAYOUT, WindowLayout, WindowLayouts, parse_document,
};
use crate::{
    ValidationNotice,
    api::valid_id,
    catalog::files,
    validation::layout::{self, Providers},
};

const SELECTOR: &str = "window.json";
const SCHEMA: &str = "layout-v1.schema.json";
const RECEIPT: &str = "shipped-files.json";
const MAX_RECEIPT: usize = 128 * 1024;
const MAX_ENTRIES: usize = 128;
const WORKING: &str = "working-layout.json";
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
        Kind::Layout,
        "kanban",
        include_str!("../../examples/kanban.json"),
    ),
    Asset(
        Kind::Mod,
        "longest-waiting",
        include_str!("../../examples/longest-waiting.js"),
    ),
    Asset(
        Kind::Example,
        "agent-status",
        include_str!("../../examples/agent-status.js"),
    ),
    Asset(
        Kind::Example,
        "session-pulse",
        include_str!("../../examples/session-pulse.js"),
    ),
];

pub fn is_shipped_mod(slug: &str) -> bool {
    SHIPPED.iter().any(|a| a.0 == Kind::Mod && a.1 == slug)
}

pub(crate) fn check_managed(relative: &Path, source: &str) -> Result<()> {
    let Some(dir) = relative.parent() else {
        return Ok(());
    };
    if dir != Path::new("mods") && dir != Path::new("layouts") {
        return Ok(());
    }
    ensure!(
        relative
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(valid_id),
        "{}:1: invalid portable filename",
        relative.display()
    );
    if let Some(asset) = SHIPPED
        .iter()
        .find(|asset| relative == Path::new(&asset.0.path(asset.1)))
    {
        unchanged(relative, source, asset.2)?;
    }
    Ok(())
}

fn unchanged(path: &Path, text: &str, canonical: &str) -> Result<()> {
    if text != canonical {
        let common = text
            .bytes()
            .zip(canonical.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let line = 1 + text.as_bytes()[..common]
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        bail!(
            "{}:{line}: refused edit to shipped file; clone first",
            path.display()
        );
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    layout: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint<'a> {
    layout: Cow<'a, str>,
    source: Cow<'a, str>,
}

struct Candidate {
    cut: WindowLayouts,
    source: String,
}

fn failure(path: &Path, line: usize, reason: impl std::fmt::Display) -> ValidationNotice {
    ValidationNotice {
        path: path.into(),
        message: format!("{}:{line}: {reason}", path.display()),
        can_revert: true,
    }
}

fn validate_file(
    path: &Path,
    source: &str,
    providers: &Providers,
) -> Result<WindowLayout, ValidationNotice> {
    layout::validate(path, source, providers).map_err(|errors| ValidationNotice {
        path: path.into(),
        message: crate::validation::report(errors).to_string(),
        can_revert: true,
    })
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
    path: PathBuf,
    providers: Providers,
    source: Option<String>,
    checkpoint_problem: Option<String>,
    // A loaded checkpoint is fallback only until the first authored cut is
    // validated against this session's providers.
    applied: bool,
    notice: Option<ValidationNotice>,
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
            path: std::path::absolute(root)?,
            providers: Providers::default(),
            source: None,
            checkpoint_problem: None,
            applied: false,
            notice: None,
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
        let schema = serde_json::to_string_pretty(&*LAYOUT_SCHEMA)? + "\n";
        if let Err(e) = write_generated(&config.root, SCHEMA, &schema) {
            config.startup.push(format!("{e:#}"));
        }
        if let Err(e) = config.restore_checkpoint() {
            let path = config.path.join("plugin-host").join(WORKING);
            config.checkpoint_problem = Some(format!(
                "{}:1: {e:#}; ignoring invalid recovery copy",
                path.display()
            ));
        }
        // A missing authored selector in an existing installation is also a
        // failed edit; don't silently select default over a saved user layout.
        match config.root.symlink_metadata(SELECTOR) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && config.source.is_none() => {
                if let Err(e) = create(&config.root, SELECTOR, "{\"layout\":\"default\"}\n") {
                    config.startup.push(format!("creating {SELECTOR}: {e:#}"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => config.startup.push(format!("{SELECTOR}: {e}")),
            Ok(_) => (),
        }
        Ok(config)
    }

    fn restore_checkpoint(&mut self) -> Result<()> {
        let control = files::directory(&self.root, "plugin-host", true)?;
        let text = match files::text(&control, WORKING.as_ref(), MAX_LAYOUT * 6 + 256) {
            Ok(text) => text,
            Err(e) if is_missing(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        let record: Checkpoint<'_> = serde_json::from_str(&text)?;
        ensure!(valid_id(&record.layout), "invalid saved layout name");
        // A previous release's shipped bytes never override this binary's.
        let source = match self.asset(Kind::Layout, &record.layout) {
            Some(canonical) => canonical.to_owned(),
            None => record.source.into_owned(),
        };
        let path = self.path.join(Kind::Layout.path(&record.layout));
        let layout = layout::from_checkpoint(&path, &source).map_err(crate::validation::report)?;
        let current = Arc::make_mut(&mut self.current);
        current.active = record.layout.into_owned();
        current.layout = layout;
        if current.active != DEFAULT {
            current.names.push(current.active.clone());
            current.names.sort_unstable();
        }
        self.source = Some(source);
        Ok(())
    }

    pub(crate) fn set_layout_providers(&mut self, providers: Providers) {
        self.providers = providers;
    }

    pub(crate) fn layout_notice(&self) -> Option<&ValidationNotice> {
        self.notice.as_ref()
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
        let path = if kind == Kind::Layout {
            self.path.join(kind.path(id))
        } else {
            PathBuf::from(kind.path(id))
        };
        let text = files::text(dir, name.as_ref(), kind.limit()).with_context(|| {
            let location = if kind == Kind::Layout { ":1" } else { "" };
            let reason = if shipped.is_some() {
                "shipped file unavailable; clone first"
            } else {
                "cannot read file"
            };
            format!("{}{location}: {reason}", path.display())
        })?;
        if let Some(canonical) = shipped {
            unchanged(&path, &text, canonical)?;
        }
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
                let invalid = self.path.join(kind.directory()).join(&filename);
                problems.push(format!(
                    "{}:1: invalid portable filename",
                    invalid.display()
                ));
            }
        }
        names.sort_unstable();
        for asset in self.shipped.iter().filter(|a| a.0 == kind) {
            if names.binary_search_by(|s| s.as_str().cmp(asset.1)).is_err() {
                let path = self.path.join(kind.path(asset.1));
                problems.push(format!(
                    "{}:1: shipped file missing; restart to reinstall or clone first",
                    path.display()
                ));
            }
        }
        Ok((names, count))
    }

    fn cut(
        &self,
        id: &str,
        allow_applied: bool,
        selector_line: usize,
        problems: &mut Vec<String>,
    ) -> Result<Candidate, ValidationNotice> {
        let selector = self.path.join(SELECTOR);
        if !valid_id(id) {
            return Err(failure(
                &selector,
                selector_line,
                "Invalid layout slug; expected a portable name.",
            ));
        }
        let kind = Kind::Layout;
        let active_path = self.path.join(kind.path(id));
        let dir = self
            .dir(kind)
            .map_err(|e| failure(&active_path, 1, format!("{e:#}")))?;
        let (names, _) = self
            .names(&dir, kind, problems)
            .map_err(|e| failure(&active_path, 1, format!("Cannot enumerate layouts: {e:#}")))?;
        let mut active = None;
        let mut valid = Vec::new();
        for name in names {
            let path = self.path.join(kind.path(&name));
            let doc = self
                .text(&dir, kind, &name)
                .map_err(|e| ValidationNotice {
                    path: path.clone(),
                    message: format!("{e:#}"),
                    can_revert: true,
                })
                .and_then(|source| {
                    // Refreshing an exact, already-applied cut is not applying
                    // an edit. Its unavailable surfaces continue to collapse.
                    let unchanged = allow_applied
                        && self.applied
                        && name == self.current.active
                        && self.source.as_deref() == Some(&source);
                    let layout = if unchanged {
                        self.current.layout.clone()
                    } else {
                        validate_file(&path, &source, &self.providers)?
                    };
                    Ok((layout, source))
                });
            match doc {
                Ok(document) => {
                    if name == id {
                        active = Some(Ok(document));
                    }
                    valid.push(name);
                }
                Err(e) if name == id => active = Some(Err(e)),
                Err(e) => problems.push(e.message),
            }
        }
        let (layout, source) = active.ok_or_else(|| {
            failure(
                &selector,
                selector_line,
                format!("Selected layout {} does not exist.", kind.path(id)),
            )
        })??;
        Ok(Candidate {
            source,
            cut: WindowLayouts {
                active: id.to_owned(),
                layout,
                names: valid,
                shipped: self
                    .shipped
                    .iter()
                    .filter(|a| a.0 == kind)
                    .map(|a| a.1.to_owned())
                    .collect(),
            },
        })
    }

    pub(crate) fn refresh_layouts(&mut self) -> Vec<String> {
        let mut problems = self.startup.clone();
        let path = self.path.join(SELECTOR);
        let selection = files::text(&self.root, SELECTOR.as_ref(), MAX_LAYOUT)
            .map_err(|e| failure(&path, 1, format!("Cannot read selector: {e:#}")))
            .and_then(|s| {
                // Locate the actual value, including when the key is escaped
                // or its value starts on the following line.
                let selection = parse_document::<Selection>(&s)
                    .map_err(|e| failure(&path, e.line().max(1), e))?;
                let offset = s.find(':').expect("selection object contains a field") + 1;
                let start = s[offset..]
                    .find(|c: char| !c.is_ascii_whitespace())
                    .unwrap_or(0)
                    + offset;
                Ok((
                    selection,
                    1 + s[..start].bytes().filter(|c| *c == b'\n').count(),
                ))
            });
        let result = selection
            .and_then(|(s, line)| self.cut(&s.layout, true, line, &mut problems))
            .and_then(|candidate| {
                self.commit(candidate).map_err(|e| {
                    let checkpoint = self.path.join("plugin-host").join(WORKING);
                    let mut notice = failure(
                        &checkpoint,
                        1,
                        format!("Cannot save the working layout: {e:#}"),
                    );
                    notice.can_revert = false;
                    notice
                })
            });
        self.notice = match result {
            Ok(()) => None,
            Err(mut error) => {
                // Discovery is complete now. A cold checkpoint is a new
                // application, unlike the live screen retained on a bad save.
                if !self.applied
                    && let Some(source) = &self.source
                {
                    let path = self.path.join(Kind::Layout.path(&self.current.active));
                    match validate_file(&path, source, &self.providers) {
                        Ok(_) => self.applied = true,
                        Err(invalid) => {
                            self.checkpoint_problem = Some(format!(
                                "{}; cannot restore last working layout",
                                invalid.message
                            ));
                            self.source = None;
                            self.current = Arc::default();
                        }
                    }
                }
                if self.source.is_some() {
                    error.message.push_str(&format!(
                        "; keeping last working layout '{}'",
                        self.current.active
                    ));
                } else {
                    error
                        .message
                        .push_str("; using shipped default layout (no last working layout)");
                }
                if let Some(problem) = &self.checkpoint_problem {
                    problems.push(problem.clone());
                }
                problems.push(error.message.clone());
                Some(error)
            }
        };
        problems.sort_unstable();
        problems
    }

    fn commit(&mut self, Candidate { cut, source }: Candidate) -> Result<()> {
        if cut.active != self.current.active || self.source.as_deref() != Some(&source) {
            let record = Checkpoint {
                layout: Cow::Borrowed(&cut.active),
                source: Cow::Borrowed(&source),
            };
            let control = files::directory(&self.root, "plugin-host", true)?;
            write_generated(&control, WORKING, &serde_json::to_string(&record)?)?;
            self.source = Some(source);
        }
        self.checkpoint_problem = None;
        if cut != *self.current {
            self.current = Arc::new(cut);
        }
        self.applied = true;
        Ok(())
    }

    pub(crate) fn layouts(&self) -> Arc<WindowLayouts> {
        Arc::clone(&self.current)
    }

    pub(crate) fn select_layout(&mut self, id: &str) -> Result<()> {
        let candidate = self
            .cut(id, false, 1, &mut Vec::new())
            .map_err(|e| anyhow!(e.message))?;
        self.write_selection(id)?;
        self.commit(candidate)?;
        self.notice = None;
        Ok(())
    }

    fn write_selection(&self, id: &str) -> Result<()> {
        let selection = Selection { layout: id.into() };
        write_generated(
            &self.root,
            SELECTOR,
            &(serde_json::to_string(&selection)? + "\n"),
        )
    }

    pub(crate) fn revert_layout(&mut self) -> Result<()> {
        ensure!(
            self.notice.as_ref().is_some_and(|n| n.can_revert),
            "No failed active layout to revert"
        );
        let source = self.source.as_deref().unwrap_or(DEFAULT_JSON);
        let dir = self.dir(Kind::Layout)?;
        write_generated(&dir, &Kind::Layout.filename(&self.current.active), source)?;
        self.write_selection(&self.current.active)?;
        // The user explicitly chose the already-validated checkpoint, even
        // if one of its surfaces is no longer available.
        self.applied = self.source.is_some();
        self.refresh_layouts();
        if let Some(error) = &self.notice {
            bail!("{}", error.message);
        }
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

    /// External window documents use the same directories and validation as an
    /// editor save. Publish exactly the checked bytes, without replacing user work.
    pub(crate) fn install_file(&self, path: &Path, layout: bool) -> Result<String> {
        let kind = if layout { Kind::Layout } else { Kind::Mod };
        let path = std::path::absolute(path)?;
        let slug = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| valid_id(s))
            .context("expected a portable layout or mod filename")?;
        ensure!(
            self.asset(kind, slug).is_none(),
            "{} is shipped; choose a new name",
            kind.path(slug)
        );
        let filename = kind.filename(slug);
        let parent = Dir::open_ambient_dir(
            path.parent().context("missing source parent")?,
            ambient_authority(),
        )?;
        let text = files::text(&parent, filename.as_ref(), kind.limit())
            .with_context(|| format!("reading {}", path.display()))?;
        if layout {
            validate_file(&path, &text, &self.providers).map_err(|e| anyhow!(e.message))?;
        } else {
            crate::validation::validate_script(&self.path, &path, &text, &Default::default())?;
        }
        let dest = self.dir(kind)?;
        let (_, count) = self.names(&dest, kind, &mut Vec::new())?;
        ensure!(count < MAX_ENTRIES, "{} is full", kind.directory());
        let control = files::open_dir(&self.root, "plugin-host".as_ref())?;
        let staging = tempfile::tempdir_in(self.path.join("plugin-host"))?;
        let stage = files::open_dir(&control, staging.path().file_name().unwrap())?;
        files::write_new(&stage, "payload", text.as_bytes())?;
        files::publish(
            &stage,
            &dest,
            staging.path(),
            &self.path.join(kind.directory()),
            &filename,
        )
        .with_context(|| format!("installing {} (destination must be new)", kind.path(slug)))?;
        Ok(slug.to_owned())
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
        if kind == Kind::Layout {
            let path = self.path.join(kind.path(source));
            validate_file(&path, contents, &self.providers).map_err(|e| anyhow!(e.message))?;
        }
        create(&dir, &kind.filename(dest), contents)
            .with_context(|| format!("creating {} (clone needs a new filename)", kind.path(dest)))
    }
}

fn digest(contents: &str) -> String {
    format!("{:x}", Sha256::digest(contents.as_bytes()))
}
