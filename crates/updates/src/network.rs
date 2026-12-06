use std::{
    io::{self, Read, Write},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

use crate::{Product, stable, target};

const OWNER: &str = "Astynomus-LLC";
const METADATA_LIMIT: u64 = 1024 * 1024;
pub(super) const ARCHIVE_LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub page_url: String,
    product: Product,
    url: String,
    pub(super) digest: [u8; 32],
    size: u64,
}

impl Release {
    pub fn product(&self) -> Product {
        self.product
    }

    pub fn is_newer_than(&self, current: &str) -> Result<bool> {
        crate::is_newer(&self.version, current)
    }
}

#[derive(Deserialize)]
struct Metadata {
    tag_name: String,
    prerelease: bool,
    draft: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
    state: String,
}

pub(super) fn from_metadata(product: Product, bytes: &[u8]) -> Result<Release> {
    let meta: Metadata =
        serde_json::from_slice(bytes).context("invalid GitHub release metadata")?;
    ensure!(
        !meta.prerelease && !meta.draft,
        "not a published stable release"
    );
    let version = meta
        .tag_name
        .strip_prefix('v')
        .context("expected a v-prefixed release tag")?;
    stable(version)?;
    let target = target()?;
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    let name = format!("{}-v{version}-{target}.{ext}", product.repo());
    ensure!(meta.assets.len() <= 64, "too many release assets");
    let mut matches = meta.assets.into_iter().filter(|a| a.name == name);
    let asset = matches
        .next()
        .with_context(|| format!("release has no {name}"))?;
    ensure!(matches.next().is_none(), "ambiguous release asset");
    ensure!(
        asset.state == "uploaded" && (1..=ARCHIVE_LIMIT).contains(&asset.size),
        "asset is incomplete or too large"
    );
    let root = format!("https://github.com/{OWNER}/{}/releases", product.repo());
    let url = format!("{root}/download/v{version}/{name}");
    ensure!(
        asset.browser_download_url == url,
        "unexpected asset download URL"
    );
    let digest = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .context("missing GitHub SHA-256 digest")?;
    let mut hash = [0; 32];
    hex::decode_to_slice(digest, &mut hash).context("invalid GitHub SHA-256 digest")?;
    Ok(Release {
        product,
        version: version.to_owned(),
        page_url: format!("{root}/tag/v{version}"),
        url,
        digest: hash,
        size: asset.size,
    })
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(Duration::from_secs(15)))
        .build()
        .into()
}

/// Reads only the official public repository. A 404 from its `latest` endpoint means no release.
pub fn check(product: Product) -> Result<Option<Release>> {
    target()?;
    let url = format!(
        "https://api.github.com/repos/{OWNER}/{}/releases/latest",
        product.repo()
    );
    let mut response = agent(Duration::from_secs(20))
        .get(&url)
        .header("User-Agent", "astynomux-updater")
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("GitHub release check failed")?;
    match response.status().as_u16() {
        404 => Ok(None),
        200 => {
            let bytes = response
                .body_mut()
                .with_config()
                .limit(METADATA_LIMIT)
                .read_to_vec()
                .context("reading GitHub release metadata")?;
            from_metadata(product, &bytes).map(Some)
        }
        code => bail!("GitHub release check returned HTTP {code}"),
    }
}

pub(super) fn allowed_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
}

pub(super) fn archive_reader(release: &Release) -> Result<ureq::BodyReader<'static>> {
    let mut url = Url::parse(&release.url)?;
    let agent = agent(Duration::from_secs(120));
    for hop in 0..=2 {
        // Never put the signed CDN URL in the error text (it may carry a short-lived token).
        let response = agent
            .get(url.as_str())
            .header("User-Agent", "astynomux-updater")
            .call()
            .map_err(|_| anyhow::anyhow!("release download failed contacting GitHub"))?;
        match response.status().as_u16() {
            200 => return Ok(response.into_body().into_reader()),
            301 | 302 | 303 | 307 | 308 if hop < 2 => {
                let location = response
                    .headers()
                    .get("location")
                    .context("missing asset redirect")?
                    .to_str()?;
                let next = url.join(location).context("invalid asset redirect")?;
                ensure!(
                    allowed_redirect(&next),
                    "refusing unofficial asset redirect"
                );
                url = next;
            }
            code => bail!("GitHub release download returned HTTP {code}"),
        }
    }
    unreachable!()
}

pub(super) fn copy_verified(
    release: &Release,
    source: impl Read,
    dest: &mut impl Write,
) -> Result<()> {
    let mut source = source.take(release.size + 1);
    let mut hasher = Sha256::new();
    let mut buf = [0; 64 * 1024];
    let mut size = 0;
    loop {
        let n = match source.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            n => n?,
        };
        if n == 0 {
            break;
        }
        size += n as u64;
        ensure!(
            size <= release.size,
            "release archive exceeds declared size"
        );
        dest.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
    }
    ensure!(size == release.size, "truncated release archive");
    ensure!(
        <[u8; 32]>::from(hasher.finalize()) == release.digest,
        "GitHub release SHA-256 mismatch"
    );
    Ok(())
}
