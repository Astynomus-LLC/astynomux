use super::*;
use astynomux_client::{
    AgentEvent, AgentState::*, Confidence, PaneLaunch, SessionInfo, Settlement, SettlementUndo,
};

fn snapshot(ids: &[u64]) -> SessionSnapshot {
    SessionSnapshot {
        daemon_version: astynomux_client::VERSION,
        desktop_policy: None,
        sessions: ids
            .iter()
            .map(|&id| SessionInfo {
                id,
                pane: id + 1,
                name: format!("session-{id}"),
                running: Some(true),
                worktree: None,
                settlement: Settlement::default(),
            })
            .collect(),
        agents: Arc::default(),
        pane_labels: Arc::default(),
        pane_launches: Arc::default(),
    }
}

fn observe(s: &mut SessionSnapshot, session: u64, pane: u64, state: AgentState, source: &str) {
    let agents = Arc::make_mut(&mut s.agents);
    agents.insert(
        (session, pane),
        Arc::new(AgentEvent {
            session,
            pane,
            state,
            source: source.into(),
            previous: agents.get(&(session, pane)).map(|e| e.state),
            timestamp_ms: 7,
            confidence: if source == "screen" {
                Confidence::Low
            } else {
                Confidence::High
            },
            detail: None,
        }),
    );
}

fn visible(s: &SessionSnapshot) -> Vec<(u64, u64, Option<AgentState>)> {
    entries(s)
        .into_iter()
        .map(|r| (r.session, r.pane, r.state))
        .collect()
}

#[test]
fn attention_promotes_and_drops_back_without_changing_equal_rank_roster_order() {
    let mut s = snapshot(&[11, 21, 31, 41, 51, 61]);
    observe(&mut s, 61, 62, Blocked, "claude");
    observe(&mut s, 51, 52, Error, "opencode");
    observe(&mut s, 11, 12, Working, "codex");
    observe(&mut s, 21, 22, Done, "pi");
    let order = |s: &SessionSnapshot| entries(s).iter().map(|r| r.session).collect::<Vec<_>>();
    for (state, expected) in [
        (Working, [11, 31, 51, 61, 21, 41]),
        (WaitingForInput, [31, 11, 51, 61, 21, 41]),
        (Working, [11, 31, 51, 61, 21, 41]),
        (Done, [11, 51, 61, 21, 31, 41]),
    ] {
        observe(&mut s, 31, 32, state, "pi");
        assert_eq!(order(&s), expected);
        assert_eq!(
            entries(&s).iter().find(|r| r.session == 31).unwrap().state,
            Some(state)
        );
    }
    observe(&mut s, 21, 22, WaitingForInput, "pi");
    assert_eq!(order(&s), [21, 11, 51, 61, 31, 41]);
    Arc::make_mut(&mut s.agents).remove(&(21, 22));
    assert_eq!(order(&s), [11, 51, 61, 31, 21, 41]);
    assert_eq!(visible(&s)[4], (21, 22, None));
}

#[test]
fn one_split_session_routes_to_the_displayed_agent_not_the_daemon_focus() {
    let mut s = snapshot(&[1]); // daemon focus: 2
    Arc::make_mut(&mut s.pane_labels).insert((1, 2), "Shell".into());
    observe(&mut s, 1, 2, Working, "screen");
    observe(&mut s, 1, 3, WaitingForInput, "pi");
    observe(&mut s, 1, 4, WaitingForInput, "codex");
    // An early event from a session not yet discovered is not a nameless row.
    observe(&mut s, 5, 6, WaitingForInput, "other-native-source");
    assert_eq!(visible(&s), [(1, 3, Some(WaitingForInput))]);
    assert_eq!(entries(&s)[0].harness(&s), "pi");
    observe(&mut s, 1, 3, Done, "pi");
    assert_eq!(visible(&s), [(1, 4, Some(WaitingForInput))]);
    assert_eq!(entries(&s)[0].harness(&s), "codex");
    observe(&mut s, 1, 4, Working, "codex");
    assert_eq!(visible(&s), [(1, 2, Some(Working))]);
    assert_eq!(entries(&s)[0].harness(&s), "Shell");
    s.agents = Arc::default(); // fresh subscription after a daemon restart
    assert_eq!(visible(&s), [(1, 2, None)]);
    assert_eq!(entries(&s)[0].harness(&s), "Shell");
}

fn launch(s: &mut SessionSnapshot, session: u64, pane: u64, dir: &str, time: u64, agent: bool) {
    Arc::make_mut(&mut s.pane_launches).insert(
        (session, pane),
        PaneLaunch {
            cwd: dir.into(),
            created_at_ms: time,
            configured_agent: agent,
        },
    );
}

