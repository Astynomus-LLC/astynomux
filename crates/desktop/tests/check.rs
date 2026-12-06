use std::{fs, path::Path, process::Command};

#[test]
fn headless_checks_report_all_independent_lines_and_never_apply() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let run = |p: &Path| {
        Command::new(env!("CARGO_BIN_EXE_astynomux"))
            .arg("--config")
            .arg(&config)
            .arg("check")
            .arg(p)
            .output()
            .unwrap()
    };
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins");
    for path in [
        "examples/agent-status.js",
        "examples/session-pulse.js",
        "examples/kanban.json",
        "examples/longest-waiting.js",
        "src/window_config/default.json",
    ] {
        let out = run(&plugins.join(path));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let layout = dir.path().join("desk.json");
    fs::write(&layout,"{\n\"version\":1, \"extra\":1,\n\"sidebar\":42,\n\"tabs\":\"top\",\n\"pane_grid\":{\"axis\":\"row\",\"order\":[\"grid\",\"panels\",\"browser\"],\n\"panes\":[\"missing.board\"]},\n\"panels\":[\"missing.panel\"]\n}").unwrap();
    let module = dir.path().join("editor.js");
    fs::write(&module,"// Direct and deferred calls must both be checked.\napi.missing.command();\napi.commands.register('test','Test',()=>api.exec.run([]));\nif (false) api.network.request({});").unwrap();
    for (file, expected) in [
        (
            &module,
            vec![(2, "missing.command"), (3, "exec"), (4, "network")],
        ),
        (
            &layout,
            vec![
                (2, "extra"),
                (3, "sidebar"),
                (6, "missing.board"),
                (7, "missing.panel"),
            ],
        ),
    ] {
        let out = run(file);
        assert!(!out.status.success());
        let errors = String::from_utf8(out.stderr).unwrap();
        for (line, name) in expected {
            assert!(errors.lines().any(|s| s.contains(&format!("{}:{line}:",file.display())) && s.contains(name)),"{errors}");
        }
    }
    fs::write(
        &module,
        "// Runtime trap: check compiles but cannot execute this.\nthrow Error('must not run');",
    )
    .unwrap();
    assert!(run(&module).status.success());
    assert!(!dir.path().join("plugin-host").exists());
}

#[test]
fn release_probe_reports_the_pin_without_opening_a_workspace() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("absent").join("daemon.toml");
    let out = Command::new(env!("CARGO_BIN_EXE_astynomux"))
        .arg("--config")
        .arg(&config)
        .arg("--release-info")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let info: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        info["bundled_core_version"],
        astynomux_core::RELEASE_VERSION
    );
    assert_eq!(
        info["protocol_major"],
        astynomux_core::protocol::VERSION.major
    );
    assert_eq!(
        info["protocol_minor"],
        astynomux_core::protocol::VERSION.minor
    );
    assert!(!config.parent().unwrap().exists());
}
