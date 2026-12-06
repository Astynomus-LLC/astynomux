mod longest_waiting;

mod board;

use std::sync::Arc;

use astynomux_client::AgentState;
use astynomux_plugins::{Contributions, PluginInfo, Snapshot, Surface, View};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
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
        status: [(
            "state".into(),
            astynomux_plugins::Status {
                title: "State".into(),
                text: "Ready".into(),
            },
        )]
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
            blocked_shortcuts: Default::default(),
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
            Default::default(),
            feed,
            client,
            runtime.handle().clone(),
            settings,
            policy,
            w,
            cx,
        );
        shell.plugins._updates = None;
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
    let status = cx
        .debug_bounds("pane-status:desk:Board:desk · State: Ready")
        .unwrap();
    assert!(
        full.contains(&status.center())
            && status.center().y >= full.bottom() - crate::chrome::FOOTER
    );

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

#[gpui::test]
fn live_panel_shares_attention_sidebar_and_status_reaches_each_split_and_footer(
    cx: &mut TestAppContext,
) {
    use astynomux_client::{Axis, DaemonClient, DesktopPolicy, Layout, PaneId, SessionSnapshot};
    use astynomux_plugins::Status;
    use serde_json::json;

    use crate::chrome::FOOTER;

    let slots = |state, count: &str, dock: bool| {
        let mut snapshot = Snapshot::default();
        if dock {
            Arc::make_mut(&mut snapshot.window).layout.panels = vec!["desk.summary".into()];
        }
        snapshot.plugins.insert(
            "desk".into(),
            PluginInfo {
                name: "Desk".into(),
                enabled: true,
                loaded: true,
                generation: 1,
                permissions: Default::default(),
                grants: Default::default(),
                blocked_shortcuts: Default::default(),
                error: None,
                ui: Arc::new(Contributions {
                    panels: [(
                        "summary".into(),
                        Surface {
                            title: "Summary".into(),
                            view: View::StatusChip { state },
                        },
                    )]
                    .into(),
                    status: [(
                        "waiting".into(),
                        Status {
                            title: "Waiting".into(),
                            text: count.into(),
                        },
                    )]
                    .into(),
                    ..Default::default()
                }),
            },
        );
        Arc::new(snapshot)
    };
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::load(Some(&dir.path().join("config.toml"))).unwrap();
    // Worker I/O doesn't run on this runtime; feed each immutable input cut directly.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_available, client) = oneshot::channel();
    let (_updates, feed) = watch::channel(SessionView::Connecting);
    let (policy, _rx) = watch::channel(true);
    let (view, cx) = cx.add_window_view(|w, cx| {
        let mut shell = SessionWindow::new(
            Default::default(),
            feed,
            client,
            runtime.handle().clone(),
            settings,
            policy,
            w,
            cx,
        );
        shell.plugins._updates = None;
        shell.client = Some(DaemonClient::new(dir.path().join("socket")));
        shell.plugin_snapshot(slots(AgentState::Working, "0", false), w, cx);
        let layout = Layout::new(PaneId(2))
            .split(PaneId(2), Axis::Horizontal, PaneId(3))
            .unwrap();
        let panes = [2, 3].map(|id| {
            json!({
                "id": id, "command": [], "default_shell": true, "cwd": "/",
                "created_at_ms": 0, "running": true
            })
        });
        let details: astynomux_client::SessionDetails = serde_json::from_value(json!({
            "id": 1, "name": "Split", "pane": 2, "created_at_ms": 0, "running": true,
            "cols": 60, "rows": 8, "layout": layout, "panes": panes
        }))
        .unwrap();
        shell.set_view(
            SessionView::Ready(Arc::new(SessionSnapshot {
                daemon_version: astynomux_client::VERSION,
                desktop_policy: Some(DesktopPolicy {
                    enabled: true,
                    shell_tsp: false,
                }),
                sessions: [details.info.clone()].into(),
                agents: Default::default(),
                pane_labels: Default::default(),
                pane_launches: Default::default(),
            })),
            w,
            cx,
        );
        shell
            .visible_grid()
            .unwrap()
            .update(cx, |grid, cx| grid.present_inspect(details, w, cx));
        shell
    });

    let sidebar = cx.debug_bounds("session-sidebar").unwrap();
    let queue = cx.debug_bounds("attention-section").unwrap();
    let card = cx.debug_bounds("panel-view:desk:Summary").unwrap();
    assert!(sidebar.contains(&card.center()) && card.top() >= queue.bottom());
    assert!(queue.size.height > gpui::px(0.));
    assert!(card.contains(&cx.debug_bounds("agent-chip:working").unwrap().center()));
    for (updated, app_text, pane_texts) in [
        (
            false,
            "app-status:desk · Waiting: 0",
            [
                "pane-status:2:desk · Waiting: 0",
                "pane-status:3:desk · Waiting: 0",
            ],
        ),
        (
            true,
            "app-status:desk · Waiting: 1",
            [
                "pane-status:2:desk · Waiting: 1",
                "pane-status:3:desk · Waiting: 1",
            ],
        ),
    ] {
        if updated {
            cx.update(|w, cx| {
                view.update(cx, |v, cx| {
                    v.plugin_snapshot(slots(AgentState::Done, "1", false), w, cx)
                })
            });
            cx.run_until_parked();
            assert!(card.contains(&cx.debug_bounds("agent-chip:done").unwrap().center()));
        }
        let status = cx.debug_bounds(app_text).unwrap();
        assert!(status.left() >= sidebar.right());
        assert!(
            status.center().y >= sidebar.bottom() - FOOTER && status.bottom() <= sidebar.bottom()
        );
        for (tile, text) in ["session-tile:2", "session-tile:3"]
            .into_iter()
            .zip(pane_texts)
        {
            let pane = cx.debug_bounds(tile).unwrap();
            let text = cx.debug_bounds(text).unwrap();
            assert!(pane.contains(&text.center()) && text.center().y >= pane.bottom() - FOOTER);
        }
    }

    // Explicit layout placement moves the same panel out of the rail; the
    // attention section takes back its space rather than keeping a second card.
    cx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.plugin_snapshot(slots(AgentState::Done, "1", true), w, cx)
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("panel-view:desk:Summary").unwrap().left() >= sidebar.right());
    assert!(cx.debug_bounds("attention-section").unwrap().size.height > queue.size.height);

    let with_status = cx.debug_bounds("pane-body:2").unwrap();
    cx.update(|w, cx| view.update(cx, |v, cx| v.plugin_snapshot(Arc::default(), w, cx)));
    cx.run_until_parked();
    click(cx, "session-tab:1:3");
    cx.update(|_, cx| {
        let grid = view.read(cx).visible_grid().unwrap();
        assert_eq!(grid.read(cx).selected_pane(), Some(3));
    });
    assert_eq!(
        cx.debug_bounds("pane-body:2").unwrap().size.height,
        with_status.size.height + FOOTER
    );

    // The inspected PTY is still 60 × 8. Both painted siblings must fit now,
    // without waiting for a daemon resize or panning to the selected terminal.
    for width in [940., 500., 224.] {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(336.)));
        cx.run_until_parked();
        let rail = cx.debug_bounds("navigation-rail").unwrap();
        let panel = cx.debug_bounds("session-sidebar").unwrap();
        let left = cx.debug_bounds("session-tile:2").unwrap();
        let right = cx.debug_bounds("session-tile:3").unwrap();
        assert_eq!(rail.left(), gpui::px(0.));
        assert!(rail.right() <= panel.left() && panel.right() <= left.left());
        assert!(left.right() <= right.left());
        assert!(right.right() <= gpui::px(width));
        assert!(right.right() >= gpui::px(width) - crate::chrome::SM * 2.);
        assert!(left.size.width > gpui::px(0.) && right.size.width > gpui::px(0.));
        assert_eq!(left.top(), right.top());
        assert_eq!(left.bottom(), right.bottom());
    }

    // A layout may move the session panel, not the application shortcuts.
    // The measured terminal slot and its split must keep their width.
    let split_width = cx.debug_bounds("session-tile:3").unwrap().size.width;
    cx.update(|w, cx| {
        view.update(cx, |v, cx| {
            let mut cut = Snapshot::default();
            Arc::make_mut(&mut cut.window).layout.sidebar =
                astynomux_plugins::window_config::Side::Right;
            v.plugin_snapshot(Arc::new(cut), w, cx);
        })
    });
    cx.run_until_parked();
    let rail = cx.debug_bounds("navigation-rail").unwrap();
    let left = cx.debug_bounds("session-tile:2").unwrap();
    let right = cx.debug_bounds("session-tile:3").unwrap();
    let panel = cx.debug_bounds("session-sidebar").unwrap();
    assert_eq!(rail.left(), gpui::px(0.));
    assert!(rail.right() <= left.left() && right.right() <= panel.left());
    let tolerance = gpui::px(1.);
    assert!((split_width - tolerance..=split_width + tolerance).contains(&right.size.width));
}
