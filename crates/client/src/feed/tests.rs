//! Scripted peers on real Phase 1 pathname sockets, including intentionally split records.
use super::*;
use astynomux_core::{
    Axis, Layout, PaneId,
    agent::{AgentState, Confidence},
    protocol::{PaneInfo, PaneMetadata, SessionDetails, write_reply},
    transport::Listener,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::test_socket::{accept, bounded, endpoint};

async fn answer_line(listener: &Listener, record: &[u8]) -> Request {
    let (request, mut stream) = accept(listener).await;
    stream.write_all(record).await.unwrap();
    stream.write_all(b"\n").await.unwrap();
    request
}

fn event(
    session: u64,
    pane: u64,
    previous: Option<AgentState>,
    state: AgentState,
) -> Arc<AgentEvent> {
    Arc::new(AgentEvent {
        session,
        pane,
        previous,
        state,
        timestamp_ms: 991, // Equal wall-clock times do not imply duplicate transitions.
        source: "test-producer".into(),
        confidence: Confidence::High,
        detail: None,
    })
}

fn session(id: u64, pane: u64, running: bool) -> SessionInfo {
    SessionInfo {
        id,
        name: format!("session-{id}"),
        pane,
        worktree: None,
        running: Some(running),
        settlement: Default::default(),
    }
}

async fn list_reply(stream: &mut Stream, sessions: Vec<SessionInfo>) {
    write_reply(stream, &Reply::Sessions { sessions })
        .await
        .unwrap();
}

fn pane(id: u64, adapter: Option<&str>, executable: Option<&str>) -> PaneInfo {
    PaneInfo {
        foreground: None,
        model: None,
        tsp_visible: false,
        metadata: PaneMetadata {
            id,
            mode: Default::default(),
            tsp: false,
            adapter: adapter.map(str::to_owned),
            acp_adapter: None,
            default_shell: executable.is_none(),
            command: vec![executable.unwrap_or("/bin/sh").into()],
            cwd: "/".into(),
            created_at_ms: 1,
        },
        running: true,
        agent: None,
    }
}

async fn inspection(listener: &Listener, id: u64) -> Stream {
    let (request, stream) = accept(listener).await;
    assert!(
        matches!(request, Request::Inspect { session } if session == id),
        "{request:?}"
    );
    stream
}

async fn details_reply(stream: &mut Stream, info: SessionInfo, panes: Vec<PaneInfo>) {
    let focus = PaneId(info.pane);
    let mut layout = Layout::new(focus);
    for leaf in &panes {
        let id = PaneId(leaf.metadata.id);
        if id != focus {
            layout = layout.split(focus, Axis::Horizontal, id).unwrap();
        }
    }
    let session = SessionDetails {
        linked_pull_request: None,
        info,
        created_at_ms: 1,
        cols: 80,
        rows: 24,
        branch: None,
        helper: None,
        layout,
        panes,
    };
    write_reply(stream, &Reply::Session { session })
        .await
        .unwrap();
}

#[tokio::test]
async fn running_roster_refreshes_split_pane_models_and_exits_without_state_events() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let info = session(1, 3, true);
        for (model, running) in [
            (None, true),
            (Some("atlas/v2"), true),
            (Some("atlas/v2"), false),
        ] {
            let serve = async {
                let (req, mut socket) = accept(&listener).await;
                assert!(matches!(req, Request::List));
                list_reply(&mut socket, vec![session(2, 5, false), info.clone()]).await;
                let mut socket = inspection(&listener, info.id).await;
                let mut split = pane(4, Some("codex"), Some("/bin/guessed-model"));
                split.model = model.map(str::to_owned);
                split.running = running;
                let mut primary = pane(3, None, None);
                primary.metadata.tsp = true;
                primary.tsp_visible = model.is_some() && running;
                // Neither an old observation nor the TSP offer proves identity.
                primary.agent = Some(event(1, 3, None, AgentState::Working));
                details_reply(&mut socket, info.clone(), vec![primary, split]).await;
            };
            let (rows, ()) = tokio::join!(client.running_panes(), serve);
            let rows = rows.unwrap();
            let mut expected = vec![RunningPane {
                session: 1,
                pane: 3,
                name: "session-1".into(),
                model: None,
                agent: model.is_some() && running,
            }];
            if running {
                expected.push(RunningPane {
                    session: 1,
                    pane: 4,
                    name: "session-1".into(),
                    model: model.map(str::to_owned),
                    agent: true,
                });
            }
            assert_eq!(rows, expected);
        }
    })
    .await;
}

