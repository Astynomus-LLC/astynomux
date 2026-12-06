//! Only this desktop-owned UI may install packages and change grants. Rendering and
//! input routing consult one immutable snapshot; neither path evaluates guest code.
mod dock;
mod gallery;
#[cfg(test)]
mod interaction;
mod manager;
mod palette;
mod status;
mod surface;
#[cfg(test)]
mod validation_interaction;

pub(super) use status::StatusItems;
pub(super) use surface::pane_card;

use std::{collections::BTreeSet, path::Path, sync::Arc};

use astynomux_plugins::{Action, DesktopPlugins, Navigation, PluginInfo, Snapshot};
use gpui::{Context, Entity, Focusable, KeyDownEvent, KeyUpEvent, Keystroke, Task, Window};
use serde_json::Value;
use tokio::runtime::Handle;

use crate::{SessionWindow, text_field::TextField};

type ResolvedPane<'a> = (&'a str, u64, &'a astynomux_plugins::Surface);

#[derive(Clone, PartialEq, Eq)]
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
    Panel,
    Layout,
}

#[derive(Default)]
enum MenuPage {
    #[default]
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
    gallery: gallery::Gallery,
    path: Entity<TextField>,
    command: Option<(Target, Entity<TextField>)>,
    shortcut: Option<Target>,
    clone_file: Option<(CloneSource, Entity<TextField>)>,
}

#[derive(Default)]
pub(super) struct PluginUi {
    pub(super) service: Option<DesktopPlugins>,
    snapshot: Arc<Snapshot>,
    pub(super) status: StatusItems,
    manager: Option<Manager>,
    space: Option<(Target, SpaceKind)>,
    menu: MenuPage,
    palette: Option<palette::Palette>,
    diagnostic: Option<String>,
    captured: BTreeSet<String>,
    _updates: Option<Task<()>>,
}

impl PluginUi {
    pub(super) fn new(
        local: Option<(&Path, Arc<std::sync::Mutex<()>>)>,
        io: Handle,
        w: &mut Window,
        cx: &mut Context<SessionWindow>,
    ) -> Self {
        let Some((config, turn)) = local else {
            return Self::default();
        };
        let (service, mut updates) = DesktopPlugins::start_scoped(config.to_owned(), io, turn);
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
            service: Some(service),
            status: StatusItems::from_cut(&snapshot),
            snapshot,
            manager: None,
            space: None,
            menu: MenuPage::Closed,
            palette: None,
            diagnostic: None,
            captured: BTreeSet::new(),
            _updates: Some(task),
        }
    }

    pub(super) fn layout(&self) -> &astynomux_plugins::window_config::WindowLayout {
        &self.snapshot.window.layout
    }

    pub(super) fn pane_title(&self, spec: &str) -> Option<&str> {
        let (_, _, surface) = resolve_pane(&self.snapshot, spec)?;
        Some(&surface.title)
    }

    pub(super) fn tiled_panes(&self) -> impl Iterator<Item = (&str, ResolvedPane<'_>)> {
        self.layout()
            .pane_grid
            .panes
            .iter()
            .filter_map(|spec| Some((spec.as_str(), resolve_pane(&self.snapshot, spec)?)))
    }

    fn pane(&self) -> Option<(&Target, &astynomux_plugins::Surface)> {
        let (t, kind) = self.space.as_ref()?;
        let ui = &t.instance(&self.snapshot)?.ui;
        let id = match kind {
            SpaceKind::Panel => return None,
            SpaceKind::Layout => ui.layouts[&t.local].pane.as_ref()?,
        };
        Some((t, &ui.panes[id]))
    }

    pub(super) fn has_space(&self) -> bool {
        self.space.is_some()
    }

    // A sidebar panel alone does not displace the terminal or its browser.
    pub(super) fn occupies_workspace(&self) -> bool {
        self.pane().is_some()
    }

    pub(super) fn leave_workspace(&mut self) {
        self.space = None;
    }

    pub(super) fn palette_open(&self) -> bool {
        self.palette.is_some()
    }

    pub(super) fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }
}

// References survive successful reloads; only a button in the resolved tree
// captures the generation, so an obsolete click cannot reach a new instance.
fn resolve_pane<'a>(cut: &'a Snapshot, spec: &str) -> Option<ResolvedPane<'a>> {
    let (owner, local) = spec.split_once('.')?;
    let (owner, p) = cut.plugins.get_key_value(owner)?;
    if !p.loaded {
        return None;
    }
    Some((owner, p.generation, p.ui.panes.get(local)?))
}

