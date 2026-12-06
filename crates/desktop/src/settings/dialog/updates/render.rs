use gpui::{Div, FontWeight, div, prelude::*, rgb};

use super::*;
use crate::chrome::{CAPTION, Chrome, MD, SM, XS, hairline};
use crate::settings::dialog::{setting_button, settings_hint};

fn detail(text: impl Into<gpui::SharedString>, c: Chrome) -> Div {
    div()
        .text_size(CAPTION)
        .text_color(rgb(c.muted))
        .child(text.into())
}

fn problem(text: impl Into<gpui::SharedString>, c: Chrome) -> Div {
    div()
        .text_size(CAPTION)
        .text_color(rgb(c.error))
        .child(text.into())
}

fn version(protocol: Version) -> String {
    format!("{}.{}", protocol.major, protocol.minor)
}

impl SessionWindow {
    pub(in crate::settings::dialog) fn updates_page(
        &self,
        dialog: &SettingsDialog,
        c: Chrome,
        cx: &Context<Self>,
    ) -> Div {
        let page = &dialog.updates;
        let busy = dialog.saving || page.ticket.is_some();
        let check = match (page.ticket.is_some(), page.lookup) {
            (true, Lookup::Releases) => "Checking…",
            (true, _) => "Reading local status…",
            (false, _) => "Check for updates",
        };
        div()
            .flex()
            .flex_col()
            .gap(MD)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(SM)
                    .child(
                        setting_button("check-updates", check, !busy, c)
                            .debug_selector(|| "check-updates".into())
                            .when(!busy, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| {
                                    this.load_updates(Lookup::Releases, cx)
                                }))
                            }),
                    )
                    .child(settings_hint("Manual checks only · Stable releases", c)),
            )
            .child(self.restart_controls(dialog, c, cx))
            .child(self.release_card(Product::Desktop, dialog, c, cx))
            .child(self.release_card(Product::Core, dialog, c, cx))
    }

    fn release_card(
        &self,
        product: Product,
        dialog: &SettingsDialog,
        c: Chrome,
        cx: &Context<Self>,
    ) -> Div {
        let page = &dialog.updates;
        let row = page.row(product);
        let remote = self.scope.host.is_some();
        let mut card = div()
            .flex()
            .flex_col()
            .gap(XS)
            .border_t_1()
            .border_color(hairline(c))
            .pt(SM);
        match product {
            Product::Desktop => {
                card = card
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Desktop · This computer"),
                    )
                    .child(detail(
                        format!("Running {APP_VERSION} · Protocol {}", version(VERSION)),
                        c,
                    ));
            }
            Product::Core => {
                card = card.child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("Core · {}", self.scope.label())),
                );
                if !remote {
                    card = card.child(detail(
                        format!("Desktop core pin {}", astynomux_core::RELEASE_VERSION),
                        c,
                    ));
                }
                card = match &page.daemon {
                    Some(Ok(Daemon::Local(status))) => {
                        let ownership = match status.management {
                            CoreManagement::Managed => "Desktop-managed",
                            CoreManagement::Stopped => "Not running · Desktop-managed launch",
                            CoreManagement::Unmanaged => "Not desktop-managed",
                        };
                        let mut d =
                            card.child(detail(format!("At last inspection: {ownership}"), c));
                        if !matches!(status.management, CoreManagement::Stopped) {
                            d = d.child(detail(
                                format!(
                                    "Running {}{}",
                                    status.release.as_deref().unwrap_or("release unknown"),
                                    status
                                        .protocol
                                        .map(|v| format!(" · Protocol {}", version(v)))
                                        .unwrap_or_default()
                                ),
                                c,
                            ));
                        }
                        d
                    }
                    Some(Ok(Daemon::Remote(release, protocol))) => card.child(detail(
                        format!(
                            "Running at last check: {release} · Protocol {}",
                            version(*protocol)
                        ),
                        c,
                    )),
                    result => {
                        let mut d = card;
                        if let astynomux_client::SessionView::Ready(s) = &self.view {
                            d = d.child(detail(
                                format!(
                                    "Connected protocol {} · Running release not yet verified",
                                    version(s.daemon_version)
                                ),
                                c,
                            ));
                        } else {
                            d = d.child(settings_hint("Running release not verified.", c));
                        }
                        if let Some(Err(e)) = result {
                            d = d.child(problem(format!("Could not inspect running core: {e}"), c));
                            if !remote {
                                d = d.child(settings_hint("Cannot establish ownership. If the old core uses an incompatible protocol, save work and stop it through its original manager before reconnecting.", c));
                            }
                        }
                        d
                    }
                };
                if remote {
                    card = card.child(settings_hint("Remote core: ask the host administrator to install the official core release and restart when work is saved. This desktop cannot update or restart that daemon.", c));
                } else if page.local().is_some_and(|s| !managed(s)) {
                    card = card.child(settings_hint("Managed elsewhere: update the configured binary or service yourself. This desktop will not replace or stop it.", c));
                }
            }
        }
        let Some(row) = row else {
            return card.child(settings_hint(
                if page.ticket.is_some() && page.lookup == Lookup::Releases {
                    "Looking for a stable release…"
                } else {
                    "Release catalog not checked."
                },
                c,
            ));
        };
        let can_install =
            product == Product::Desktop || (!remote && page.local().is_some_and(managed));
        if let Some(disk) = &row.disk {
            // Never imply our local selection is the installation used by an unmanaged daemon.
            let disk_label = match product {
                Product::Core => "Selected for current desktop",
                Product::Desktop => "Selected on disk",
            };
            card = match disk {
                Ok(d) if product == Product::Desktop && d.selected == APP_VERSION => card,
                Ok(d)
                    if product == Product::Core
                        && page.local().is_some_and(|s| {
                            managed(s) && s.release.as_deref() == Some(&d.selected)
                        }) =>
                {
                    card
                }
                Ok(d) => card.child(detail(
                    format!(
                        "{disk_label}: {}",
                        if d.selected == ABSENT {
                            "Not installed"
                        } else {
                            &d.selected
                        }
                    ),
                    c,
                )),
                Err(e) => card.child(problem(
                    format!("Could not verify installed selection: {e}"),
                    c,
                )),
            };
        }
        if let Some(next) = row
            .disk()
            .and_then(|d| d.next_core.as_ref().filter(|n| n.version != d.selected))
        {
            card = card.child(detail(
                format!(
                    "Selected for next desktop: {} · Protocol {}.{}",
                    next.version, next.protocol_major, next.protocol_minor
                ),
                c,
            ));
        }
        if !remote
            && product == Product::Core
            && matches!(page.decision, Decision::None)
            && (page.restart_failed
                || matches!(page.daemon, Some(Err(_)))
                || (page.lookup == Lookup::Disk
                    && row.disk().is_some_and(|d| d.next_core.is_some())))
        {
            let enabled = !dialog.saving && page.ticket.is_none();
            card =
                card.child(
                    div().flex().child(
                        setting_button(
                            "inspect-staged",
                            "Inspect local restart options",
                            enabled,
                            c,
                        )
                        .when(enabled, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| {
                                this.load_updates(Lookup::LocalRestart, cx)
                            }))
                        }),
                    ),
                );
        }
        match &row.latest {
            None => return card.child(settings_hint("Release catalog not checked.", c)),
            Some(Err(e)) => return card.child(problem(format!("Release check failed: {e}"), c)),
            Some(Ok(None)) => return card.child(settings_hint("No published stable release.", c)),
            Some(Ok(Some(r))) => {
                let latest = format!("Latest stable: {}", r.version);
                let page_url = r.page_url.clone();
                let id = if product == Product::Core {
                    "core-release-notes"
                } else {
                    "desktop-release-notes"
                };
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(SM)
                        .child(detail(latest, c))
                        .child(
                            setting_button(id, "Release notes", !dialog.saving, c)
                                .when(!dialog.saving, |b| {
                                    b.on_click(move |_, _, cx| cx.open_url(&page_url))
                                }),
                        ),
                );
            }
        }
        if !can_install {
            return card;
        }
        match page.install_offer(product) {
            Ok(Some(_)) => {
                let label = if row.disk().is_some_and(|d| d.selected == ABSENT) {
                    "Install"
                } else {
                    "Update"
                };
                let (id, name) = match product {
                    Product::Core => ("install-core", "core"),
                    Product::Desktop => ("install-desktop", "desktop"),
                };
                let enabled = !dialog.saving && page.ticket.is_none();
                card.child(
                    div().flex().child(
                        setting_button(id, format!("{label} {name}"), enabled, c)
                            .debug_selector(move || id.into())
                            .when(enabled, |b| {
                                b.on_click(cx.listener(move |this, _, w, cx| {
                                    this.install_update(product, w, cx)
                                }))
                            }),
                    ),
                )
            }
            Ok(None) if row.disk().is_some() => {
                card.child(settings_hint("No newer update to install.", c))
            }
            Ok(None) => card,
            Err(e) => card.child(problem(
                format!("Could not compare release versions: {e:#}"),
                c,
            )),
        }
    }

    fn restart_controls(&self, dialog: &SettingsDialog, c: Chrome, cx: &Context<Self>) -> Div {
        let page = &dialog.updates;
        let busy = dialog.saving || page.ticket.is_some();
        let mut group = div().flex().flex_col().gap(SM);
        let mut actions = div().flex().flex_wrap().gap(SM);
        let defer =
            |this: &mut Self, _: &gpui::ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                if let Some(d) = &mut this.settings_dialog
                    && !d.saving
                {
                    d.updates.decision = Decision::None;
                    d.updates.deferred = true;
                    d.feedback = None;
                    cx.notify();
                }
            };
        let later = setting_button("defer-restart", "Later", !busy, c)
            .debug_selector(|| "defer-restart".into())
            .when(!busy, |b| b.on_click(cx.listener(defer)));
        match &page.decision {
            Decision::Confirm(r) | Decision::Force(r) => {
                let force = matches!(page.decision, Decision::Force(_));
                let work = match r.observed.active_sessions {
                    Some(count) => format!("{count} live session(s) at inspection"),
                    None => "Live session count unknown".into(),
                };
                group = group.child(div().font_weight(FontWeight::SEMIBOLD).child(if force {
                    "The identified core did not exit. Force stop it?"
                } else { "Restart desktop and core now?" }))
                    .child(detail(format!("{work}. Stopping this core ends its terminals and agents; unsaved work may be lost."), c));
                if !r.observed.active_names.is_empty() {
                    group = group.child(detail(r.observed.active_names.join(", "), c));
                }
                let (id, label) = if force {
                    ("force-core", "Force stop and restart")
                } else {
                    ("confirm-restart", "Stop live work and restart")
                };
                return group.child(
                    actions.child(later).child(
                        setting_button(id, label, !busy, c)
                            .debug_selector(move || id.into())
                            .when(!busy, |b| {
                                b.on_click(cx.listener(move |this, _, _, cx| {
                                    this.confirm_core_restart(force, cx)
                                }))
                            }),
                    ),
                );
            }
            Decision::None => (),
        }
        let core = match page.core_target() {
            Ok(target) => self.scope.host.is_none() && target.is_some(),
            Err(e) => {
                group = group.child(problem(format!("Cannot restart core: {e:#}"), c));
                false
            }
        };
        let app = page.app_restart();
        if page.restart_failed {
            group = group.child(settings_hint("The running core or disk selection may have changed. Inspect local restart options again before another core restart.", c));
        }
        if !app && !core {
            return group;
        }
        if page.deferred {
            return group
                .child(settings_hint(
                    "Selected versions will be used on their next starts. No restart requested.",
                    c,
                ))
                .child(
                    actions.child(
                        setting_button("review-restart", "Review restart options", !busy, c)
                            .debug_selector(|| "review-restart".into())
                            .when(!busy, |b| {
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(d) = &mut this.settings_dialog {
                                        d.updates.deferred = false;
                                        cx.notify();
                                    }
                                }))
                            }),
                    ),
                );
        }
        if app {
            actions = actions.child(
                setting_button("restart-desktop", "Restart desktop only", !busy, c)
                    .debug_selector(|| "restart-desktop".into())
                    .when(!busy, |b| {
                        b.on_click(cx.listener(|this, _, _, cx| this.restart_app(cx)))
                    }),
            );
        }
        if core {
            actions = actions.child(
                setting_button("restart-both", "Restart desktop and core now…", !busy, c)
                    .debug_selector(|| "restart-both".into())
                    .when(!busy, |b| {
                        b.on_click(cx.listener(|this, _, _, cx| this.request_core_restart(cx)))
                    }),
            );
        }
        group.child(settings_hint(if app { "Update ready. Restarting only the desktop leaves the daemon and its sessions alone." } else { "Core update ready. Choose Later to keep the current daemon and live work." }, c)).child(actions.child(later))
    }
}