async fn bootstrap(
    listener: &Listener,
    sessions: Vec<SessionInfo>,
    states: Vec<Arc<AgentEvent>>,
) -> Stream {
    let mut sessions = Some(sessions);
    let mut states = Some(states);
    let mut subscription = None;
    for _ in 0..2 {
        let (request, mut stream) = accept(listener).await;
        match request {
            Request::List => list_reply(&mut stream, sessions.take().unwrap()).await,
            Request::Subscribe => {
                write_reply(
                    &mut stream,
                    &Reply::Subscribed {
                        states: states.take().unwrap(),
                    },
                )
                .await
                .unwrap();
                subscription = Some(stream);
            }
            _ => panic!("unexpected request: {request:?}"),
        }
    }
    subscription.unwrap()
}

#[tokio::test(start_paused = true)]
async fn resumable_roster_replaces_agents_without_replaying_launch_preferences() {
    use crate::RecoveryStatus;
    let (client, mut peer) = crate::test_socket::resumable();
    let (tx, mut rx) = watch::channel(SessionView::Connecting);
    let (_setting, preference) = watch::channel(true);
    let worker = tokio::spawn(async move { client.watch_desktop(&tx, preference).await });
    for (index, pane) in [12, 19].into_iter().enumerate() {
        let e = event(7, pane, None, AgentState::Working);
        let (request, mut subscription) = peer.next().await;
        assert!(matches!(request, Request::Subscribe));
        write_reply(
            &mut subscription,
            &Reply::Subscribed {
                states: vec![e.clone()],
            },
        )
        .await
        .unwrap();
        let (request, mut list) = peer.next().await;
        assert!(matches!(request, Request::List));
        write_reply(
            &mut list,
            &Reply::Sessions {
                sessions: vec![session(7, pane, true)],
            },
        )
        .await
        .unwrap();
        if index == 0 {
            let (request, mut policy) = peer.next().await;
            assert!(matches!(request, Request::SetNativeUi { enabled: true }));
            write_reply(&mut policy, &Reply::Ok).await.unwrap();
        }
        let (request, mut inspect) = peer.next().await;
        assert!(matches!(request, Request::Inspect { session: 7 }));
        write_reply(
            &mut inspect,
            &Reply::Error {
                code: "not_found".into(),
                message: "gone".into(),
            },
        )
        .await
        .unwrap();
        let live = ready(&mut rx).await;
        assert_eq!(live.sessions[0].pane, pane);
        assert_eq!(*live.agents, BTreeMap::from([((7, pane), e)]));
        if index == 0 {
            drop(subscription);
            let lost = rx
                .wait_for(|v| {
                    matches!(
                        v,
                        SessionView::Offline {
                            status: RecoveryStatus::Reconnecting(1),
                            ..
                        }
                    )
                })
                .await
                .unwrap();
            assert!(Arc::ptr_eq(lost.snapshot().unwrap(), &live));
        } else {
            write_reply(
                &mut subscription,
                &Reply::Error {
                    code: "permission_denied".into(),
                    message: "rejected".into(),
                },
            )
            .await
            .unwrap();
        }
    }
    worker.await.unwrap().unwrap_err();
    assert!(matches!(
        &*rx.borrow(),
        SessionView::Offline {
            status: RecoveryStatus::Stopped,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn lost_preference_acknowledgement_stops_the_watch_without_resending() {
    let (client, mut peer) = crate::test_socket::resumable();
    let (tx, rx) = watch::channel(SessionView::Connecting);
    let (_setting, preference) = watch::channel(true);
    let worker = tokio::spawn(async move { client.watch_desktop(&tx, preference).await });
    let (request, mut subscription) = peer.next().await;
    assert!(matches!(request, Request::Subscribe));
    write_reply(&mut subscription, &Reply::Subscribed { states: vec![] })
        .await
        .unwrap();
    let (request, mut list) = peer.next().await;
    assert!(matches!(request, Request::List));
    write_reply(&mut list, &Reply::Sessions { sessions: vec![] })
        .await
        .unwrap();
    let (request, unconfirmed) = peer.next().await;
    assert!(matches!(request, Request::SetNativeUi { enabled: true }));
    drop(unconfirmed);
    worker.await.unwrap().unwrap_err();
    assert!(
        matches!(&*rx.borrow(), SessionView::Offline { status: crate::RecoveryStatus::Stopped, last: None, reason }
        if reason.contains("desktop preference not confirmed"))
    );
}

fn watching(
    client: DaemonClient,
) -> (
    watch::Receiver<SessionView>,
    tokio::task::JoinHandle<Result<()>>,
) {
    let (tx, rx) = watch::channel(SessionView::Connecting);
    (rx, tokio::spawn(async move { client.watch(&tx).await }))
}

async fn changed(rx: &mut watch::Receiver<SessionView>) -> SessionView {
    rx.changed().await.unwrap();
    rx.borrow_and_update().clone()
}

async fn ready(rx: &mut watch::Receiver<SessionView>) -> Arc<SessionSnapshot> {
    match changed(rx).await {
        SessionView::Ready(snapshot) => snapshot,
        other => panic!("expected a fresh session view, got {other:?}"),
    }
}

async fn labeled(rx: &mut watch::Receiver<SessionView>, key: (u64, u64)) -> Arc<SessionSnapshot> {
    let view = rx
        .wait_for(|v| matches!(v, SessionView::Ready(s) if s.pane_labels.contains_key(&key)))
        .await
        .unwrap();
    match &*view {
        SessionView::Ready(snapshot) => Arc::clone(snapshot),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn list_preserves_v1_0_unknown_liveness_and_subscribe_accepts_the_v1_2_cut() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (result, request) = tokio::join!(client.list(), answer_line(&listener,
            br#"{"version":{"major":1,"minor":0},"type":"sessions","sessions":[{"id":18446744073709551615,"name":"old","pane":3,"worktree":null}]}"#));
        assert!(matches!(request, Request::List));
        let sessions = result.unwrap();
        assert_eq!(sessions[0].id, u64::MAX);
        assert_eq!(sessions[0].running, None);
        let (result, request) = tokio::join!(client.subscribe(), answer_line(&listener,
            br#"{"version":{"major":1,"minor":2},"type":"subscribed","states":[]}"#));
        assert!(matches!(request, Request::Subscribe));
        assert!(result.unwrap().states.is_empty());
    }).await;
}

#[tokio::test]
async fn roster_version_follows_the_subscription_across_daemon_replacements() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        for minor in [10, crate::VERSION.minor, crate::VERSION.minor + 1] {
            let (request, mut stream) = accept(&listener).await;
            assert!(matches!(request, Request::Subscribe));
            let record = format!("{{\"version\":{{\"major\":1,\"minor\":{minor}}},\"type\":\"subscribed\",\"states\":[]}}\n");
            stream.write_all(record.as_bytes()).await.unwrap();
            let (request, mut list) = accept(&listener).await;
            assert!(matches!(request, Request::List));
            list_reply(&mut list, vec![]).await;
            assert_eq!(ready(&mut rx).await.daemon_version, Version { major: 1, minor });
            drop(stream);
            rx.wait_for(|v| matches!(v, SessionView::Unavailable(_))).await.unwrap();
        }
        drop(rx);
        worker.await.unwrap().unwrap();
    }).await;
}

#[tokio::test]
async fn desktop_waits_for_policy_on_connect_after_save_and_after_disconnect() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (tx, mut rx) = watch::channel(SessionView::Connecting);
        let (setting, preference) = watch::channel(true);
        let worker = tokio::spawn(async move { client.watch_desktop(&tx, preference).await });
        for (attempt, enabled) in [true, false, false].into_iter().enumerate() {
            let subscription = bootstrap(&listener, vec![], vec![]).await;
            let (request, mut policy_socket) = accept(&listener).await;
            assert!(matches!(request, Request::SetNativeUi { enabled: value } if value == enabled));
            assert!(!matches!(&*rx.borrow(), SessionView::Ready(_)));
            write_reply(&mut policy_socket, &Reply::Ok).await.unwrap();
            rx.wait_for(|v| {
                matches!(v, SessionView::Ready(cut)
                if cut.desktop_policy == Some(DesktopPolicy { enabled, shell_tsp: false }))
            })
            .await
            .unwrap();
            if attempt == 0 {
                setting.send(false).unwrap();
                rx.wait_for(|v| matches!(v, SessionView::Connecting))
                    .await
                    .unwrap();
            }
            drop(subscription);
            if attempt == 1 {
                rx.wait_for(|v| matches!(v, SessionView::Unavailable(_)))
                    .await
                    .unwrap();
            }
        }
        drop(rx);
        worker.await.unwrap().unwrap();
    })
    .await;
}

#[tokio::test]
async fn only_an_unknown_policy_request_enables_the_legacy_shell_offer() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let unknown = br#"{"version":{"major":1,"minor":8},"type":"error","code":"invalid_message","message":"unknown variant `set_native_ui`, expected one of `list`, `create`"}"#;
        for enabled in [true, false] {
            let (result, _) = tokio::join!(client.set_native_ui(enabled), answer_line(&listener, unknown));
            assert_eq!(result.unwrap().shell_tsp, enabled);
        }
        let invalid = br#"{"version":{"major":1,"minor":8},"type":"error","code":"invalid_message","message":"missing field `enabled`"}"#;
        let (result, _) = tokio::join!(client.set_native_ui(true), answer_line(&listener, invalid));
        assert!(format!("{:#}", result.unwrap_err()).contains("missing field"));
    }).await;
}

