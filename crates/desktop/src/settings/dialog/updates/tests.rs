use super::*;
use crate::{
    hosts::{Host, HostScope, Transport},
    settings::Settings,
};
use astynomux_client::{SessionView, SshHost};
use gpui::{Modifiers, TestAppContext, VisualTestContext, prelude::*};
use tokio::sync::{oneshot, watch};

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), Modifiers::none());
}

#[gpui::test]
fn remote_manual_check_reports_worker_failures_and_later_keeps_installed_app(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let settings = Settings::load(Some(&config)).unwrap();
    // A stopped executor deterministically rejects both workers *before* they
    // can do any I/O. This is also an actual UI failure path, not an HTTP mock.
    let io = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = io.handle().clone();
    io.shutdown_background();
    let (_available, client) = oneshot::channel();
    let (_updates, feed) = watch::channel(SessionView::Connecting);
    let (policy, _rx) = watch::channel(true);
    let (view, cx) = cx.add_window_view(|w, cx| {
        let scope = HostScope {
            host: Some(Host {
                ssh: SshHost {
                    name: "Build host".into(),
                    address: "invalid.example".into(),
                    identity: None,
                },
                transport: Transport::Ssh,
                relay: None,
            }),
            config: Some(config),
            ..Default::default()
        };
        let mut this = SessionWindow::new(scope, feed, client, handle, settings, policy, w, cx);
        this.show_settings(w, cx);
        this
    });
    click(cx, "settings-section:Updates");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let d = view.read(cx).settings_dialog.as_ref().unwrap();
        assert!(d.section == Section::Updates);
        assert!(d.updates.ticket.is_none() && d.updates.daemon.is_none());
        for p in [Product::Desktop, Product::Core] {
            assert!(d.updates.row(p).unwrap().latest.is_none());
        }
    });
    click(cx, "check-updates");
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |this, cx| {
            let page = &mut this.settings_dialog.as_mut().unwrap().updates;
            assert!(page.ticket.is_none());
            for product in [Product::Core, Product::Desktop] {
                assert!(
                    page.row(product)
                        .unwrap()
                        .latest
                        .as_ref()
                        .unwrap()
                        .as_ref()
                        .unwrap_err()
                        .contains("Release check stopped")
                );
                assert!(page.install_offer(product).unwrap().is_none());
            }
            // A selected local desktop remains restartable despite a catalog error.
            // There is no local daemon target when inspecting this remote workspace.
            page.desktop.as_mut().unwrap().disk = Some(Ok(Disk {
                bundled: APP_VERSION.into(),
                selected: "99.0.0".into(),
                next_core: None,
            }));
            assert!(page.core_target().unwrap().is_none());
            cx.notify();
        })
    });
    cx.run_until_parked();
    click(cx, "defer-restart");
    cx.update(|_, cx| {
        let page = &view.read(cx).settings_dialog.as_ref().unwrap().updates;
        assert!(page.deferred && page.app_restart());
        assert!(matches!(page.decision, Decision::None));
    });
    click(cx, "review-restart");
    cx.update(|_, cx| {
        let page = &view.read(cx).settings_dialog.as_ref().unwrap().updates;
        assert!(!page.deferred && page.app_restart());
        assert!(page.core_target().unwrap().is_none());
    });
}

#[test]
fn a_late_report_cannot_replace_the_current_host_check() {
    let old = Arc::new(());
    let current = Arc::new(());
    let mut page = Updates {
        ticket: Some(current.clone()),
        ..Default::default()
    };
    let report =
        |page: &mut Updates| page.daemon = Some(Ok(Daemon::Remote("0.2.0".into(), VERSION)));
    assert!(!page.accept(&old, report));
    assert!(page.daemon.is_none());
    assert!(page.accept(&current, report));
    assert!(matches!(page.daemon, Some(Ok(Daemon::Remote(_, _)))));
}

