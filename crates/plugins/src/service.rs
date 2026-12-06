mod saves;

use std::{
    future::pending,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};

use anyhow::{Result, anyhow};
use astynomux_client::DaemonClient;
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    task::JoinHandle,
    time::sleep_until,
};

use crate::{
    Action, Host, Navigation, Selection, Snapshot,
    feed::{self, AgentCut, Frame},
};

// Selection transitions and user actions share a FIFO: a click after a tab
// switch sees the new selection even when the worker has not caught up yet.
// Between actions the worker needs only the latest selection. Seal a batch
// under the same lock on dequeue OR on action submission, whichever is first.
struct SelectionBatch {
    latest: Selection,
    sealed: bool,
}

impl SelectionBatch {
    fn seal(&mut self) -> Selection {
        self.sealed = true;
        self.latest
    }
}

enum Request {
    Select(Arc<Mutex<SelectionBatch>>),
    Action(Action, OwnedSemaphorePermit, Option<tempfile::TempDir>),
}

/// The only handle held by a window. Bounded requests; latest immutable paint
/// cut. Ordered guest events and timers live on the owner, not in this channel.
pub struct DesktopPlugins {
    actions: mpsc::UnboundedSender<Request>,
    slots: Arc<Semaphore>,
    selection: Selection,
    pending_selection: Option<Arc<Mutex<SelectionBatch>>>,
    navigation: mpsc::UnboundedReceiver<(Navigation, OwnedSemaphorePermit)>,
    client: watch::Sender<Option<DaemonClient>>,
}

impl DesktopPlugins {
    pub fn start(config_dir: PathBuf, io: Handle) -> (Self, watch::Receiver<Arc<Snapshot>>) {
        Self::start_scoped(config_dir, io, Arc::default())
    }

    /// Successive workspaces in the same window share a turn: a new worker
    /// waits off the UI thread for the old VM and its catalog lease to drop.
    pub fn start_scoped(
        config_dir: PathBuf,
        io: Handle,
        turn: Arc<Mutex<()>>,
    ) -> (Self, watch::Receiver<Arc<Snapshot>>) {
        let (actions, rx) = mpsc::unbounded_channel();
        let (navigate, navigation) = mpsc::unbounded_channel();
        let (client, connection) = watch::channel(None);
        let (publish, state) = watch::channel(Arc::default());
        let tx = publish.clone();
        if let Err(error) = thread::Builder::new()
            .name("desktop-plugins".into())
            .spawn(move || {
                let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
                if tx.is_closed() {
                    return;
                }
                io.block_on(serve(&config_dir, &io, rx, connection, tx, navigate));
            })
        {
            publish.send_replace(failed(format!("Cannot start plugin worker: {error}")));
        }
        (
            Self {
                actions,
                slots: Arc::new(Semaphore::new(32)),
                selection: None,
                pending_selection: None,
                navigation,
                client,
            },
            state,
        )
    }

    pub fn send(&self, action: Action) -> Result<()> {
        self.enqueue(action, None)
    }

    /// Keep a downloaded source alive until the ordinary local installer has
    /// consumed it, including when the settings page closes before dispatch.
    pub fn install_staged(&self, path: PathBuf, staging: tempfile::TempDir) -> Result<()> {
        self.enqueue(Action::Install(path), Some(staging))
    }

    fn enqueue(&self, action: Action, staging: Option<tempfile::TempDir>) -> Result<()> {
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow!("Plugin worker busy; action was not queued"))?;
        if let Some(batch) = &self.pending_selection {
            batch.lock().unwrap().seal();
        }
        self.actions
            .send(Request::Action(action, slot, staging))
            .map_err(|_| anyhow!("Plugin worker closed"))
    }

    /// Report the latest local selection without crossing a queued user action.
    pub fn select(&mut self, selection: Selection) {
        if self.selection == selection {
            return;
        }
        self.selection = selection;
        if let Some(pending) = &self.pending_selection {
            let mut batch = pending.lock().unwrap();
            if !batch.sealed {
                batch.latest = selection;
                return;
            }
        }
        let batch = Arc::new(Mutex::new(SelectionBatch {
            latest: selection,
            sealed: false,
        }));
        let _ = self.actions.send(Request::Select(batch.clone()));
        self.pending_selection = Some(batch);
    }

    /// Drain after a paint notification. Unlike snapshots, commands are not
    /// coalesced or replayed. An unconsumed result retains its action slot.
    pub fn next_navigation(&mut self) -> Option<Navigation> {
        self.navigation.try_recv().ok().map(|(request, _)| request)
    }

    pub fn connect(&self, client: DaemonClient) {
        self.client.send_replace(Some(client));
    }
}