#[test]
fn spaces_group_by_full_directory_and_route_to_a_real_session() {
    let mut s = snapshot(&[7, 2, 4, 9, 12]);
    Arc::make_mut(&mut s.sessions)[0].worktree = Some("/a/review".into());
    launch(&mut s, 7, 8, "/elsewhere", 100, true);
    launch(&mut s, 2, 3, "/a/review", 101, false);
    launch(&mut s, 4, 5, "/b/review", 102, true);
    // A waiting split has its own path; it does not move the whole space.
    launch(&mut s, 2, 6, "/b/review", 103, true);
    observe(&mut s, 2, 6, WaitingForInput, "pi");
    let row = entries(&s)[0];
    assert_eq!(
        directory(&s, row.index, row.pane),
        Some(Path::new("/b/review"))
    );
    let spaces = Spaces::from_snapshot(&s);
    // Two missing directories are not proof that the sessions share a space.
    assert_eq!(spaces.first, [0, 2, 3, 4]);
    assert_eq!(spaces.representative(0, None), (0, false));
    assert_eq!(spaces.representative(0, Some(2)), (1, true));
    assert_eq!(spaces.representative(1, Some(2)), (2, false));
}

#[test]
fn counts_distinguish_quiet_agents_from_unclassified_terminals() {
    let mut s = snapshot(&[1, 4, 7]);
    launch(&mut s, 1, 2, "/", 1, true); // configured and classified
    launch(&mut s, 1, 3, "/", 2, true); // quiet split
    launch(&mut s, 4, 5, "/", 3, false); // name alone does not prove an agent
    Arc::make_mut(&mut s.pane_labels).insert((4, 5), "pi".into());
    observe(&mut s, 1, 2, Done, "pi");
    observe(&mut s, 7, 8, Working, "screen");
    observe(&mut s, 9, 10, WaitingForInput, "pi"); // unlisted session
    launch(&mut s, 9, 11, "/", 4, true);
    assert_eq!(agent_counts(&s).panes, 3);
    assert_eq!(agent_counts(&s).idle_sessions, 0); // quiet split of an observed session
    assert_eq!(Groups::from_rows(&entries(&s)).count(Group::Unreported), 1);
    Arc::make_mut(&mut s.agents).remove(&(7, 8));
    assert_eq!(agent_counts(&s).panes, 2);
    assert_eq!(Groups::from_rows(&entries(&s)).count(Group::Unreported), 2);
    s.sessions = Arc::from(&s.sessions[1..]);
    assert_eq!(agent_counts(&s).panes, 0);
    assert_eq!(Groups::from_rows(&entries(&s)).count(Group::Unreported), 2);
    launch(&mut s, 7, 8, "/", 5, true);
    launch(&mut s, 7, 9, "/", 6, true);
    let counts = agent_counts(&s);
    assert_eq!(counts.panes, 2);
    assert_eq!(counts.idle_sessions, 1); // the two quiet agents share one row
    assert_eq!(
        Groups::from_rows(&entries(&s)).count(Group::Unreported) - counts.idle_sessions,
        1
    );
}

#[test]
fn relative_age_repaints_at_its_own_boundary_and_never_invents_missing_time() {
    let stamp = 1_234;
    for (elapsed, expected, next) in [
        (0, "<1m", MINUTE_MS),
        (MINUTE_MS - 1, "<1m", MINUTE_MS),
        (MINUTE_MS, "1m", 2 * MINUTE_MS),
        (HOUR_MS - 1, "59m", HOUR_MS),
        (HOUR_MS, "1h", 2 * HOUR_MS),
        (DAY_MS - 1, "23h", DAY_MS),
        (DAY_MS, "1d", 2 * DAY_MS),
    ] {
        let (text, repaint) = age(Some(stamp), stamp + elapsed);
        assert_eq!(text.as_deref(), Some(expected));
        assert_eq!(repaint, Some(stamp + next));
    }
    assert_eq!(age(None, stamp), (None, None));
    assert_eq!(age(Some(stamp), stamp - 1), (None, Some(stamp)));
}

#[test]
fn clearing_or_retargeting_a_row_drops_the_old_event_age() {
    let mut s = snapshot(&[1]);
    launch(&mut s, 1, 2, "/root", 500, false);
    let timestamp = |s: &SessionSnapshot| entries(s)[0].timestamp(s);
    assert_eq!(timestamp(&s), Some(500));
    observe(&mut s, 1, 3, WaitingForInput, "pi");
    assert_eq!(timestamp(&s), Some(7));
    Arc::make_mut(&mut s.agents).remove(&(1, 3));
    assert_eq!(timestamp(&s), Some(500));
    Arc::make_mut(&mut s.sessions)[0].pane = 4;
    assert_eq!(timestamp(&s), None);
}

