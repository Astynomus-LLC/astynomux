use std::{fs, sync::Arc};

use astynomux_client::{DaemonClient, DesktopPolicy, SessionInfo, SessionSnapshot};
use astynomux_core::transport::Listener;
use astynomux_plugins::Action;
use gpui::TestAppContext;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::oneshot,
};

use super::super::validation_interaction::{click, live_window, until};
use crate::SessionView;

#[gpui::test]
fn longest_waiting_palette_and_explicit_menu_focus_the_current_winner(cx: &mut TestAppContext) {
    // Keep the Unix socket name within sockaddr_un even on macOS.
    #[cfg(unix)]
    let dir = tempfile::Builder::new()
        .prefix("ax-")
        .tempdir_in("/tmp")
        .unwrap();
    #[cfg(not(unix))]
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Session pulse's public count is an observable barrier for each frame. Both
    // scripts see the same cut before it is published; no sleeps before a click.
    fs::create_dir_all(root.join("mods")).unwrap();
    fs::write(
        root.join("mods/meter.js"),
        include_str!("../../../../plugins/examples/session-pulse.js"),
    )
    .unwrap();
    let (shell, cx) = live_window(cx, root);
    let owner = "mod:longest-waiting";
    until(cx, "shipped sample discovered", |cx| {
        cx.update(|_, cx| shell.read(cx).plugins.snapshot.plugins.contains_key(owner))
    });
    let (clear, cleared) = oneshot::channel::<()>();
    let (_hold, held) = oneshot::channel::<()>();
    cx.update(|w, cx| shell.update(cx, |shell, cx| {
        let socket = root.join("ipc/s");
        let listener = {
            let _runtime = shell.io.enter();
            Listener::bind(&socket).unwrap()
        };
        shell.io.spawn(async move {
            let mut stream = BufReader::new(listener.accept().await.unwrap());
            let mut request = String::new();
            stream.read_line(&mut request).await.unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&request).unwrap()["type"], "subscribe");
            stream.get_mut().write_all(concat!(
                "{\"version\":{\"major\":1,\"minor\":2},\"type\":\"subscribed\",\"states\":[",
                r#"{"session":1,"pane":10,"previous":null,"state":"waiting_for_input","timestamp_ms":100,"source":"omp","confidence":"high"},"#,
                r#"{"session":2,"pane":20,"previous":null,"state":"waiting_for_input","timestamp_ms":99,"source":"omp","confidence":"high"}]}"#, "\n"
            ).as_bytes()).await.unwrap();
            if cleared.await.is_ok() {
                stream.get_mut().write_all(b"{\"version\":{\"major\":1,\"minor\":2},\"type\":\"agent_cleared\",\"session\":2,\"pane\":20}\n").await.unwrap();
                let _ = held.await;
            }
        });
        let service = shell.plugins.service.as_ref().unwrap();
        service.connect(DaemonClient::new(socket));
        for id in [owner, "mod:meter"] {
            service.send(Action::Enable(id.into())).unwrap();
        }
        // Terminal streams are separate from the subscription being exercised.
        shell.client = Some(DaemonClient::new(root.join("ipc/no-terminal")));
        shell.set_view(SessionView::Ready(Arc::new(SessionSnapshot {
            daemon_version: astynomux_client::VERSION,
            desktop_policy: Some(DesktopPolicy { enabled: shell.settings.native_ui(), shell_tsp: false }),
            sessions: [1, 2].map(|id| SessionInfo {
                id, name: format!("Session {id}"), pane: 10 * id, worktree: None,
                running: Some(true), settlement: Default::default(),
            }).into(),
            agents: Default::default(), pane_labels: Default::default(), pane_launches: Default::default(),
        })), w, cx);
    }));
    let wait_count = |cx: &mut gpui::VisualTestContext, count: &str| {
        until(cx, "observed subscribed waiting count", |cx| {
            cx.update(|_, cx| {
                shell
                    .read(cx)
                    .plugins
                    .snapshot
                    .plugins
                    .get("mod:meter")
                    .and_then(|p| p.ui.status.get("waiting"))
                    .is_some_and(|v| v.text == count)
            })
        });
    };
    let wait_focus = |cx: &mut gpui::VisualTestContext, id| {
        until(cx, "selected session", |cx| {
            cx.update(|_, cx| {
                shell
                    .read(cx)
                    .tabs
                    .active()
                    .is_some_and(|tab| tab.session == id)
            })
        });
    };
    wait_count(cx, "2");
    wait_focus(cx, 1);
    click(cx, "open-command-palette");
    cx.simulate_input("longest-waiting");
    assert!(
        cx.debug_bounds("palette-command:mod:longest-waiting.focus")
            .is_some()
    );
    cx.simulate_keystrokes("enter");
    wait_focus(cx, 2);
    clear.send(()).unwrap();
    wait_count(cx, "1");
    click(cx, "open-plugin-menu");
    click(cx, "command-menu:mod:longest-waiting.attention");
    click(cx, "menu-command:mod:longest-waiting.focus");
    wait_focus(cx, 1);
}
