use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use astynomux_core::{
    agent::AgentEvent,
    protocol::{Reply, Request, SessionInfo},
    transport::Stream,
};
use tokio::{
    sync::{Notify, watch},
    time,
};

use crate::{
    DaemonClient,
    connection::{RECONNECT_DELAY, Reader, exchange, peer_error, receive, recoverable},
};

const RELIST_INTERVAL: Duration = Duration::from_secs(1);

// A classified generation can retire while its inspect reply is in flight.
// The one outstanding metadata reader only needs tombstones for that session.
#[derive(Default)]
struct InspectCut {
    session: Option<u64>,
    retired: BTreeSet<u64>,
}

/// The complete agent-state cut returned by `subscribe`, and its live continuation.
/// Dropping this value closes only the subscription.
pub struct Subscription {
    pub states: Vec<Arc<AgentEvent>>,
    reader: Option<Reader>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentChange {
    Transition(Arc<AgentEvent>),
    Cleared { session: u64, pane: u64 },
}

/// Display facts from the most recent successful `inspect`, not live process state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneLaunch {
    pub cwd: PathBuf,
    pub created_at_ms: u64,
    pub configured_agent: bool,
}

/// Presentation metadata only. An exited pane may still have a classified
/// event but is not a member of the running roster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningPane {
    pub session: u64,
    pub pane: u64,
    pub name: Arc<str>,
    /// Positive launch/foreground or live native UI evidence, not a state observation.
    pub agent: bool,
    pub model: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopPolicy {
    pub enabled: bool,
    /// Only older daemons need a TSP offer on newly created shell PTYs.
    pub shell_tsp: bool,
}

#[derive(Clone, Debug)]
pub struct SessionSnapshot {
    pub desktop_policy: Option<DesktopPolicy>,
    /// Exactly the last `list` reply, in daemon order. Process liveness is not agent activity.
    pub sessions: Arc<[SessionInfo]>,
    /// Last classified event for every observed pane, regardless of which pane has focus.
    pub agents: Arc<BTreeMap<(u64, u64), Arc<AgentEvent>>>,
    /// Cached launch identities from `inspect`, not a live pane roster. A newly
    /// discovered pane may not have its label yet; classification is not required.
    pub pane_labels: Arc<BTreeMap<(u64, u64), String>>,
    pub pane_launches: Arc<BTreeMap<(u64, u64), PaneLaunch>>,
}

#[derive(Clone, Debug)]
pub enum SessionView {
    Connecting,
    Ready(Arc<SessionSnapshot>),
    Unavailable(String),
}

impl DaemonClient {
    /// Each control transaction uses its own connection, never the subscription socket.
    pub async fn list(&self) -> Result<Vec<SessionInfo>> {
        list_connected(self.connect().await?).await
    }

    /// Refresh live membership and confirmed models without opening a transcript
    /// or UI tree. One control socket at a time; a session can vanish between
    /// list and inspect. Never import inspect's agent state.
    pub async fn running_panes(&self) -> Result<Vec<RunningPane>> {
        let mut rows = Vec::new();
        for session in self.list().await? {
            if session.running == Some(false) {
                continue;
            }
            let details = match self.inspect(session.id).await {
                Ok(details) => details,
                Err(error) if peer_error(&error, "not_found") => continue,
                Err(error) => return Err(error),
            };
            let name: Arc<str> = details.info.name.into();
            rows.extend(
                details
                    .panes
                    .into_iter()
                    .filter(|p| p.running)
                    .map(|p| RunningPane {
                        session: session.id,
                        pane: p.metadata.id,
                        name: name.clone(),
                        agent: p.metadata.mode == crate::PaneMode::Acp
                            || p.metadata.adapter.is_some()
                            || p.foreground.is_some()
                            || p.tsp_visible,
                        model: p.model,
                    }),
            );
        }
        Ok(rows)
    }

