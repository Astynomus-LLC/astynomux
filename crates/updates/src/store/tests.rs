use super::*;
use crate::{archive::Fingerprint, tests::info};
use sha2::{Digest, Sha256};

fn stage(config: &Path, product: Product, info: ReleaseInfo) -> PathBuf {
    let core = (product == Product::Desktop).then(|| info.clone());
    stage_bundle(config, product, info, core)
}

fn stage_bundle(
    config: &Path,
    product: Product,
    info: ReleaseInfo,
    bundled_core: Option<ReleaseInfo>,
) -> PathBuf {
    let root = store(config, product, true).unwrap().unwrap();
    let tmp = staging_directory(&root).unwrap();
    let mut files = Files::new();
    for name in product.names() {
        let bytes = format!("{name} {}", info.version);
        regular(
            &tmp.path().join(name),
            OpenOptions::new().create_new(true).write(true),
        )
        .unwrap()
        .write_all(bytes.as_bytes())
        .unwrap();
        files.insert(
            (*name).to_owned(),
            Fingerprint {
                size: bytes.len() as u64,
                digest: Sha256::digest(bytes).into(),
            },
        );
    }
    let archive = Sha256::digest(&info.version).into();
    publish(
        &root,
        product,
        tmp,
        Receipt {
            info,
            bundled_core,
            target: crate::target().unwrap_or("unsupported").into(),
            archive,
            files,
        },
        selection(&root).unwrap(),
    )
    .unwrap()
}

#[test]
fn app_upgrade_preserves_only_newer_compatible_independent_core() {
    let config = tempfile::tempdir().unwrap();
    let dir = config.path();
    let selected = stage(dir, Product::Core, info("1.8.0", 1, 14));
    assert_eq!(
        selected_core(dir, &info("1.7.0", 1, 13)).unwrap(),
        Some(selected)
    );
    for bundle in [
        info("1.8.0", 1, 14),
        info("1.9.0", 1, 14),
        info("1.7.0", 1, 15),
        info("1.7.0", 2, 0),
    ] {
        assert_eq!(selected_core(dir, &bundle).unwrap(), None);
        assert_eq!(
            installed_core_version(dir, &bundle).unwrap(),
            bundle.version
        );
    }
}

#[test]
fn stage_does_not_replace_previous_image_and_rollback_is_conditional() {
    let config = tempfile::tempdir().unwrap();
    let dir = config.path();
    let first = stage(dir, Product::Desktop, info("0.2.0", 1, 12));
    let second = stage(dir, Product::Desktop, info("0.3.0", 1, 12));
    assert_ne!(first, second);
    assert_eq!(
        fs::read_to_string(&first).unwrap(),
        format!("{} 0.2.0", Product::Desktop.names()[0])
    );
    rollback(dir, Product::Desktop, &first).unwrap();
    assert_eq!(
        selected_binary(dir, Product::Desktop, "0.1.0")
            .unwrap()
            .unwrap(),
        second
    );
    rollback(dir, Product::Desktop, &second).unwrap();
    assert_eq!(
        selected_binary(dir, Product::Desktop, "0.1.0")
            .unwrap()
            .unwrap(),
        first
    );
    rollback(dir, Product::Desktop, &first).unwrap();
    assert!(
        selected_binary(dir, Product::Desktop, "0.1.0")
            .unwrap()
            .is_none()
    );
}

#[test]
fn missing_or_tampered_bundled_helpers_refuse_desktop_redirect() {
    let config = tempfile::tempdir().unwrap();
    let desktop = stage(config.path(), Product::Desktop, info("1.0.0", 1, 12));
    let helper = desktop.with_file_name(Product::Desktop.names()[2]);
    let mut bytes = fs::read(&helper).unwrap();
    bytes[0] ^= 1;
    fs::write(&helper, bytes).unwrap();
    assert!(selected_binary(config.path(), Product::Desktop, "0.1.0").is_err());
    fs::remove_file(&helper).unwrap();
    assert!(selected_binary(config.path(), Product::Desktop, "0.1.0").is_err());
    rollback(config.path(), Product::Desktop, &desktop).unwrap();
    assert!(
        selected_binary(config.path(), Product::Desktop, "0.1.0")
            .unwrap()
            .is_none()
    );
}

#[test]
fn read_only_lookup_does_not_create_an_update_store() {
    let config = tempfile::tempdir().unwrap();
    assert!(
        selected_binary(config.path(), Product::Desktop, "0.1.0")
            .unwrap()
            .is_none()
    );
    assert!(!config.path().join("updates").exists());
}

