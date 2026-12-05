//! Watch directories, not file inodes: atomic editor saves replace the inode.
//! The OS callback signals dirtiness only; the plugin owner reads complete files.
use std::{
    ffi::OsStr,
    future::pending,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::{sync::watch, time::Instant};

const QUIET: Duration = Duration::from_millis(120);
const FOLDERS: [&str; 3] = ["layouts", "mods", "plugins"];

#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct Revisions {
    layouts: u64,
    mods: u64,
    plugins: u64,
    // A folder may be replaced while multiple notifications coalesce. Never
    // lose the instruction to bind its new inode behind a later ordinary edit.
    bindings: u64,
}

#[derive(Default)]
struct Dirty {
    revisions: Revisions,
    error: Option<String>,
}

impl Revisions {
    fn rescan(&mut self) {
        self.layouts = self.layouts.wrapping_add(1);
        self.mods = self.mods.wrapping_add(1);
        self.plugins = self.plugins.wrapping_add(1);
        self.bindings = self.bindings.wrapping_add(1);
    }

    fn observe(&mut self, root: &Path, event: &Event) -> bool {
        if event.need_rescan() {
            self.rescan();
            return true;
        }
        // A rescan itself opens files; don't build a read -> rescan feedback loop.
        if matches!(event.kind, EventKind::Access(_)) {
            return false;
        }
        // Directory limits count all entries, including editor temp files.
        // Removing the file that exceeded the limit must clear the diagnostic.
        let listing = matches!(
            event.kind,
            EventKind::Create(_)
                | EventKind::Remove(_)
                | EventKind::Modify(notify::event::ModifyKind::Name(_))
        );
        let before = *self;
        for path in event.paths.iter().filter_map(|p| p.strip_prefix(root).ok()) {
            let parent = path.parent();
            let ext = path.extension().and_then(OsStr::to_str);
            let layouts = Path::new("layouts");
            let mods = Path::new("mods");
            let plugins = Path::new("plugins");
            if path == layouts || path == mods || path == plugins {
                self.bindings = self.bindings.wrapping_add(1);
            }
            if path == layouts
                || path == Path::new("window.json")
                || (parent == Some(layouts) && (listing || ext == Some("json")))
            {
                self.layouts = self.layouts.wrapping_add(1);
            }
            if path == mods || (parent == Some(mods) && (listing || ext == Some("js"))) {
                self.mods = self.mods.wrapping_add(1);
            }
            // Installed single-file scripts have no manifest or privileged grants.
            // Package subdirectories keep their explicit reload workflow.
            if path == plugins || (parent == Some(plugins) && ext == Some("js")) {
                self.plugins = self.plugins.wrapping_add(1);
            }
        }
        before != *self
    }
}

struct Inputs {
    backend: RecommendedWatcher,
    root: PathBuf,
    signals: watch::Receiver<Dirty>,
    seen: Revisions,
    due: Option<Instant>,
}

impl Inputs {
    fn open(dir: &Path) -> Result<Self> {
        let root = dir.canonicalize()?;
        let watched = root.clone();
        let (signal, signals) = watch::channel(Dirty::default());
        let mut backend = RecommendedWatcher::new(
            move |result: notify::Result<Event>| {
                signal.send_if_modified(|s| match result {
                    Ok(event) => {
                        let updated = s.revisions.observe(&watched, &event);
                        if updated {
                            s.error = None;
                        }
                        updated
                    }
                    Err(e) => {
                        s.revisions.rescan();
                        s.error = Some(e.to_string());
                        true
                    }
                });
            },
            Config::default().with_follow_symlinks(false),
        )?;
        backend.watch(&root, RecursiveMode::NonRecursive)?;
        Ok(Self {
            backend,
            root,
            signals,
            seen: Revisions::default(),
            due: None,
        })
    }

    fn bind_folders(&mut self, replace: bool) -> Option<String> {
        let mut errors = Vec::new();
        for name in FOLDERS {
            let path = self.root.join(name);
            if replace {
                // A removed directory may already have been unwatched by the OS.
                let _ = self.backend.unwatch(&path);
            }
            let mut watch = || -> Result<()> {
                anyhow::ensure!(path.symlink_metadata()?.is_dir(), "not a directory");
                Ok(self.backend.watch(&path, RecursiveMode::NonRecursive)?)
            };
            if let Err(e) = watch().with_context(|| format!("watching {}", path.display())) {
                errors.push(format!("{e:#}"));
            }
        }
        (!errors.is_empty()).then(|| errors.join("; "))
    }

    // Cancellation-safe: an action, timer or daemon event winning the outer
    // select must not forget the trailing save, nor stall those other sources.
    async fn settled(&mut self) -> Result<()> {
        loop {
            if let Some(at) = self.due {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(at) => { self.due = None; return Ok(()); }
                    changed = self.signals.changed() => changed?,
                }
            } else {
                self.signals.changed().await?;
            }
            self.due = Some(Instant::now() + QUIET);
        }
    }
}

pub(super) struct Saves {
    inputs: Option<Inputs>,
    pub(super) problem: Option<String>,
}

impl Saves {
    pub(super) fn start(dir: &Path) -> Self {
        match Inputs::open(dir) {
            Ok(mut inputs) => Self {
                problem: inputs.bind_folders(false),
                inputs: Some(inputs),
            },
            Err(e) => Self {
                inputs: None,
                problem: Some(format!("{e:#}")),
            },
        }
    }

    pub(super) async fn changed(&mut self) -> (bool, bool, bool) {
        let Some(inputs) = &mut self.inputs else {
            return pending().await;
        };
        if let Err(e) = inputs.settled().await {
            self.problem = Some(format!("watcher closed: {e}"));
            self.inputs = None;
            return (true, true, true);
        }
        let signal = inputs.signals.borrow_and_update();
        let previous = std::mem::replace(&mut inputs.seen, signal.revisions);
        let changed = (
            previous.layouts != inputs.seen.layouts,
            previous.mods != inputs.seen.mods,
            previous.plugins != inputs.seen.plugins,
        );
        if inputs.seen.bindings != previous.bindings {
            let error = signal.error.clone();
            drop(signal);
            self.problem = inputs.bind_folders(true).or(error);
        }
        changed
    }
}
