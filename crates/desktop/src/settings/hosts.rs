use std::{path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result, ensure};
use astynomux_client::{RelayHost, SessionView, SshHost};
use gpui::{App, Context, Div, Entity, Focusable, SharedString, Window, div, prelude::*, rgb};

use super::{
    Settings, SettingsDialog,
    dialog::{setting_button, settings_hint},
};
use crate::{
    SessionWindow,
    chrome::{CAPTION, Chrome, MD, SM, XS},
    hosts::{Host, LOCAL, Transport},
    text_field::{FieldKind, TextField},
};

mod identity;
use identity::DraftIdentity;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostChange {
    Save,
    Remove,
    FinishRotation,
}

pub(super) struct HostEditor {
    original: Option<Host>,
    transport: Transport,
    name: Entity<TextField>,
    address: Entity<TextField>,
    identity: Entity<TextField>,
    relay_address: Entity<TextField>,
    draft_identity: Option<Arc<DraftIdentity>>,
    peer_pin: Entity<TextField>,
}

impl HostEditor {
    fn new(original: Option<Host>, cx: &mut App) -> Self {
        let mut field = |kind, value| cx.new(|cx| TextField::new(kind, value, cx));
        let path = |p: Option<&PathBuf>| {
            p.map_or_else(SharedString::default, |p| p.display().to_string().into())
        };
        let ssh = original.as_ref().map(|h| &h.ssh);
        let relay = original.as_ref().and_then(|h| h.relay.as_ref());
        Self {
            transport: original.as_ref().map_or(Transport::Ssh, |h| h.transport),
            name: field(
                FieldKind::HostName,
                ssh.map_or_else(Default::default, |h| h.name.clone().into()),
            ),
            address: field(
                FieldKind::HostAddress,
                ssh.map_or_else(Default::default, |h| h.address.clone().into()),
            ),
            identity: field(
                FieldKind::IdentityPath,
                path(ssh.and_then(|h| h.identity.as_ref())),
            ),
            relay_address: field(
                FieldKind::RelayAddress,
                relay.map_or_else(Default::default, |h| h.address.clone().into()),
            ),
            draft_identity: None,
            peer_pin: field(FieldKind::PeerPin, path(relay.map(|h| &h.peer_key_file))),
            original,
        }
    }

    fn read(&self, cx: &App) -> Host {
        let name = self.name.read(cx).value().trim().to_owned();
        // Only commit the visible, validated form. Preserve the other
        // transport's saved settings, never an unfinished hidden draft.
        let ssh = match self.transport {
            Transport::Ssh => {
                let identity = self.identity.read(cx).value().trim();
                SshHost {
                    name,
                    address: self.address.read(cx).value().trim().to_owned(),
                    identity: (!identity.is_empty()).then(|| identity.into()),
                }
            }
            Transport::Relay => SshHost {
                name,
                address: self
                    .original
                    .as_ref()
                    .map_or_else(String::new, |h| h.ssh.address.clone()),
                identity: self.original.as_ref().and_then(|h| h.ssh.identity.clone()),
            },
        };
        let relay = match self.transport {
            Transport::Ssh => self.original.as_ref().and_then(|h| h.relay.clone()),
            Transport::Relay => Some(RelayHost {
                address: self.relay_address.read(cx).value().trim().to_owned(),
                identity: self.identity_fingerprint().unwrap_or_default().to_owned(),
                peer_key_file: self.peer_pin.read(cx).value().trim().into(),
            }),
        };
        Host {
            ssh,
            transport: self.transport,
            relay,
        }
    }
}

impl Settings {
    // Compare against the record the user edited, not a potentially stale
    // index. Read-modify-write preserves unrelated desktop preferences.
    fn change_host(path: PathBuf, old: Option<Host>, new: Option<Host>) -> Result<Self> {
        Self::update(path, |prefs| {
            let hosts = &mut prefs.hosts;
            let index = old
                .as_ref()
                .map(|old| {
                    hosts.iter().position(|h| h == old).context(
                        "This host was changed on disk. Reopen Astynomux before editing it.",
                    )
                })
                .transpose()?;
            if let Some(host) = new {
                host.validate()?;
                ensure!(
                    !host.ssh.name.eq_ignore_ascii_case(LOCAL)
                        && !hosts.iter().enumerate().any(|(i, h)| Some(i) != index
                            && h.ssh.name.eq_ignore_ascii_case(&host.ssh.name)),
                    "Choose a unique host name."
                );
                if let Some(index) = index {
                    hosts[index] = host;
                } else {
                    hosts.push(host);
                }
            } else if let Some(index) = index {
                hosts.remove(index);
            }
            Ok(())
        })
    }
}

