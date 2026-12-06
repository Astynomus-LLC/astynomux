use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

fn cargo(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(env!("CARGO_MANIFEST_DIR")).args(args);
    cmd
}

fn stdout(mut cmd: Command) -> Result<Vec<u8>> {
    let output = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    ensure!(
        output.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

/// Cargo doesn't build dev targets of Git dependencies as workspace targets.
/// Use the exact checkout Cargo resolved, including the fixture's own lockfile.
/// Keep its target directory outside Cargo's (possibly read-only) source cache.
pub(super) fn fixture() -> Result<PathBuf> {
    let metadata: Value = serde_json::from_slice(&stdout(cargo(&[
        "metadata",
        "--locked",
        "--format-version",
        "1",
        "--filter-platform",
        "host-tuple",
    ]))?)?;
    let manifest = metadata["packages"]
        .as_array()
        .and_then(|packages| packages.iter().find(|p| p["name"] == "astynomux-core"))
        .and_then(|p| p["manifest_path"].as_str())
        .context("resolved astynomux-core manifest")?;
    let target_dir = metadata["target_directory"]
        .as_str()
        .context("Cargo target directory")?;
    let mut cmd = cargo(&[
        "test",
        "--locked",
        "--no-run",
        "--test",
        "acp_e2e",
        "--message-format=json-render-diagnostics",
        "--manifest-path",
        manifest,
        "--target-dir",
    ]);
    cmd.arg(Path::new(target_dir).join("acp-fixture"));
    let messages = stdout(cmd)?;
    for msg in serde_json::Deserializer::from_slice(&messages).into_iter::<Value>() {
        let msg = msg?;
        if msg["reason"] == "compiler-artifact"
            && msg["target"]["name"] == "acp_e2e"
            && let Some(exe) = msg["executable"].as_str()
        {
            return Ok(PathBuf::from(exe));
        }
    }
    bail!("Cargo did not report the pinned acp_e2e executable")
}
