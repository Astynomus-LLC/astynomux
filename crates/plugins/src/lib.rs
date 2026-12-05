//! Desktop-owned plugin host. Only the data in `Snapshot` crosses into GPUI;
//! neither the VM nor a privileged service is a window, pane, or daemon handle.
mod api;
mod broker;
mod catalog;
mod feed;
mod reference;
mod runtime;
mod service;
pub mod window_config;

pub use api::{
    API_VERSION, CommandMenu, Contributions, Layout, Permission, Status, Surface, Theme, View,
};
pub use service::DesktopPlugins;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use astynomux_client::RunningPane;
use serde_json::Value;

use broker::Broker;
use catalog::{Catalog, Package, Policy};
use feed::{AgentCut, Frame};
use runtime::Instance;
use window_config::{ConfigFiles, WindowLayouts};

/// Requests from trusted desktop controls. A rendered control addresses the
/// instance that produced it, not whichever code now owns the same string ID.
pub enum Action {
    Discover,
    Install(PathBuf),
    Enable(String),
    Disable(String),
    Reload(String),
    SelectLayout(String),
    CloneLayout {
        source: String,
        name: String,
    },
    CloneMod {
        source: String,
        name: String,
    },
    Grant {
        id: String,
        generation: u64,
        permission: Permission,
        allow: bool,
    },
    Invoke {
        id: String,
        generation: u64,
        command: String,
        args: Value,
    },
}

pub struct PluginInfo {
    pub name: String,
    pub enabled: bool,
    pub loaded: bool,
    pub permissions: BTreeSet<Permission>,
    pub grants: BTreeSet<Permission>,
    pub generation: u64,
    pub ui: Arc<Contributions>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Snapshot {
    pub plugins: BTreeMap<String, PluginInfo>,
    pub window: Arc<WindowLayouts>,
    pub problems: Vec<String>,
    pub feedback: Option<String>,
}

enum Script {
    Installed(Package),
    // The latest edit, which need not be the code in `Entry::live`. Retain
    // even a rejected candidate so unrelated saves don't evaluate it again.
    Mod(Result<String, String>),
}

impl Script {
    fn package(&self) -> Result<&Package> {
        match self {
            Self::Installed(package) => Ok(package),
            Self::Mod(_) => anyhow::bail!("Mods do not declare permissions"),
        }
    }
}

struct Entry {
    script: Script,
    policy: Policy,
    live: Option<Instance>,
    generation: u64,
    error: Option<String>,
}

impl Entry {
    fn problem(&self) -> Option<&str> {
        match &self.script {
            Script::Mod(Err(read_error)) => Some(read_error),
            _ => self.error.as_deref(),
        }
    }
}

struct Host {
    catalog: Catalog,
    config_dir: PathBuf,
    config: Option<ConfigFiles>,
    layout_problems: Vec<String>,
    mod_problems: Vec<String>,
    reference_error: Option<String>,
    entries: BTreeMap<String, Entry>,
    cut: AgentCut,
    roster: Option<Vec<RunningPane>>,
    serial: u64,
    problems: Vec<String>,
    feedback: Option<String>,
    empty: Arc<Contributions>,
}

impl Host {
    fn open(config_dir: &Path) -> Result<Self> {
        let mut host = Self {
            catalog: Catalog::open(config_dir)?,
            config_dir: config_dir.to_owned(),
            config: None,
            layout_problems: Vec::new(),
            mod_problems: Vec::new(),
            reference_error: None,
            entries: BTreeMap::new(),
            cut: AgentCut::default(),
            roster: None,
            serial: 0,
            problems: Vec::new(),
            feedback: None,
            empty: Arc::default(),
        };
        host.discover(None)?;
        host.refresh_config();
        host.write_reference();
        Ok(host)
    }

    fn write_reference(&mut self) {
        self.reference_error = reference::write_reference(&self.config_dir)
            .err()
            .map(|e| format!("Config reference: {e:#}"));
    }

    /// Explicit refresh and post-watch startup reconciliation.
    fn refresh_config(&mut self) {
        if self.reference_error.is_some() {
            self.write_reference();
        }
        self.files_changed(true, true);
    }