fn failed(message: String) -> Arc<Snapshot> {
    Arc::new(Snapshot {
        problems: vec![message],
        ..Default::default()
    })
}

struct Link<T> {
    frames: mpsc::Receiver<T>,
    task: JoinHandle<()>,
}

impl<T> Link<T> {
    fn start<F: Future<Output = ()> + Send + 'static>(
        client: DaemonClient,
        io: &Handle,
        capacity: usize,
        follow: impl FnOnce(DaemonClient, mpsc::Sender<T>) -> F,
    ) -> Self {
        let (tx, frames) = mpsc::channel(capacity);
        Self {
            frames,
            task: io.spawn(follow(client, tx)),
        }
    }
}

impl<T> Drop for Link<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn receive<T>(link: &mut Option<Link<T>>) -> Option<T> {
    match link {
        Some(link) => link.frames.recv().await,
        None => pending().await,
    }
}

async fn tick_at(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time.into()).await,
        None => pending().await,
    }
}

async fn serve(
    dir: &Path,
    io: &Handle,
    mut actions: mpsc::UnboundedReceiver<Request>,
    mut connection: watch::Receiver<Option<DaemonClient>>,
    publish: watch::Sender<Arc<Snapshot>>,
    navigate: mpsc::UnboundedSender<(Navigation, OwnedSemaphorePermit)>,
) {
    // The catalog lease still has just one writer. Discover can retry opening
    // it without restarting the daemon or closing the window.
    let mut selection = None;
    let mut host = loop {
        match Host::open(dir, selection) {
            Ok(host) => break host,
            Err(error) => {
                publish.send_replace(failed(format!("Plugin host unavailable: {error:#}")));
            }
        }
        loop {
            tokio::select! {
                _ = publish.closed() => return,
                action = actions.recv() => match action {
                    Some(Request::Action(Action::Discover, _, _)) => break,
                    Some(Request::Select(batch)) => selection = batch.lock().unwrap().seal(),
                    Some(_) => continue,
                    None => return,
                }
            }
        }
    };
    let mut saves = saves::Saves::start(dir);
    // Edits between opening the catalog and registering directory watches are
    // covered by this cut; later edits must produce a notification.
    let _ = host.discover(None); // discover records failures in the published snapshot
    host.refresh_config();
    let mut client = connection.borrow_and_update().clone();
    let mut link = None;
    let mut roster = None;
    let mut repaint = true;
    loop {
        if host.has_hooks() {
            if link.is_none()
                && let Some(client) = client.as_ref()
            {
                link = Some(Link::start(client.clone(), io, 64, feed::follow));
            }
        } else {
            link = None;
            host.cut = AgentCut::default();
        }
        if host.has_roster_hooks() {
            if roster.is_none()
                && let Some(client) = client.as_ref()
            {
                roster = Some(Link::start(client.clone(), io, 1, feed::follow_roster));
            }
        } else {
            roster = None;
            host.roster = None;
        }
        if repaint {
            let mut snapshot = host.snapshot();
            if let Some(problem) = &saves.problem {
                snapshot.problems.push(format!(
                    "Config watcher: {problem}. Use Discover to reconnect."
                ));
            }
            publish.send_replace(Arc::new(snapshot));
        }
        repaint = tokio::select! {
            _ = publish.closed() => return,
            action = actions.recv() => {
                match action {
                    Some(Request::Select(batch)) => {
                        let selection = batch.lock().unwrap().seal();
                        host.select(selection)
                    }
                    Some(Request::Action(action, slot, _source_guard)) => {
                        if matches!(action, Action::Discover) && saves.problem.is_some() {
                            saves = saves::Saves::start(dir);
                        }
                        if let Some(request) = host.dispatch(action) {
                            let _ = navigate.send((request, slot));
                        }
                        true
                    }
                    None => return,
                }
            }
            (layouts, mods, plugins) = saves.changed() => {
                if plugins {
                    let _ = host.discover(None);
                }
                host.files_changed(layouts, mods);
                true
            }
            change = connection.changed() => {
                if change.is_err() { return }
                link = None;
                roster = None;
                client = connection.borrow_and_update().clone();
                let changed = if matches!(host.cut, AgentCut::Online(_)) {
                    host.notify(Frame::Disconnected("Daemon connection replaced".into()))
                } else { false };
                host.cut = AgentCut::default();
                let cleared = host.roster.is_some() && host.notify_roster(Vec::new());
                host.roster = None;
                changed || cleared
            }
            // A terminal reader stays closed until the client or hook lease
            // changes. A mismatched `None` disables this arm for the select.
            Some(frame) = receive(&mut link) => host.notify(frame),
            Some(rows) = receive(&mut roster) => host.notify_roster(rows),
            _ = tick_at(host.next_tick()) => host.tick(Instant::now()),
        };
    }
}
