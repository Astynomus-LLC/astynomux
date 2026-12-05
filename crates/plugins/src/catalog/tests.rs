use std::{collections::BTreeSet, fs, path::Path};

use anyhow::Result;
use serde_json::json;
use tempfile::tempdir;

use super::{CONTROL, Catalog, MAX_ENTRIES, PACKAGES, package::MAX_SOURCE};
use crate::api::Permission;

fn manifest(folder: &Path, id: &str, entry: &str) -> Result<()> {
    fs::create_dir_all(folder)?;
    fs::write(
        folder.join("manifest.json"),
        serde_json::to_vec(&json!({
            "api_version": 1, "id": id, "name": "Desk", "entry": entry,
            "permissions": ["network"], "enabled": true, "grants": ["network", "exec"]
        }))?,
    )?;
    Ok(())
}

#[test]
fn install_copies_only_reviewed_payload_and_never_adopts_packaged_policy() -> Result<()> {
    let config = tempdir()?;
    let source = tempdir()?;
    let mut host = Catalog::open(config.path())?;
    manifest(source.path(), "desk", "start.js")?;
    let program = "throw new Error('install and discovery must not evaluate me')";
    fs::write(source.path().join("start.js"), program)?;
    fs::write(source.path().join("policy.json"), "not host data")?;
    assert_eq!(host.install(source.path())?, "desk");
    let target = config.path().join(PACKAGES).join("desk");
    assert!(!target.join("policy.json").exists());
    fs::write(source.path().join("start.js"), "other bytes")?;
    assert!(host.install(source.path()).is_err());
    let found = host.discover()?;
    let p = &found.packages["desk"];
    assert_eq!(p.source, program);
    assert_eq!(p.permissions, BTreeSet::from([Permission::Network]));
    assert!(!host.policy(p).enabled);
    assert!(host.policy(p).grants.is_empty());
    assert!(host.set_grant(p, Permission::Exec, true).is_err());
    host.set_enabled(p, true)?;
    host.set_grant(p, Permission::Network, true)?;

    // Remove a package out of band, without a discovery in between. Even an
    // identical payload installed again must begin disabled and untrusted.
    fs::remove_dir_all(&target)?;
    fs::write(source.path().join("start.js"), program)?;
    host.install(source.path())?;
    let installed = host.discover()?;
    let policy = host.policy(&installed.packages["desk"]);
    assert!(!policy.enabled && policy.grants.is_empty());
    Ok(())
}

#[test]
fn discovery_excludes_all_claimants_and_isolates_bad_neighbors() -> Result<()> {
    let config = tempdir()?;
    let source = tempdir()?;
    let host = Catalog::open(config.path())?;
    let base = config.path().join(PACKAGES);
    // Two valid, one unreadable entry: not first-wins, last-wins or odd/even.
    for name in ["alias-a", "alias-z"] {
        manifest(&base.join(name), "clash", "start.js")?;
    }
    fs::write(base.join("alias-a/start.js"), "a")?;
    fs::write(base.join("clash.js"), "b")?;
    fs::write(base.join("healthy.js"), "ok")?;
    fs::create_dir(base.join("broken"))?;
    fs::write(base.join("broken/manifest.json"), "{")?;
    fs::write(base.join("oversize.js"), vec![b'a'; MAX_SOURCE + 1])?;
    manifest(&base.join("older"), "future", "run.js")?;
    fs::write(
        base.join("older/manifest.json"),
        br#"{"api_version":2,"id":"future","name":"Next","entry":"run.js"}"#,
    )?;
    fs::write(base.join("older/run.js"), "later")?;
    let found = host.discover()?;
    assert_eq!(
        found
            .packages
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["healthy"]
    );
    assert!(
        found
            .errors
            .iter()
            .any(|e| e.contains("duplicate plugin id 'clash'"))
    );
    assert!(
        found
            .errors
            .iter()
            .any(|e| e.contains("unsupported plugin API version"))
    );
    assert!(found.errors.iter().any(|e| e.contains("oversize.js")));

    // Manually installed folders need not be named after their manifest.
    manifest(&base.join("custom-folder"), "manual", "run.js")?;
    fs::write(base.join("custom-folder/run.js"), "untouched")?;
    let candidate = source.path().join("manual.js");
    fs::write(&candidate, "must not install")?;
    assert!(host.install(&candidate).is_err());
    assert!(!base.join("manual.js").exists());
    Ok(())
}