    /// Native watcher scope: only the affected inventories and their
    /// diagnostics change. Package files never participate in these scans.
    fn files_changed(&mut self, layouts: bool, mods: bool) {
        let _ = self.scan_config(layouts, mods, None);
    }

    fn scan_config(&mut self, layouts: bool, mods: bool, force_mod: Option<&str>) -> Result<()> {
        let opened = self.config.is_none();
        if opened {
            match ConfigFiles::open(&self.config_dir) {
                Ok(config) => self.config = Some(config),
                Err(error) => {
                    self.layout_problems = vec![format!("Opening window config: {error:#}")];
                    return Err(error);
                }
            }
        }
        let config = self.config.as_mut().unwrap();
        if layouts || opened {
            self.layout_problems = config.refresh_layouts();
        }
        if mods || opened {
            let scan = config.scan_mods();
            self.mod_problems.clear();
            if let Err(error) = scan.and_then(|scan| self.apply_mod_scan(scan, force_mod)) {
                self.mod_problems.push(format!("Mod discovery: {error:#}"));
                return Err(error);
            }
        }
        Ok(())
    }

    fn apply_mod_scan(
        &mut self,
        scan: window_config::ModScan,
        force_mod: Option<&str>,
    ) -> Result<()> {
        self.mod_problems = scan.problems;
        self.entries.retain(|id, _| {
            id.strip_prefix("mod:")
                .is_none_or(|slug| scan.files.contains_key(slug))
        });
        self.catalog
            .reconcile_mods(|slug| scan.files.contains_key(slug))?;
        for (slug, source) in scan.files {
            let id = format!("mod:{slug}");
            let source = source.map_err(|e| format!("{e:#}"));
            let enabled = self.catalog.mod_enabled(&slug);
            let runnable = enabled && source.is_ok();
            if let Some(entry) = self.entries.get_mut(&id) {
                if force_mod != Some(&id)
                    && matches!(&entry.script, Script::Mod(old) if old == &source)
                {
                    continue;
                }
                entry.script = Script::Mod(source);
                entry.error = None;
            } else {
                self.entries.insert(
                    id.clone(),
                    Entry {
                        script: Script::Mod(source),
                        policy: Policy {
                            enabled,
                            grants: BTreeSet::new(),
                        },
                        live: None,
                        generation: 0,
                        error: None,
                    },
                );
            }
            if runnable && let Err(error) = self.activate(&id) {
                self.entries.get_mut(&id).unwrap().error = Some(format!("{error:#}"));
            }
        }
        Ok(())
    }

    /// Only an explicit rescan/install/reload or trust decision reopens packages.
    /// Remove all retired generations before comparing new key registrations.
    fn discover(&mut self, force: Option<&str>) -> Result<()> {
        let found = match self.catalog.discover() {
            Ok(found) => found,
            Err(error) => {
                self.entries
                    .retain(|_, e| matches!(e.script, Script::Mod(_)));
                if !self.has_hooks() {
                    self.cut = AgentCut::default();
                }
                if !self.has_roster_hooks() {
                    self.roster = None;
                }
                self.problems = vec![format!("Plugin discovery failed: {error:#}")];
                return Err(error);
            }
        };
        self.problems = found.errors;
        self.entries
            .retain(|id, e| matches!(e.script, Script::Mod(_)) || found.packages.contains_key(id));
        let mut start = Vec::new();
        for (id, package) in found.packages {
            let policy = self.catalog.policy(&package);
            if force != Some(id.as_str()) && self.entries.get(&id).is_some_and(|old| {
                matches!(&old.script, Script::Installed(p) if p.fingerprint == package.fingerprint)
                    && old.policy == policy
            }) {
                continue;
            }
            self.serial += 1;
            if policy.enabled {
                start.push(id.clone());
            }
            self.entries.insert(
                id,
                Entry {
                    script: Script::Installed(package),
                    policy,
                    live: None,
                    generation: self.serial,
                    error: None,
                },
            );
        }
        for id in start {
            if let Err(error) = self.activate(&id) {
                self.entries.get_mut(&id).unwrap().error = Some(format!("{error:#}"));
            }
        }
        Ok(())
    }

