use std::sync::Arc;

use astynomux_client::AgentState;
use astynomux_plugins::{Contributions, PluginInfo, Snapshot, Surface, View};
use gpui::{Modifiers, Task, TestAppContext, VisualTestContext};
use tokio::sync::{oneshot, watch};

use crate::{CloseTab, NextTab, SessionView, SessionWindow, settings::Settings};

// GPUI's input to the renderer is an immutable cut, not a VM. Drive that boundary
// directly: no filesystem notification, daemon event or sleep controls the frame.
fn cut(generation: u64, board: View) -> Arc<Snapshot> {
    let mut cut = Snapshot::default();
    Arc::make_mut(&mut cut.window).layout.pane_grid.panes = vec!["desk.board".into()];
    let ui = Contributions {
        panes: [
            (
                "board".into(),
                Surface {
                    title: "Board".into(),
                    view: board,
                },
            ),
            (
                "notes".into(),
                Surface {
                    title: "Notes".into(),
                    view: View::Text {
                        text: "Notes".into(),
                    },
                },
            ),
        ]
        .into(),
        ..Default::default()
    };
    cut.plugins.insert(
        "desk".into(),
        PluginInfo {
            name: "Desk".into(),
            enabled: true,
            loaded: true,
            generation,
            permissions: Default::default(),
            grants: Default::default(),
            ui: Arc::new(ui),
            error: None,
        },
    );
    Arc::new(cut)
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), Modifiers::none());
}

#[gpui::test]
fn tiled_renderer_opens_in_a_tab_survives_reload_and_closes_back_to_the_tile(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::load(Some(&dir.path().join("config.toml"))).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (_available, client) = oneshot::channel();
    let (_updates, feed) = watch::channel(SessionView::Connecting);
    let (policy, _rx) = watch::channel(true);
    let (window, cx) = cx.add_window_view(|w, cx| {
        let mut shell = SessionWindow::new(
            feed,
            client,
            runtime.handle().clone(),
            settings,
            policy,
            w,
            cx,
        );
        shell.plugins._updates = Task::ready(());
        let chip = View::StatusChip {
            state: AgentState::Working,
        };
        shell.plugin_snapshot(
            cut(
                1,
                View::List {
                    children: vec![View::Row {
                        children: vec![chip],
                    }],
                },
            ),
            w,
            cx,
        );
        shell
    });
    let tile = cx.debug_bounds("pane-view:desk:Board").unwrap();
    let chip = cx.debug_bounds("agent-chip:working").unwrap();
    assert!(tile.contains(&chip.center()));
    click(cx, "open-plugin-menu");
    click(cx, "open-pane:desk.board");
    let full = cx.debug_bounds("pane-view:desk:Board").unwrap();
    assert!(full.origin.x < tile.origin.x && full.size.width > tile.size.width);

    cx.update(|w, cx| {
        window.update(cx, |shell, cx| {
            shell.plugin_snapshot(
                cut(
                    2,
                    View::RenderError {
                        message: "broken render".into(),
                    },
                ),
                w,
                cx,
            );
        })
    });
    cx.run_until_parked();
    assert!(full.contains(&cx.debug_bounds("pane-render-error").unwrap().center()));
    click(cx, "open-plugin-menu");
    click(cx, "open-pane:desk.notes");
    assert_eq!(cx.debug_bounds("pane-view:desk:Notes").unwrap(), full);
    cx.dispatch_action(NextTab);
    cx.update(|w, cx| {
        window.update(cx, |shell, cx| {
            shell.plugin_snapshot(
                cut(
                    3,
                    View::StatusChip {
                        state: AgentState::Done,
                    },
                ),
                w,
                cx,
            );
        })
    });
    cx.run_until_parked();
    assert!(full.contains(&cx.debug_bounds("agent-chip:done").unwrap().center()));
    cx.dispatch_action(CloseTab);
    cx.update(|_, cx| assert_eq!(window.read(cx).tabs.open.len(), 1));
    cx.dispatch_action(CloseTab);
    cx.update(|_, cx| assert!(window.read(cx).tabs.open.is_empty()));
    assert_eq!(cx.debug_bounds("pane-view:desk:Board").unwrap(), tile);
}
