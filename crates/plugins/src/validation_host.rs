use super::*;
use validation::{Recovery, layout::Providers};

impl Entry {
    pub(super) fn source(&self) -> Result<&str> {
        match &self.script {
            Script::Installed(p) => Ok(&p.source),
            Script::Mod(bytes) => bytes.as_deref().map_err(|e| anyhow::anyhow!("{e}")),
        }
    }
    pub(super) fn key(&self, id: &str) -> PathBuf {
        match &self.script {
            Script::Installed(p) => Path::new("plugins").join(&p.relative_path),
            Script::Mod(_) => Path::new("mods").join(format!("{}.js", &id[4..])),
        }
    }
    pub(super) fn record_render_failure(&self, recovery: &Recovery, id: &str) -> Result<()> {
        if let Some(message) = self.live.as_ref().and_then(Instance::take_render_failure) {
            recovery.record(&self.key(id), &self.live_hash, &message)?;
        }
        Ok(())
    }
}

impl Host {
    pub(super) fn sync_providers(&mut self) -> Result<()> {
        let mut providers = Providers::default();
        for (id, entry) in &self.entries {
            let Some(vm) = &entry.live else { continue };
            let ui = vm.contributions();
            if ui.panes.is_empty() && ui.panels.is_empty() {
                continue;
            }
            let (file, fingerprint) = match &entry.script {
                Script::Installed(p) => (p.relative_path.clone(), p.fingerprint.clone()),
                Script::Mod(_) => (entry.key(id), entry.live_hash.clone()),
            };
            providers.sources.insert(id.clone(), (file, fingerprint));
            providers
                .panes
                .extend(ui.panes.keys().map(|k| format!("{id}.{k}")));
            providers
                .panels
                .extend(ui.panels.keys().map(|k| format!("{id}.{k}")));
        }
        if self.providers.as_ref() != Some(&providers) {
            self.recovery.publish_providers(&providers)?;
            if let Some(config) = &mut self.config {
                config.set_layout_providers(providers.clone());
            }
            self.providers = Some(providers);
        }
        Ok(())
    }
    pub(super) fn check(&mut self, path: &Path) -> Result<String> {
        self.sync_providers()?;
        let actual = validation::check(
            &self.config_dir,
            path,
            self.providers.as_ref().unwrap(),
            Some(&self.recovery),
        )?;
        // Check never runs guest code. Reload is an explicit, separate action.
        Ok(format!("{}: OK", actual.display()))
    }
    pub(super) fn recover_mod(&mut self, id: &str, failure: anyhow::Error) {
        let slug = &id[4..];
        let mut message = format!("{failure:#}");
        // A failed edit must not reset even the closure state of a running VM.
        // Only a cold start needs to evaluate the durable backup.
        if self.entries[id].live.is_none() {
            let fallback = (|| -> Result<()> {
                let Some(source) = self.recovery.last_mod(slug)? else {
                    return Ok(());
                };
                let entry = self.entries.get_mut(id).unwrap();
                if entry.source().ok() == Some(source.as_str()) {
                    return Ok(());
                }
                let candidate = std::mem::replace(&mut entry.script, Script::Mod(Ok(source)));
                let result = self.activate(id, false);
                self.entries.get_mut(id).unwrap().script = candidate;
                result
            })();
            if let Err(e) = fallback {
                message.push_str(&format!("; restoring last working mod failed: {e:#}"));
            }
        }
        self.entries.get_mut(id).unwrap().rejected_mod = true;
        self.entries.get_mut(id).unwrap().error = Some(message);
    }
    pub(super) fn validation_notices(&self) -> Vec<ValidationNotice> {
        let mut notices = Vec::new();
        if let Some(notice) = self.config.as_ref().and_then(ConfigFiles::layout_notice) {
            notices.push(notice.clone());
        }
        for (id, e) in &self.entries {
            let Some(problem) = e.problem() else { continue };
            if !e.policy.enabled || !e.rejected_mod {
                continue;
            }
            let path = self.config_dir.join(e.key(id));
            let fallback = if e.live.is_some() {
                "; keeping last working mod"
            } else {
                "; using the window without this mod"
            };
            let problem = if problem.contains(&format!("{}:", path.display())) {
                problem.to_owned()
            } else {
                format!("{}:1: {problem}", path.display())
            };
            notices.push(ValidationNotice {
                path,
                message: format!("{problem}{fallback}"),
                can_revert: true,
            });
        }
        notices
    }
    pub(super) fn revert(&mut self, path: &Path) -> Result<String> {
        if let Some(config) = &mut self.config
            && config
                .layout_notice()
                .is_some_and(|n| n.path == path && n.can_revert)
        {
            config.revert_layout()?;
            self.files_changed(true, false);
        } else {
            let id = self
                .entries
                .iter()
                .find(|(id, e)| {
                    e.rejected_mod
                        && e.policy.enabled
                        && e.problem().is_some()
                        && self.config_dir.join(e.key(id)) == path
                })
                .map(|(id, _)| id.clone())
                .context("No rejected edit at that path")?;
            let slug = &id[4..];
            if let Some(source) = self.recovery.last_mod(slug)? {
                let dir = catalog::files::open_dir(self.catalog.root_dir(), "mods".as_ref())?;
                window_config::write_generated(&dir, &format!("{slug}.js"), &source)?;
                self.scan_config(false, true, None)?;
                if let Some(problem) = self.entries[&id].problem() {
                    anyhow::bail!("{problem}");
                }
            } else {
                self.enable(&id, false)?;
                return Ok(format!(
                    "Disabled {id}; no last working version. The authored file was not changed."
                ));
            }
        }
        Ok(format!("Reverted {}", path.display()))
    }
}
