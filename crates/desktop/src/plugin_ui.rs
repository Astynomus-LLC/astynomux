//! Only this desktop-owned UI may install packages and change grants. Rendering and
//! input routing consult one immutable snapshot; neither path evaluates guest code.
mod dock;
mod manager;
mod surface;

use std::{collections::BTreeSet, path::Path, sync::Arc};

use astynomux_plugins::{Action, DesktopPlugins, PluginInfo, Snapshot};
use gpui::{Context, Entity, KeyDownEvent, KeyUpEvent, Keystroke, Task, Window, prelude::*};
use serde_json::Value;
use tokio::runtime::Handle;

use crate::{
    SessionWindow,
    chrome::Chrome,
    text_field::{FieldKind, TextField},
};

#[derive(Clone, Eq, PartialEq)]
struct Target {
    plugin: String,
    generation: u64,
    local: String,
}

impl Target {
    fn new(plugin: &str, generation: u64, local: &str) -> Self {
        Self {
            plugin: plugin.into(),
            generation,
            local: local.into(),
        }
    }

    fn instance<'a>(&self, snapshot: &'a Snapshot) -> Option<&'a PluginInfo> {
        snapshot
            .plugins
            .get(&self.plugin)
            .filter(|p| p.loaded && p.generation == self.generation)
    }

    fn invoke(&self, args: Value) -> Action {
        Action::Invoke {
            id: self.plugin.clone(),
            generation: self.generation,
            command: self.local.clone(),
            args,
        }
    }
}

#[derive(Clone, Copy)]
enum SpaceKind {
    Pane,
    Panel,
    Layout,
}

enum MenuPage {
    Closed,
    List,
    Commands(Target),
}

enum CloneSource {
    Layout(String),
    Mod(String),
}

struct Manager {
    selected: Option<String>,
    path: Entity<TextField>,
    command: Option<(Target, Entity<TextField>)>,
    clone_file: Option<(CloneSource, Entity<TextField>)>,
}

pub(super) struct PluginUi {
    pub(super) service: DesktopPlugins,
    snapshot: Arc<Snapshot>,
    manager: Option<Manager>,
    space: Option<(Target, SpaceKind)>,
    menu: MenuPage,
    theme: Option<(Target, Chrome)>,
    diagnostic: Option<String>,
    captured: BTreeSet<String>,
    _updates: Task<()>,
}

impl PluginUi {
    pub(super) fn new(
        config: &Path,
        io: Handle,
        w: &mut Window,
        cx: &mut Context<SessionWindow>,
    ) -> Self {
        let (service, mut updates) = DesktopPlugins::start(config.to_owned(), io);
        let snapshot = Arc::clone(&updates.borrow_and_update());
        let task = cx.spawn_in(w, async move |this, cx| {
            while updates.changed().await.is_ok() {
                let next = Arc::clone(&updates.borrow_and_update());
                if this
                    .update_in(cx, |this, w, cx| this.plugin_snapshot(next, w, cx))
                    .is_err()
                {
                    return;
                }
            }
            let _ = this.update_in(cx, |this, w, cx| {
                this.plugins.diagnostic =
                    Some("Plugin worker stopped. Restart the desktop to reconnect.".into());
                this.plugin_snapshot(Arc::default(), w, cx);
            });
        });
        Self {
            service,
            snapshot,
            manager: None,
            space: None,
            menu: MenuPage::Closed,
            theme: None,
            diagnostic: None,
            captured: BTreeSet::new(),
            _updates: task,
        }
    }

    pub(super) fn layout(&self) -> &astynomux_plugins::window_config::WindowLayout {
        &self.snapshot.window.layout
    }

    fn pane(&self) -> Option<(&Target, &astynomux_plugins::Surface)> {
        let (t, kind) = self.space.as_ref()?;
        let ui = &t.instance(&self.snapshot)?.ui;
        let id = match kind {
            SpaceKind::Panel => return None,
            SpaceKind::Pane => &t.local,
            SpaceKind::Layout => ui.layouts[&t.local].pane.as_ref()?,
        };
        Some((t, &ui.panes[id]))
    }

    pub(super) fn has_space(&self) -> bool {
        self.space.is_some()
    }

    // A sidebar panel alone does not displace the terminal or its browser.
    pub(super) fn occupies_workspace(&self) -> bool {
        self.manager_open() || self.pane().is_some()
    }

    pub(super) fn manager_open(&self) -> bool {
        self.manager.is_some()
    }

    pub(super) fn leave_workspace(&mut self) {
        self.manager = None;
        self.space = None;
    }

    pub(super) fn chrome(&self) -> Chrome {
        self.theme
            .as_ref()
            .map_or(Chrome::DARK, |(_, chrome)| *chrome)
    }
}

impl SessionWindow {
    fn plugin_snapshot(&mut self, next: Arc<Snapshot>, w: &mut Window, cx: &mut Context<Self>) {
        let occupied = self.plugins.occupies_workspace();
        let stale = |t: &Target| t.instance(&next).is_none();
        if self.plugins.theme.as_ref().is_some_and(|(t, _)| stale(t)) {
            self.plugins.theme = None;
        }
        if self.plugins.space.as_ref().is_some_and(|(t, _)| stale(t)) {
            self.plugins.space = None;
        }
        if let Some(m) = &mut self.plugins.manager
            && m.command.as_ref().is_some_and(|(t, _)| stale(t))
        {
            m.command = None;
            self.focus.focus(w);
        }
        self.plugins.snapshot = next;
        if occupied != self.plugins.occupies_workspace() {
            self.plugin_workspace_changed(w, cx);
        } else {
            cx.notify();
        }
    }

