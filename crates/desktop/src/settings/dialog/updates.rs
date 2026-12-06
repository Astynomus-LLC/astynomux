//! Release lookup is a user action, never a consequence of rendering this page.
//! Checks may outlive the dialog; installs and restarts hold its existing save lock.
use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, ensure};
use astynomux_client::{
    CoreManagement, GracefulStopTimedOut, LocalCoreStatus, RestartMode, VERSION, Version,
    bundled_core_version, inspect_local_core, next_core_release, restart_local_core,
};
use astynomux_updates::{Product, Release, ReleaseInfo};
use gpui::{Context, Window};

use super::{Section, SessionWindow, SettingsDialog};

mod render;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const ABSENT: &str = "0.0.0";
type Observation<T> = std::result::Result<T, String>;

fn observed<T>(result: Result<T>) -> Observation<T> {
    result.map_err(|e| format!("{e:#}"))
}

fn info(version: &str) -> Result<ReleaseInfo> {
    Ok(ReleaseInfo {
        version: version.to_owned(),
        protocol_major: VERSION.major.try_into()?,
        protocol_minor: VERSION.minor.try_into()?,
    })
}

struct Disk {
    bundled: String,
    selected: String,
    // May come from a newly staged desktop, not the current executable's sibling.
    next_core: Option<ReleaseInfo>,
}

fn installed(dir: &Path, product: Product) -> Result<Disk> {
    let (bundled, selected, next_core) = match product {
        Product::Desktop => (
            APP_VERSION.to_owned(),
            astynomux_updates::installed_version(dir, product, APP_VERSION)?,
            None,
        ),
        Product::Core => {
            let bundled = bundled_core_version()?.unwrap_or_else(|| ABSENT.to_owned());
            let selected = astynomux_updates::installed_core_version(dir, &info(&bundled)?)?;
            (bundled, selected, next_core_release(dir)?)
        }
    };
    Ok(Disk {
        bundled,
        selected,
        next_core,
    })
}

struct Row {
    latest: Option<Observation<Option<Release>>>,
    // The local disk does not describe what's installed on another computer.
    disk: Option<Observation<Disk>>,
}

impl Row {
    fn load(product: Product, dir: &Path, local_disk: bool, catalog: bool) -> Self {
        Self {
            disk: local_disk.then(|| observed(installed(dir, product))),
            latest: catalog.then(|| observed(astynomux_updates::check(product))),
        }
    }

    fn disk(&self) -> Option<&Disk> {
        self.disk.as_ref()?.as_ref().ok()
    }

    fn offered(&self) -> Result<Option<&Release>> {
        let (Some(disk), Some(Ok(Some(release)))) = (self.disk(), &self.latest) else {
            return Ok(None);
        };
        Ok(release.is_newer_than(&disk.selected)?.then_some(release))
    }
}

enum Daemon {
    Local(LocalCoreStatus),
    Remote(String, Version),
}

fn managed(status: &LocalCoreStatus) -> bool {
    matches!(
        status.management,
        CoreManagement::Managed | CoreManagement::Stopped
    )
}

struct Restart {
    observed: LocalCoreStatus,
    expected: String,
}

enum Decision {
    None,
    Confirm(Restart),
    Force(Restart),
}