#[tokio::test]
async fn unsupported_major_and_rejected_subscribe_are_not_an_empty_success() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (result, _) = tokio::join!(client.list(), answer_line(&listener,
            br#"{"version":{"major":2,"minor":0},"type":"unknown_major_two_reply"}"#));
        assert!(format!("{:#}", result.unwrap_err()).contains("unsupported_version"));
        let (result, _) = tokio::join!(client.subscribe(), answer_line(&listener,
            br#"{"version":{"major":1,"minor":1},"type":"error","code":"invalid_message","message":"unknown request type subscribe"}"#));
        let diagnostic = format!("{:#}", result.err().expect("older peer rejected the subscription"));
        assert!(diagnostic.contains("invalid_message"));
        assert!(diagnostic.contains("unknown request type subscribe"));
        assert!(diagnostic.contains("Daemon protocol 1.1"));
        assert!(diagnostic.contains("update astynomux-core"));
    }).await;
}

#[tokio::test]
async fn subscription_delivers_the_atomic_cut_then_every_change_in_wire_order() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let first = event(7, 9, None, AgentState::Working);
        let next = event(7, 9, Some(AgentState::Working), AgentState::WaitingForInput);
        let fresh = event(7, 9, None, AgentState::Blocked);
        let server = async {
            let (request, mut stream) = accept(&listener).await;
            assert!(matches!(request, Request::Subscribe));
            for reply in [
                Reply::Subscribed {
                    states: vec![first.clone()],
                },
                Reply::AgentEvent {
                    event: next.clone(),
                },
                Reply::AgentCleared {
                    session: 7,
                    pane: 9,
                },
                Reply::AgentEvent {
                    event: fresh.clone(),
                },
            ] {
                write_reply(&mut stream, &reply).await.unwrap();
            }
        };
        let (sub, ()) = tokio::join!(client.subscribe(), server);
        let mut sub = sub.unwrap();
        assert_eq!(sub.states, [first]);
        assert_eq!(
            sub.next_change().await.unwrap(),
            AgentChange::Transition(next)
        );
        assert_eq!(
            sub.next_change().await.unwrap(),
            AgentChange::Cleared {
                session: 7,
                pane: 9
            }
        );
        assert_eq!(
            sub.next_change().await.unwrap(),
            AgentChange::Transition(fresh)
        );
        assert!(sub.next_change().await.is_err()); // EOF isn't a synthetic clear.
    })
    .await;
}