#[test]
fn settling_excludes_old_attention_and_spaces_and_waking_restores_active_order() {
    let mut s = snapshot(&[11, 21, 31, 41, 51, 61]);
    launch(&mut s, 11, 12, "/shared", 1, true);
    launch(&mut s, 21, 22, "/shared", 2, true);
    observe(&mut s, 11, 12, WaitingForInput, "pi");
    observe(&mut s, 31, 32, WaitingForInput, "pi");
    observe(&mut s, 41, 42, Working, "codex");
    observe(&mut s, 51, 52, Done, "codex");
    let sessions = Arc::make_mut(&mut s.sessions);
    sessions[0].settlement.settled_at_ms = Some(20);
    sessions[3].settlement.pinned = true;
    sessions[4].settlement.reactivated_at_ms = Some(12);
    sessions[5].settlement.settled_at_ms = Some(30);

    let ids = |slice: &[Entry]| slice.iter().map(|r| r.session).collect::<Vec<_>>();
    let rows = entries(&s);
    let groups = Groups::from_rows(&rows);
    let (active, settled) = rows.split_at(groups.active_len());
    assert_eq!(ids(active), [41, 51, 31, 21]);
    assert_eq!(ids(settled), [61, 11]);
    assert_eq!(groups.count(Group::Pinned), 1);
    assert_eq!(groups.count(Group::Waiting), 1);
    assert_eq!(agent_counts(&s).panes, 4);
    assert_eq!(
        Spaces::from_snapshot(&s).representative(0, Some(11)),
        (1, false)
    );

    let sessions = Arc::make_mut(&mut s.sessions);
    sessions[0].settlement = Settlement {
        reactivated_at_ms: Some(35),
        ..Default::default()
    };
    sessions[3].settlement = Settlement {
        settled_at_ms: Some(40),
        ..Default::default()
    };
    let rows = entries(&s);
    let groups = Groups::from_rows(&rows);
    let (active, settled) = rows.split_at(groups.active_len());
    assert_eq!(ids(active), [11, 51, 31, 21]);
    assert_eq!(ids(settled), [41, 61]);
    assert_eq!(groups.count(Group::Pinned), 0);
    assert_eq!(
        Spaces::from_snapshot(&s).representative(0, Some(11)),
        (0, true)
    );
}

#[test]
fn undo_uses_the_roster_token_and_its_absolute_deadline_in_either_section() {
    let mut state = Settlement {
        settled_at_ms: Some(1_000),
        undo: Some(SettlementUndo {
            token: 7,
            expires_at_ms: 6_000,
        }),
        ..Default::default()
    };
    let offer = settlement::unexpired_undo;
    assert_eq!(offer(state, 5_999).map(|undo| undo.token), Some(7));
    assert_eq!(offer(state, 6_000), None);
    state.settled_at_ms = None;
    state.reactivated_at_ms = Some(5_999);
    state.undo = Some(SettlementUndo {
        token: 8,
        expires_at_ms: 10_999,
    });
    assert_eq!(offer(state, 6_000).map(|undo| undo.token), Some(8));
    assert_eq!(offer(state, 10_999), None);
}

#[test]
fn override_click_targets_the_named_session_even_after_a_roster_refresh() {
    use astynomux_client::SessionView;
    use settlement::needs_override;

    let mut cut = snapshot(&[21, 11]);
    let sessions = Arc::make_mut(&mut cut.sessions);
    // A settled session keeps its preference for later, and a pin is not an opt-out.
    sessions[0].settlement.pinned = true;
    sessions[1].settlement.settled_at_ms = Some(20);
    sessions[1].settlement.auto_settle_disabled = true;
    let view = SessionView::Ready(Arc::new(cut));
    assert!(!needs_override(&view, 11, true).unwrap());
    assert!(needs_override(&view, 11, false).unwrap());
    assert!(needs_override(&view, 21, true).unwrap());
    assert!(needs_override(&view, 31, true).is_err());
    assert!(needs_override(&SessionView::Connecting, 21, true).is_err());
}

#[test]
fn overview_counts_sessions_not_panes_and_does_not_invent_activity() {
    use overview::Status;

    let mut cut = snapshot(&[1, 4, 7, 10, 13, 16]);
    observe(&mut cut, 1, 2, Working, "pi");
    observe(&mut cut, 1, 3, WaitingForInput, "codex");
    launch(&mut cut, 4, 5, "/", 1, false);
    launch(&mut cut, 4, 6, "/", 1, true); // quiet agent in a nonfocused split
    launch(&mut cut, 7, 8, "/", 1, false);
    observe(&mut cut, 10, 11, Working, "pi");
    observe(&mut cut, 13, 14, WaitingForInput, "pi");
    let sessions = Arc::make_mut(&mut cut.sessions);
    sessions[2].running = None; // older daemon: unknown does not mean stopped
    sessions[3].running = Some(false);
    sessions[4].settlement.settled_at_ms = Some(5);
    sessions[5].running = Some(false);
    observe(&mut cut, 20, 21, Blocked, "pi"); // not in this roster

    let rows = entries(&cut);
    let counts = overview::status_counts(&cut, &rows);
    assert_eq!(counts[Status::Waiting as usize], 1);
    assert_eq!(counts[Status::Idle as usize], 1);
    assert_eq!(counts[Status::Unclassified as usize], 1);
    assert_eq!(counts[Status::Stopped as usize], 2);
    assert_eq!(counts[Status::Settled as usize], 1);
    assert_eq!(counts.iter().sum::<usize>(), 6);
}
