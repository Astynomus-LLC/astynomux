use std::{
    fs::File,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use object::{Architecture, BinaryFormat, Object};
use serde::Deserialize;

use crate::{Product, ReleaseInfo, stable};

#[derive(Deserialize)]
pub(super) struct Probe {
    #[serde(flatten)]
    pub info: ReleaseInfo,
    pub bundled_core_version: Option<String>,
}

fn native(path: &Path) -> Result<()> {
    let cache = object::read::ReadCache::new(File::open(path)?);
    let file = object::File::parse(&cache).context("invalid executable image")?;
    let expected = if cfg!(target_os = "macos") {
        (BinaryFormat::MachO, Architecture::Aarch64)
    } else if cfg!(windows) {
        (BinaryFormat::Pe, Architecture::X86_64)
    } else {
        (BinaryFormat::Elf, Architecture::X86_64)
    };
    ensure!(
        (file.format(), file.architecture()) == expected,
        "executable is not for this OS and architecture"
    );
    Ok(())
}

/// Execute the machine-readable probe on an *already trusted* local binary. Does not discover or start a daemon.
pub fn binary_info(path: &Path) -> Result<ReleaseInfo> {
    Ok(probe(path)?.info)
}

fn probe(path: &Path) -> Result<Probe> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let path = std::path::absolute(path)?;
    let mut cmd = Command::new(&path);
    cmd.current_dir(
        path.parent()
            .context("executable has no parent directory")?,
    );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .arg("--release-info")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot probe {}", path.display()))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::sync_channel(1);
    // Drain concurrently: never wait for a process that is blocked writing to a full pipe.
    // Neither inherited pipes nor a child that prints and then hangs can hold the caller forever.
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take(8193).read_to_end(&mut bytes).map(|_| bytes);
        let _ = tx.send(result);
    });
    let result = (|| {
        let bytes = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .context("release-info probe timed out")??;
        ensure!(bytes.len() <= 8192, "oversized release-info output");
        loop {
            if let Some(status) = child.try_wait()? {
                ensure!(status.success(), "release-info probe exited with {status}");
                break;
            }
            if Instant::now() >= deadline {
                bail!("release-info probe timed out");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let parsed: Probe =
            serde_json::from_slice(&bytes).context("invalid --release-info JSON")?;
        stable(&parsed.info.version)?;
        Ok(parsed)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

pub(super) fn inspect_bundle(
    dir: &Path,
    product: Product,
    version: &str,
    desktop: &ReleaseInfo,
) -> Result<(ReleaseInfo, Option<ReleaseInfo>)> {
    let mut reports = Vec::new();
    for name in product.names() {
        let path = dir.join(name);
        native(&path).with_context(|| format!("checking {name} architecture"))?;
        reports.push(probe(&path).with_context(|| format!("checking {name} release information"))?);
    }
    validate_reports(product, version, desktop, &reports)?;
    let mut reports = reports.into_iter();
    Ok((
        reports.next().expect("verified main binary").info,
        reports.next().map(|core| core.info),
    ))
}

pub(super) fn validate_reports(
    product: Product,
    version: &str,
    desktop: &ReleaseInfo,
    reports: &[Probe],
) -> Result<()> {
    ensure!(
        reports.len() == product.names().len(),
        "incomplete binary set"
    );
    let main = &reports[0];
    ensure!(
        main.info.version == version,
        "binary version does not match release tag"
    );
    match product {
        Product::Core => ensure!(
            desktop.accepts(&main.info),
            "core protocol {}.{} is incompatible with desktop {}.{}",
            main.info.protocol_major,
            main.info.protocol_minor,
            desktop.protocol_major,
            desktop.protocol_minor
        ),
        Product::Desktop => {
            let core = &reports[1].info;
            ensure!(
                main.bundled_core_version.as_deref() == Some(core.version.as_str()),
                "bundled core version does not match desktop declaration"
            );
            ensure!(
                main.info.accepts(core),
                "bundled core protocol is incompatible with desktop"
            );
            ensure!(
                reports[2].info == main.info,
                "CLI does not match desktop release and protocol"
            );
        }
    }
    Ok(())
}
