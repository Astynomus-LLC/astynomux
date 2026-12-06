use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use astynomux_core::{protocol::VERSION, transport::ensure_private_dir};
use serde::{Deserialize, Serialize};
use tempfile::{Builder, NamedTempFile};

use crate::{
    Product, Release, ReleaseInfo,
    archive::{self, Files},
    is_newer, network, probe, stable,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Receipt {
    pub info: ReleaseInfo,
    pub bundled_core: Option<ReleaseInfo>,
    pub target: String,
    pub archive: [u8; 32],
    pub files: Files,
}

impl Receipt {
    fn directory(&self, root: &Path) -> Result<PathBuf> {
        stable(&self.info.version)?;
        Ok(root.join(format!(
            "v{}-{}",
            self.info.version,
            hex::encode(self.archive)
        )))
    }

    fn binary(&self, root: &Path, product: Product) -> Result<PathBuf> {
        Ok(self.directory(root)?.join(product.names()[0]))
    }

    fn verify(&self, root: &Path, product: Product) -> Result<PathBuf> {
        let dir = self.directory(root)?;
        fs::symlink_metadata(&dir).context("selected release directory is missing")?;
        ensure_private_dir(&dir)?;
        let names = product.names();
        ensure!(self.files.len() == names.len(), "invalid selection receipt");
        // Don't allow an unexpected sibling DLL or helper to enter the process search path.
        for entry in fs::read_dir(&dir)? {
            let name = entry?.file_name();
            ensure!(
                name.to_str().is_some_and(|n| names.contains(&n)),
                "unexpected file in selected release directory"
            );
        }
        for &name in names {
            let digest = self
                .files
                .get(name)
                .context("incomplete selection receipt")?;
            let file = regular(&dir.join(name), OpenOptions::new().read(true))?;
            archive::fingerprint(file, digest)
                .with_context(|| format!("checking installed {name}"))?;
        }
        self.binary(root, product)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Selection {
    current: Option<Receipt>,
    previous: Option<Receipt>,
}

fn regular(path: &Path, opts: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    let secure = meta.is_file();
    #[cfg(unix)]
    let secure = {
        use std::os::unix::fs::MetadataExt;
        secure
            && meta.mode() & 0o077 == 0
            && meta.uid() == rustix::process::geteuid().as_raw()
            && meta.nlink() == 1
    };
    #[cfg(windows)]
    let secure = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        secure && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    };
    if !secure {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a private regular file", path.display()),
        ));
    }
    Ok(file)
}

fn store(config: &Path, product: Product, create: bool) -> Result<Option<PathBuf>> {
    let parent = std::path::absolute(config)?.join("updates");
    let root = parent.join(product.repo());
    for dir in [&parent, &root] {
        if !create {
            match fs::symlink_metadata(dir) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                other => {
                    other?;
                }
            }
        }
        ensure_private_dir(dir)
            .with_context(|| format!("verifying private updates directory {}", dir.display()))?;
    }
    Ok(Some(root))
}

fn selection(root: &Path) -> Result<Selection> {
    let file = match regular(&root.join("selection.json"), OpenOptions::new().read(true)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Selection::default()),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16 * 1024, "oversized selection receipt");
    serde_json::from_slice(&bytes).context("invalid selection receipt")
}

fn sync_directory(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn save(root: &Path, state: &Selection) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(root)?;
    serde_json::to_writer(&mut tmp, state)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(root.join("selection.json"))?;
    sync_directory(root)
}

fn lock(root: &Path) -> Result<File> {
    let file = regular(
        &root.join("update.lock"),
        OpenOptions::new().read(true).write(true).create(true),
    )?;
    file.try_lock()
        .context("another update is modifying this selection")?;
    Ok(file)
}

fn applicable(
    candidate: &Receipt,
    product: Product,
    bundled_version: &str,
    desktop: &ReleaseInfo,
) -> Result<bool> {
    Ok(candidate.target == crate::target().unwrap_or("unsupported")
        && is_newer(&candidate.info.version, bundled_version)?
        && (product != Product::Core || desktop.accepts(&candidate.info)))
}

fn selected(
    config: &Path,
    product: Product,
    bundled_version: &str,
    desktop: &ReleaseInfo,
) -> Result<Option<(Receipt, PathBuf)>> {
    stable(bundled_version)?;
    let Some(root) = store(config, product, false)? else {
        return Ok(None);
    };
    let Some(entry) = selection(&root)?.current else {
        return Ok(None);
    };
    if !applicable(&entry, product, bundled_version, desktop)? {
        return Ok(None);
    }
    let path = entry.verify(&root, product)?;
    Ok(Some((entry, path)))
}

fn current_protocol() -> Result<ReleaseInfo> {
    Ok(ReleaseInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_major: VERSION.major.try_into()?,
        protocol_minor: VERSION.minor.try_into()?,
    })
}

/// Newer, verified, effective override, or None to use the caller's bundled binary. No network.
pub fn selected_binary(
    config_dir: &Path,
    product: Product,
    bundled_version: &str,
) -> Result<Option<PathBuf>> {
    Ok(selected(config_dir, product, bundled_version, &current_protocol()?)?.map(|s| s.1))
}

/// Select a newer independent core only if it also implements this desktop's protocol.
pub fn selected_core(config_dir: &Path, bundled: &ReleaseInfo) -> Result<Option<PathBuf>> {
    Ok(selected(config_dir, Product::Core, &bundled.version, bundled)?.map(|s| s.1))
}