impl Default for Decision {
    fn default() -> Self {
        Self::None
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Lookup {
    #[default]
    Disk,
    LocalRestart,
    Releases,
}

#[derive(Default)]
pub(super) struct Updates {
    // New dialog/recheck means new identity, including after an A → B → A host switch.
    ticket: Option<Arc<()>>,
    lookup: Lookup,
    desktop: Option<Row>,
    core: Option<Row>,
    daemon: Option<Observation<Daemon>>,
    decision: Decision,
    deferred: bool,
    restart_failed: bool,
    needs_relaunch: bool,
}

impl Updates {
    fn accept(&mut self, ticket: &Arc<()>, apply: impl FnOnce(&mut Self)) -> bool {
        if !self.ticket.as_ref().is_some_and(|t| Arc::ptr_eq(t, ticket)) {
            return false;
        }
        apply(self);
        if self.desktop.is_some()
            && self.core.is_some()
            && (self.lookup == Lookup::Disk || self.daemon.is_some())
        {
            self.ticket = None;
        }
        true
    }

    fn row(&self, product: Product) -> Option<&Row> {
        match product {
            Product::Core => &self.core,
            Product::Desktop => &self.desktop,
        }
        .as_ref()
    }

    fn local(&self) -> Option<&LocalCoreStatus> {
        match self.daemon.as_ref()? {
            Ok(Daemon::Local(s)) => Some(s),
            _ => None,
        }
    }

    fn install_offer(&self, product: Product) -> Result<Option<&Release>> {
        let Some(row) = self.row(product) else {
            return Ok(None);
        };
        let offer = row.offered()?;
        if product == Product::Core {
            let Some(status) = self.local().filter(|s| managed(s)) else {
                return Ok(None);
            };
            if let (Some(release), Some(running)) = (offer, status.release.as_deref())
                && astynomux_updates::is_newer(running, &release.version)?
            {
                return Ok(None);
            }
            if let (Some(release), Some(next)) =
                (offer, row.disk().and_then(|d| d.next_core.as_ref()))
                && !release.is_newer_than(&next.version)?
            {
                return Ok(None);
            }
        }
        Ok(offer)
    }

    fn restart_failure(&mut self, request: Restart, mode: RestartMode, error: &anyhow::Error) {
        self.restart_failed = true;
        self.decision = if mode == RestartMode::Graceful && error.is::<GracefulStopTimedOut>() {
            Decision::Force(request)
        } else {
            Decision::None
        };
    }

    fn core_target(&self) -> Result<Option<(&LocalCoreStatus, &str)>> {
        if self.restart_failed {
            return Ok(None);
        }
        let (Some(status), Some(disk)) = (self.local(), self.core.as_ref().and_then(Row::disk))
        else {
            return Ok(None);
        };
        if !managed(status) {
            return Ok(None);
        }
        let Some(next) = &disk.next_core else {
            return Ok(None);
        };
        ensure!(
            u64::from(next.protocol_major) == VERSION.major
                && u64::from(next.protocol_minor) >= VERSION.minor,
            "The selected core uses protocol {}.{}. A combined restart cannot be verified by this desktop. Save your work, restart the desktop only, then inspect the core with the matching desktop. If the old core cannot be identified there, stop it through its original manager before reconnecting.",
            next.protocol_major,
            next.protocol_minor
        );
        let needed = match &status.release {
            Some(running) => astynomux_updates::is_newer(&next.version, running)?,
            None => matches!(status.management, CoreManagement::Stopped),
        };
        Ok(needed.then_some((status, next.version.as_str())))
    }

    fn app_restart(&self) -> bool {
        self.needs_relaunch
            || self
                .desktop
                .as_ref()
                .and_then(Row::disk)
                .is_some_and(|d| d.selected != APP_VERSION)
    }
}

impl SessionWindow {
    pub(super) fn load_update_inventory(&mut self, cx: &mut Context<Self>) {
        if self
            .settings_dialog
            .as_ref()
            .is_some_and(|d| d.updates.desktop.is_none())
        {
            self.load_updates(Lookup::Disk, cx);
        }
    }

    fn load_updates(&mut self, lookup: Lookup, cx: &mut Context<Self>) {
        if lookup == Lookup::LocalRestart && self.scope.host.is_some() {
            return;
        }
        let Some(dialog) = self
            .settings_dialog
            .as_mut()
            .filter(|d| d.section == Section::Updates && !d.saving && d.updates.ticket.is_none())
        else {
            return;
        };
        let ticket = Arc::new(());
        dialog.feedback = None;
        dialog.updates = Updates {
            ticket: Some(ticket.clone()),
            lookup,
            needs_relaunch: dialog.updates.needs_relaunch,
            ..Default::default()
        };
        let local = self.scope.host.is_none();
        for product in [Product::Desktop, Product::Core] {
            let dir = self.settings.config_dir().to_owned();
            let local_disk = local || product == Product::Desktop;
            let catalog = lookup == Lookup::Releases;
            let job = self
                .io
                .spawn_blocking(move || Row::load(product, &dir, local_disk, catalog));
            let ticket = ticket.clone();
            cx.spawn(async move |this, cx| {
                let row = job.await.unwrap_or_else(|e| Row {
                    disk: local_disk.then(|| Err(format!("Inventory stopped: {e}"))),
                    latest: catalog.then(|| Err(format!("Release check stopped: {e}"))),
                });
                let _ = this.update(cx, |this, cx| {
                    this.finish_check(
                        &ticket,
                        |page| {
                            *match product {
                                Product::Desktop => &mut page.desktop,
                                Product::Core => &mut page.core,
                            } = Some(row);
                        },
                        cx,
                    )
                });
            })
            .detach();
        }
        if lookup == Lookup::Disk {
            cx.notify();
            return;
        }
        let config = self.scope.config.clone();
        let client = self
            .client
            .clone()
            .filter(|_| matches!(self.view, astynomux_client::SessionView::Ready(_)));
        let job = self.io.spawn(async move {
            if local {
                inspect_local_core(config.as_deref())
                    .await
                    .map(Daemon::Local)
            } else {
                let client = client.context("Remote host is not connected")?;
                let (release, protocol) =
                    tokio::time::timeout(Duration::from_secs(5), client.core_release())
                        .await
                        .context("Remote release query timed out")??;
                Ok(Daemon::Remote(release, protocol))
            }
        });
        cx.spawn(async move |this, cx| {
            let daemon = observed(job.await.context("Core inspection stopped").and_then(|r| r));
            let _ = this.update(cx, |this, cx| {
                this.finish_check(&ticket, |page| page.daemon = Some(daemon), cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_check(
        &mut self,
        ticket: &Arc<()>,
        apply: impl FnOnce(&mut Updates),
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = &mut self.settings_dialog
            && dialog.updates.accept(ticket, apply)
        {
            cx.notify();
        }
    }

    fn install_update(&mut self, product: Product, w: &mut Window, cx: &mut Context<Self>) {
        let local = self.scope.host.is_none();
        let Some(dialog) = self
            .settings_dialog
            .as_mut()
            .filter(|d| d.section == Section::Updates && !d.saving && d.updates.ticket.is_none())
        else {
            return;
        };
        if product == Product::Core && !(local && dialog.updates.local().is_some_and(managed)) {
            return;
        }
        let release = match dialog.updates.install_offer(product) {
            Ok(Some(r)) => r.clone(),
            Ok(None) => return,
            Err(e) => {
                dialog.feedback = Some(Err(format!("{e:#}")));
                cx.notify();
                return;
            }
        };
        let dir = self.settings.config_dir().to_owned();
        let config = self.scope.config.clone();
        dialog.saving = true;
        dialog.feedback = None;
        dialog.updates.decision = Decision::None;
        dialog.focus.focus(w);
        let job = self.io.spawn(async move {
            if product == Product::Core {
                let status = inspect_local_core(config.as_deref()).await?;
                ensure!(
                    managed(&status),
                    "This core is no longer desktop-managed. Check again."
                );
                if let Some(running) = status.release {
                    ensure!(
                        !astynomux_updates::is_newer(&running, &release.version)?,
                        "A newer core is already running. Check again."
                    );
                }
            }
            tokio::task::spawn_blocking(move || {
                let disk = installed(&dir, product)?;
                ensure!(
                    release.is_newer_than(&disk.selected)?,
                    "Installed selection changed. Check again."
                );
                if let Some(next) = &disk.next_core {
                    ensure!(
                        release.is_newer_than(&next.version)?,
                        "Next desktop already selects core {}. Check again.",
                        next.version
                    );
                }
                astynomux_updates::install(&dir, &release, &disk.bundled, &info(APP_VERSION)?)?;
                let disk = installed(&dir, product)?;
                ensure!(
                    disk.selected == release.version,
                    "Expected {} but selected {}. Check again.",
                    release.version,
                    disk.selected
                );
                let core = (local && product == Product::Desktop)
                    .then(|| observed(installed(&dir, Product::Core)));
                Ok((disk, core))
            })
            .await
            .context("Installer stopped")?
        });
        cx.spawn(async move |this, cx| {
            let result = job.await.context("Installation stopped").and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                let Some(dialog) = &mut this.settings_dialog else {
                    return;
                };
                dialog.saving = false;
                dialog.feedback = Some(match result {
                    Ok((disk, core)) => {
                        let row = match product {
                            Product::Desktop => &mut dialog.updates.desktop,
                            Product::Core => &mut dialog.updates.core,
                        };
                        if let Some(row) = row {
                            row.disk = Some(Ok(disk));
                        }
                        if let (Some(next), Some(core)) = (core, &mut dialog.updates.core) {
                            core.disk = Some(next);
                        }
                        dialog.updates.deferred = false;
                        Ok("Update verified and selected. Nothing has restarted.")
                    }
                    Err(e) => Err(format!("Could not stage update: {e:#}")),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn request_core_restart(&mut self, cx: &mut Context<Self>) {
        if self.scope.host.is_some() {
            return;
        }
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| {
            !d.saving && d.updates.ticket.is_none() && matches!(d.updates.decision, Decision::None)
        }) else {
            return;
        };
        match dialog.updates.core_target() {
            Ok(Some((observed, expected))) => {
                let request = Restart {
                    observed: observed.clone(),
                    expected: expected.to_owned(),
                };
                if matches!(request.observed.management, CoreManagement::Stopped)
                    || request.observed.active_sessions == Some(0)
                {
                    self.run_core_restart(request, RestartMode::Graceful, cx);
                } else {
                    dialog.feedback = None;
                    dialog.updates.decision = Decision::Confirm(request);
                    cx.notify();
                }
            }
            Ok(None) => (),
            Err(e) => {
                dialog.feedback = Some(Err(format!("{e:#}")));
                cx.notify();
            }
        }
    }

    fn confirm_core_restart(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        match (force, std::mem::take(&mut dialog.updates.decision)) {
            (false, Decision::Confirm(request)) => {
                self.run_core_restart(request, RestartMode::Graceful, cx)
            }
            (true, Decision::Force(request)) => {
                self.run_core_restart(request, RestartMode::Force, cx)
            }
            (_, other) => dialog.updates.decision = other,
        }
    }

    fn run_core_restart(&mut self, request: Restart, mode: RestartMode, cx: &mut Context<Self>) {
        if self.scope.host.is_some() {
            return;
        }
        let Some(dialog) = self
            .settings_dialog
            .as_mut()
            .filter(|d| !d.saving && d.section == Section::Updates)
        else {
            return;
        };
        dialog.feedback = None;
        dialog.saving = true;
        let config = self.scope.config.clone();
        let job = self.io.spawn(async move {
            let result = restart_local_core(
                config.as_deref(),
                &request.observed,
                &request.expected,
                mode,
            )
            .await;
            (request, result)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                let Some(dialog) = &mut this.settings_dialog else {
                    return;
                };
                dialog.saving = false;
                match result {
                    Ok((_, Ok(verified))) => {
                        dialog.updates.daemon = Some(Ok(Daemon::Local(verified)));
                        dialog.updates.needs_relaunch = true;
                        this.restart_app(cx);
                    }
                    Ok((request, Err(e))) => {
                        dialog.updates.restart_failure(request, mode, &e);
                        dialog.feedback = Some(Err(format!("Core restart not verified: {e:#}")));
                    }
                    Err(e) => {
                        dialog.updates.restart_failed = true;
                        dialog.feedback = Some(Err(format!("Core restart worker stopped: {e}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn restart_app(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self
            .settings_dialog
            .as_mut()
            .filter(|d| !d.saving && d.updates.app_restart())
        else {
            return;
        };
        dialog.saving = true;
        dialog.feedback = None;
        let config = self.scope.config.clone();
        let dir = self.settings.config_dir().to_owned();
        let job = self
            .io
            .spawn_blocking(move || crate::relaunch::prepare(&dir, config.as_deref()));
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .context("Desktop relaunch worker stopped")
                .and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                let Some(dialog) = &mut this.settings_dialog else {
                    return;
                };
                if let Err(e) = result.and_then(|prepared| prepared.finish(cx)) {
                    dialog.saving = false;
                    if let Some(row) = dialog.updates.desktop.as_mut() {
                        row.disk = Some(Err(
                            "Selection may have changed. Reopen Updates or check again.".into(),
                        ));
                    }
                    let prefix = if dialog.updates.needs_relaunch {
                        "Core restart verified. "
                    } else {
                        ""
                    };
                    dialog.feedback =
                        Some(Err(format!("{prefix}Could not relaunch desktop: {e:#}")));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests;