    fn entry(&self, id: &str) -> Result<&Entry> {
        self.entries
            .get(id)
            .with_context(|| format!("No installed plugin: {id}"))
    }

    fn activate(&mut self, id: &str) -> Result<()> {
        let entry = self.entry(id)?;
        let (source, broker, staged) = match &entry.script {
            Script::Installed(p) => (
                p.source.as_str(),
                Broker::new(
                    id,
                    self.catalog.state_dir(),
                    &p.permissions,
                    &entry.policy.grants,
                )?,
                None,
            ),
            Script::Mod(bytes) => {
                let source = bytes.as_deref().map_err(|e| anyhow::anyhow!("{e}"))?;
                let (broker, commit) = Broker::for_mod(
                    id.strip_prefix("mod:").expect("mod key"),
                    self.catalog.state_dir(),
                )?;
                (source, broker, Some(commit))
            }
        };
        let mut instance = Instance::load(source, broker).with_context(|| format!("Load {id}"))?;
        let ui = instance.contributions();
        for (other_id, other) in &self.entries {
            if other_id != id
                && let Some(live) = &other.live
            {
                let occupied = live.contributions();
                if let Some(chord) = ui.keys.keys().find(|key| occupied.keys.contains_key(*key)) {
                    anyhow::bail!("Shortcut {chord} already belongs to {other_id}");
                }
            }
        }
        drop(ui);
        if instance.has_hooks()
            && let Some(frame) = self.cut.snapshot()
        {
            instance.event(&frame).context("Initial agent snapshot")?;
        }
        if instance.has_roster_hooks()
            && let Some(rows) = &self.roster
        {
            instance
                .roster(&feed::roster(rows))
                .context("Initial running pane roster")?;
        }
        if let Some(commit) = staged {
            // Nothing can invoke either VM between this atomic file replace
            // and publication; failed candidates never write to the old store.
            commit().context("Committing mod storage")?;
            self.serial += 1;
            self.entries.get_mut(id).unwrap().generation = self.serial;
        }
        self.entries.get_mut(id).unwrap().live = Some(instance);
        Ok(())
    }

    fn refresh_entry(&mut self, id: &str) -> Result<()> {
        if id.starts_with("mod:") {
            self.scan_config(false, true, Some(id))?;
        } else {
            self.discover(Some(id))?;
        }
        if let Some(error) = self.entry(id)?.problem() {
            anyhow::bail!("{error}");
        }
        Ok(())
    }

    /// Use the exact bytes whose policy was reviewed. Re-scanning here would
    /// open a second code-selection race and could run initialization twice.
    fn apply_policy(&mut self, id: &str, policy: Policy) -> Result<()> {
        let entry = self.entries.get_mut(id).unwrap();
        if entry.policy != policy {
            self.serial += 1;
            entry.generation = self.serial;
            entry.live = None;
            entry.error = None;
            entry.policy = policy;
            if entry.policy.enabled
                && let Err(error) = self.activate(id)
            {
                self.entries.get_mut(id).unwrap().error = Some(format!("{error:#}"));
                return Err(error);
            }
        } else if let Some(error) = &entry.error {
            anyhow::bail!("{error}");
        }
        Ok(())
    }

    fn policy_failed(&mut self, id: &str, error: anyhow::Error) -> anyhow::Error {
        // A failed persistence operation can be indeterminate (e.g. directory
        // sync after rename). Never keep using the old grant in this process.
        self.serial += 1;
        let entry = self.entries.get_mut(id).unwrap();
        entry.live = None;
        entry.generation = self.serial;
        entry.error = Some(format!(
            "Plugin stopped: could not persist policy: {error:#}"
        ));
        error
    }

