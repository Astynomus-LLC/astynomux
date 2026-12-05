#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod browser;
mod chrome;
mod conversation;
mod geometry;
mod grid;
mod layout;
mod pane;
mod plugin_ui;
mod preview;
mod preview_url;
mod settings;
mod sidebar;
mod tabs;
mod task_source;
mod task_surface;
mod terminal_paint;
mod text_field;
mod workspace;

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, bail, ensure};
use astynomux_client::{DaemonClient, SessionSnapshot, SessionView, ensure_daemon};
use chrome::{BODY, CAPTION, Chrome, Icon, LG, LINE, MD, SM, XS, icon};
use gpui::{
    App, Application, Bounds, Context, Div, Entity, FocusHandle, FontWeight, KeyBinding, Menu,
    MenuItem, MouseButton, ScrollHandle, Task, TitlebarOptions, Window, WindowBounds,
    WindowOptions, actions, div, point, prelude::*, px, rgb, size,
};
use grid::SessionGrid;
use sidebar::Sidebar;
use tabs::Tabs;
use task_surface::TaskSurface;
use tokio::{
    runtime,
    sync::{oneshot, watch},
};

const USAGE: &str = "Usage: astynomux [--config PATH]";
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
        ToggleTask,
        ToggleBrowser,
        SplitRight,
        SplitDown,
        ClosePane
    ]
);

struct SessionViews {
    grid: Entity<SessionGrid>,
    task: Entity<TaskSurface>,
}

struct SessionWindow {
    view: SessionView,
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
    _updates: Task<()>,
}

impl SessionWindow {
    fn new(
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
        let plugins = plugin_ui::PluginUi::new(settings.config_dir(), io.clone(), window, cx);
        let updates = cx.spawn_in(window, async move |this, cx| {
            let client = available.await.ok();
            if this
                .update(cx, |this, _| {
                    if let Some(client) = &client {
                        this.plugins.service.connect(client.clone());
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
            view: SessionView::Connecting,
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
            _updates: updates,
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
            if !matches!(&self.view, SessionView::Ready(old) if old.desktop_policy == Some(policy))
            {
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
            self.reconcile(new, window, cx);
        } else if matches!(self.view, SessionView::Ready(_)) {
            self.hide_active(window, cx);
        }
        self.view = view;
        self.sync_browser(cx);
        self.keep_settings_focus(window, cx);
        cx.notify();
    }
}

impl Render for SessionWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                } else if let Some(id) = this.tabs.current().map(tabs::OpenTab::id) {
                    this.close_tab(&id, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, w, cx| this.cycle(false, w, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, w, cx| this.cycle(true, w, cx)))
            .on_action(cx.listener(|this, _: &OpenSession, w, cx| this.focus_sidebar(w, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, w, cx| this.show_settings(w, cx)))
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
            .bg(rgb(c.canvas))
            .text_color(rgb(c.ink))
            .text_size(BODY)
            .line_height(LINE);
        let page = self.arrange_window(page, c, window, cx);
        // Keep the workspace in the same element tree when the dialog opens.
        // Pane and sidebar menus are deferred; the modal must occlude them too.
        div().relative().size_full().child(page).children(
            self.render_settings(c, cx)
                .map(|dialog| gpui::deferred(dialog).with_priority(1)),
        )
    }
}

async fn observe(
    config: Option<PathBuf>,
    updates: watch::Sender<SessionView>,
    available: oneshot::Sender<DaemonClient>,
    native_ui: watch::Receiver<bool>,
) {
    let result = async {
        let client = ensure_daemon(config.as_deref(), STARTUP_TIMEOUT).await?;
        if available.send(client.clone()).is_err() {
            return Ok(());
        }
        client.watch_desktop(&updates, native_ui).await
    }
    .await;
    if let Err(error) = result {
        let _ = updates.send(SessionView::Unavailable(format!("{error:#}")));
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let config = match args.next().as_deref() {
        None => None,
        Some(flag) if flag == "--config" => Some(PathBuf::from(args.next().context(USAGE)?)),
        Some(flag) if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => bail!(USAGE),
    };
    ensure!(args.next().is_none(), USAGE);
    let settings = settings::Settings::load(config.as_deref())?;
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
            let bounds = Bounds::centered(None, size(px(980.), px(620.)), cx);
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Astynomux".into()),
                    // Keep native traffic lights over the same row as the tabs. On
                    // Windows/Linux the window manager keeps its own system controls.
                    appears_transparent: cfg!(target_os = "macos"),
                    traffic_light_position: cfg!(target_os = "macos")
                        .then_some(point(chrome::MD, (chrome::TABS - chrome::ICON) / 2.)),
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            if let Err(error) = cx.open_window(options, move |window, cx| {
                let (tx, rx) = watch::channel(SessionView::Connecting);
                let (available, client) = oneshot::channel();
                let (policy, native_ui) = watch::channel(settings.native_ui());
                io.spawn(observe(config, tx, available, native_ui));
                cx.new(|cx| SessionWindow::new(rx, client, io, settings, policy, window, cx))
            }) {
                eprintln!("Cannot open the Astynomux window: {error:#}");
                std::process::exit(1);
            }
            cx.activate(true);
        });
    Ok(())
}