#[tokio::test]
async fn acp_launch_is_configured_even_before_its_first_classification() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let info = session(5, 8, true);
        let _subscription = bootstrap(&listener, vec![info.clone()], vec![]).await;
        let mut acp = pane(8, None, Some("/bin/agent"));
        acp.metadata.mode = crate::PaneMode::Acp;
        details_reply(&mut inspection(&listener, 5).await, info, vec![acp]).await;
        let cut = labeled(&mut rx, (5, 8)).await;
        assert!(cut.agents.is_empty());
        assert!(cut.pane_launches[&(5, 8)].configured_agent);
        drop(rx);
        worker.await.unwrap().unwrap();
    })
    .await;
}

#[tokio::test]
async fn partial_event_survives_quiet_topology_refreshes_and_updates_a_nonfocused_pane() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        // Daemon order, not sorted by ID. Session 3 has never had a classification.
        let initial = vec![session(7, 8, true), session(3, 4, true)];
        let working = event(7, 9, None, AgentState::Working);
        let mut sub = bootstrap(&listener, initial.clone(), vec![working.clone()]).await;
        details_reply(
            &mut inspection(&listener, 3).await,
            initial[1].clone(),
            vec![pane(4, None, None)],
        )
        .await;
        details_reply(
            &mut inspection(&listener, 7).await,
            initial[0].clone(),
            vec![pane(8, Some("pi"), None), pane(9, None, Some("bin/worker"))],
        )
        .await;
        let old = labeled(&mut rx, (7, 9)).await;
        assert_eq!(old.pane_labels[&(3, 4)], "Shell");
        assert_eq!(old.pane_labels[&(7, 8)], "pi");
        assert_eq!(old.pane_labels[&(7, 9)], "worker");
        assert_eq!(
            old.pane_launches[&(7, 8)],
            PaneLaunch {
                cwd: "/".into(),
                created_at_ms: 1,
                configured_agent: true,
            }
        );
        assert!(!old.pane_launches[&(3, 4)].configured_agent);
        assert!(!old.pane_launches[&(7, 9)].configured_agent);
        assert_eq!(&*old.sessions, initial);
        assert_eq!(old.agents.get(&(7, 9)), Some(&working));

        let done = event(7, 9, Some(AgentState::Working), AgentState::Done);
        let mut line = Vec::new();
        write_reply(
            &mut line,
            &Reply::AgentEvent {
                event: done.clone(),
            },
        )
        .await
        .unwrap();
        let (head, tail) = line.split_at(line.len() / 2);
        sub.write_all(head).await.unwrap();
        let (req, mut poll) = accept(&listener).await;
        assert!(matches!(req, Request::List));
        list_reply(&mut poll, initial).await;
        let (req, mut poll) = accept(&listener).await;
        assert!(matches!(req, Request::List));
        assert!(
            !rx.has_changed().unwrap(),
            "unchanged list must not wake the renderer"
        );

        // Quiet session 3 vanishes, quiet session 5 appears, and session 7 stops.
        let current = vec![session(5, 6, true), session(7, 8, false)];
        list_reply(&mut poll, current.clone()).await;
        let relisted = ready(&mut rx).await;
        assert_eq!(&*relisted.sessions, current);
        assert_eq!(relisted.agents.get(&(7, 9)), Some(&working));
        assert_eq!(relisted.agents.len(), 1);
        assert!(!relisted.pane_labels.contains_key(&(3, 4)));
        assert!(!relisted.pane_launches.contains_key(&(3, 4)));
        // Don't answer this lookup until the full transition and clear have
        // painted. One slow control peer must not stall the agent stream.
        let mut vanished = inspection(&listener, 5).await;
        sub.write_all(tail).await.unwrap();
        let transitioned = ready(&mut rx).await;
        assert_eq!(transitioned.agents.get(&(7, 9)), Some(&done));
        assert_eq!(transitioned.sessions[1].running, Some(false));
        write_reply(
            &mut sub,
            &Reply::AgentCleared {
                session: 7,
                pane: 9,
            },
        )
        .await
        .unwrap();
        let cleared = ready(&mut rx).await;
        assert!(cleared.agents.is_empty());
        assert!(!cleared.pane_launches.contains_key(&(7, 9)));
        assert_eq!(&*cleared.sessions, current);
        assert_eq!(old.agents.get(&(7, 9)), Some(&working)); // Retained views stay immutable.
        assert_eq!(old.pane_labels[&(3, 4)], "Shell");
        write_reply(
            &mut vanished,
            &Reply::Error {
                code: "not_found".into(),
                message: "session closed during inspection".into(),
            },
        )
        .await
        .unwrap();
        let (req, mut poll) = accept(&listener).await;
        assert!(matches!(req, Request::List));
        list_reply(&mut poll, vec![session(7, 8, false)]).await;
        assert_eq!(ready(&mut rx).await.sessions.len(), 1);

        drop(rx);
        worker.await.unwrap().unwrap();
        assert_eq!(sub.read(&mut [0u8; 1]).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn first_classification_discovers_its_session_without_a_roster_tick() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (tx, mut rx) = watch::channel(SessionView::Connecting);
        // A periodic list cannot satisfy this test within the socket deadline.
        let mut retry = client.watch_retry();
        let feed = client.follow_connection(&tx, Duration::from_secs(3600), None, &mut retry);
        let peer = async {
            let mut sub = bootstrap(&listener, vec![], vec![]).await;
            assert!(ready(&mut rx).await.sessions.is_empty());
            let waiting = event(10, 12, None, AgentState::WaitingForInput);
            write_reply(
                &mut sub,
                &Reply::AgentEvent {
                    event: waiting.clone(),
                },
            )
            .await
            .unwrap();
            let (req, mut list) = accept(&listener).await;
            assert!(matches!(req, Request::List));
            let info = session(10, 11, true);
            list_reply(&mut list, vec![info.clone()]).await;
            let cut = rx
                .wait_for(|v| matches!(v, SessionView::Ready(s) if !s.sessions.is_empty()))
                .await
                .unwrap();
            let SessionView::Ready(s) = &*cut else {
                unreachable!()
            };
            assert_eq!(&*s.sessions, [info]);
            assert_eq!(s.agents[&(10, 12)], waiting);
        };
        let (ended, ()) = tokio::join!(feed, peer);
        assert!(ended.is_err()); // subscriber closed by peer
    })
    .await;
}