    fn apply(&mut self, action: Action) -> Result<String> {
        match action {
            Action::Discover => {
                self.discover(None)?;
                self.refresh_config();
                Ok(format!("Discovered {} plugin(s)", self.entries.len()))
            }
            Action::Install(path) => {
                let installed = self.catalog.install(&path);
                self.discover(None)?;
                let id = installed?;
                self.entry(&id)?;
                Ok(format!("Installed {id} · disabled"))
            }
            Action::SelectLayout(name) => {
                self.config
                    .as_mut()
                    .context("Window config unavailable")?
                    .select_layout(&name)?;
                self.files_changed(true, false);
                Ok(format!("Selected layout {name}"))
            }
            Action::CloneLayout { source, name } => {
                self.config
                    .as_ref()
                    .context("Window config unavailable")?
                    .clone_layout(&source, &name)?;
                self.files_changed(true, false);
                Ok(format!("Cloned layout {source} as {name}"))
            }
            Action::CloneMod { source, name } => {
                // Forget a deleted destination's old preference before publishing
                // its new bytes, even if its deletion has not been watched yet.
                self.scan_config(false, true, None)?;
                self.config
                    .as_ref()
                    .context("Window config unavailable")?
                    .clone_mod(&source, &name)?;
                self.files_changed(false, true);
                Ok(format!("Cloned mod {source} as {name} · disabled"))
            }
            Action::Enable(id) => self.enable(&id, true),
            Action::Disable(id) => self.enable(&id, false),
            Action::Reload(id) => {
                self.refresh_entry(&id)?;
                Ok(format!(
                    "Reloaded {id}{}",
                    if self.entry(&id)?.policy.enabled {
                        ""
                    } else {
                        " · disabled"
                    }
                ))
            }
            Action::Grant {
                id,
                generation,
                permission,
                allow,
            } => {
                ensure!(!id.starts_with("mod:"), "Mods do not declare permissions");
                self.discover(None)?;
                let entry = self.entry(&id)?;
                ensure!(
                    entry.generation == generation,
                    "Plugin changed; review the current declaration before granting"
                );
                ensure!(
                    entry.script.package()?.permissions.contains(&permission),
                    "{id} did not declare {}",
                    permission.as_str()
                );
                self.catalog
                    .set_grant(self.entries[&id].script.package()?, permission, allow)
                    .map_err(|error| self.policy_failed(&id, error))?;
                self.apply_policy(
                    &id,
                    self.catalog.policy(self.entries[&id].script.package()?),
                )?;
                Ok(format!(
                    "{} {} for {id}",
                    if allow { "Granted" } else { "Revoked" },
                    permission.as_str()
                ))
            }
            Action::Invoke {
                id,
                generation,
                command,
                args,
            } => {
                let entry = self
                    .entries
                    .get_mut(&id)
                    .context("Plugin no longer installed")?;
                ensure!(
                    entry.generation == generation,
                    "Plugin changed; command not dispatched"
                );
                let instance = entry.live.as_mut().context("Plugin is not loaded")?;
                ensure!(
                    instance.contributions().commands.contains_key(&command),
                    "Unknown local command: {command}"
                );
                let result = instance
                    .invoke(&command, &args)
                    .with_context(|| format!("{id}.{command}"))?;
                // Feedback is visible only in trusted management chrome. Do not log command args or results.
                let mut message = format!("{id}.{command}: {result}");
                if message.len() > 2048 {
                    message.truncate(message.floor_char_boundary(2048));
                    message.push('…');
                }
                Ok(message)
            }
        }
    }

    fn enable(&mut self, id: &str, enabled: bool) -> Result<String> {
        let policy = if let Some(slug) = id.strip_prefix("mod:") {
            if enabled {
                self.scan_config(false, true, None)?;
            }
            self.entry(id)?;
            if let Err(error) = self.catalog.set_mod_enabled(slug, enabled) {
                self.entries.get_mut(id).unwrap().policy.enabled = false;
                return Err(self.policy_failed(id, error));
            }
            Policy {
                enabled,
                grants: BTreeSet::new(),
            }
        } else {
            if enabled {
                self.discover(None)?;
            }
            let package = self
                .entries
                .get(id)
                .with_context(|| format!("No installed plugin: {id}"))?
                .script
                .package()?;
            self.catalog
                .set_enabled(package, enabled)
                .map_err(|error| self.policy_failed(id, error))?;
            self.catalog.policy(self.entries[id].script.package()?)
        };
        self.apply_policy(id, policy)?;
        Ok(format!(
            "{} {id}",
            if enabled { "Enabled" } else { "Disabled" }
        ))
    }

