mod saves;

use std::{
    future::pending,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Instant,
};

use anyhow::{Result, anyhow};
use astynomux_client::DaemonClient;
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    task::JoinHandle,
    time::sleep_until,
};

use crate::{
    Action, Host, Snapshot,
    feed::{self, AgentCut, Frame},
};

/// The only handle held by a window. Bounded requests; latest immutable paint
/// cut. Ordered guest events and timers live on the owner, not in this channel.
pub struct DesktopPlugins {
    actions: mpsc::Sender<Action>,
    client: watch::Sender<Option<DaemonClient>>,
}

impl DesktopPlugins {
    pub fn start(config_dir: PathBuf, io: Handle) -> (Self, watch::Receiver<Arc<Snapshot>>) {
        let (actions, rx) = mpsc::channel(32);
        let (client, connection) = watch::channel(None);
        let (publish, state) = watch::channel(Arc::default());
        let tx = publish.clone();
        if let Err(error) = thread::Builder::new()
            .name("desktop-plugins".into())
            .spawn(move || {
                io.block_on(serve(&config_dir, &io, rx, connection, tx));
            })
        {
            publish.send_replace(failed(format!("Cannot start plugin worker: {error}")));
        }
        (Self { actions, client }, state)
    }

    pub fn send(&self, action: Action) -> Result<()> {
        self.actions.try_send(action).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => {
                anyhow!("Plugin worker busy; action was not queued")
            }
            mpsc::error::TrySendError::Closed(_) => anyhow!("Plugin worker closed"),
        })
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
    mut actions: mpsc::Receiver<Action>,
    mut connection: watch::Receiver<Option<DaemonClient>>,
    publish: watch::Sender<Arc<Snapshot>>,
) {
    // The catalog lease still has just one writer. Discover can retry opening
    // it without restarting the daemon or closing the window.
    let mut host = loop {
        match Host::open(dir) {
            Ok(host) => break host,
            Err(error) => {
                publish.send_replace(failed(format!("Plugin host unavailable: {error:#}")));
            }
        }
        loop {
            tokio::select! {
                _ = publish.closed() => return,
                action = actions.recv() => match action {
                    Some(Action::Discover) => break,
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
                let Some(action) = action else { return };
                if matches!(action, Action::Discover) && saves.problem.is_some() {
                    saves = saves::Saves::start(dir);
                }
                host.dispatch(action);
                true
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