#[tokio::test]
async fn discovery_racing_list_and_inspect_preserves_the_stream_cut() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut sub = bootstrap(&listener, vec![], vec![]).await;
        assert!(ready(&mut rx).await.sessions.is_empty());
        let first = event(1, 3, None, AgentState::Working);
        write_reply(
            &mut sub,
            &Reply::AgentEvent {
                event: first.clone(),
            },
        )
        .await
        .unwrap();
        let early = ready(&mut rx).await;
        assert!(early.sessions.is_empty());
        assert_eq!(early.agents[&(1, 3)], first);

        let (req, mut poll) = accept(&listener).await;
        assert!(matches!(req, Request::List));
        let info = session(1, 2, true);
        list_reply(&mut poll, vec![info.clone()]).await;
        assert_eq!(ready(&mut rx).await.agents[&(1, 3)], first);
        let mut lookup = inspection(&listener, 1).await;
        // A second split emits its first classification before inspect returns
        // (and without ever appearing as the focused pane of a list reply).
        let second = event(1, 4, None, AgentState::WaitingForInput);
        write_reply(
            &mut sub,
            &Reply::AgentEvent {
                event: second.clone(),
            },
        )
        .await
        .unwrap();
        let live = ready(&mut rx).await;
        assert_eq!(live.agents[&(1, 4)], second);
        assert!(live.pane_labels.is_empty());
        let mut stale = pane(3, None, Some("dir/first"));
        stale.agent = Some(event(1, 3, None, AgentState::Error));
        details_reply(&mut lookup, info.clone(), vec![pane(2, None, None), stale]).await;
        let mut lookup = inspection(&listener, 1).await;
        details_reply(
            &mut lookup,
            info,
            vec![
                pane(2, None, None),
                pane(3, None, Some("dir/first")),
                pane(4, None, Some("bin/second")),
            ],
        )
        .await;
        let labeled_view = labeled(&mut rx, (1, 4)).await;
        assert_eq!(labeled_view.agents[&(1, 3)], first);
        assert_eq!(labeled_view.agents[&(1, 4)], second);
        assert_eq!(labeled_view.pane_labels[&(1, 4)], "second");
        assert!(early.pane_labels.is_empty());

        // Focus can expose a new, entirely quiet pane on the next roster.
        let (req, mut poll) = accept(&listener).await;
        assert!(matches!(req, Request::List));
        let info = session(1, 5, true);
        list_reply(&mut poll, vec![info.clone()]).await;
        let mut lookup = inspection(&listener, 1).await;
        write_reply(
            &mut sub,
            &Reply::AgentCleared {
                session: 1,
                pane: 4,
            },
        )
        .await
        .unwrap();
        while ready(&mut rx).await.agents.contains_key(&(1, 4)) {}
        details_reply(
            &mut lookup,
            info,
            vec![
                pane(3, None, Some("dir/first")),
                pane(4, None, Some("bin/second")),
                pane(5, Some("codex"), None),
            ],
        )
        .await;
        let focused = labeled(&mut rx, (1, 5)).await;
        assert_eq!(focused.pane_labels[&(1, 5)], "codex");
        assert!(!focused.pane_labels.contains_key(&(1, 2)));
        assert!(!focused.pane_launches.contains_key(&(1, 2)));
        // An inspect started before the clear cannot resurrect its obsolete launch.
        assert!(!focused.pane_launches.contains_key(&(1, 4)));
        assert_eq!(labeled_view.pane_labels[&(1, 2)], "Shell");
        drop(rx);
        worker.await.unwrap().unwrap();
    })
    .await;
}

