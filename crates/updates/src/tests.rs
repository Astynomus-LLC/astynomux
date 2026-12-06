use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use super::*;
use probe::{Probe, validate_reports};

pub(super) fn metadata(product: Product, version: &str, data: &[u8]) -> Value {
    let repo = product.repo();
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    let name = format!("{repo}-v{version}-{}.{ext}", target().unwrap());
    let url =
        format!("https://github.com/Astynomus-LLC/{repo}/releases/download/v{version}/{name}");
    json!({"tag_name": format!("v{version}"), "draft": false, "prerelease": false, "body": "release notes", "assets": [{"name":name,"browser_download_url":url,"state":"uploaded","digest":format!("sha256:{:x}",Sha256::digest(data)),"size":data.len()}]})
}

fn release(meta: &Value) -> Result<Release> {
    network::from_metadata(Product::Core, &serde_json::to_vec(meta)?)
}

#[test]
fn stable_metadata_requires_an_unambiguous_complete_official_asset() {
    if target().is_err() {
        return;
    }
    let base = metadata(Product::Core, "1.10.0", b"archive");
    let candidate = release(&base).unwrap();
    assert!(candidate.is_newer_than("1.9.0").unwrap());
    assert!(!candidate.is_newer_than("1.10.0").unwrap());
    assert!(!candidate.is_newer_than("2.0.0").unwrap());
    for (key, val) in [
        ("draft", json!(true)),
        ("prerelease", json!(true)),
        ("tag_name", json!("1.10.0")),
        ("assets", json!([])),
    ] {
        let mut bad = base.clone();
        bad[key] = val;
        assert!(release(&bad).is_err(), "{key}");
    }
    for (key, val) in [
        ("digest", Value::Null),
        ("digest", json!("sha256:123")),
        ("state", json!("new")),
        ("size", json!(0)),
        ("size", json!(network::ARCHIVE_LIMIT + 1)),
        (
            "browser_download_url",
            json!("https://unofficial.example/asset"),
        ),
        ("name", json!("astynomux-core-v1.10.0-wrong-target.tar.gz")),
    ] {
        let mut bad = base.clone();
        bad["assets"][0][key] = val;
        assert!(release(&bad).is_err(), "{key}");
    }
    let mut duplicate = base.clone();
    duplicate["assets"]
        .as_array_mut()
        .unwrap()
        .push(base["assets"][0].clone());
    assert!(release(&duplicate).is_err());
    for tag in ["1.0.0-alpha.1", "1.0.0+different", "01.0.0", "../../1.0.0"] {
        assert!(release(&metadata(Product::Core, tag, b"bytes")).is_err());
    }
}

#[test]
fn corrupted_truncated_and_oversized_downloads_cannot_pass_verification() {
    if target().is_err() {
        return;
    }
    let candidate = release(&metadata(Product::Core, "0.2.0", b"abcd")).unwrap();
    let mut file = Vec::new();
    network::copy_verified(&candidate, &b"abcd"[..], &mut file).unwrap();
    assert_eq!(file, b"abcd");
    for body in [&b"abce"[..], b"abc", b"abcde"] {
        assert!(network::copy_verified(&candidate, body, &mut std::io::sink()).is_err());
    }
}

#[test]
fn redirects_must_remain_on_the_exact_https_asset_hosts() {
    for (url, allowed) in [
        (
            "https://release-assets.githubusercontent.com/path?sig=ok",
            true,
        ),
        ("http://release-assets.githubusercontent.com/path", false),
        (
            "https://release-assets.githubusercontent.com.attacker.test/file",
            false,
        ),
        ("https://attacker@objects.githubusercontent.com/file", false),
        ("https://objects.githubusercontent.com:8080/file", false),
        ("https://raw.githubusercontent.com/repo/file", false),
    ] {
        assert_eq!(
            network::allowed_redirect(&Url::parse(url).unwrap()),
            allowed,
            "{url}"
        );
    }
}

pub(super) fn info(version: &str, major: u32, minor: u32) -> ReleaseInfo {
    ReleaseInfo {
        version: version.into(),
        protocol_major: major,
        protocol_minor: minor,
    }
}

fn report(info: ReleaseInfo) -> Probe {
    Probe {
        info,
        bundled_core_version: None,
    }
}

#[test]
fn newer_core_must_support_current_desktop_protocol() {
    let desktop = info("1.2.0", 1, 12);
    for (major, minor, expected) in [(1, 12, true), (1, 13, true), (1, 11, false), (2, 12, false)] {
        let core = report(info("1.8.0", major, minor));
        assert_eq!(
            validate_reports(Product::Core, "1.8.0", &desktop, &[core]).is_ok(),
            expected
        );
    }
    assert!(
        validate_reports(
            Product::Core,
            "1.7.0",
            &desktop,
            &[report(info("1.8.0", 1, 12))]
        )
        .is_err()
    );
}

#[test]
fn desktop_bundle_validates_its_independent_core_version_and_its_cli() {
    let desktop = info("1.4.0", 2, 1);
    let current = info("1.0.0", 1, 12);
    let mut reports = vec![
        Probe {
            info: desktop.clone(),
            bundled_core_version: Some("3.5.0".into()),
        },
        report(info("3.5.0", 2, 1)),
        report(desktop.clone()),
    ];
    validate_reports(Product::Desktop, "1.4.0", &current, &reports).unwrap();
    reports[1].info.version = "3.4.9".into();
    assert!(validate_reports(Product::Desktop, "1.4.0", &current, &reports).is_err());
    reports[1].info = info("3.5.0", 2, 0);
    assert!(validate_reports(Product::Desktop, "1.4.0", &current, &reports).is_err());
    reports[1].info.protocol_minor = 1;
    reports[2].info.version = "1.3.0".into();
    assert!(validate_reports(Product::Desktop, "1.4.0", &current, &reports).is_err());
}