    /// Probe the 1.2 agent-stream operation. Phase 1's codec accepts additive v1 minors;
    /// a pre-1.2 daemon can answer `list` but reject this request.
    pub async fn subscribe(&self) -> Result<Subscription> {
        let (reader, reply) = self
            .open(Request::Subscribe)
            .await
            .context("subscribe (requires the v1.2 agent stream)")?;
        match reply {
            Reply::Subscribed { states } => Ok(Subscription {
                states,
                reader: Some(reader),
            }),
            _ => bail!("expected an atomic subscribed snapshot from the daemon"),
        }
    }

    /// Publish the latest complete view; slow receivers skip paints, not protocol changes.
    /// Lost connections and lag replace old data with a diagnostic until a fresh cut.
    /// Incompatible or rejected requests stay unavailable and return an error. Dropping
    /// the last receiver cancels the watch. This never launches or restarts a daemon.
    pub async fn watch(&self, updates: &watch::Sender<SessionView>) -> Result<()> {
        self.watch_sessions(updates, None).await
    }

    /// A desktop roster is not ready for input until the current daemon has
    /// accepted the saved launch preference (or explicitly lacks that request).
    pub async fn watch_desktop(
        &self,
        updates: &watch::Sender<SessionView>,
        native_ui: watch::Receiver<bool>,
    ) -> Result<()> {
        self.watch_sessions(updates, Some(native_ui)).await
    }

    async fn watch_sessions(
        &self,
        updates: &watch::Sender<SessionView>,
        mut policy: Option<watch::Receiver<bool>>,
    ) -> Result<()> {
        updates.send_if_modified(|view| {
            if matches!(view, SessionView::Connecting) {
                return false;
            }
            *view = SessionView::Connecting;
            true
        });
        let follow = async {
            loop {
                match self
                    .follow_connection(updates, RELIST_INTERVAL, policy.as_mut())
                    .await
                {
                    Ok(()) => {
                        // Preference changed. Re-bootstrap before exposing another ready cut.
                        updates.send_replace(SessionView::Connecting);
                        continue;
                    }
                    Err(error) => {
                        let reason = format!("{error:#}");
                        updates.send_if_modified(|view| {
                            if matches!(view, SessionView::Unavailable(old) if *old == reason) {
                                return false;
                            }
                            *view = SessionView::Unavailable(reason);
                            true
                        });
                        if !Subscription::can_resubscribe(&error) {
                            return Err(error);
                        }
                    }
                }
                time::sleep(RECONNECT_DELAY).await;
            }
        };
        tokio::select! {
            biased;
            _ = updates.closed() => Ok(()),
            result = follow => result,
        }
    }

    async fn follow_connection(
        &self,
        updates: &watch::Sender<SessionView>,
        quiet_relist: Duration,
        mut policy: Option<&mut watch::Receiver<bool>>,
    ) -> Result<()> {
        // Get names after the agent cut. New classifications during list are
        // already queued on this subscription.
        let mut subscription = self.subscribe().await?;
        let sessions = self.list().await?;
        let agents = std::mem::take(&mut subscription.states)
            .into_iter()
            .map(|e| ((e.session, e.pane), e))
            .collect();
        let desktop_policy = if let Some(preference) = policy.as_mut() {
            let enabled = *preference.borrow_and_update();
            Some(self.set_native_ui(enabled).await?)
        } else {
            None
        };
        updates.send_replace(SessionView::Ready(Arc::new(SessionSnapshot {
            desktop_policy,
            sessions: sessions.into(),
            agents: Arc::new(agents),
            pane_labels: Arc::default(),
            pane_launches: Arc::default(),
        })));

        // Keep each wire reader alive across work on the other sockets. A slow
        // launch-metadata lookup must never hold up an event paint or a relist.
        let discovered = Notify::new();
        let unlisted = Notify::new();
        let inspect_cut = Mutex::new(InspectCut::default());
        let events = async {
            loop {
                let change = subscription.next_change().await?;
                if let AgentChange::Cleared { session, pane } = &change {
                    let mut cut = inspect_cut.lock().unwrap();
                    if cut.session == Some(*session) {
                        cut.retired.insert(*pane);
                    }
                }
                modify_ready(updates, |snapshot| {
                    if let AgentChange::Transition(event) = &change {
                        let key = (event.session, event.pane);
                        if !snapshot.agents.contains_key(&key)
                            && !snapshot.pane_labels.contains_key(&key)
                        {
                            if snapshot.sessions.iter().any(|s| s.id == event.session) {
                                discovered.notify_one();
                            } else {
                                // The stream has IDs, not names. Resolve a new
                                // agent now rather than waiting for the quiet roster tick.
                                unlisted.notify_one();
                            }
                        }
                    }
                    change.apply(snapshot)
                });
            }
        };
        let topology = async {
            loop {
                tokio::select! {
                    _ = unlisted.notified() => {}
                    _ = time::sleep(quiet_relist) => {}
                }
                let sessions = self.list().await?;
                modify_ready(updates, |snapshot| {
                    if *snapshot.sessions == sessions[..] {
                        return false;
                    }
                    let listed: BTreeSet<_> = sessions.iter().map(|s| s.id).collect();
                    let snapshot = Arc::make_mut(snapshot);
                    retain_listed(&mut snapshot.pane_labels, &listed);
                    retain_listed(&mut snapshot.pane_launches, &listed);
                    snapshot.sessions = sessions.into();
                    discovered.notify_one();
                    true
                });
            }
        };
        tokio::select! {
            change = async {
                match policy {
                    Some(preference) => preference.changed().await,
                    None => std::future::pending().await,
                }
            } => change.context("desktop preference channel closed"),
            result = events => result,
            result = topology => result,
            result = self.follow_labels(updates, &discovered, &inspect_cut) => result,
        }
    }