pub fn installed_version(
    config_dir: &Path,
    product: Product,
    bundled_version: &str,
) -> Result<String> {
    Ok(
        selected(config_dir, product, bundled_version, &current_protocol()?)?
            .map_or_else(|| bundled_version.to_owned(), |s| s.0.info.version),
    )
}

pub fn installed_core_version(config_dir: &Path, bundled: &ReleaseInfo) -> Result<String> {
    Ok(
        selected(config_dir, Product::Core, &bundled.version, bundled)?
            .map_or_else(|| bundled.version.clone(), |s| s.0.info.version),
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedCore {
    pub path: PathBuf,
    pub info: ReleaseInfo,
    pub desktop_path: PathBuf,
    pub desktop_info: ReleaseInfo,
}

/// Resolve a combined restart against the *next* desktop, not the running desktop's bundle.
/// Only hashes and facts obtained by probing the verified installation are used; no processes start.
pub fn staged_desktop_core(
    config_dir: &Path,
    current_desktop_version: &str,
) -> Result<Option<StagedCore>> {
    let Some((desktop, desktop_path)) = selected(
        config_dir,
        Product::Desktop,
        current_desktop_version,
        &current_protocol()?,
    )?
    else {
        return Ok(None);
    };
    let bundled = desktop
        .bundled_core
        .context("missing staged desktop core information")?;
    ensure!(
        desktop.info.accepts(&bundled),
        "staged desktop has an incompatible bundled core"
    );
    let (info, path) = match selected(config_dir, Product::Core, &bundled.version, &desktop.info)? {
        Some((independent, path)) => (independent.info, path),
        None => (
            bundled,
            desktop_path.with_file_name(Product::Core.names()[0]),
        ),
    };
    Ok(Some(StagedCore {
        path,
        info,
        desktop_path,
        desktop_info: desktop.info,
    }))
}

/// On explicit user action only. Publishes a selection *after* all members pass validation.
/// The caller decides when to restart. Neither current executables nor running processes change.
pub fn install(
    config_dir: &Path,
    release: &Release,
    bundled_version: &str,
    desktop: &ReleaseInfo,
) -> Result<PathBuf> {
    install_from(
        config_dir,
        release,
        bundled_version,
        desktop,
        network::archive_reader,
    )
}

fn install_from<R: Read>(
    config_dir: &Path,
    release: &Release,
    bundled_version: &str,
    desktop: &ReleaseInfo,
    source: impl FnOnce(&Release) -> Result<R>,
) -> Result<PathBuf> {
    let product = release.product();
    ensure!(
        release.is_newer_than(bundled_version)?,
        "release is not newer than the bundle"
    );
    if product == Product::Desktop {
        ensure!(
            release.is_newer_than(&desktop.version)?,
            "release is not newer than the running desktop"
        );
    }
    let root = store(config_dir, product, true)?.expect("created store");
    // Keep multiple processes from concurrently downloading and trying to replace each other's selection.
    let _lock = lock(&root)?;
    let state = selection(&root)?;
    if let Some(current) = &state.current
        && applicable(current, product, bundled_version, desktop)?
    {
        ensure!(
            release.is_newer_than(&current.info.version)?,
            "release is not newer than the selected installation"
        );
    }
    let mut archive_file = tempfile::tempfile_in(&root)?;
    network::copy_verified(release, source(release)?, &mut archive_file)?;
    let stage = staging_directory(&root)?;
    let files = archive::extract(&mut archive_file, stage.path(), product)?;
    let (info, bundled_core) =
        probe::inspect_bundle(stage.path(), product, &release.version, desktop)?;
    let receipt = Receipt {
        info,
        bundled_core,
        target: crate::target()?.into(),
        files,
        archive: release.digest,
    };
    publish(&root, product, stage, receipt, state)
}

fn staging_directory(root: &Path) -> Result<tempfile::TempDir> {
    let mut builder = Builder::new();
    builder.prefix(".stage-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = builder.tempdir_in(root)?;
    ensure_private_dir(stage.path())?;
    Ok(stage)
}

fn publish(
    root: &Path,
    product: Product,
    stage: tempfile::TempDir,
    receipt: Receipt,
    state: Selection,
) -> Result<PathBuf> {
    let dir = receipt.directory(root)?;
    match fs::symlink_metadata(&dir) {
        Ok(_) => {
            receipt.verify(root, product)?;
        } // Retained immutable bundle (e.g. after rollback).
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            sync_directory(stage.path())?;
            fs::rename(stage.path(), &dir)?;
            sync_directory(root)?;
        }
        Err(e) => return Err(e.into()),
    }
    let path = receipt.binary(root, product)?;
    save(
        root,
        &Selection {
            current: Some(receipt),
            previous: state.current,
        },
    )?;
    Ok(path)
}

/// If this exact selection fails to relaunch, restore its predecessor (or the bundle).
/// A concurrent newer installation is never undone. Never starts or stops a process.
pub fn rollback(config_dir: &Path, product: Product, failed_binary: &Path) -> Result<()> {
    let Some(root) = store(config_dir, product, false)? else {
        return Ok(());
    };
    let _lock = lock(&root)?;
    let state = selection(&root)?;
    let Some(current) = &state.current else {
        return Ok(());
    };
    if current.binary(&root, product)? == failed_binary {
        save(
            &root,
            &Selection {
                current: state.previous,
                previous: None,
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
