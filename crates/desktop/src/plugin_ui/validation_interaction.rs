use std::{
    fs,
    path::Path,
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};

use astynomux_plugins::Action;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use tokio::{
    runtime::Runtime,
    sync::{oneshot, watch},
};

use crate::{OpenCommandPalette, SessionView, SessionWindow, settings::Settings, workspace};

const DEFAULT: &str = include_str!("../../../plugins/src/window_config/default.json");

pub(super) fn live_window<'a>(
    cx: &'a mut TestAppContext,
    config: &Path,
) -> (Entity<SessionWindow>, &'a mut VisualTestContext) {
    // GPUI releases the window/service after the test body returns. Its worker
    // must still have a live executor while it drains and drops its watch.
    static IO: LazyLock<Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap()
    });
    let settings = Settings::load(Some(&config.join("config.toml"))).unwrap();
    let (_, client) = oneshot::channel();
    let (_, feed) = watch::channel(SessionView::Connecting);
    let (policy, _) = watch::channel(true);
    cx.update(workspace::bind_actions);
    cx.add_window_view(|w, cx| {
        SessionWindow::new(
            Default::default(),
            feed,
            client,
            IO.handle().clone(),
            settings,
            policy,
            w,
            cx,
        )
    })
}

// The real worker and filesystem watcher are outside GPUI's executor. Advance
// frames until the observed state is painted, never assume a particular delay.
pub(super) fn until(
    cx: &mut VisualTestContext,
    label: &str,
    mut ready: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if ready(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "{label}");
        thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), Modifiers::none());
}

