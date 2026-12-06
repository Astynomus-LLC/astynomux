//! Search and Contents both use api.github.com: no HTML scraping, Link traversal,
//! git checkout, repository-provided URLs, or per-entry fetch while browsing.
use std::{
    collections::BTreeSet,
    fs,
    path::PathBuf,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use astynomux_plugins::window_config::valid_asset_slug;
use serde::Deserialize;
use tempfile::TempDir;
use ureq::{Agent, Body, http::Response};

const API: &str = "https://api.github.com";
const SEARCH_BYTES: u64 = 2 * 1024 * 1024;
const PER_PAGE: usize = 100;
const PAGE_LIMIT: usize = 10; // GitHub Search exposes at most 1,000 matches per query.
const JSON: &str = "application/vnd.github+json";
const RAW: &str = "application/vnd.github.raw+json";

type Get = dyn Fn(&str, &str) -> Result<Response<Body>> + Send + Sync;

#[derive(Clone)]
pub(super) struct Github(Arc<Get>);

impl Default for Github {
    fn default() -> Self {
        // Constructing settings (and painting/repainting it) does no networking.
        let agent = LazyLock::new(|| {
            Agent::config_builder()
                .https_only(true)
                .proxy(None)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(12)))
                .user_agent("Astynomux-Gallery")
                .build()
                .new_agent()
        });
        Self(Arc::new(move |url, accept| {
            Ok(agent.get(url).header("accept", accept).call()?)
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Layout,
    Mod,
}

impl Kind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Layout => "Layout",
            Self::Mod => "Mod",
        }
    }
    fn topic(self) -> &'static str {
        match self {
            Self::Layout => "astynomux-layout",
            Self::Mod => "astynomux-mod",
        }
    }
    fn dir(self) -> &'static str {
        match self {
            Self::Layout => "layouts",
            Self::Mod => "mods",
        }
    }
    fn ext(self) -> &'static str {
        match self {
            Self::Layout => "json",
            Self::Mod => "js",
        }
    }
    fn limit(self) -> u64 {
        match self {
            Self::Layout => 16 * 1024,
            Self::Mod => 256 * 1024,
        }
    }
}

#[derive(Deserialize)]
struct SearchPage {
    total_count: usize,
    incomplete_results: bool,
    items: Vec<Repository>,
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
    private: bool,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Entry {
    pub kind: Kind,
    pub repo: String,
}

impl Entry {
    fn slug(&self) -> Option<&str> {
        let (owner, name) = self.repo.split_once('/')?;
        (valid_segment(owner) && valid_asset_slug(name)).then_some(name)
    }
    pub(super) fn installable(&self) -> bool {
        self.slug().is_some()
    }
}

// A GitHub path component, not a URL, branch name, or relative filesystem path.
fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[derive(Default)]
pub(super) struct Index {
    pub entries: Vec<Entry>,
    pub warnings: Vec<String>,
}

impl Github {
    fn bytes(&self, url: &str, accept: &str, limit: u64) -> Result<Vec<u8>> {
        let mut response = self.0(url, accept)?;
        let status = response.status();
        if matches!(status.as_u16(), 403 | 429) {
            bail!(
                "GitHub denied the anonymous request (HTTP {status}); the rate limit may be reached. Try again later."
            );
        }
        ensure!(status.as_u16() == 200, "GitHub returned HTTP {status}");
        Ok(response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()?)
    }

    pub(super) fn search(&self, closed: &AtomicBool) -> Index {
        let mut found = BTreeSet::new();
        let mut warnings = Vec::new();
        for kind in [Kind::Layout, Kind::Mod] {
            let topic = kind.topic();
            let mut partial = false;
            let mut malformed = 0;
            for page in 1..=PAGE_LIMIT {
                if closed.load(Ordering::Acquire) {
                    break;
                }
                let url = format!(
                    "{API}/search/repositories?q=topic%3A{topic}%20is%3Apublic%20fork%3Atrue&per_page={PER_PAGE}&page={page}"
                );
                let response: Result<SearchPage> = self
                    .bytes(&url, JSON, SEARCH_BYTES)
                    .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?));
                let result = match response {
                    Ok(page) => page,
                    Err(e) => {
                        warnings.push(format!("{topic}, page {page}: {e:#}"));
                        break;
                    }
                };
                partial |= result.incomplete_results;
                let count = result.items.len();
                if count > PER_PAGE {
                    warnings.push(format!("{topic}: invalid search page (too many entries)."));
                    break;
                }
                for repo in result.items {
                    if repo.private {
                        continue;
                    }
                    if !repo
                        .full_name
                        .split_once('/')
                        .is_some_and(|(a, b)| valid_segment(a) && valid_segment(b))
                    {
                        malformed += 1;
                        continue;
                    }
                    found.insert(Entry {
                        kind,
                        repo: repo.full_name,
                    });
                }
                if count == 0 || page * PER_PAGE >= result.total_count {
                    break;
                }
                if page == PAGE_LIMIT {
                    warnings.push(format!(
                        "{topic}: GitHub limits search to the first 1,000 matches."
                    ));
                }
            }
            if partial {
                warnings.push(format!(
                    "Partial results for {topic}: GitHub did not finish the search."
                ));
            }
            if malformed != 0 {
                warnings.push(format!(
                    "{topic}: ignored {malformed} malformed repository names."
                ));
            }
        }
        Index {
            entries: found.into_iter().collect(),
            warnings,
        }
    }

    pub(super) fn stage(&self, entry: &Entry) -> Result<(PathBuf, TempDir)> {
        let slug = entry
            .slug()
            .context("Repository name is not a portable asset name")?;
        let kind = entry.kind;
        let relative = format!("{}/{slug}.{}", kind.dir(), kind.ext());
        let url = format!("{API}/repos/{}/contents/{relative}", entry.repo);
        let bytes = self
            .bytes(&url, RAW, kind.limit())
            .with_context(|| format!("Could not download {}/{relative}", entry.repo))?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("astynomux-gallery-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let staging = builder
            .tempdir()
            .context("Cannot create private staging directory")?;
        fs::create_dir(staging.path().join(kind.dir()))?;
        let path = staging.path().join(relative);
        fs::write(&path, bytes)?;
        Ok((path, staging))
    }

    #[cfg(test)]
    pub(super) fn fixture(
        get: impl Fn(&str, &str) -> Result<Response<Body>> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(get))
    }
}
