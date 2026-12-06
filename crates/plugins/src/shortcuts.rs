use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Result, ensure};

use crate::{Host, Instance, api::valid_shortcut, catalog::Overrides};

/// A trusted desktop preference, not a guest registration or permission.
#[derive(Clone)]
pub enum Shortcut {
    Default,
    Unbound,
    Bind(String),
}

type Keys = BTreeMap<String, String>;

#[derive(Default)]
pub(super) struct Registrations {
    defaults: Keys,
    pub(super) blocked: Arc<BTreeSet<String>>,
}

impl Host {
    /// Compute the prospective map without modifying a live VM or its preferences.
    /// For a stopped, conflicting candidate, validate just the edited command
    /// against *all* claimants so multiple conflicts can be repaired one at a time.
    fn resolve_shortcuts(
        &self,
        id: &str,
        defaults: &Keys,
        prefs: &Overrides,
        registered: impl Fn(&str) -> bool,
        only: Option<&str>,
    ) -> Result<Keys> {
        let claims = || {
            defaults
                .iter()
                .filter(|(_, cmd)| !prefs.contains_key(*cmd))
                .chain(prefs.iter().filter_map(|(cmd, chord)| {
                    chord
                        .as_ref()
                        .filter(|_| registered(cmd))
                        .map(|key| (key, cmd))
                }))
        };
        let mut keys = Keys::new();
        for (key, cmd) in claims().filter(|(_, c)| only.is_none_or(|target| *c == target)) {
            if let Some(other) = keys.insert(key.clone(), cmd.clone()) {
                anyhow::bail!("Shortcut {key} conflicts: {id}.{other} and {id}.{cmd}");
            }
        }
        if let Some(target) = only {
            for (key, cmd) in claims().filter(|(_, c)| *c != target) {
                ensure!(
                    !keys.contains_key(key),
                    "Shortcut {key} already belongs to {id}.{cmd}"
                );
            }
        }
        Ok(keys)
    }

    fn check_shortcuts(&self, id: &str, keys: &Keys, claim_unused: bool) -> Result<()> {
        if !keys.is_empty() {
            for (owner, entry) in &self.entries {
                if owner == id {
                    continue;
                }
                if let Some(live) = &entry.live {
                    let occupied = live.contributions();
                    for (key, cmd) in keys {
                        if let Some(other) = occupied.keys.get(key) {
                            anyhow::bail!(
                                "Shortcut {key} for {id}.{cmd} already belongs to {owner}.{other}"
                            );
                        }
                    }
                }
            }
            if !claim_unused {
                for key in keys.keys() {
                    if let Some(owner) = self.catalog.shortcut_owner(key)
                        && owner != id
                    {
                        anyhow::bail!(
                            "Shortcut {key} was last used by {owner}; choose Reload to claim it for {id} if unused"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn activation_shortcuts(
        &mut self,
        id: &str,
        instance: &mut Instance,
        claim_unused: bool,
    ) -> Result<Registrations> {
        let ui = instance.contributions();
        let keys = match self.catalog.shortcuts(id) {
            Some(prefs) => self
                .resolve_shortcuts(
                    id,
                    &ui.keys,
                    prefs,
                    |cmd| ui.commands.contains_key(cmd),
                    None,
                )
                .map(Some),
            None => Ok(None),
        }
        .and_then(|keys| {
            self.check_shortcuts(id, keys.as_ref().unwrap_or(&ui.keys), claim_unused)?;
            Ok(keys)
        });
        let defaults = ui.keys.clone();
        match keys {
            Ok(keys) => {
                drop(ui);
                if let Some(keys) = keys {
                    instance.set_keys(keys);
                }
                Ok(Registrations {
                    defaults,
                    ..Default::default()
                })
            }
            Err(error) => {
                let entry = self.entries.get_mut(id).unwrap();
                if entry.live.is_none() {
                    // Keep only bounded names, not a rejected VM or invokable UI.
                    self.serial += 1;
                    entry.generation = self.serial;
                    entry.shortcuts = Registrations {
                        defaults,
                        blocked: Arc::new(ui.commands.keys().cloned().collect()),
                    };
                }
                Err(error.context(
                    "Shortcut conflict; choose Shortcuts in Settings → Plugins, then Reload",
                ))
            }
        }
    }

    pub(super) fn set_shortcut(
        &mut self,
        id: &str,
        generation: u64,
        command: &str,
        shortcut: Shortcut,
    ) -> Result<String> {
        let entry = self.entry(id)?;
        ensure!(
            entry.generation == generation,
            "Plugin changed; shortcut was not changed"
        );
        let ui = entry.live.as_ref().map(Instance::contributions);
        let registered = |cmd: &str| {
            ui.as_ref().map_or_else(
                || entry.shortcuts.blocked.contains(cmd),
                |ui| ui.commands.contains_key(cmd),
            )
        };
        ensure!(
            entry.policy.enabled && registered(command),
            "Unknown shortcut command: {id}.{command}"
        );
        let mut prefs = self.catalog.shortcuts(id).cloned().unwrap_or_default();
        match shortcut {
            Shortcut::Default => {
                prefs.remove(command);
            }
            Shortcut::Unbound => {
                prefs.insert(command.into(), None);
            }
            Shortcut::Bind(chord) => {
                ensure!(
                    valid_shortcut(&chord),
                    "expected ctrl-alt-LETTER or ctrl-alt-DIGIT; ctrl-alt-w is reserved"
                );
                prefs.insert(command.into(), Some(chord));
            }
        }
        let keys = self.resolve_shortcuts(
            id,
            &entry.shortcuts.defaults,
            &prefs,
            registered,
            ui.is_none().then_some(command),
        )?;
        self.check_shortcuts(id, &keys, true)?;
        self.catalog
            .publish_shortcuts(id, Some(prefs), ui.as_ref().map(|_| &keys))?;
        if let Some(live) = &mut self.entries.get_mut(id).unwrap().live {
            drop(ui);
            live.set_keys(keys);
            Ok(format!("Shortcut updated for {id}.{command}"))
        } else {
            Ok(format!(
                "Shortcut saved for {id}.{command} · Reload to retry activation"
            ))
        }
    }
}