impl SessionWindow {
    fn edit_host(&mut self, original: Option<Host>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        let editor = HostEditor::new(original, cx);
        editor.name.read(cx).focus_handle(cx).focus(w);
        dialog.host_editor = Some(editor);
        dialog.feedback = None;
        cx.notify();
    }

    fn save_host(&mut self, change: HostChange, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        let Some(editor) = &dialog.host_editor else {
            return;
        };
        let rotation = change == HostChange::FinishRotation;
        let remove = change == HostChange::Remove;
        if rotation != editor.is_rotating() || (remove && editor.draft_identity.is_some()) {
            return;
        }
        let old = editor.original.clone();
        let draft = editor.draft_identity.clone();
        let mut new = (!remove).then(|| editor.read(cx));
        let check = if rotation {
            // Stage only on the unmodified saved route. Never let a change to
            // address, peer pin, or transport ride along with a verified rotation.
            if old != new {
                dialog.feedback = Some(Err("Save other host changes before rotating.".into()));
                cx.notify();
                return;
            }
            let relay = new.as_mut().unwrap().relay.as_mut().unwrap();
            let old_route = relay.clone();
            relay
                .identity
                .clone_from(&draft.as_ref().unwrap().fingerprint);
            Some((old_route, relay.identity.clone()))
        } else {
            None
        };
        let active_change =
            (old.is_some() && old == self.scope.host && old != new).then(|| new.clone());
        dialog.saving = true;
        dialog.feedback = rotation.then_some(Ok(
            "Checking relay policy and the replacement’s pinned connection…",
        ));
        dialog.focus.focus(w);
        let path = self.settings.path.clone();
        let job = self.io.spawn(async move {
            let prepared = match check {
                Some((host, replacement)) => Some(
                    astynomux_client::prepare_rotation(&host, &replacement)
                        .await
                        .map_err(|_| anyhow::anyhow!("Rotation not applied. Check native key access, relay connectivity, revocation of the old key, admission of the replacement, and the running peer’s replacement pin."))?,
                ),
                None => None,
            };
            tokio::task::spawn_blocking(move || {
                let settings = Settings::change_host(path, old, new)?;
                if let Some(draft) = draft {
                    draft.retain();
                }
                if let Some(prepared) = prepared {
                    prepared.activate();
                }
                Ok::<_, anyhow::Error>(settings)
            })
            .await?
        });
        cx.spawn_in(w, async move |this, cx| {
            let saved = job
                .await
                .context("host settings worker stopped")
                .and_then(|r| r);
            let _ = this.update_in(cx, |this, w, cx| {
                let result = match saved {
                    Ok(settings) => {
                        this.apply_desktop_settings(settings, w, cx);
                        Ok(if remove {
                            "Host removed. Keys and SSH trust were not changed."
                        } else if rotation {
                            "Rotation verified and saved. New connections use the replacement identity."
                        } else {
                            "Host saved."
                        })
                    }
                    Err(error) => Err(format!("{error:#}")),
                };
                let dialog = this.settings_dialog.as_mut().expect("settings saving");
                dialog.saving = false;
                if result.is_ok() {
                    dialog.host_editor = None;
                    if let Some(target) = active_change {
                        if rotation {
                            // Same peer and authenticated streams: preserve the
                            // workspace, including tabs, grid, history and focus.
                            this.scope.host = target;
                        } else {
                            this.switch_host(target, w, cx);
                            return;
                        }
                    }
                }
                dialog.feedback = Some(result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn host_page(
        &self,
        dialog: &SettingsDialog,
        c: Chrome,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = !dialog.saving;
        let mut body = div().flex().flex_col().gap(MD);
        if let Some(editor) = &dialog.host_editor {
            let can_switch_transport = enabled && editor.draft_identity.is_none();
            let can_edit = enabled && !editor.is_rotating();
            let mut transports = div().flex().items_center().gap(SM).child("Transport");
            for transport in [Transport::Ssh, Transport::Relay] {
                let selected = transport == editor.transport;
                let label = transport.label();
                transports = transports.child(
                    setting_button(label, label, can_switch_transport, c)
                        .debug_selector(move || format!("host-transport:{label}"))
                        .when(selected, |b| b.bg(rgb(c.selected)).text_color(rgb(c.ink)))
                        .when(can_switch_transport && !selected, |b| {
                            b.on_click(cx.listener(move |this, _, w, cx| {
                                if let Some(dialog) = &mut this.settings_dialog
                                    && let Some(editor) = &mut dialog.host_editor
                                {
                                    editor.transport = transport;
                                    dialog.feedback = None;
                                    dialog.focus.focus(w);
                                    cx.notify();
                                }
                            }))
                        }),
                );
            }
            body = body.child(transports);
            let fields: &[(&str, &Entity<TextField>)] = match editor.transport {
                Transport::Ssh => &[
                    ("Name", &editor.name),
                    ("SSH address", &editor.address),
                    ("SSH identity file (optional)", &editor.identity),
                ],
                Transport::Relay => &[
                    ("Name", &editor.name),
                    ("Relay address (host:port)", &editor.relay_address),
                    ("Trusted host public key file (SPKI DER)", &editor.peer_pin),
                ],
            };
            for &(label, field) in fields {
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(XS)
                        .child(settings_hint(label, c))
                        .when_else(
                            can_edit,
                            |d| d.child(field.clone()),
                            |d| d.child(field.read(cx).value().clone()),
                        ),
                );
            }
            if editor.transport == Transport::Relay {
                body = body.child(self.relay_identity_controls(editor, enabled, c, cx));
            }
            let hint = match editor.transport {
                Transport::Ssh => {
                    "Leave identity blank to use ssh-agent. Only file paths are saved."
                }
                Transport::Relay => {
                    "Get the peer’s public key from an independent trusted source, not the relay."
                }
            };
            let can_save = can_edit
                && (editor.transport != Transport::Relay
                    || editor.identity_fingerprint().is_some());
            let save = setting_button("save-host", "Save host", can_save, c)
                .debug_selector(|| "save-host".into())
                .when(can_save, |b| {
                    b.on_click(
                        cx.listener(|this, _, w, cx| this.save_host(HostChange::Save, w, cx)),
                    )
                });
            let cancel =
                setting_button("cancel-host-edit", "Cancel", enabled, c).when(enabled, |b| {
                    b.on_click(cx.listener(|this, _, w, cx| {
                        if this.confirm_discard_exported_key(false, w, cx) {
                            return;
                        }
                        if let Some(d) = &mut this.settings_dialog {
                            d.host_editor = None;
                            d.feedback = None;
                            d.focus.focus(w);
                        }
                        cx.notify();
                    }))
                });
            return body.child(settings_hint(hint, c)).child(
                div().flex().gap(SM).child(save).child(cancel).when(
                    editor.original.is_some() && editor.draft_identity.is_none(),
                    |d| {
                        d.child(
                            setting_button("remove-host", "Remove host", enabled, c).when(
                                enabled,
                                |b| {
                                    b.on_click(cx.listener(|this, _, w, cx| {
                                        this.save_host(HostChange::Remove, w, cx)
                                    }))
                                },
                            ),
                        )
                    },
                ),
            );
        }
        body = body.child(settings_hint(
            "Choose where to work. Astynomux always starts on this computer.",
            c,
        ));
        for (index, host) in std::iter::once(None)
            .chain(self.settings.prefs.hosts.iter().map(Some))
            .enumerate()
        {
            let current = self.scope.host.as_ref() == host;
            let offline = current
                && match &self.view {
                    SessionView::Unavailable(_) => true,
                    SessionView::Offline { status, .. } => !status.retrying(),
                    _ => false,
                };
            let label = if offline {
                "Retry"
            } else if current {
                "Selected"
            } else {
                "Connect"
            };
            let can_select = enabled && (!current || offline);
            let target = host.cloned();
            let select = setting_button(("select-host", index), label, can_select, c)
                .debug_selector(move || format!("select-host:{index}"))
                .when(can_select, |b| {
                    b.on_click(
                        cx.listener(move |this, _, w, cx| this.switch_host(target.clone(), w, cx)),
                    )
                });
            let mut row = div()
                .flex()
                .items_center()
                .gap(SM)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .child(SharedString::new(host.map_or(LOCAL, |h| &h.ssh.name))),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(CAPTION)
                                .text_color(rgb(c.muted))
                                .child(host.map_or_else(
                                    || "Local daemon".to_owned(),
                                    |h| match h.transport {
                                        Transport::Ssh => format!("SSH · {}", h.ssh.address),
                                        Transport::Relay => format!(
                                            "Relay · {}",
                                            h.relay.as_ref().map_or("Not configured", |r| {
                                                r.address.as_str()
                                            })
                                        ),
                                    },
                                )),
                        ),
                )
                .child(select);
            if let Some(host) = host {
                let host = host.clone();
                row = row.child(
                    setting_button(("edit-host", index), "Edit", enabled, c)
                        .debug_selector(move || format!("edit-host:{index}"))
                        .when(enabled, |b| {
                            b.on_click(cx.listener(move |this, _, w, cx| {
                                this.edit_host(Some(host.clone()), w, cx)
                            }))
                        }),
                );
            }
            body = body.child(row);
        }
        body.child(
            div().flex().child(
                setting_button("add-host", "Add host", enabled, c)
                    .debug_selector(|| "add-host".into())
                    .when(enabled, |b| {
                        b.on_click(cx.listener(|this, _, w, cx| this.edit_host(None, w, cx)))
                    }),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_edits_preserve_preferences_and_do_not_overwrite_a_replaced_host() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("desktop.json");
        std::fs::write(&file, r#"{"native_ui":false}"#).unwrap();
        let old = Host {
            ssh: SshHost {
                name: "Builder".into(),
                address: "ci@example.test:2222".into(),
                identity: None,
            },
            transport: Transport::Ssh,
            relay: None,
        };
        let mut new = old.clone();
        new.ssh.address = "ci@new.example.test".into();
        Settings::change_host(file.clone(), None, Some(old.clone())).unwrap();
        Settings::change_host(file.clone(), Some(old.clone()), Some(new.clone())).unwrap();
        assert!(Settings::change_host(file.clone(), Some(old), None).is_err());
        let settings = Settings::read(file).unwrap();
        assert_eq!(settings.prefs.hosts, [new]);
        assert!(!settings.native_ui());
    }

    #[gpui::test]
    fn legacy_host_switches_to_relay_and_back_with_both_configurations_intact(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("desktop.json");
        let fingerprint = "ab".repeat(32);
        let peer_key_file = dir.path().join("host.der");
        std::fs::write(
            &file,
            r#"{"hosts":[{"name":"Builder","address":"ops@ci.test:2222"}]}"#,
        )
        .unwrap();
        let ssh = Settings::read(file.clone()).unwrap().prefs.hosts.remove(0);
        assert_eq!(ssh.transport, Transport::Ssh);
        let relay = cx.update(|cx| {
            let mut editor = HostEditor::new(Some(ssh.clone()), cx);
            editor.transport = Transport::Relay;
            let io = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let draft = Arc::new(DraftIdentity::stored(
                fingerprint.clone(),
                io.handle().clone(),
            ));
            draft.retain();
            editor.draft_identity = Some(draft);
            for (field, text) in [
                (&editor.relay_address, "self-hosted.test:8422".to_owned()),
                (&editor.peer_pin, peer_key_file.display().to_string()),
            ] {
                field.update(cx, |f, cx| f.set_value(text.into(), false, cx));
            }
            editor.read(cx)
        });
        assert_eq!(
            relay.relay,
            Some(RelayHost {
                address: "self-hosted.test:8422".into(),
                identity: fingerprint,
                peer_key_file,
            })
        );
        Settings::change_host(file.clone(), Some(ssh.clone()), Some(relay.clone())).unwrap();
        let selected = Settings::read(file.clone()).unwrap().prefs.hosts.remove(0);
        assert_eq!(selected, relay);
        let selected = cx.update(|cx| {
            let mut editor = HostEditor::new(Some(selected), cx);
            // An unfinished inactive draft must not overwrite the saved pin.
            editor
                .peer_pin
                .update(cx, |f, cx| f.set_value("wrong".into(), false, cx));
            editor.transport = Transport::Ssh;
            editor.read(cx)
        });
        Settings::change_host(file.clone(), Some(relay.clone()), Some(selected)).unwrap();
        let restored = Settings::read(file).unwrap().prefs.hosts.remove(0);
        assert_eq!(restored.transport, Transport::Ssh);
        assert_eq!(restored.ssh, ssh.ssh);
        assert_eq!(restored.relay, relay.relay);
    }

    #[test]
    fn relay_only_host_does_not_require_or_persist_a_dummy_ssh_address() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("desktop.json");
        let entry = serde_json::json!({
            "name": "Off VPN",
            "transport": "relay",
            "relay": {
                "address": "relay.test:8422",
                "identity": "ab".repeat(32),
                "peer_key_file": dir.path().join("host.der"),
            }
        });
        let host: Host = serde_json::from_value(entry.clone()).unwrap();
        Settings::change_host(file.clone(), None, Some(host.clone())).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["hosts"][0], entry);
        let mut ssh = host.clone();
        ssh.transport = Transport::Ssh;
        assert!(Settings::change_host(file.clone(), Some(host.clone()), Some(ssh)).is_err());
        assert_eq!(Settings::read(file).unwrap().prefs.hosts, [host]);
    }
}