    fn dispatch(&mut self, action: Action) {
        self.feedback = Some(
            self.apply(action)
                .unwrap_or_else(|e| format!("Error: {e:#}")),
        );
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            window: self
                .config
                .as_ref()
                .map(ConfigFiles::layouts)
                .unwrap_or_default(),
            problems: self
                .problems
                .iter()
                .chain(&self.layout_problems)
                .chain(&self.mod_problems)
                .chain(&self.reference_error)
                .cloned()
                .chain(
                    self.entries
                        .iter()
                        .filter_map(|(id, e)| match (&e.script, e.problem()) {
                            (Script::Mod(_), Some(error)) if e.live.is_some() => {
                                Some(format!("{id}: {error}; keeping last working mod"))
                            }
                            (Script::Mod(_), Some(error)) => Some(format!("{id}: {error}")),
                            _ => None,
                        }),
                )
                .collect(),
            feedback: self.feedback.clone(),
            plugins: self
                .entries
                .iter()
                .map(|(id, e)| {
                    (
                        id.clone(),
                        PluginInfo {
                            name: match &e.script {
                                Script::Installed(p) => p.name.clone(),
                                Script::Mod(_) => {
                                    id.strip_prefix("mod:").expect("mod key").to_owned()
                                }
                            },
                            enabled: e.policy.enabled,
                            loaded: e.live.is_some(),
                            generation: e.generation,
                            permissions: match &e.script {
                                Script::Installed(p) => p.permissions.clone(),
                                Script::Mod(_) => BTreeSet::new(),
                            },
                            grants: e.policy.grants.clone(),
                            ui: e
                                .live
                                .as_ref()
                                .map_or_else(|| self.empty.clone(), Instance::contributions),
                            error: e.problem().map(str::to_owned),
                        },
                    )
                })
                .collect(),
        }
    }

    fn has_hooks(&self) -> bool {
        self.entries
            .values()
            .any(|e| e.live.as_ref().is_some_and(Instance::has_hooks))
    }

    fn has_roster_hooks(&self) -> bool {
        self.entries
            .values()
            .any(|e| e.live.as_ref().is_some_and(Instance::has_roster_hooks))
    }

    fn next_tick(&self) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|e| e.live.as_ref()?.next_tick())
            .min()
    }

    fn notify(&mut self, frame: Frame) -> bool {
        let Some(json) = self.cut.apply(frame) else {
            return false;
        };
        self.callbacks(|instance| instance.has_hooks().then(|| instance.event(&json)))
    }

    fn notify_roster(&mut self, rows: Vec<RunningPane>) -> bool {
        if self.roster.as_ref() == Some(&rows) {
            return false;
        }
        let json = feed::roster(&rows);
        self.roster = Some(rows);
        self.callbacks(|instance| instance.has_roster_hooks().then(|| instance.roster(&json)))
    }

    fn tick(&mut self, now: Instant) -> bool {
        self.callbacks(|instance| {
            instance
                .next_tick()
                .filter(|t| *t <= now)
                .map(|_| instance.tick(now))
        })
    }

    /// Uncaught background callback errors retire that VM; don't keep invoking a
    /// broken timer, miss events silently, or tear down other plugins. No retries.
    fn callbacks(&mut self, mut run: impl FnMut(&mut Instance) -> Option<Result<()>>) -> bool {
        let mut repaint = false;
        for entry in self.entries.values_mut() {
            let Some(instance) = entry.live.as_mut() else {
                continue;
            };
            let old = instance.contributions();
            match run(instance) {
                Some(Err(error)) => {
                    self.serial += 1;
                    entry.generation = self.serial;
                    entry.live = None;
                    entry.error = Some(format!("Plugin callback stopped: {error:#}"));
                    repaint = true;
                }
                Some(Ok(())) => repaint |= !Arc::ptr_eq(&old, &instance.contributions()),
                None => {}
            }
        }
        repaint
    }
}

#[cfg(test)]
mod tests;