#[gpui::test]
fn palette_checks_external_file_and_reverts_refused_layout(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("profile");
    fs::create_dir_all(config.join("layouts")).unwrap();
    let layout = config.join("layouts/my-layout.json");
    let good = DEFAULT.replace("\"top\"", "\"bottom\"");
    fs::write(&layout, &good).unwrap();
    fs::write(config.join("window.json"), r#"{"layout":"my-layout"}"#).unwrap();
    let external = dir.path().join("Work in Progress.json");
    let broken = "{\n\"version\":1,\n\"tabs\":\"top\",\n\"badFirst\":0,\n\"badSecond\":0\n}";
    fs::write(&external, broken).unwrap();

    let (shell, cx) = live_window(cx, &config);
    until(cx, "initial custom layout", |cx| {
        cx.update(|_, cx| shell.read(cx).plugins.snapshot.window.active == "my-layout")
    });
    cx.update(|_, cx| {
        assert!(
            shell
                .read(cx)
                .plugins
                .snapshot
                .plugins
                .values()
                .all(|p| !p.loaded)
        )
    });
    let tabs = cx.debug_bounds("workspace-tabs").unwrap();
    assert!(tabs.top() > gpui::px(0.));
    click(cx, "open-command-palette");
    click(cx, "palette-command:Check");
    cx.simulate_input(&external.to_string_lossy());
    cx.simulate_keystrokes("enter");
    until(cx, "check reports both file errors", |cx| {
        cx.update(|_, cx| {
            shell
                .read(cx)
                .plugins
                .snapshot
                .feedback
                .as_deref()
                .is_some_and(|s| {
                    s.contains("Work in Progress.json")
                        && s.contains("badFirst")
                        && s.contains("badSecond")
                })
        })
    });
    assert!(cx.debug_bounds("check-result").is_some());
    cx.simulate_keystrokes("escape");
    fs::write(&layout, broken).unwrap();
    until(cx, "refused edit offers revert", |cx| {
        cx.debug_bounds("revert-file:0").is_some()
    });
    assert_eq!(cx.debug_bounds("workspace-tabs").unwrap(), tabs);
    assert!(cx.debug_bounds("validation-message:0").is_some());
    click(cx, "revert-file:0");
    until(cx, "revert restores working file and clears notice", |cx| {
        fs::read_to_string(&layout).is_ok_and(|contents| contents == good)
            && cx.update(|_, cx| shell.read(cx).plugins.snapshot.validation.is_empty())
    });
    assert_eq!(cx.debug_bounds("workspace-tabs").unwrap(), tabs);
}

#[gpui::test]
fn refused_mod_keeps_both_tiles_then_a_runtime_throw_stays_in_its_tile(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("mods")).unwrap();
    let path = root.join("mods/probe.js");
    let script = r#"let broken = false;
api.commands.register("break", "Break demo board", () => { broken = true; });
api.panes.registerRenderer("board", "Board", 1, () => {
    if (broken) throw Error("deliberate board fault");
    return {type:"text", text:"Ready"};
});
api.panes.register("other", "Sibling", {type:"status_chip", state:"working"});"#;
    fs::write(&path, script).unwrap();
    let (shell, cx) = live_window(cx, root);
    until(cx, "discovered mod", |cx| {
        cx.update(|_, cx| {
            shell
                .read(cx)
                .plugins
                .snapshot
                .plugins
                .contains_key("mod:probe")
        })
    });
    cx.update(|_, cx| {
        shell
            .read(cx)
            .plugins
            .service
            .as_ref()
            .unwrap()
            .send(Action::Enable("mod:probe".into()))
            .unwrap()
    });
    until(cx, "enabled mod", |cx| {
        cx.update(|_, cx| shell.read(cx).plugins.snapshot.plugins["mod:probe"].loaded)
    });
    let tiled = DEFAULT.replace(
        "\"axis\"",
        "\"panes\": [\"mod:probe.board\",\"mod:probe.other\"], \"axis\"",
    );
    fs::write(root.join("layouts/tiled.json"), tiled).unwrap();
    fs::write(root.join("window.json"), r#"{"layout":"tiled"}"#).unwrap();
    until(cx, "healthy tiled renderer", |cx| {
        cx.debug_bounds("pane-view:mod:probe:Board").is_some()
    });

    fs::write(&path, "api.panes.register(\n").unwrap();
    until(cx, "broken mod edit offers revert", |cx| {
        cx.debug_bounds("revert-file:0").is_some()
    });
    assert!(cx.debug_bounds("pane-view:mod:probe:Board").is_some());
    assert!(cx.debug_bounds("agent-chip:working").is_some());
    cx.update(|_, cx| assert!(shell.read(cx).plugins.issue().is_none()));
    // Refusing this mod must not hide a different discovery error.
    let inactive = root.join("layouts/inactive.json");
    fs::write(&inactive, "{").unwrap();
    until(cx, "unrelated configuration error remains visible", |cx| {
        cx.update(|_, cx| {
            shell
                .read(cx)
                .plugins
                .issue()
                .is_some_and(|(_, m)| m.contains("inactive.json"))
        })
    });
    click(cx, "revert-file:0");
    until(cx, "disk mod restored", |cx| {
        fs::read_to_string(&path).is_ok_and(|s| s == script)
            && cx.update(|_, cx| shell.read(cx).plugins.snapshot.validation.is_empty())
    });
    fs::remove_file(inactive).unwrap();
    cx.dispatch_action(OpenCommandPalette);
    cx.simulate_input("Break demo board");
    cx.simulate_keystrokes("enter");
    until(cx, "runtime error drawn", |cx| {
        cx.debug_bounds("pane-render-error").is_some()
    });
    let failed = cx.debug_bounds("pane-render-error").unwrap();
    let board = cx.debug_bounds("pane-view:mod:probe:Board").unwrap();
    let sibling = cx.debug_bounds("pane-view:mod:probe:Sibling").unwrap();
    assert!(board.contains(&failed.center()));
    assert!(!sibling.contains(&failed.center()));
    assert!(sibling.contains(&cx.debug_bounds("agent-chip:working").unwrap().center()));
    click(cx, "open-command-palette");
    assert!(cx.debug_bounds("palette-command:Check").is_some());
}