#[tokio::test]
async fn lag_and_disconnect_hide_stale_data_and_resubscribe_at_a_new_cut() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let sessions = vec![session(1, 2, true)];
        let old = event(1, 2, None, AgentState::Working);
        let mut sub = bootstrap(&listener, sessions.clone(), vec![old.clone()]).await;
        details_reply(
            &mut inspection(&listener, 1).await,
            sessions[0].clone(),
            vec![pane(2, Some("pi"), None)],
        ).await;
        let before = labeled(&mut rx, (1, 2)).await;
        assert_eq!(before.agents.get(&(1, 2)), Some(&old));
        assert_eq!(before.pane_labels[&(1, 2)], "pi");
        write_reply(&mut sub, &Reply::Error { code: "event_lagged".into(), message: "receiver fell behind".into() }).await.unwrap();
        assert!(matches!(changed(&mut rx).await, SessionView::Unavailable(s) if s.contains("event_lagged")));
        let mut sub = bootstrap(&listener, sessions.clone(), vec![]).await;
        let recovered = ready(&mut rx).await;
        assert!(recovered.agents.is_empty());
        assert_eq!(&*recovered.sessions, sessions);
        assert!(recovered.pane_labels.is_empty());
        details_reply(
            &mut inspection(&listener, 1).await,
            sessions[0].clone(),
            vec![pane(2, None, None)],
        ).await;
        assert_eq!(labeled(&mut rx, (1, 2)).await.pane_labels[&(1, 2)], "Shell");
        // A disconnect may interrupt a write, not just fall between records.
        sub.write_all(b"{\"version\":").await.unwrap();
        drop(sub);
        assert!(matches!(changed(&mut rx).await, SessionView::Unavailable(_)));
        let new = event(8, 9, None, AgentState::Done);
        let new_sessions = vec![session(8, 9, false)];
        let _sub = bootstrap(&listener, new_sessions.clone(), vec![new.clone()]).await;
        let restarted = ready(&mut rx).await;
        assert_eq!(&*restarted.sessions, new_sessions);
        assert_eq!(restarted.agents.get(&(8, 9)), Some(&new));
        drop(rx);
        worker.await.unwrap().unwrap();
    }).await;
}

