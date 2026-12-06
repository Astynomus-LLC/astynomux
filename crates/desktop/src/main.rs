#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod browser;
mod chrome;
mod conversation;
mod daemon_notice;
mod frame;
mod geometry;
mod grid;
mod hosts;
mod layout;
mod pane;
mod plugin_ui;
mod preview;
mod preview_url;
mod relaunch;
mod settings;
mod sidebar;
mod tabs;
mod task_source;
mod task_surface;
mod terminal_paint;
mod text_field;
mod workspace;
#[cfg(target_os = "linux")]
mod x11_window;

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, bail, ensure};
use astynomux_client::{DaemonClient, SessionSnapshot, SessionView, ensure_daemon};
use chrome::{BODY, CAPTION, Chrome, Icon, LG, LINE, MD, SM, XS, icon};
use gpui::{
    App, Application, Context, Div, Entity, FocusHandle, FontWeight, KeyBinding, Menu, MenuItem,
    MouseButton, ScrollHandle, Task, TitlebarOptions, Window, WindowBounds, WindowOptions, actions,
    div, point, prelude::*, px, rgb, size,
};
use grid::SessionGrid;
use sidebar::Sidebar;
use tabs::Tabs;
use task_surface::TaskSurface;
use tokio::{
    runtime,
    sync::{oneshot, watch},
};

const USAGE: &str =
    "Usage: astynomux [--config PATH] [check FILE | --version | --release-info | --bundled]";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

actions!(
    astynomux_desktop,
    [
        Quit,
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        OpenSession,
        OpenSettings,
        OpenCommandPalette,
        ToggleTask,
        ToggleBrowser,
        SplitRight,
        SplitDown,
        ClosePane
    ]
);

struct SessionViews {
    grid: Entity<SessionGrid>,
    task: Option<Entity<TaskSurface>>,
}

struct SessionWindow {
    scope: hosts::HostScope,
    trust: Option<hosts::TrustRequest>,
    view: SessionView,
    dismissed_daemon: Option<astynomux_client::Version>,
    sidebar: Sidebar,
    client: Option<DaemonClient>,
    io: runtime::Handle,
    tabs: Tabs<SessionViews>,
    task_open: bool,
    preview: preview::PreviewDock,
    measured_slot: layout::MeasuredSlot,
    tab_scroll: ScrollHandle,
    focus: FocusHandle,
    first_roster: bool,
    creating: bool,
    settings: settings::Settings,
    policy: watch::Sender<bool>,
    shell_tsp: bool,
    settings_dialog: Option<settings::SettingsDialog>,
    plugins: plugin_ui::PluginUi,
    error: Option<String>,
    _updates: Option<Task<()>>,
}

