use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use astynomux_client::keys;
use gpui::{Context, Div, Focusable, PromptLevel, Stateful, Window, div, prelude::*};
use tokio::runtime::Handle;

use super::{HostChange, HostEditor};
use crate::{
    SessionWindow,
    chrome::{Chrome, SM, XS},
    hosts::Transport,
    settings::dialog::{setting_button, settings_hint},
};

// An unsaved, unexported key belongs to this editor alone. Keep the guard
// alive in jobs too: a window can disappear between native storage I/O and
// the UI callback. Once published or saved, never remove it implicitly.
pub(super) struct DraftIdentity {
    pub(super) fingerprint: String,
    retained: AtomicBool,
    io: Handle,
}

impl DraftIdentity {
    pub(super) fn stored(fingerprint: String, io: Handle) -> Self {
        Self {
            fingerprint,
            retained: AtomicBool::new(false),
            io,
        }
    }

    fn resume(path: &std::path::Path, old: &str, io: Handle) -> Result<Self, &'static str> {
        let id = keys::from_public_file(path).map_err(|_| {
            "Choose the replacement’s exported public SPKI. Its matching signing key must be available in your native credential store."
        })?;
        if id == old {
            return Err("That is the saved identity. Choose the replacement’s exported SPKI.");
        }
        let key = Self::stored(id, io);
        // This credential already existed before the editor opened.
        key.retain();
        Ok(key)
    }

    pub(super) fn retain(&self) {
        self.retained.store(true, Ordering::Relaxed);
    }
}

impl Drop for DraftIdentity {
    fn drop(&mut self) {
        if !*self.retained.get_mut() {
            let id = std::mem::take(&mut self.fingerprint);
            self.io.spawn_blocking(move || {
                if keys::remove(&id).is_err() {
                    eprintln!("Could not remove unused relay identity {id} from native storage.");
                }
            });
        }
    }
}