#[test]
fn source_edits_revocation_and_rollback_survive_reopen_without_regrant() -> Result<()> {
    let config = tempdir()?;
    let source = tempdir()?;
    let mut catalog = Catalog::open(config.path())?;
    manifest(source.path(), "desk", "main.js")?;
    fs::write(source.path().join("main.js"), "v1")?;
    catalog.install(source.path())?;
    let v1 = catalog.discover()?;
    catalog.set_enabled(&v1.packages["desk"], true)?;
    catalog.set_grant(&v1.packages["desk"], Permission::Network, true)?;
    let script = config.path().join(PACKAGES).join("desk/main.js");
    drop(catalog);
    let mut catalog = Catalog::open(config.path())?;
    let reopened = catalog.discover()?;
    assert_eq!(
        catalog.policy(&reopened.packages["desk"]).grants,
        BTreeSet::from([Permission::Network])
    );
    fs::write(&script, "v2")?;
    let v2 = catalog.discover()?;
    let policy = catalog.policy(&v2.packages["desk"]);
    assert!(policy.enabled && policy.grants.is_empty());
    catalog.set_grant(&v2.packages["desk"], Permission::Network, true)?;
    catalog.set_grant(&v2.packages["desk"], Permission::Network, false)?;
    drop(catalog);
    fs::write(&script, "v1")?;
    let catalog = Catalog::open(config.path())?;
    let rollback = catalog.discover()?;
    let policy = catalog.policy(&rollback.packages["desk"]);
    assert!(policy.enabled && policy.grants.is_empty());
    Ok(())
}

#[test]
fn manifest_only_change_retires_grant_even_when_immediately_rolled_back() -> Result<()> {
    let config = tempdir()?;
    let mut catalog = Catalog::open(config.path())?;
    let dir = config.path().join(PACKAGES).join("desk");
    manifest(&dir, "desk", "main.js")?;
    fs::write(dir.join("main.js"), "v1")?;
    let initial = catalog.discover()?;
    catalog.set_grant(&initial.packages["desk"], Permission::Network, true)?;
    let path = dir.join("manifest.json");
    let original = fs::read_to_string(&path)?;
    fs::write(&path, format!("{original}\n"))?;
    let changed = catalog.discover()?;
    assert!(catalog.policy(&changed.packages["desk"]).grants.is_empty());
    fs::write(&path, original)?;
    drop(catalog);
    let catalog = Catalog::open(config.path())?;
    let rollback = catalog.discover()?;
    assert!(catalog.policy(&rollback.packages["desk"]).grants.is_empty());
    Ok(())
}

#[test]
fn failed_policy_write_and_corrupt_policy_do_not_elevate_or_fall_back() -> Result<()> {
    let config = tempdir()?;
    let mut catalog = Catalog::open(config.path())?;
    assert!(Catalog::open(config.path()).is_err());
    let dir = config.path().join(PACKAGES).join("desk");
    manifest(&dir, "desk", "main.js")?;
    fs::write(dir.join("main.js"), "v1")?;
    let discovered = catalog.discover()?;
    let p = &discovered.packages["desk"];
    catalog.set_enabled(p, true)?;
    let control = config.path().join(CONTROL);
    fs::create_dir(control.join("policy.pending"))?;
    assert!(catalog.set_grant(p, Permission::Network, true).is_err());
    assert!(catalog.policy(p).grants.is_empty());
    drop(catalog);
    let catalog = Catalog::open(config.path())?;
    let reopened = catalog.discover()?;
    let policy = catalog.policy(&reopened.packages["desk"]);
    assert!(policy.enabled && policy.grants.is_empty());
    drop(catalog);
    fs::write(control.join("policy.json"), "{")?;
    assert!(Catalog::open(config.path()).is_err());
    Ok(())
}

