use std::{fs, sync::Arc};

use anyhow::Result;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{
    disk::{Asset, Kind},
    *,
};
use crate::validation::layout::{self, Providers};

#[test]
fn reload_commits_only_a_complete_selected_layout() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    let mut files = ConfigFiles::open(root)?;
    files.set_layout_providers(Providers {
        panes: ["agent-status.board".into(), "mod:notes.today".into()].into(),
        panels: ["package.summary".into(), "mod:helper.watch".into()].into(),
        ..Default::default()
    });
    files.clone_layout("default", "desk")?;
    files.select_layout("desk")?;
    let mut doc = WindowLayout::default();
    doc.sidebar = Side::Right;
    doc.tabs = TabEdge::Bottom;
    doc.pane_grid = PaneGrid {
        axis: Flow::Column,
        order: [Slot::Browser, Slot::Panels, Slot::Grid],
        agent_board: AgentBoard::Below,
        panes: vec!["agent-status.board".into(), "mod:notes.today".into()],
    };
    doc.panels = vec![
        "package.summary".into(),
        "mod:helper.watch".into(),
        "*".into(),
    ];
    let path = root.join("layouts/desk.json");
    fs::write(&path, serde_json::to_vec(&doc)?)?;
    assert!(files.refresh_layouts().is_empty());
    assert_eq!(files.layouts().layout, doc);
    files.clone_layout("default", "other")?;
    assert!(files.refresh_layouts().is_empty());
    let cut = files.layouts();
    assert!(cut.names.iter().any(|name| name == "desk"));
    assert!(cut.names.iter().any(|name| name == "other"));
    assert_eq!(cut.active, "desk");
    assert_eq!(cut.layout, doc);

    fs::write(&path, "{\"sidebar\":")?;
    assert!(
        files
            .refresh_layouts()
            .iter()
            .any(|p| p.contains("layouts/desk.json") && p.contains("keeping last working"))
    );
    assert!(Arc::ptr_eq(&cut, &files.layouts()));
    // Selection through the desktop does not persist an invalid choice.
    let selector = root.join("window.json");
    let last_selector = fs::read(&selector)?;
    assert!(files.select_layout("desk").is_err());
    assert_eq!(fs::read(&selector)?, last_selector);
    fs::remove_file(&path)?;
    assert!(
        files
            .refresh_layouts()
            .join(" ")
            .contains("layouts/desk.json")
    );
    for body in [
        "not JSON",
        "{\"layout\":\"../outside\"}",
        "{\"layout\":\"unknown\"}",
    ] {
        fs::write(&selector, body)?;
        assert!(files.refresh_layouts().join(" ").contains("window.json"));
        assert!(Arc::ptr_eq(&cut, &files.layouts()));
    }
    fs::remove_file(&selector)?;
    assert!(files.refresh_layouts().join(" ").contains("window.json"));
    assert!(Arc::ptr_eq(&cut, &files.layouts()));
    fs::write(&selector, "{\"layout\":\"other\"}")?;
    assert!(files.refresh_layouts().is_empty());
    assert_eq!(files.layouts().active, "other");
    assert!(!files.layouts().names.iter().any(|name| name == "desk"));
    assert_eq!(files.layouts().layout, WindowLayout::default());
    Ok(())
}

#[test]
fn malformed_startup_selector_is_left_for_repair() -> Result<()> {
    let tmp = TempDir::new()?;
    let path = tmp.path().join("window.json");
    fs::write(&path, "partial save")?;
    let mut files = ConfigFiles::open(tmp.path())?;
    let problems = files.refresh_layouts().join(" ");
    assert!(
        problems.contains("window.json:1:") && problems.contains("using shipped default layout")
    );
    assert_eq!(files.layouts().layout, WindowLayout::default());
    assert_eq!(fs::read_to_string(&path)?, "partial save");
    files.clone_layout("default", "mine")?;
    files.select_layout("mine")?;
    assert!(files.refresh_layouts().is_empty());
    drop(files);
    let mut restarted = ConfigFiles::open(tmp.path())?;
    assert!(restarted.refresh_layouts().is_empty());
    assert_eq!(restarted.layouts().active, "mine");
    Ok(())
}