#[tokio::test]
async fn incompatible_peer_retires_the_ready_view_without_reconnecting() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut sub = bootstrap(&listener, vec![session(1, 2, true)], vec![]).await;
        assert_eq!(ready(&mut rx).await.sessions[0].id, 1);
        details_reply(
            &mut inspection(&listener, 1).await,
            session(1, 2, true),
            vec![pane(2, None, None)],
        )
        .await;
        labeled(&mut rx, (1, 2)).await;

        sub.write_all(b"{\"version\":{\"major\":2,\"minor\":0},\"type\":\"agent_event\"}\n")
            .await
            .unwrap();
        let SessionView::Unavailable(reason) = changed(&mut rx).await else {
            panic!("an incompatible stream must retire its last ready view");
        };
        assert!(reason.contains("unsupported_version"));
        tokio::select! {
            result = worker => assert_eq!(format!("{:#}", result.unwrap().unwrap_err()), reason),
            _ = listener.accept() => panic!("terminal protocol error triggered a reconnect"),
        }
    })
    .await;
}

#[tokio::test]
async fn incomplete_initial_reply_times_out_and_releases_its_socket() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let peer = async {
            let (request, mut stream) = accept(&listener).await;
            assert!(matches!(request, Request::Subscribe));
            stream.write_all(b"{\"version\":").await.unwrap();
            assert_eq!(stream.read(&mut [0u8; 1]).await.unwrap(), 0);
        };
        let (result, ()) = tokio::join!(client.subscribe(), peer);
        let reason = format!(
            "{:#}",
            result.err().expect("incomplete first reply must not hang")
        );
        assert!(reason.contains("timed out"));
    })
    .await;
}