impl HostEditor {
    fn saved_fingerprint(&self) -> Option<&str> {
        let id = self.original.as_ref()?.relay.as_ref()?.identity.as_str();
        // Never render arbitrary settings-file contents as a fingerprint.
        (id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
        .then_some(id)
    }

    pub(super) fn identity_fingerprint(&self) -> Option<&str> {
        self.saved_fingerprint()
            .or_else(|| self.draft_identity.as_ref().map(|k| k.fingerprint.as_str()))
    }

    pub(super) fn is_rotating(&self) -> bool {
        self.saved_fingerprint().is_some() && self.draft_identity.is_some()
    }
}

impl SessionWindow {
    // Esc and Close must not silently forget a replacement whose public key
    // may already be in use on the peer or in the registry.
    pub(in crate::settings) fn confirm_discard_exported_key(
        &mut self,
        close_settings: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return false;
        };
        let Some(key) = dialog
            .host_editor
            .as_ref()
            .and_then(|e| e.draft_identity.as_ref())
            .filter(|k| k.retained.load(Ordering::Relaxed))
        else {
            return false;
        };
        let answer = w.prompt(
            PromptLevel::Warning,
            "Discard this exported identity draft?",
            Some(&format!(
                "The saved host will not change. Key {} stays in native storage. If the peer or relay policy has already changed, keep editing to finish the handoff.",
                key.fingerprint
            )),
            &["Keep editing", "Discard draft"],
            cx,
        );
        dialog.saving = true;
        cx.spawn_in(w, async move |this, cx| {
            let discard = answer.await == Ok(1);
            let _ = this.update_in(cx, |this, w, cx| {
                let dialog = this
                    .settings_dialog
                    .as_mut()
                    .expect("discarding host draft");
                dialog.saving = false;
                if discard {
                    dialog.host_editor = None;
                    dialog.feedback = Some(Ok("Draft discarded. Saved hosts were not changed."));
                    if close_settings {
                        this.close_settings(w, cx);
                        return;
                    }
                }
                dialog.focus.focus(w);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        true
    }

    fn generate_relay_identity(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.stage_relay_identity(false, w, cx);
    }

    fn stage_relay_identity(&mut self, resume: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        let Some(editor) = dialog
            .host_editor
            .as_ref()
            .filter(|e| e.transport == Transport::Relay && e.draft_identity.is_none())
        else {
            return;
        };
        let replacing = editor.saved_fingerprint().is_some();
        if editor.name.read(cx).value().trim().is_empty() {
            dialog.feedback = Some(Err("Name the host before generating its identity.".into()));
            editor.name.read(cx).focus_handle(cx).focus(w);
            cx.notify();
            return;
        }
        if replacing && editor.original.as_ref() != Some(&editor.read(cx)) {
            dialog.feedback = Some(Err(
                "Save your host changes before staging a replacement.".into()
            ));
            cx.notify();
            return;
        }
        let selection = if resume {
            let Some(old) = editor.saved_fingerprint() else {
                return;
            };
            Some((
                old.to_owned(),
                cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Select the replacement’s exported public SPKI".into()),
                }),
            ))
        } else {
            None
        };
        dialog.saving = true;
        dialog.feedback = None;
        dialog.focus.focus(w);
        let io = self.io.clone();
        cx.spawn_in(w, async move |this, cx| {
            let result = async {
                let selected = if let Some((old, choice)) = selection {
                    let Some(mut files) = choice.await.ok().and_then(Result::ok)
                        .ok_or("Could not open the system file picker.")? else {
                        return Ok(None);
                    };
                    Some((old, files.pop().ok_or("No public SPKI was selected.")?))
                } else {
                    None
                };
                let worker = io.clone();
                io.spawn_blocking(move || match selected {
                    Some((old, path)) => DraftIdentity::resume(&path, &old, worker),
                    None => keys::generate()
                        .map(|id| DraftIdentity::stored(id, worker))
                        .map_err(|_| "Could not generate and store the identity. Unlock or enable your OS credential store and try again."),
                })
                .await
                .map_err(|_| "The identity worker stopped.")?
                .map(|key| Some(Arc::new(key)))
            }.await;
            let _ = this.update(cx, |this, cx| {
                let dialog = this.settings_dialog.as_mut().expect("generating in host editor");
                dialog.saving = false;
                dialog.feedback = Some(match result {
                    Ok(Some(key)) => {
                        dialog.host_editor.as_mut().unwrap().draft_identity = Some(key);
                        Ok(if resume {
                            "Staged replacement restored, not active. Finish rotation after the peer and operator complete the handoff."
                        } else if replacing {
                            "Replacement staged, not active. Export its public key before coordinating the change."
                        } else {
                            "Identity generated in native storage. Save the host to assign it."
                        })
                    }
                    Ok(None) => Ok("Selection cancelled. The saved identity was not changed."),
                    Err(message) => Err(message.to_owned()),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn export_relay_identity(&mut self, staged: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings_dialog.as_mut().filter(|d| !d.saving) else {
            return;
        };
        let Some(editor) = &dialog.host_editor else {
            return;
        };
        let (id, draft) = if staged || editor.saved_fingerprint().is_none() {
            let Some(draft) = editor.draft_identity.as_ref() else {
                return;
            };
            (draft.fingerprint.clone(), Some(draft.clone()))
        } else {
            (editor.saved_fingerprint().unwrap().to_owned(), None)
        };
        let filename = format!("viewer-{}.spki", &id[..12]);
        let choice = cx.prompt_for_new_path(self.settings.config_dir(), Some(&filename));
        dialog.saving = true;
        dialog.feedback = None;
        dialog.focus.focus(w);
        let io = self.io.clone();
        cx.spawn_in(w, async move |this, cx| {
            let feedback = match choice.await {
                Ok(Ok(None)) => Ok("Export cancelled. No file was written."),
                Ok(Ok(Some(path))) => {
                    let job = io.spawn_blocking(move || {
                        keys::export_public(&id, &path)?;
                        if let Some(draft) = draft {
                            draft.retain();
                        }
                        anyhow::Ok(())
                    });
                    match job.await {
                        Ok(Ok(())) => Ok("Public SPKI exported. Share it through an independently trusted channel."),
                        _ => Err("Public export failed. Check access to the native credential store and the chosen file.".into()),
                    }
                }
                _ => Err("Could not open the system Save dialog.".into()),
            };
            let _ = this.update(cx, |this, cx| {
                let dialog = this.settings_dialog.as_mut().expect("exporting in host editor");
                dialog.saving = false;
                dialog.feedback = Some(feedback);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn relay_identity_controls(
        &self,
        editor: &HostEditor,
        enabled: bool,
        c: Chrome,
        cx: &mut Context<Self>,
    ) -> Div {
        let saved = editor.saved_fingerprint().is_some();
        let mut body = div().flex().flex_col().gap(XS);
        let button = |id: &'static str,
                      label: &'static str,
                      action: fn(&mut Self, &mut Window, &mut Context<Self>)|
         -> Stateful<Div> {
            setting_button(id, label, enabled, c)
                .debug_selector(move || id.into())
                .when(enabled, |b| {
                    b.on_click(cx.listener(move |this, _, w, cx| action(this, w, cx)))
                })
        };
        if let Some(id) = editor.identity_fingerprint() {
            let label = if saved {
                "Saved identity"
            } else {
                "New identity (not assigned)"
            };
            body = body
                .child(format!("{label} · {}", editor.name.read(cx).value().trim()))
                .child(id.to_owned())
                .child(div().flex().child(button(
                    "export-relay-key",
                    "Export public SPKI…",
                    |this, w, cx| this.export_relay_identity(false, w, cx),
                )));
        }
        if editor.is_rotating() {
            let draft = editor.draft_identity.as_ref().unwrap();
            body.child("Staged replacement (not active)").child(draft.fingerprint.clone())
                .child(settings_hint("Send the replacement SPKI to the peer independently. Have the operator revoke the old fingerprint and allow the new one in one atomic registry edit. Finish only after the peer trusts the replacement.", c))
                .child(settings_hint("Keep the public export to resume this handoff after closing the editor. Cancelling does not undo peer or relay changes.", c))
                .child(div().flex().flex_wrap().gap(SM)
                    .child(button("export-staged-key", "Export replacement SPKI…", |this, w, cx| {
                        this.export_relay_identity(true, w, cx)
                    }))
                    .child(button("finish-rotation", "Finish rotation", |this, w, cx| {
                        this.save_host(HostChange::FinishRotation, w, cx)
                    })))
        } else if editor.draft_identity.is_none() {
            let label = if saved {
                "Stage replacement"
            } else {
                "Generate identity"
            };
            body.child(settings_hint("Private signing keys stay in the OS credential store. Only the public SPKI can be exported here.", c))
                .child(div().flex().flex_wrap().gap(SM)
                    .child(button("generate-relay-key", label, Self::generate_relay_identity))
                    .when(saved, |row| row.child(button("resume-staged-key", "Resume staged replacement…", |this, w, cx| {
                        this.stage_relay_identity(true, w, cx)
                    }))))
        } else {
            body
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        hosts::{Host, HostScope},
        settings::Settings,
    };
    use astynomux_client::SessionView;
    use tokio::sync::{oneshot, watch};

    #[gpui::test]
    fn cancelling_staged_export_preserves_the_saved_and_active_host(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("desktop.json");
        let host: Host = serde_json::from_value(serde_json::json!({
            "name": "Observatory", "transport": "relay", "relay": {
                "address": "localhost:8422", "identity": "ab".repeat(32),
                "peer_key_file": dir.path().join("host.spki")
            }
        }))
        .unwrap();
        let settings = Settings::change_host(file.clone(), None, Some(host.clone())).unwrap();
        let io = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (_updates, feed) = watch::channel(SessionView::Connecting);
        let (_available, client) = oneshot::channel();
        let (policy, _policy_rx) = watch::channel(true);
        let scope = HostScope {
            host: Some(host.clone()),
            ..Default::default()
        };
        let (window, cx) = cx.add_window_view(|w, cx| {
            SessionWindow::new(
                scope,
                feed,
                client,
                io.handle().clone(),
                settings,
                policy,
                w,
                cx,
            )
        });
        let staged = "cd".repeat(32);
        cx.update(|w, cx| {
            window.update(cx, |window, cx| {
                window.show_hosts(w, cx);
                window.edit_host(Some(host.clone()), w, cx);
                // Start with an already-exported draft. Neither the fixture nor
                // cancelling the repeat export should touch a real credential store.
                let key = Arc::new(DraftIdentity::stored(staged.clone(), io.handle().clone()));
                key.retain();
                let dialog = window.settings_dialog.as_mut().unwrap();
                dialog.host_editor.as_mut().unwrap().draft_identity = Some(key);
                window.save_host(HostChange::Save, w, cx);
                assert!(
                    !window.settings_dialog.as_ref().unwrap().saving,
                    "ordinary Save must not apply a replacement"
                );
                window.export_relay_identity(true, w, cx);
            })
        });
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Keep editing");
        cx.run_until_parked();
        cx.update(|_, cx| {
            let window = window.read(cx);
            let dialog = window.settings_dialog.as_ref().unwrap();
            let editor = dialog.host_editor.as_ref().unwrap();
            assert_eq!(editor.read(cx), host);
            assert_eq!(editor.draft_identity.as_ref().unwrap().fingerprint, staged);
            assert_eq!(window.scope.host.as_ref(), Some(&host));
        });
        cx.simulate_keystrokes("escape");
        cx.simulate_prompt_answer("Discard draft");
        cx.run_until_parked();
        cx.update(|w, cx| {
            assert_eq!(w.root::<SessionWindow>().unwrap().unwrap(), window);
            assert!(window.read(cx).settings_dialog.is_none());
            assert_eq!(window.read(cx).scope.host.as_ref(), Some(&host));
        });
        assert_eq!(Settings::read(file).unwrap().prefs.hosts, [host]);
    }

    #[gpui::test]
    #[ignore = "requires a live, unlocked native credential store"]
    async fn native_generate_export_and_save(cx: &mut gpui::TestAppContext) {
        // Keychain work is on real Tokio blocking threads, not the simulated
        // GPUI dispatcher. Wait for editor notifications when those jobs finish.
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(Some(&dir.path().join("demo.toml"))).unwrap();
        let prefs_path = settings.path.clone();
        let io = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (_updates, feed) = watch::channel(SessionView::Connecting);
        let (_available, client) = oneshot::channel();
        let (policy, _policy_rx) = watch::channel(true);
        let (window, cx) = cx.add_window_view(|w, cx| {
            SessionWindow::new(
                Default::default(),
                feed,
                client,
                io.handle().clone(),
                settings,
                policy,
                w,
                cx,
            )
        });
        cx.update(|w, cx| {
            window.update(cx, |window, cx| {
                window.show_hosts(w, cx);
                window.edit_host(None, w, cx);
                let editor = window
                    .settings_dialog
                    .as_mut()
                    .unwrap()
                    .host_editor
                    .as_mut()
                    .unwrap();
                editor.transport = Transport::Relay;
                for (field, value) in [
                    (&editor.name, "Viewer proof".to_owned()),
                    (&editor.relay_address, "localhost:8422".to_owned()),
                    (
                        &editor.peer_pin,
                        dir.path().join("peer.spki").display().to_string(),
                    ),
                ] {
                    field.update(cx, |f, cx| f.set_value(value.into(), false, cx));
                }
                window.generate_relay_identity(w, cx);
            })
        });
        let idle = |w: &mut SessionWindow, _: &mut Context<SessionWindow>| {
            !w.settings_dialog.as_ref().unwrap().saving
        };
        cx.condition(&window, idle).await;
        let host = cx.update(|_, cx| {
            let window = window.read(cx);
            let dialog = window.settings_dialog.as_ref().unwrap();
            let editor = dialog.host_editor.as_ref().unwrap();
            assert!(
                editor.draft_identity.is_some(),
                "generation failed: {:?}",
                dialog.feedback
            );
            assert!(window.settings.prefs.hosts.is_empty());
            editor.read(cx)
        });
        struct Cleanup(Option<String>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(id) = &self.0 {
                    let _ = keys::remove(id);
                }
            }
        }
        let id = &host.relay.as_ref().unwrap().identity;
        let mut cleanup = Cleanup(Some(id.clone()));
        let path = dir.path().join("viewer.spki");
        cx.update(|w, cx| {
            window.update(cx, |window, cx| window.export_relay_identity(false, w, cx))
        });
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.condition(&window, idle).await;
        assert!(
            std::fs::read(&path).unwrap().as_slice() == keys::load(id).unwrap().public_key(),
            "export is not exactly the stored identity's public DER SPKI"
        );
        cx.update(|w, cx| {
            window.update(cx, |window, cx| window.save_host(HostChange::Save, w, cx))
        });
        cx.condition(&window, idle).await;
        cx.update(|_, cx| {
            assert!(
                window
                    .read(cx)
                    .settings_dialog
                    .as_ref()
                    .unwrap()
                    .host_editor
                    .is_none()
            );
            assert!(
                window.read(cx).scope.host.is_none(),
                "saving must not connect the host"
            );
        });
        assert_eq!(
            Settings::read(prefs_path).unwrap().prefs.hosts.as_slice(),
            std::slice::from_ref(&host)
        );
        // Reopening the editor with an exported *replacement* must recover
        // the stored credential, not generate or destroy a second identity.
        let retired = "00".repeat(32);
        let resume = |old: &str| DraftIdentity::resume(&path, old, io.handle().clone());
        assert!(
            resume(id).is_err(),
            "must not stage the current identity again"
        );
        let recovered = resume(&retired).unwrap();
        assert_eq!(&recovered.fingerprint, id);
        assert!(recovered.retained.load(Ordering::Relaxed));
        drop(recovered);
        keys::remove(id).unwrap();
        cleanup.0 = None;
        assert!(keys::load(id).is_err());
        assert!(
            resume(&retired).is_err(),
            "a public file alone is not a local identity"
        );
    }
}