#[test]
fn shipped_layout_and_mod_never_take_bytes_from_an_edited_copy() -> Result<()> {
    const RELEASE: &[Asset] = &[
        Asset(Kind::Layout, "default", DEFAULT_JSON),
        Asset(Kind::Mod, "fixture", "/* trusted fixture */\n"),
    ];
    let tmp = TempDir::new()?;
    let root = tmp.path();
    let mut files = ConfigFiles::with_assets(root, RELEASE)?;
    let altered_layout = DEFAULT_JSON.replace("\"left\"", "\"right\"");
    fs::write(root.join("layouts/default.json"), &altered_layout)?;
    fs::write(root.join("mods/fixture.js"), "/* untrusted edit */")?;
    for run in 0..2 {
        if run == 1 {
            files = ConfigFiles::with_assets(root, RELEASE)?;
        }
        assert!(
            files
                .refresh_layouts()
                .join(" ")
                .contains("default.json:3: refused edit")
        );
        assert_eq!(files.layouts().layout.sidebar, Side::Left);
        assert!(files.select_layout("default").is_err());
        let mods = files.scan_mods()?;
        let err = mods.files["fixture"].as_ref().unwrap_err();
        assert!(err.to_string().contains("mods/fixture.js:1: refused edit"));
        assert_eq!(
            fs::read_to_string(root.join("layouts/default.json"))?,
            altered_layout
        );
    }
    files.clone_layout("default", "clone")?;
    files.clone_mod("fixture", "clone")?;
    assert_eq!(
        fs::read_to_string(root.join("layouts/clone.json"))?,
        DEFAULT_JSON
    );
    assert_eq!(
        fs::read_to_string(root.join("mods/clone.js"))?,
        RELEASE[1].2
    );
    for bad in ["../escape", "../mods/escape", "aux", "lpt9", "HasCaps"] {
        assert!(files.clone_layout("default", bad).is_err());
        assert!(files.clone_mod(bad, "another").is_err());
    }
    assert!(files.clone_mod("clone", "fixture").is_err());
    fs::write(root.join("mods/clone.js"), "my work")?;
    assert!(files.clone_mod("fixture", "clone").is_err());
    assert_eq!(fs::read_to_string(root.join("mods/clone.js"))?, "my work");
    fs::write(root.join("layouts/default.json"), DEFAULT_JSON)?;
    assert!(files.refresh_layouts().is_empty());
    Ok(())
}

#[test]
fn release_update_replaces_only_untouched_shipped_files() -> Result<()> {
    const OLD: &[Asset] = &[
        Asset(Kind::Layout, "default", DEFAULT_JSON),
        Asset(Kind::Mod, "untouched", "old"),
        Asset(Kind::Mod, "modified", "old"),
    ];
    const NEW: &[Asset] = &[
        Asset(Kind::Layout, "default", DEFAULT_JSON),
        Asset(Kind::Mod, "untouched", "new"),
        Asset(Kind::Mod, "modified", "new"),
    ];
    let tmp = TempDir::new()?;
    let root = tmp.path();
    ConfigFiles::with_assets(root, OLD)?.clone_mod("untouched", "personal")?;
    fs::write(root.join("mods/modified.js"), "authored bytes")?;
    let newer = ConfigFiles::with_assets(root, NEW)?;
    let mods = newer.scan_mods()?;
    assert_eq!(mods.files["untouched"].as_ref().unwrap(), "new");
    assert_eq!(mods.files["personal"].as_ref().unwrap(), "old");
    assert!(mods.files["modified"].is_err());
    assert_eq!(fs::read_to_string(root.join("mods/untouched.js"))?, "new");
    assert_eq!(
        fs::read_to_string(root.join("mods/modified.js"))?,
        "authored bytes"
    );
    newer.clone_mod("modified", "latest")?;
    assert_eq!(fs::read_to_string(root.join("mods/latest.js"))?, "new");
    Ok(())
}