    async fn follow_labels(
        &self,
        updates: &watch::Sender<SessionView>,
        discovered: &Notify,
        inspect_cut: &Mutex<InspectCut>,
    ) -> Result<()> {
        let mut attempted = BTreeSet::new();
        loop {
            let missing = match &*updates.borrow() {
                SessionView::Ready(snapshot) => snapshot.missing_labels(),
                _ => unreachable!("all three readers share the lifetime of one ready view"),
            };
            // One lookup per affected session, not per event or roster tick. An
            // observed pane can already be closed when inspection reaches it.
            let mut last = None;
            for &(id, _) in missing.difference(&attempted) {
                if last.replace(id) == Some(id) {
                    continue;
                }
                inspect_cut.lock().unwrap().session = Some(id);
                let reply = self.inspect(id).await;
                let cut = std::mem::take(&mut *inspect_cut.lock().unwrap());
                let details = match reply {
                    Ok(details) => details,
                    Err(error) if peer_error(&error, "not_found") => continue,
                    Err(error) => return Err(error),
                };
                let mut labels = BTreeMap::new();
                let mut launches = BTreeMap::new();
                for pane in details.panes {
                    let metadata = pane.metadata;
                    let key = (id, metadata.id);
                    let configured_agent =
                        metadata.mode == crate::PaneMode::Acp || metadata.adapter.is_some();
                    if let Some(label) =
                        launch_label(metadata.adapter, metadata.default_shell, &metadata.command)
                    {
                        labels.insert(key, label);
                    }
                    if !cut.retired.contains(&key.1) {
                        launches.insert(
                            key,
                            PaneLaunch {
                                cwd: metadata.cwd,
                                created_at_ms: metadata.created_at_ms,
                                configured_agent,
                            },
                        );
                    }
                }
                modify_ready(updates, |cut| {
                    // Never resurrect a removed session or use inspect's older agent state.
                    if !cut.sessions.iter().any(|s| s.id == id) {
                        return false;
                    }
                    let snapshot = Arc::make_mut(cut);
                    let changed = replace_session(&mut snapshot.pane_labels, id, labels);
                    replace_session(&mut snapshot.pane_launches, id, launches) || changed
                });
            }
            attempted = missing;
            discovered.notified().await;
        }
    }
}

impl SessionSnapshot {
    fn missing_labels(&self) -> BTreeSet<(u64, u64)> {
        self.sessions
            .iter()
            .flat_map(|s| {
                std::iter::once((s.id, s.pane)).chain(
                    self.agents
                        .range((s.id, 0)..=(s.id, u64::MAX))
                        .map(|(&key, _)| key),
                )
            })
            .filter(|key| !self.pane_labels.contains_key(key))
            .collect()
    }
}