#[gpui::test]
fn staged_desktop_bundle_uses_live_work_confirmation_and_cannot_force_after_identity_failure(
    cx: &mut TestAppContext,
) {
    // Use a private unused endpoint; this test neither runs a core nor has the
    // private evidence necessary to stop one, even if display fields are stale.
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap()
    };
    #[cfg(not(unix))]
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        "daemon_binary='other'\nsocket_path='unused'\ndata_dir='private'\n",
    )
    .unwrap();
    let settings = Settings::load(Some(&config)).unwrap();
    let io = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut observed = io.block_on(inspect_local_core(Some(&config))).unwrap();
    assert_eq!(observed.management, CoreManagement::Unmanaged);
    observed.management = CoreManagement::Managed;
    observed.release = Some("0.1.0".into());
    observed.active_sessions = Some(1);
    observed.active_names = vec!["build".into()];
    let (_available, client) = oneshot::channel();
    let (_updates, feed) = watch::channel(SessionView::Connecting);
    let (policy, _rx) = watch::channel(true);
    let (view, cx) = cx.add_window_view(|w, cx| {
        let scope = HostScope {
            config: Some(config),
            ..Default::default()
        };
        let mut this = SessionWindow::new(
            scope,
            feed,
            client,
            io.handle().clone(),
            settings,
            policy,
            w,
            cx,
        );
        this.show_settings(w, cx);
        let dialog = this.settings_dialog.as_mut().unwrap();
        dialog.section = Section::Updates;
        dialog.updates.daemon = Some(Ok(Daemon::Local(observed.clone())));
        dialog.updates.desktop = Some(Row {
            latest: None,
            disk: Some(Ok(Disk {
                bundled: APP_VERSION.into(),
                selected: "2.0.0".into(),
                next_core: None,
            })),
        });
        dialog.updates.core = Some(Row {
            latest: None,
            disk: Some(Ok(Disk {
                bundled: "0.1.0".into(),
                selected: "0.1.0".into(),
                next_core: Some(info("1.3.0").unwrap()),
            })),
        });
        this
    });
    assert!(cx.debug_bounds("restart-desktop").is_some());
    click(cx, "restart-both");
    cx.update(|_, cx| {
        let dialog = view.read(cx).settings_dialog.as_ref().unwrap();
        let Decision::Confirm(request) = &dialog.updates.decision else {
            panic!("live work needs consent")
        };
        assert_eq!(request.expected, "1.3.0");
        assert_eq!(request.observed.active_names, ["build"]);
        assert!(!dialog.saving);
    });
    click(cx, "confirm-restart");
    io.block_on(tokio::task::yield_now());
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |this, cx| {
            let dialog = this.settings_dialog.as_mut().unwrap();
            assert!(!dialog.saving);
            assert!(
                dialog
                    .feedback
                    .as_ref()
                    .unwrap()
                    .as_ref()
                    .unwrap_err()
                    .contains("unmanaged")
            );
            assert!(matches!(dialog.updates.decision, Decision::None));
            assert!(dialog.updates.core_target().unwrap().is_none());
            // Only the backend's typed timeout unlocks the separate force action.
            let request = Restart {
                observed,
                expected: "1.3.0".into(),
            };
            dialog.updates.restart_failure(
                request,
                RestartMode::Graceful,
                &GracefulStopTimedOut.into(),
            );
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("force-core").is_some());
    click(cx, "defer-restart");
    cx.update(|_, cx| {
        let dialog = view.read(cx).settings_dialog.as_ref().unwrap();
        assert!(matches!(dialog.updates.decision, Decision::None));
        assert!(dialog.updates.deferred && !dialog.saving);
    });
    cx.update(|_, cx| {
        view.update(cx, |this, _| {
            let page = &mut this.settings_dialog.as_mut().unwrap().updates;
            page.restart_failed = false;
            let core = page
                .core
                .as_mut()
                .unwrap()
                .disk
                .as_mut()
                .unwrap()
                .as_mut()
                .unwrap();
            core.next_core.as_mut().unwrap().protocol_major += 1;
            assert!(
                page.core_target()
                    .unwrap_err()
                    .to_string()
                    .contains("restart the desktop only")
            );
            assert!(page.app_restart());
        })
    });
    io.shutdown_background();
}