#[test]
fn mod_scan_distinguishes_a_broken_present_file_from_removal() -> Result<()> {
    let tmp = TempDir::new()?;
    let files = ConfigFiles::open(tmp.path())?;
    let mods = tmp.path().join("mods");
    fs::write(mods.join("readable.js"), "/* ok */")?;
    fs::write(mods.join("broken.js"), [0xfe])?;
    fs::write(mods.join("large.js"), vec![b'a'; 256 * 1024 + 1])?;
    let scan = files.scan_mods()?;
    assert_eq!(scan.files["readable"].as_ref().unwrap(), "/* ok */");
    assert!(format!("{:#}", scan.files["broken"].as_ref().unwrap_err()).contains("mods/broken.js"));
    assert!(format!("{:#}", scan.files["large"].as_ref().unwrap_err()).contains("exceeds"));
    fs::remove_file(mods.join("broken.js"))?;
    assert!(!files.scan_mods()?.files.contains_key("broken"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn clones_and_scans_never_follow_replaced_directories_or_file_links() -> Result<()> {
    use std::os::unix::fs::symlink;
    let tmp = TempDir::new()?;
    let root = tmp.path();
    let external = TempDir::new()?;
    let target = external.path().join("outside.js");
    fs::write(&target, "outside")?;
    let mut files = ConfigFiles::open(root)?;
    symlink(&target, root.join("mods/linked.js"))?;
    fs::hard_link(&target, root.join("mods/shared.js"))?;
    fs::write(root.join("mods/regular.js"), "inside")?;
    for name in ["linked", "shared"] {
        assert!(files.clone_mod(name, "copy").is_err());
        assert!(files.clone_mod("regular", name).is_err());
        assert!(files.scan_mods()?.files[name].is_err());
    }
    assert_eq!(fs::read_to_string(&target)?, "outside");
    files.clone_layout("default", "desk")?;
    files.select_layout("desk")?;
    let cut = files.layouts();
    fs::rename(root.join("layouts"), root.join("old"))?;
    symlink(external.path(), root.join("layouts"))?;
    assert!(files.refresh_layouts().join(" ").contains("layouts"));
    assert!(Arc::ptr_eq(&cut, &files.layouts()));
    assert!(files.revert_layout().is_err());
    assert!(!external.path().join("desk.json").exists());
    assert!(files.clone_layout("default", "redirected").is_err());
    assert!(!external.path().join("redirected.json").exists());
    fs::remove_file(root.join("layouts"))?;
    fs::create_dir(root.join("layouts"))?;
    for shipped in &cut.shipped {
        let file = format!("{shipped}.json");
        fs::copy(
            root.join("old").join(&file),
            root.join("layouts").join(file),
        )?;
    }
    let doc = DEFAULT_JSON.replace("\"top\"", "\"bottom\"");
    fs::write(root.join("layouts/desk.json"), doc)?;
    assert!(files.refresh_layouts().is_empty());
    assert_eq!(files.layouts().layout.tabs, TabEdge::Bottom);
    Ok(())
}

#[test]
fn generated_schema_and_reader_agree_on_v1_structure_and_panel_selectors() -> Result<()> {
    let tmp = TempDir::new()?;
    let _files = ConfigFiles::open(tmp.path())?;
    let schema: Value =
        serde_json::from_slice(&fs::read(tmp.path().join("layout-v1.schema.json"))?)?;
    let props = &schema["properties"];
    let order = &schema["$defs"]["PaneGrid"]["properties"]["order"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(props["version"]["const"], 1);
    assert_eq!(order["minItems"], 3);
    assert_eq!(order["maxItems"], 3);
    assert_eq!(order["uniqueItems"], true);
    assert_eq!(props["panels"]["uniqueItems"], true);
    assert_eq!(props["panels"]["maxItems"], MAX_PANELS);
    let tiles = &schema["$defs"]["PaneGrid"]["properties"]["panes"];
    assert_eq!(tiles["maxItems"], MAX_PANE_TILES);
    assert_eq!(tiles["uniqueItems"], true);
    assert_eq!(tiles["items"], props["panels"]["items"]["anyOf"][1]);
    let original: Value = serde_json::from_str(DEFAULT_JSON)?;
    let mut doc = original.clone();
    for (key, bad) in [
        ("extra", json!(true)),
        ("version", json!(2)),
        ("tabs", json!("left")),
        ("sidebar", json!({"left":null})),
        ("pane_grid", json!(["row", ["grid", "panels", "browser"]])),
        (
            "pane_grid",
            json!({"axis":"row","order":[{"grid":null},"panels","browser"]}),
        ),
        ("panels", json!(["*", "*"])),
        (
            "panels",
            json!(
                (0..=MAX_PANELS)
                    .map(|i| format!("mod:user.p{i}"))
                    .collect::<Vec<_>>()
            ),
        ),
        (
            "pane_grid",
            json!({"axis":"row","order":["grid","panels","panels"]}),
        ),
        (
            "pane_grid",
            json!({"axis":"row","order":["browser","grid"]}),
        ),
        (
            "pane_grid",
            json!({"axis":"row","order":["browser","grid","panels"],"extra":0}),
        ),
        (
            "pane_grid",
            json!({"axis":"row","order":["grid","panels","browser"],"agent_board":"sideways"}),
        ),
    ] {
        doc[key] = bad;
        assert!(
            serde_json::from_value::<WindowLayout>(doc.clone()).is_err(),
            "{doc}"
        );
        doc = original.clone();
    }
    for bad in [
        json!(["*"]),
        json!(["unqualified"]),
        json!(["agent-status.board", "agent-status.board"]),
        json!(
            (0..=MAX_PANE_TILES)
                .map(|i| format!("pkg.p{i}"))
                .collect::<Vec<_>>()
        ),
    ] {
        doc["pane_grid"]["panes"] = bad;
        assert!(
            serde_json::from_value::<WindowLayout>(doc.clone()).is_err(),
            "{doc}"
        );
    }
    doc = original.clone();
    assert!(
        parse_document::<WindowLayout>(
            r#"[1,"left","top",{"axis":"row","order":["grid","panels","browser"]},[]]"#
        )
        .is_err()
    );

    // Exercise the generated ECMA patterns in a real ECMA regex engine; a
    // document that the editor accepts must not be rejected here on save.
    let patterns = &props["panels"]["items"]["anyOf"];
    let js = rquickjs::Runtime::new().unwrap();
    let ctx = rquickjs::Context::full(&js).unwrap();
    let long_valid = format!("mod:{}.{}", "a".repeat(48), "p".repeat(48));
    let long_invalid = format!("{long_valid}x");
    for (selector, expected) in [
        ("*", true),
        ("mod:my-work.p2", true),
        ("com0.lpt10", true),
        (&long_valid, true),
        ("m.x\n", false),
        ("mod:com1.p", false),
        ("name.aux", false),
        ("a.B", false),
        ("pkg:one.p", false),
        ("a.b.c", false),
        ("mod:.p", false),
        (&long_invalid, false),
    ] {
        let probe = format!(
            "(s => s === {} || (new RegExp({}).test(s) && !new RegExp({}).test(s)))({})",
            patterns[0]["const"],
            patterns[1]["pattern"],
            patterns[1]["not"]["pattern"],
            json!(selector)
        );
        assert_eq!(
            ctx.with(|cx| cx.eval::<bool, _>(probe)).unwrap(),
            expected,
            "schema: {selector:?}"
        );
        doc["panels"] = json!([selector]);
        assert_eq!(
            serde_json::from_value::<WindowLayout>(doc.clone()).is_ok(),
            expected,
            "reader: {selector:?}"
        );
    }
    Ok(())
}

#[test]
fn every_schema_and_provider_error_points_to_its_own_source_line() {
    let source = r#"{
  "version": 2,
  "sidebar": "left",
  "tabs": 42,
  "bad/name": true,
  "pane_grid": {
    "axis": "row",
    "extra": false,
    "order": ["grid", "panels",
      "grid"],
    "panes": ["package.board",
      "bad pane"]
  },
  "panels": ["*",
    "mod:package.board",
    "*"],
  "sideb\u0061r": "right"
}"#;
    let path = std::path::Path::new("desk.json");
    // A panel of the same name is not a pane; mod and package namespaces
    // must not be conflated either.
    let providers = Providers {
        panels: ["package.board".into()].into(),
        ..Default::default()
    };
    let errors = layout::validate(path, source, &providers).unwrap_err();
    let lines: BTreeSet<_> = errors.iter().map(|e| e.line).collect();
    assert_eq!(lines, [2, 4, 5, 8, 10, 11, 12, 15, 16, 17].into());
    for (line, text) in [
        (5, "bad/name"),
        (8, "extra"),
        (10, "Duplicate"),
        (11, "package.board"),
        (15, "mod:package.board"),
        (17, "sidebar"),
    ] {
        assert!(
            errors
                .iter()
                .any(|e| e.path == path && e.line == line && e.message.contains(text)),
            "{errors:?}"
        );
    }
}

#[test]
fn an_unloaded_provider_does_not_invalidate_the_cut_but_edits_and_clones_are_checked() -> Result<()>
{
    let dir = TempDir::new()?;
    let mut files = ConfigFiles::open(dir.path())?;
    files.set_layout_providers(Providers {
        panes: ["package.board".into()].into(),
        ..Default::default()
    });
    let mut layout = WindowLayout::default();
    layout.pane_grid.panes.push("package.board".into());
    let path = dir.path().join("layouts/desk.json");
    let contents = serde_json::to_string_pretty(&layout)?;
    fs::write(&path, &contents)?;
    files.select_layout("desk")?;
    let cut = files.layouts();
    files.set_layout_providers(Providers::default());
    assert!(files.refresh_layouts().is_empty());
    assert!(Arc::ptr_eq(&cut, &files.layouts()));
    assert!(files.clone_layout("desk", "clone").is_err());
    assert!(!dir.path().join("layouts/clone.json").exists());
    // Even a formatting-only edit is new candidate bytes.
    fs::write(&path, format!("{contents}\n"))?;
    assert!(files.refresh_layouts().join(" ").contains("package.board"));
    assert!(Arc::ptr_eq(&cut, &files.layouts()));
    assert!(files.select_layout("desk").is_err());
    files.revert_layout()?;
    assert_eq!(fs::read_to_string(path)?, contents);
    assert!(files.layout_notice().is_none());
    // A new process cannot reapply the saved cut without its provider.
    drop(files);
    let mut restarted = ConfigFiles::open(dir.path())?;
    let errors = restarted.refresh_layouts().join("\n");
    assert!(
        errors.contains("using shipped default layout") && errors.contains("package.board"),
        "{errors}"
    );
    assert_eq!(restarted.layouts().layout, WindowLayout::default());
    Ok(())
}

#[test]
fn startup_keeps_the_exact_last_working_bytes_until_explicit_revert() -> Result<()> {
    let dir = TempDir::new()?;
    let root = dir.path();
    let source = DEFAULT_JSON.replace("\"left\"", "\"right\"") + "\n\n";
    let path = root.join("layouts/desk.json");
    {
        let mut files = ConfigFiles::open(root)?;
        fs::write(&path, &source)?;
        files.select_layout("desk")?;
    }
    fs::write(&path, "{\n  \"oops\":")?;
    let mut files = ConfigFiles::open(root)?;
    let errors = files.refresh_layouts();
    assert!(errors.iter().any(|e| e.contains("desk.json:2:") && e.contains("keeping last working layout 'desk'")), "{errors:?}");
    assert_eq!(files.layouts().active, "desk");
    assert_eq!(files.layouts().layout.sidebar, Side::Right);
    assert_eq!(fs::read_to_string(&path)?, "{\n  \"oops\":");
    let notice = files.layout_notice().unwrap();
    assert_eq!(notice.path, path);
    assert!(notice.can_revert);
    // Also repair a missing selector in the same user action.
    fs::remove_file(root.join("window.json"))?;
    drop(files);
    let mut files = ConfigFiles::open(root)?;
    assert!(files.refresh_layouts().join(" ").contains("window.json"));
    assert!(!root.join("window.json").exists());
    files.revert_layout()?;
    assert!(files.refresh_layouts().is_empty());
    assert_eq!(fs::read_to_string(path)?, source);
    assert_eq!(files.layouts().active, "desk");
    Ok(())
}
