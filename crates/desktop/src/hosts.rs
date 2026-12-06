//! A workspace (including its subscriptions, commands, and plugin VM) belongs
//! to exactly one daemon. Replace the GPUI root rather than reusing pane IDs.
use std::sync::Mutex;

use astynomux_client::{RelayHost, SshConnection, SshHost, connect_relay, connect_ssh};
use gpui::Stateful;
use serde::{Deserialize, Serialize};

use super::*;

pub(super) const LOCAL: &str = "This computer";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Transport {
    #[default]
    Ssh,
    Relay,
}

impl Transport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ssh => "SSH",
            Self::Relay => "Relay",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Host {
    #[serde(flatten, with = "SshFields")]
    pub ssh: SshHost,
    #[serde(default)]
    pub transport: Transport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayHost>,
}

// Keep the original flat desktop JSON. A relay-only host doesn't need an SSH
// address; SSH callers outside the desktop still get the original SshHost.
#[derive(Deserialize, Serialize)]
#[serde(remote = "SshHost")]
struct SshFields {
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<PathBuf>,
}

impl Host {
    fn relay(&self) -> Result<&RelayHost> {
        self.relay
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Configure this host’s relay first."))
    }

    pub fn validate(&self) -> Result<()> {
        match self.transport {
            Transport::Ssh => self.ssh.validate(),
            Transport::Relay => {
                let name = &self.ssh.name;
                ensure!(
                    !name.is_empty() && name.trim() == name && !name.contains(char::is_control),
                    "Choose a nonblank host name without control characters or surrounding spaces."
                );
                self.relay()?.validate()
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct HostScope {
    pub host: Option<Host>,
    pub config: Option<PathBuf>,
    pub plugin_turn: Arc<Mutex<()>>,
}

impl HostScope {
    pub fn label(&self) -> gpui::SharedString {
        self.host.as_ref().map_or_else(
            || LOCAL.into(),
            |h| format!("{} · {}", h.transport.label(), h.ssh.name).into(),
        )
    }
}

pub(super) struct TrustRequest {
    fingerprint: String,
    answer: oneshot::Sender<bool>,
}

impl SessionWindow {
    pub(super) fn connect_host(
        scope: HostScope,
        io: runtime::Handle,
        settings: settings::Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (updates, feed) = watch::channel(SessionView::Connecting);
        let (available, client) = oneshot::channel();
        let (policy, native_ui) = watch::channel(settings.native_ui());
        let connect = match scope.host.as_ref() {
            None => Ok(HostConnection::Local(scope.config.clone())),
            Some(host) if host.transport == Transport::Relay => {
                host.relay().cloned().map(HostConnection::Relay)
            }
            Some(host) => {
                let (question, prompt) = oneshot::channel();
                cx.spawn(async move |this, cx| {
                    if let Ok(request) = prompt.await {
                        let _ = this.update(cx, |this, cx| {
                            this.trust = Some(request);
                            cx.notify();
                        });
                    }
                })
                .detach();
                Ok(HostConnection::Ssh {
                    host: host.ssh.clone(),
                    dir: settings.config_dir().join("ssh-trust"),
                    question,
                })
            }
        };
        io.spawn(async move {
            let observe = async {
                let client = connect?.open().await?;
                if available.send(client.clone()).is_err() {
                    return Ok(());
                }
                client.watch_desktop(&updates, native_ui).await
            };
            tokio::select! {
                biased;
                _ = updates.closed() => {},
                result = observe => if let Err(e) = result {
                    updates.send_if_modified(|view| {
                        if matches!(view, SessionView::Offline { .. }) {
                            return false;
                        }
                        *view = SessionView::Unavailable(format!("{e:#}"));
                        true
                    });
                },
            }
        });
        window.set_window_title(&format!("Astynomux — {}", scope.label()));
        Self::new(scope, feed, client, io, settings, policy, window, cx)
    }

    pub(crate) fn switch_host(
        &mut self,
        host: Option<Host>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_dialog.as_ref().is_some_and(|d| d.saving) {
            return;
        }
        // A frame may still own the old native browser or grid. Revoke its
        // grant, unmount the webview, and stop keyboard input immediately.
        self.preview.open = false;
        self.sync_browser(cx);
        self.hide_active(w, cx);
        self.trust = None;
        self._updates = None;
        self.client = None;
        self.tabs = Tabs::default();
        self.plugins = Default::default();
        self.settings_dialog = None;
        let scope = HostScope {
            host,
            ..self.scope.clone()
        };
        let settings = self.settings.clone();
        let io = self.io.clone();
        w.replace_root(cx, move |w, cx| {
            Self::connect_host(scope, io, settings, w, cx)
        });
    }

    pub(super) fn host_button(&self, c: Chrome, cx: &mut Context<Self>) -> Stateful<Div> {
        chrome::action("choose-host", c)
            .debug_selector(|| "choose-host".into())
            .child(icon(Icon::Monitor, c.muted))
            .child(
                div()
                    .max_w(chrome::TAB_LABEL_MAX)
                    .truncate()
                    .child(self.scope.label()),
            )
            .tooltip(|_, cx| chrome::hint("Choose or add a host", cx))
            .on_click(cx.listener(|this, _, w, cx| this.show_hosts(w, cx)))
    }

    pub(super) fn host_key_prompt(
        &self,
        prompt: &TrustRequest,
        c: Chrome,
        cx: &mut Context<Self>,
    ) -> Div {
        let host = self.scope.host.as_ref().expect("SSH trust request");
        div()
            .m_auto()
            .p(LG)
            .flex()
            .flex_col()
            .gap(SM)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Verify SSH host key"),
            )
            .child(format!("{} · {}", host.ssh.name, host.ssh.address))
            .child(div().text_color(rgb(c.muted)).child(
                "Compare this fingerprint with the server administrator’s copy before trusting it.",
            ))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(prompt.fingerprint.clone()),
            )
            .child(
                div()
                    .flex()
                    .gap(SM)
                    .child(
                        chrome::button("Cancel", c)
                            .tab_index(0)
                            .debug_selector(|| "refuse-host-key".into())
                            .on_click(cx.listener(|this, _, _, cx| this.answer_trust(false, cx))),
                    )
                    .child(
                        chrome::button("Trust and connect", c)
                            .tab_index(0)
                            .debug_selector(|| "trust-host-key".into())
                            .bg(rgb(c.selected))
                            .on_click(cx.listener(|this, _, _, cx| this.answer_trust(true, cx))),
                    ),
            )
    }

    fn answer_trust(&mut self, accept: bool, cx: &mut Context<Self>) {
        if let Some(prompt) = self.trust.take() {
            let _ = prompt.answer.send(accept);
            cx.notify();
        }
    }
}

enum HostConnection {
    Local(Option<PathBuf>),
    Relay(RelayHost),
    Ssh {
        host: SshHost,
        dir: PathBuf,
        question: oneshot::Sender<TrustRequest>,
    },
}

impl HostConnection {
    async fn open(self) -> Result<DaemonClient> {
        match self {
            Self::Local(config) => ensure_daemon(config.as_deref(), STARTUP_TIMEOUT).await,
            Self::Relay(host) => connect_relay(&host).await,
            Self::Ssh {
                host,
                dir,
                question,
            } => match connect_ssh(&host, &dir).await? {
                SshConnection::Ready(client) => Ok(client),
                SshConnection::Unknown(challenge) => {
                    let (answer, decision) = oneshot::channel();
                    ensure!(
                        question
                            .send(TrustRequest {
                                fingerprint: challenge.fingerprint.clone(),
                                answer
                            })
                            .is_ok(),
                        "Workspace closed"
                    );
                    ensure!(
                        decision.await.unwrap_or(false),
                        "Host key not trusted. Connection cancelled."
                    );
                    challenge.accept().await
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext};

    #[gpui::test]
    fn switching_while_verifying_a_key_abandons_only_that_challenge(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("config.toml");
        std::fs::write(
            dir.path().join("config.toml.desktop.json"),
            r#"{"hosts":[{"name":"Builder","transport":"relay","relay":{"address":"build.example:8422","identity":"abababababababababababababababababababababababababababababababab","peer_key_file":"/keys/host.der"}}]}"#,
        )
        .unwrap();
        let settings = settings::Settings::load(Some(&profile)).unwrap();
        // Intentionally don't drive network I/O. The UI must be able to leave
        // the verification step even when no connection worker makes progress.
        let io = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_updates, feed) = watch::channel(SessionView::Connecting);
        let (_available, client) = oneshot::channel();
        let (policy, _policy_rx) = watch::channel(true);
        let (answer, mut decision) = oneshot::channel();
        let (previous, cx) = cx.add_window_view(|w, cx| {
            let scope = HostScope {
                host: Some(Host {
                    ssh: SshHost {
                        name: "Staging".into(),
                        address: "stage.example".into(),
                        identity: None,
                    },
                    transport: Transport::Ssh,
                    relay: None,
                }),
                config: Some(profile),
                ..Default::default()
            };
            let mut view = SessionWindow::new(
                scope,
                feed,
                client,
                io.handle().clone(),
                settings,
                policy,
                w,
                cx,
            );
            view.trust = Some(TrustRequest {
                fingerprint: "old fingerprint".into(),
                answer,
            });
            view
        });
        assert!(cx.debug_bounds("trust-host-key").is_some());
        for button in ["choose-host", "select-host:1"] {
            let point = cx.debug_bounds(button).expect(button).center();
            cx.simulate_click(point, Modifiers::none());
        }
        assert_eq!(
            decision.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        cx.update(|w, cx| {
            let current = w.root::<SessionWindow>().unwrap().unwrap();
            assert_ne!(current, previous);
            assert_eq!(current.read(cx).scope.label(), "Relay · Builder");
            // GPUI retains debug bounds for recycled frames. The current
            // root, not the selector cache, determines what is actionable.
            assert!(current.read(cx).trust.is_none());
        });
    }
}
