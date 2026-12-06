use std::sync::Arc;

use astynomux_client::{DesktopPolicy, SessionSnapshot, SessionView};
use gpui::{Modifiers, TestAppContext};
use tokio::sync::{oneshot, watch};

use super::{SessionWindow, Settings};

#[gpui::test]
fn sidebar_click_opens_an_occluding_dialog_and_close_restores_workspace(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::load(Some(&dir.path().join("demo.toml"))).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (_available, client) = oneshot::channel();
    let (_updates, feed) = watch::channel(SessionView::Connecting);
    let (policy, _policy_rx) = watch::channel(true);
    let (view, cx) = cx.add_window_view(|w, cx| {
        let mut view = SessionWindow::new(
            Default::default(),
            feed,
            client,
            runtime.handle().clone(),
            settings,
            policy,
            w,
            cx,
        );
        view.set_view(
            SessionView::Ready(Arc::new(SessionSnapshot {
                daemon_version: astynomux_client::VERSION,
                desktop_policy: Some(DesktopPolicy {
                    enabled: true,
                    shell_tsp: false,
                }),
                sessions: Default::default(),
                agents: Default::default(),
                pane_labels: Default::default(),
                pane_launches: Default::default(),
            })),
            w,
            cx,
        );
        view
    });
    let settings = cx.debug_bounds("sidebar-settings").unwrap().center();
    for escape in [false, true] {
        cx.update(|_, cx| assert!(view.read(cx).settings_dialog.is_none()));
        cx.simulate_click(settings, Modifiers::none());
        let close = cx
            .debug_bounds("settings-close")
            .expect("Settings should render a clickable Close button");
        // Clicking the underlying sidebar cannot re-open or focus the workspace.
        cx.simulate_click(settings, Modifiers::none());
        cx.update(|w, cx| {
            let dialog = view.read(cx).settings_dialog.as_ref().unwrap();
            assert!(dialog.focus.is_focused(w) || dialog.focus.contains_focused(w, cx));
        });
        if escape {
            cx.simulate_keystrokes("escape");
        } else {
            cx.simulate_click(close.center(), Modifiers::none());
        }
        // GPUI 0.2.2 keeps debug_bounds entries on recycled frames; use
        // them for click coordinates, not to establish that a view is gone.
        cx.update(|_, cx| assert!(view.read(cx).settings_dialog.is_none()));
        assert_eq!(
            cx.debug_bounds("sidebar-settings").unwrap().center(),
            settings
        );
        cx.update(|w, cx| assert!(view.read(cx).focus.is_focused(w)));
    }
}