impl SessionWindow {
    fn plugin_snapshot(&mut self, next: Arc<Snapshot>, w: &mut Window, cx: &mut Context<Self>) {
        let occupied = self.plugins.occupies_workspace();
        let stale = |t: &Target| t.instance(&next).is_none();
        if self.plugins.space.as_ref().is_some_and(|(t, _)| stale(t)) {
            self.plugins.space = None;
        }
        if let Some(m) = &mut self.plugins.manager
            && let Some((_, field)) = m.command.take_if(|(t, _)| stale(t))
            && field.read(cx).focus_handle(cx).is_focused(w)
        {
            self.focus_settings(w);
        }
        if StatusItems::changed(&self.plugins.snapshot, &next) {
            self.plugins.status = StatusItems::from_cut(&next);
            for tab in self.tabs.sessions() {
                tab.view.grid.update(cx, |grid, cx| {
                    grid.set_plugin_status(self.plugins.status.clone(), w, cx);
                });
            }
        }
        if let Some(p) = &mut self.plugins.palette {
            p.refresh(&self.plugins.snapshot, &next);
        }
        self.plugins.snapshot = next;
        if occupied != self.plugins.occupies_workspace() {
            // Updating the backing grid may focus it. Preserve a dialog editor's
            // caret while still reactivating the terminal after a pane unload.
            let prior = (self.settings_dialog.is_some() || self.plugins.palette_open())
                .then(|| w.focused(cx))
                .flatten();
            self.plugin_workspace_changed(w, cx);
            if let Some(prior) = prior {
                prior.focus(w);
            }
            self.keep_settings_focus(w, cx);
        } else {
            cx.notify();
        }
        while let Some(request) = self
            .plugins
            .service
            .as_mut()
            .and_then(DesktopPlugins::next_navigation)
        {
            self.plugin_navigation(request, w, cx);
        }
    }

    fn plugin_navigation(&mut self, request: Navigation, w: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.plugins.snapshot.plugins.get(&request.id) else {
            return;
        };
        if !owner.loaded || owner.generation != request.generation {
            return;
        }
        let crate::SessionView::Ready(cut) = &self.view else {
            return;
        };
        let Some(session) = cut.sessions.iter().find(|s| s.id == request.session) else {
            return;
        };
        let prior = (self.settings_dialog.is_some() || self.plugins.palette_open())
            .then(|| w.focused(cx))
            .flatten();
        if let Some(pane) = request.pane {
            let key = (session.id, pane);
            if session.pane != pane
                && !cut.agents.contains_key(&key)
                && !cut.pane_launches.contains_key(&key)
                && !self
                    .tabs
                    .tab(session.id)
                    .is_some_and(|tab| tab.view.grid.read(cx).has_pane(pane))
            {
                return;
            }
            self.task_open = false;
            self.open_session_pane(request.session, pane, w, cx);
        } else {
            self.open_session(request.session, w, cx);
        }
        if let Some(prior) = prior {
            prior.focus(w);
        }
    }

    pub(super) fn plugin_workspace_changed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(w);
        if self.plugins.occupies_workspace() || !matches!(self.view, crate::SessionView::Ready(_)) {
            self.sync_plugin_selection(cx);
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

    fn submit_plugin(&mut self, action: Action, cx: &mut Context<Self>) -> bool {
        self.plugins.diagnostic = self
            .plugins
            .service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Desktop plugins are local-only"))
            .and_then(|worker| worker.send(action))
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
        let Some(action) = binding(
            &self.plugins.snapshot,
            &e.keystroke,
            self.settings_dialog.is_some() || self.plugins.palette_open(),
        ) else {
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

fn binding(snapshot: &Snapshot, stroke: &Keystroke, settings_open: bool) -> Option<Action> {
    if settings_open || snapshot.plugins.is_empty() {
        return None;
    }
    let chord = shortcut(stroke)?;
    // The host enforces unique live chords. Never cache across instance cuts.
    snapshot
        .plugins
        .iter()
        .filter(|(_, p)| p.loaded)
        .find_map(|(id, p)| {
            p.ui.keys.get(&chord).map(|command| Action::Invoke {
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
        let stroke = Keystroke::parse(chord).unwrap();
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
                blocked_shortcuts: Default::default(),
                error: None,
            },
        );
        assert!(
            binding(&cut, &stroke, true).is_none(),
            "no guest command in Settings"
        );
        assert!(matches!(binding(&cut, &stroke, false),
            Some(Action::Invoke { id, generation: 5, command, args: Value::Null })
                if id == "desk" && command == "join"));
        let old = Target::new("desk", 5, "join");
        cut.plugins.get_mut("desk").unwrap().generation = 6;
        assert!(old.instance(&cut).is_none());
        assert!(matches!(
            binding(&cut, &stroke, false),
            Some(Action::Invoke { generation: 6, .. })
        ));
        cut.plugins.remove("desk");
        assert!(binding(&cut, &stroke, false).is_none());
    }
}