impl SessionWindow {
    fn new(
        scope: hosts::HostScope,
        mut rx: watch::Receiver<SessionView>,
        available: oneshot::Receiver<DaemonClient>,
        io: runtime::Handle,
        settings: settings::Settings,
        policy: watch::Sender<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        let plugins = plugin_ui::PluginUi::new(
            scope
                .host
                .is_none()
                .then(|| (settings.config_dir(), scope.plugin_turn.clone())),
            io.clone(),
            window,
            cx,
        );
        let updates = cx.spawn_in(window, async move |this, cx| {
            let client = available.await.ok();
            if this
                .update(cx, |this, _| {
                    if let (Some(client), Some(plugins)) = (&client, &this.plugins.service) {
                        plugins.connect(client.clone());
                    }
                    this.client = client;
                })
                .is_err()
            {
                return;
            }
            loop {
                let next = rx.borrow_and_update().clone();
                if this
                    .update_in(cx, |this, window, cx| {
                        this.set_view(next, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
        Self {
            scope,
            trust: None,
            view: SessionView::Connecting,
            dismissed_daemon: None,
            sidebar: Sidebar::new(cx.focus_handle()),
            client: None,
            io,
            tabs: Tabs::default(),
            task_open: false,
            preview: preview::PreviewDock::default(),
            measured_slot: Default::default(),
            tab_scroll: ScrollHandle::new(),
            focus,
            first_roster: true,
            creating: false,
            settings,
            policy,
            shell_tsp: false,
            settings_dialog: None,
            plugins,
            error: None,
            _updates: Some(updates),
        }
    }

    fn set_view(&mut self, view: SessionView, window: &mut Window, cx: &mut Context<Self>) {
        if let SessionView::Ready(new) = &view {
            let Some(policy) = new
                .desktop_policy
                .filter(|p| p.enabled == self.settings.native_ui())
            else {
                // A ready cut already in flight can predate the user's save.
                return;
            };
            if self.dismissed_daemon != Some(new.daemon_version) {
                self.dismissed_daemon = None;
            }
            let peer_changed = matches!(&self.view, SessionView::Ready(old)
                if old.daemon_version != new.daemon_version);
            if self.view.snapshot().and_then(|s| s.desktop_policy) != Some(policy) {
                self.shell_tsp = policy.shell_tsp;
                let appearance = self.settings.appearance(policy.shell_tsp);
                for tab in self.tabs.sessions() {
                    tab.view.grid.update(cx, |grid, cx| {
                        grid.set_appearance(appearance.clone(), window, cx)
                    });
                }
            }
            if !matches!(&self.view, SessionView::Ready(old)
                if Arc::ptr_eq(&old.sessions, &new.sessions)
                    && Arc::ptr_eq(&old.agents, &new.agents)
                    && Arc::ptr_eq(&old.pane_launches, &new.pane_launches))
            {
                self.sidebar.project(new);
            }
            if peer_changed || !matches!(self.view, SessionView::Ready(_)) {
                for tab in self.tabs.sessions() {
                    tab.view.grid.update(cx, |g, cx| {
                        if peer_changed {
                            // Even if GPUI skipped Offline, a pending confirmation
                            // cannot authorize a close against the replacement peer.
                            g.set_read_only(true, cx);
                        }
                        g.set_read_only(false, cx);
                    });
                }
            }
            self.reconcile(new, window, cx);
        } else if let SessionView::Offline { last, .. } = &view {
            // A GPUI paint can skip Ready entirely. Project the exact retained
            // snapshot, but don't reconcile selection or remount subscriptions.
            if let Some(last) = last
                && !self.view.snapshot().is_some_and(|s| Arc::ptr_eq(s, last))
            {
                self.sidebar.project(last);
            }
            for tab in self.tabs.sessions() {
                tab.view.grid.update(cx, |g, cx| g.set_read_only(true, cx));
            }
        } else if matches!(self.view, SessionView::Ready(_)) {
            self.hide_active(window, cx);
        }
        if self.scope.host.is_some() && matches!(view, SessionView::Unavailable(_)) {
            self.tabs = Tabs::default();
            self.sidebar = Sidebar::new(cx.focus_handle());
            self.client = None;
            self.task_open = false;
        }
        self.view = view;
        self.sync_plugin_selection(cx);
        self.sync_browser(cx);
        self.keep_settings_focus(window, cx);
        cx.notify();
    }
}

impl Render for SessionWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let trusted = self.trusted_chrome(window);
        if cx.try_global::<chrome::TrustedChrome>().map(|base| base.0) != Some(trusted) {
            cx.set_global(chrome::TrustedChrome(trusted));
        }
        let c = self.frame_chrome(window);
        if cx.try_global::<Chrome>() != Some(&c) {
            cx.set_global(c);
        }
        let page = div()
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::plugin_key_down))
            .capture_key_up(cx.listener(Self::plugin_key_up))
            .on_action(cx.listener(|this, _: &NewTab, w, cx| this.new_tab(w, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, w, cx| {
                if this.plugins.occupies_workspace() {
                    this.back_to_workspace(w, cx);
                } else if let Some(id) = this.tabs.current().cloned() {
                    this.close_tab(&id, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, w, cx| this.cycle(false, w, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, w, cx| this.cycle(true, w, cx)))
            .on_action(cx.listener(|this, _: &OpenSession, w, cx| this.focus_sidebar(w, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, w, cx| this.show_settings(w, cx)))
            .on_action(
                cx.listener(|this, _: &OpenCommandPalette, w, cx| this.open_command_palette(w, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleTask, w, cx| this.toggle_task(w, cx)))
            .on_action(cx.listener(|this, _: &ToggleBrowser, _, cx| this.toggle_browser(cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if let Some(pane) = this.preview.pane()
                        && let Err(e) = pane.read(cx).focus_parent()
                    {
                        this.error = Some(format!("Could not return keyboard focus: {e:#}"));
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &SplitRight, _, cx| {
                this.split(astynomux_client::Axis::Horizontal, cx)
            }))
            .on_action(cx.listener(|this, _: &SplitDown, _, cx| {
                this.split(astynomux_client::Axis::Vertical, cx)
            }))
            .on_action(cx.listener(|this, _: &ClosePane, w, cx| {
                if let Some(grid) = this.visible_grid() {
                    grid.update(cx, |g, cx| g.close_pane(w, cx));
                }
            }))
            .relative()
            .overflow_hidden()
            .size_full()
            .flex()
            .flex_col()
            .bg(chrome::backplate(c))
            .text_color(rgb(c.ink))
            .text_size(BODY)
            .line_height(LINE)
            .child(chrome::reflected_light(c));
        let page = self
            .arrange_window(page, c, window, cx)
            .children(self.daemon_notice(trusted, window, cx));
        // Keep the workspace in the same element tree when the dialog opens.
        // Pane and sidebar menus are deferred; the modal must occlude them too.
        div()
            .relative()
            .size_full()
            .child(page)
            .children(
                self.render_palette(c, cx)
                    .map(|palette| gpui::deferred(palette).with_priority(1)),
            )
            .children(
                self.render_settings(c, cx)
                    .map(|dialog| gpui::deferred(dialog).with_priority(1)),
            )
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1).peekable();
    let config = if args.next_if(|arg| arg == "--config").is_some() {
        Some(PathBuf::from(args.next().context(USAGE)?))
    } else {
        None
    };
    let handoff = args.next_if(|arg| arg == relaunch::WAIT).is_some();
    if handoff {
        ensure!(args.peek().is_none(), USAGE);
        relaunch::wait_for_exit()?;
    }
    // Keep Explorer launches console-free, but let the GUI-subsystem binary
    // report check results to its invoking console (or inherited pipes).
    #[cfg(windows)]
    if args.peek().is_some() {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    let bundled = args.next_if(|arg| arg == "--bundled").is_some();
    ensure!(!bundled || args.peek().is_none(), USAGE);
    match args.next().as_deref() {
        None => (),
        Some(flag) if flag == "--release-info" || flag == "--version" => {
            ensure!(args.next().is_none(), USAGE);
            if flag == "--version" {
                println!("astynomux {}", env!("CARGO_PKG_VERSION"));
            } else {
                let protocol = astynomux_core::protocol::VERSION;
                println!(
                    "{}",
                    serde_json::json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "protocol_major": protocol.major,
                        "protocol_minor": protocol.minor,
                        "bundled_core_version": astynomux_core::RELEASE_VERSION,
                    })
                );
            }
            return Ok(());
        }
        Some(cmd) if cmd == "check" => {
            let path = PathBuf::from(args.next().context(USAGE)?);
            ensure!(args.next().is_none(), USAGE);
            let file = settings::Settings::config_file(config.as_deref())?;
            astynomux_plugins::check_file(file.parent().context(USAGE)?, &path)?;
            println!("{}: OK", path.display());
            return Ok(());
        }
        Some(flag) if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => bail!(USAGE),
    }
    let mut launch_error = None;
    if !bundled && !handoff {
        let file = settings::Settings::config_file(config.as_deref())?;
        match relaunch::redirect(
            file.parent().context("Missing config directory")?,
            config.as_deref(),
        ) {
            Ok(true) => return Ok(()),
            Ok(false) => (),
            Err(e) => {
                launch_error = Some(format!(
                    "Using this desktop instead of the selected update: {e:#}"
                ))
            }
        }
    }
    let settings = settings::Settings::load(config.as_deref())?;
    let frame = frame::Store::new(settings::Settings::config_file(config.as_deref())?);
    let runtime = runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let io = runtime.handle().clone();
    Application::new()
        .with_assets(chrome::IconAssets)
        .run(move |cx: &mut App| {
            cx.on_action(|_: &Quit, cx| cx.quit());
            workspace::bind_actions(cx);
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let placement = frame.placement(cx);
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Astynomux".into()),
                    // Keep native traffic lights over the same row as the tabs. On
                    // Windows/Linux the window manager keeps its own system controls.
                    appears_transparent: cfg!(target_os = "macos"),
                    traffic_light_position: cfg!(target_os = "macos")
                        .then_some(point(chrome::MD, (chrome::TABS - chrome::ICON) / 2.)),
                }),
                display_id: placement.display_id,
                window_bounds: Some(WindowBounds::Windowed(placement.bounds)),
                show: !cfg!(any(target_os = "macos", windows)),
                ..Default::default()
            };
            if let Err(error) = cx.open_window(options, move |window, cx| {
                frame.attach(placement, window, cx);
                cx.new(|cx| {
                    let mut view = SessionWindow::connect_host(
                        hosts::HostScope {
                            config,
                            ..Default::default()
                        },
                        io,
                        settings,
                        window,
                        cx,
                    );
                    view.error = launch_error;
                    view
                })
            }) {
                eprintln!("Cannot open the Astynomux window: {error:#}");
                std::process::exit(1);
            }
            cx.activate(true);
        });
    Ok(())
}