#[test]
fn traversal_overlaps_and_unbounded_catalog_fail_before_publication() -> Result<()> {
    let staging = tempdir()?;
    let config = staging.path().join("cfg");
    let host = Catalog::open(&config)?;
    let src = staging.path().join("src");
    fs::write(staging.path().join("outside.js"), "outside")?;
    for entry in [
        "../outside.js",
        "/tmp/outside.js",
        "nested/main.js",
        "C:\\other.js",
        "main.js:secret",
        "CON.js",
    ] {
        manifest(&src, "escape", entry)?;
        assert!(host.install(&src).is_err(), "accepted {entry}");
        assert!(!config.join(PACKAGES).join("escape").exists());
    }
    manifest(staging.path(), "ancestor", "outside.js")?;
    assert!(host.install(staging.path()).is_err());
    let base = config.join(PACKAGES);
    manifest(&base, "self", "nested.js")?;
    fs::write(base.join("nested.js"), "nested")?;
    assert!(host.install(&base).is_err());
    assert!(host.install(&base.join("nested.js")).is_err());
    for i in 0..MAX_ENTRIES {
        fs::write(base.join(format!("extra-{i}")), "")?;
    }
    assert!(
        host.discover().is_err(),
        "a truncated cut could miss a duplicate"
    );
    Ok(())
}

#[test]
fn standalone_script_has_no_declarations_and_hard_links_are_not_packages() -> Result<()> {
    let config = tempdir()?;
    let src = tempdir()?;
    let mut host = Catalog::open(config.path())?;
    let script = src.path().join("mod.js");
    fs::write(&script, "script")?;
    fs::hard_link(&script, src.path().join("alias.js"))?;
    assert!(host.install(&script).is_err());
    fs::remove_file(src.path().join("alias.js"))?;
    assert_eq!(host.install(&script)?, "mod");
    fs::remove_file(script)?;
    let d = host.discover()?;
    let p = &d.packages["mod"];
    assert_eq!(p.source, "script");
    assert!(p.permissions.is_empty());
    assert!(host.set_grant(p, Permission::Network, true).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn links_and_special_files_cannot_redirect_or_block_install_and_discovery() -> Result<()> {
    use std::os::unix::{fs::symlink, net::UnixListener};

    let config = tempdir()?;
    let src = tempdir()?;
    let mut catalog = Catalog::open(config.path())?;
    let base = config.path().join(PACKAGES);
    let folder = src.path().join("pkg");
    manifest(&folder, "redirect", "run.js")?;
    let outside = src.path().join("outside");
    fs::write(&outside, "private")?;
    symlink(&outside, folder.join("run.js"))?;
    assert!(catalog.install(&folder).is_err());
    fs::remove_file(folder.join("run.js"))?;
    let _listener = UnixListener::bind(folder.join("run.js"))?;
    assert!(catalog.install(&folder).is_err());
    symlink(&folder, base.join("dir-link"))?;
    symlink(&outside, base.join("file-link.js"))?;
    fs::write(base.join("usable.js"), "safe")?;
    let found = catalog.discover()?;
    assert_eq!(
        found
            .packages
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["usable"]
    );
    assert_eq!(found.errors.len(), 2);
    assert!(catalog.install(&base.join("dir-link")).is_err());
    fs::remove_file(folder.join("manifest.json"))?;
    symlink(&outside, folder.join("manifest.json"))?;
    assert!(catalog.install(&folder).is_err());
    assert_eq!(fs::read(&outside)?, b"private");
    catalog.set_enabled(&found.packages["usable"], true)?;
    drop(catalog);
    let control = config.path().join(CONTROL);
    fs::remove_file(control.join("policy.json"))?;
    symlink(&outside, control.join("policy.json"))?;
    assert!(Catalog::open(config.path()).is_err());
    Ok(())
}