    fn plugin_workspace_changed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(w);
        if self.plugins.occupies_workspace() || !matches!(self.view, crate::SessionView::Ready(_)) {
            self.hide_active(w, cx);
            self.sync_browser(cx);
            cx.notify();
        } else {
            self.reveal(w, cx);
        }
    }

    pub(super) fn back_to_workspace(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.plugins.leave_workspace();
        self.plugin_workspace_changed(w, cx);
    }

    pub(super) fn toggle_plugins(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.plugins.manager.take().is_none() {
            let path = cx.new(|cx| TextField::new(FieldKind::PluginPath, Default::default(), cx));
            self.plugins.manager = Some(Manager {
                path,
                command: None,
                selected: None,
                clone_file: None,
            });
        }
        self.plugin_workspace_changed(w, cx);
    }

    fn submit_plugin(&mut self, action: Action, cx: &mut Context<Self>) -> bool {
        self.plugins.diagnostic = self
            .plugins
            .service
            .send(action)
            .err()
            .map(|e| format!("Could not send plugin action: {e:#}"));
        cx.notify();
        self.plugins.diagnostic.is_none()
    }

    pub(super) fn plugin_key_down(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &e.keystroke.key;
        if e.is_held && self.plugins.captured.contains(key) {
            cx.stop_propagation();
            w.prevent_default();
            return;
        }
        self.plugins.captured.remove(key);
        if self.plugins.manager_open() || self.plugins.snapshot.plugins.is_empty() {
            return;
        }
        let Some(chord) = shortcut(&e.keystroke) else {
            return;
        };
        let Some(action) = binding(&self.plugins.snapshot, &chord) else {
            return;
        };
        if !e.is_held {
            self.submit_plugin(action, cx);
        }
        self.plugins.captured.insert(key.clone());
        w.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn plugin_key_up(&mut self, e: &KeyUpEvent, w: &mut Window, cx: &mut Context<Self>) {
        // Kitty terminals support release events. Never deliver half a consumed shortcut,
        // even if its plugin unloaded or the modifiers were released first.
        if self.plugins.captured.remove(&e.keystroke.key) {
            w.prevent_default();
            cx.stop_propagation();
        }
    }
}

fn binding(snapshot: &Snapshot, chord: &str) -> Option<Action> {
    // The host enforces unique live chords. Never cache across instance cuts.
    snapshot
        .plugins
        .iter()
        .filter(|(_, p)| p.loaded)
        .find_map(|(id, p)| {
            p.ui.keys.get(chord).map(|command| Action::Invoke {
                id: id.clone(),
                generation: p.generation,
                command: command.clone(),
                args: Value::Null,
            })
        })
}

fn shortcut(stroke: &Keystroke) -> Option<String> {
    let m = stroke.modifiers;
    (m.control && m.alt && !m.shift && !m.function && !m.platform)
        .then(|| format!("ctrl-alt-{}", stroke.key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_shortcuts_never_shadow_shell_or_typing() {
        let key = |s| shortcut(&Keystroke::parse(s).unwrap());
        assert_eq!(key("ctrl-alt-k").as_deref(), Some("ctrl-alt-k"));
        assert_eq!(key("ctrl-alt-2").as_deref(), Some("ctrl-alt-2"));
        for s in ["k", "alt-k", "ctrl-k", "ctrl-alt-shift-k", "cmd-shift-p"] {
            assert_eq!(key(s), None, "{s}");
        }
    }

    #[test]
    fn bindings_follow_the_instance_cut_across_reload_and_unload() {
        let mut cut = Snapshot::default();
        let chord = "ctrl-alt-k";
        let mut ui = astynomux_plugins::Contributions::default();
        ui.commands.insert("join".into(), "Join".into());
        ui.keys.insert(chord.into(), "join".into());
        cut.plugins.insert(
            "desk".into(),
            PluginInfo {
                name: "Desk".into(),
                enabled: true,
                loaded: true,
                permissions: Default::default(),
                grants: Default::default(),
                generation: 5,
                ui: Arc::new(ui),
                error: None,
            },
        );
        assert!(matches!(binding(&cut, chord),
            Some(Action::Invoke { id, generation: 5, command, args: Value::Null })
                if id == "desk" && command == "join"));
        let old = Target::new("desk", 5, "join");
        cut.plugins.get_mut("desk").unwrap().generation = 6;
        assert!(old.instance(&cut).is_none());
        assert!(matches!(
            binding(&cut, chord),
            Some(Action::Invoke { generation: 6, .. })
        ));
        cut.plugins.remove("desk");
        assert!(binding(&cut, chord).is_none());
    }

    #[test]
    fn switching_partial_themes_restores_unmentioned_frame_roles() {
        let theme = |role: &str, value: &str| astynomux_plugins::Theme {
            title: "Frame".into(),
            colors: [(role.into(), value.into())].into(),
        };
        let first = Chrome::themed(&theme("accent", "#7fac01"));
        let next = Chrome::themed(&theme("strip", "#010203"));
        assert_eq!(first.accent, 0x7fac01);
        assert_eq!(next.strip, 0x010203);
        assert_eq!(next.accent, Chrome::DARK.accent);
        assert_eq!(first.ink, Chrome::DARK.ink);
    }
}