#[cfg(unix)]
#[test]
fn private_store_and_file_links_are_checked_before_selection() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let config = tempfile::tempdir().unwrap();
    let binary = stage(config.path(), Product::Core, info("1.8.0", 1, 14));
    let stored = fs::read(&binary).unwrap();
    fs::remove_file(&binary).unwrap();
    let other = config.path().join("other");
    fs::write(&other, stored).unwrap();
    symlink(&other, binary).unwrap();
    assert!(selected_core(config.path(), &info("1.0.0", 1, 12)).is_err());
    let root = config.path().join("updates");
    fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(selected_core(config.path(), &info("1.0.0", 1, 12)).is_err());
}

#[test]
fn combined_restart_resolves_against_next_desktop_not_running_bundle() {
    let config = tempfile::tempdir().unwrap();
    let dir = config.path();
    let desktop = stage_bundle(
        dir,
        Product::Desktop,
        info("1.4.0", 2, 2),
        Some(info("1.8.0", 2, 2)),
    );
    stage(dir, Product::Core, info("1.9.0", 1, 20));
    let next = staged_desktop_core(dir, "1.3.0").unwrap().unwrap();
    assert_eq!(next.path, desktop.with_file_name(Product::Core.names()[0]));
    assert_eq!(next.info, info("1.8.0", 2, 2));
    assert_eq!(next.desktop_info, info("1.4.0", 2, 2));
    let independent = stage(dir, Product::Core, info("2.0.0", 2, 3));
    let next = staged_desktop_core(dir, "1.3.0").unwrap().unwrap();
    assert_eq!(next.path, independent);
    assert_eq!(next.info, info("2.0.0", 2, 3));
    assert!(staged_desktop_core(dir, "1.4.0").unwrap().is_none());
}

#[test]
fn failed_update_preserves_selection_and_stale_update_does_not_download() {
    if crate::target().is_err() {
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let dir = config.path();
    let running = info("0.1.0", 1, 12);
    let old = stage(dir, Product::Core, info("0.3.0", 1, 12));
    let bytes = b"not an archive";
    let candidate = |version| {
        let meta = crate::tests::metadata(Product::Core, version, bytes);
        network::from_metadata(Product::Core, &serde_json::to_vec(&meta).unwrap()).unwrap()
    };
    let stale = install_from(
        dir,
        &candidate("0.2.0"),
        "0.1.0",
        &running,
        |_| -> Result<io::Empty> { panic!("stale update must not download") },
    );
    assert!(stale.unwrap_err().to_string().contains("not newer"));
    let release = candidate("0.4.0");
    let tampered = install_from(dir, &release, "0.1.0", &running, |_| {
        Ok(&b"bad an archive"[..])
    });
    assert!(tampered.unwrap_err().to_string().contains("SHA-256"));
    let malformed = install_from(dir, &release, "0.1.0", &running, |_| Ok(&bytes[..]));
    assert!(malformed.is_err());
    assert_eq!(selected_core(dir, &running).unwrap().unwrap(), old);
}

#[test]
fn native_core_is_probed_before_it_becomes_the_selected_release() {
    if crate::target().is_err() {
        return;
    }
    // Build a native probe-only test peer, never use the user's core or socket. A shell
    // script would not exercise the executable architecture checks (or work on Windows).
    let work = tempfile::tempdir().unwrap();
    let name = Product::Core.names()[0];
    let binary = work.path().join(name);
    let source = work.path().join("probe.rs");
    fs::write(
        &source,
        r##"fn main() {
        assert_eq!(std::env::args().nth(1).as_deref(), Some("--release-info"));
        println!("{}", r#"{"version":"0.4.0","protocol_major":1,"protocol_minor":13}"#);
    }"##,
    )
    .unwrap();
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let build = std::process::Command::new(compiler)
        .arg(&source)
        .args(["-C", "strip=symbols", "-o"])
        .arg(&binary)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let bytes = if cfg!(windows) {
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        io::copy(&mut File::open(binary).unwrap(), &mut zip).unwrap();
        zip.finish().unwrap().into_inner()
    } else {
        let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gzip);
        tar.append_file(name, &mut File::open(binary).unwrap())
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap()
    };
    let config = work.path().join("config");
    let running = info("0.1.0", 1, 12);
    let install_tag = |version| {
        let metadata = crate::tests::metadata(Product::Core, version, &bytes);
        let release =
            network::from_metadata(Product::Core, &serde_json::to_vec(&metadata).unwrap())?;
        install_from(&config, &release, "0.1.0", &running, |_| {
            Ok(bytes.as_slice())
        })
    };
    let path = install_tag("0.4.0").unwrap();
    assert_eq!(selected_core(&config, &running).unwrap().unwrap(), path);
    assert_eq!(crate::binary_info(&path).unwrap(), info("0.4.0", 1, 13));
    assert!(
        install_tag("0.5.0")
            .unwrap_err()
            .to_string()
            .contains("version does not match")
    );
    assert_eq!(installed_core_version(&config, &running).unwrap(), "0.4.0");
}