fn launch_label(
    adapter: Option<String>,
    default_shell: bool,
    command: &[String],
) -> Option<String> {
    adapter.or_else(|| {
        if default_shell {
            Some("Shell".into())
        } else {
            let executable = command.first()?;
            Some(Path::new(executable).file_name()?.to_str()?.to_owned())
        }
    })
}

fn retain_listed<V: Clone>(cache: &mut Arc<BTreeMap<(u64, u64), V>>, listed: &BTreeSet<u64>) {
    if cache.keys().any(|(id, _)| !listed.contains(id)) {
        Arc::make_mut(cache).retain(|(id, _), _| listed.contains(id));
    }
}

fn replace_session<V: Eq + Clone>(
    cache: &mut Arc<BTreeMap<(u64, u64), V>>,
    id: u64,
    fresh: BTreeMap<(u64, u64), V>,
) -> bool {
    let old = cache.range((id, 0)..=(id, u64::MAX));
    if old.clone().eq(fresh.iter()) {
        return false;
    }
    let removed: Vec<_> = old
        .filter_map(|(key, _)| (!fresh.contains_key(key)).then_some(*key))
        .collect();
    let values = Arc::make_mut(cache);
    for key in removed {
        values.remove(&key);
    }
    values.extend(fresh);
    true
}

fn modify_ready(
    updates: &watch::Sender<SessionView>,
    modify: impl FnOnce(&mut Arc<SessionSnapshot>) -> bool,
) {
    updates.send_if_modified(|view| match view {
        SessionView::Ready(snapshot) => modify(snapshot),
        _ => false,
    });
}

impl AgentChange {
    fn apply(self, snapshot: &mut Arc<SessionSnapshot>) -> bool {
        let (key, event) = match self {
            Self::Transition(event) => ((event.session, event.pane), Some(event)),
            Self::Cleared { session, pane } => ((session, pane), None),
        };
        // Clear retires this generation (removed or respawned). Its cached
        // adapter, cwd and creation time are no longer evidence for this pane.
        let retired = event.is_none() && snapshot.pane_launches.contains_key(&key);
        if retired {
            Arc::make_mut(&mut Arc::make_mut(snapshot).pane_launches).remove(&key);
        }
        if snapshot.agents.get(&key) == event.as_ref() {
            return retired;
        }
        let agents = Arc::make_mut(&mut Arc::make_mut(snapshot).agents);
        match event {
            Some(event) => agents.insert(key, event),
            None => agents.remove(&key),
        };
        true
    }
}

impl Subscription {
    /// Both native sidebar and plugin consumers replace their entire cut after
    /// transport loss or lag. Do not retry malformed records or rejected requests.
    pub fn can_resubscribe(error: &anyhow::Error) -> bool {
        recoverable(error) || peer_error(error, "event_lagged")
    }

    /// Read one transition or clear, in wire order. There is no idle timeout. EOF,
    /// `event_lagged`, malformed/unexpected replies, and other errors are terminal.
    /// If this future is cancelled mid-read, the connection is closed: subscribe
    /// again for a fresh cut, or keep polling the same pinned future across a timer.
    pub async fn next_change(&mut self) -> Result<AgentChange> {
        let mut reader = self
            .reader
            .take()
            .context("subscription closed; subscribe again")?;
        let change = match receive(&mut reader).await.context("reading agent stream")? {
            Reply::AgentEvent { event } => AgentChange::Transition(event),
            Reply::AgentCleared { session, pane } => AgentChange::Cleared { session, pane },
            _ => bail!("expected agent_event or agent_cleared on the subscription"),
        };
        self.reader = Some(reader);
        Ok(change)
    }
}

/// Also used to probe readiness on a socket the launcher has already connected.
pub(crate) async fn list_connected(stream: Stream) -> Result<Vec<SessionInfo>> {
    let (_, reply) = exchange(stream, Request::List)
        .await
        .context("list sessions")?;
    match reply {
        Reply::Sessions { sessions } => Ok(sessions),
        _ => bail!("expected sessions from the daemon"),
    }
}

#[cfg(test)]
mod tests;
