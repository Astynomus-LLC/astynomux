use astynomux_client::{
    AgentEvent, Axis, Confidence, DaemonClient, DesktopPolicy, Layout, PaneId, SessionDetails,
    SessionInfo, SessionSnapshot,
};
use serde_json::json;

use super::*;

fn event(session: u64, pane: u64, state: AgentState) -> Arc<AgentEvent> {
    Arc::new(AgentEvent {
        session,
        pane,
        state,
        previous: None,
        source: "screen".into(),
        confidence: Confidence::Low,
        timestamp_ms: 1,
        detail: None,
    })
}

#[gpui::test]
fn kanban_moves_one_card_per_reported_session_and_opens_its_displayed_pane(
    cx: &mut TestAppContext,
) {
    let layout = Layout::new(PaneId(2))
        .split(PaneId(2), Axis::Horizontal, PaneId(3))
        .unwrap();
    let panes = [2, 3].map(|id| {
        json!({
            "id": id, "command": [], "default_shell": true, "cwd": "/",
            "created_at_ms": 0, "running": true
        })
    });
    let split: SessionDetails = serde_json::from_value(json!({
        "id": 1, "name": "Split", "pane": 2, "created_at_ms": 0, "running": true,
        "cols": 32, "rows": 8, "layout": layout, "panes": panes
    }))
    .unwrap();
    let info = |id, pane| SessionInfo {
        id,
        pane,
        name: format!("session-{id}"),
        ..split.info.clone()
    };
    let mut snapshot = SessionSnapshot {
        daemon_version: astynomux_client::VERSION,
        desktop_policy: Some(DesktopPolicy {
            enabled: true,
            shell_tsp: false,
        }),
        sessions: [split.info.clone(), info(4, 5), info(6, 7)].into(),
        agents: Arc::new(
            [
                ((1, 2), event(1, 2, AgentState::Working)),
                ((1, 3), event(1, 3, AgentState::WaitingForInput)),
                ((6, 7), event(6, 7, AgentState::Done)),
            ]
            .into(),
        ),
        pane_labels: Default::default(),
        pane_launches: Default::default(),
    };
    let profile = tempfile::tempdir().unwrap();
    let settings = Settings::load(Some(&profile.path().join("config.toml"))).unwrap();
    // Drive the shell's two immutable inputs directly, without a daemon or a
    // watcher racing focus/inspect against the frames under test.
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
        let mut metadata = Snapshot::default();
        // The active layout name is still "default": rendering must be driven
        // solely by the validated document, including in a user-owned clone.
        Arc::make_mut(&mut metadata.window).layout =
            serde_json::from_str(include_str!("../../../../plugins/examples/kanban.json")).unwrap();
        shell.plugin_snapshot(Arc::new(metadata), w, cx);
        shell.client = Some(DaemonClient::new(profile.path().join("socket")));
        shell.set_view(SessionView::Ready(Arc::new(snapshot.clone())), w, cx);
        shell
            .visible_grid()
            .unwrap()
            .update(cx, |grid, cx| grid.present_inspect(split, w, cx));
        shell
    });
    let in_lane = |cx: &mut VisualTestContext, lane, card| {
        let bounds = cx.debug_bounds(lane).expect(lane);
        assert!(bounds.contains(&cx.debug_bounds(card).expect(card).center()));
    };
    let lanes = [
        "board-lane:working",
        "board-lane:waiting for input",
        "board-lane:done",
        "board-lane:blocked",
        "board-lane:error",
    ]
    .map(|label| cx.debug_bounds(label).expect(label));
    assert!(
        lanes
            .windows(2)
            .all(|pair| pair[0].right() <= pair[1].left())
    );
    in_lane(cx, "board-lane:waiting for input", "board-card:1:3");
    in_lane(cx, "board-lane:done", "board-card:6:7");
    assert!(cx.debug_bounds("board-card:1:2").is_none());
    assert!(cx.debug_bounds("board-card:4:5").is_none());
    let board = cx.debug_bounds("agent-board").unwrap();
    assert!(board.bottom() <= cx.debug_bounds("session-tile:2").unwrap().top());
    click(cx, "board-card:1:3");
    cx.update(|_, cx| {
        let grid = view.read(cx).visible_grid().unwrap();
        assert_eq!(grid.read(cx).selected_pane(), Some(3));
    });

    let publish = |snapshot, cx: &mut VisualTestContext| {
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.set_view(SessionView::Ready(Arc::new(snapshot)), w, cx);
            })
        });
        cx.run_until_parked();
    };
    Arc::make_mut(&mut snapshot.agents).remove(&(1, 3));
    publish(snapshot.clone(), cx);
    in_lane(cx, "board-lane:working", "board-card:1:2");
    // GPUI 0.2.2 retains old debug bounds; absence after repaint cannot
    // distinguish a removed element from its last painted rectangle.
    assert!(cx.debug_bounds("board-count:waiting for input:0").is_some());

    snapshot.agents = Arc::new([((1, 2), event(1, 2, AgentState::Error))].into());
    publish(snapshot, cx);
    in_lane(cx, "board-lane:error", "board-card:1:2");
    assert!(cx.debug_bounds("board-count:done:0").is_some());
    assert!(cx.debug_bounds("board-card:4:5").is_none());

    cx.update(|w, cx| {
        view.update(cx, |v, cx| {
            let mut metadata = Snapshot::default();
            Arc::make_mut(&mut metadata.window)
                .layout
                .pane_grid
                .agent_board = astynomux_plugins::window_config::AgentBoard::Below;
            v.plugin_snapshot(Arc::new(metadata), w, cx);
        })
    });
    cx.run_until_parked();
    let board = cx.debug_bounds("agent-board").unwrap();
    assert!(board.top() >= cx.debug_bounds("session-tile:2").unwrap().bottom());
    in_lane(cx, "board-lane:error", "board-card:1:2");

    let grid_height = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.read(cx).measured_slot.get().unwrap().1.height)
    };
    let with_board = grid_height(cx);
    cx.update(|w, cx| view.update(cx, |v, cx| v.plugin_snapshot(Arc::default(), w, cx)));
    cx.run_until_parked();
    assert!(grid_height(cx) > with_board);
    assert!(cx.debug_bounds("session-tile:2").is_some());
}
