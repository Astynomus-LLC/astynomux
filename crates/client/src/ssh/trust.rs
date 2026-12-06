use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use astynomux_core::transport::ensure_private_dir;
use russh::keys::ssh_key::Fingerprint;
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub(super) struct PinFile(PathBuf);

impl PinFile {
    pub(super) fn new(directory: &Path, host: &str, port: u16) -> Self {
        // User names and display names are not host identities. Keep DNS, IPv6
        // literals and arbitrary addresses out of native filesystem paths.
        let endpoint = format!("[{host}]:{port}");
        let name = hex::encode(Sha256::digest(endpoint.as_bytes()));
        Self(directory.join(format!("{name}.pin")))
    }

    fn directory(&self) -> &Path {
        self.0.parent().expect("pin filename has a directory")
    }

    fn read(&self) -> Result<Option<Fingerprint>> {
        let metadata = match fs::symlink_metadata(&self.0) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            metadata.is_file() && metadata.len() <= 128,
            "malformed host pin file"
        );
        let value = fs::read_to_string(&self.0)?;
        Ok(Some(
            value
                .trim_end()
                .parse()
                .context("malformed SSH fingerprint")?,
        ))
    }

    pub(super) fn load(self) -> Result<(Self, Option<Fingerprint>)> {
        ensure_private_dir(self.directory()).context("checking private SSH trust directory")?;
        let expected = self
            .read()
            .with_context(|| format!("reading host pin {}", self.0.display()))?;
        Ok((self, expected))
    }

    pub(super) fn install(&self, observed: Fingerprint) -> Result<()> {
        ensure_private_dir(self.directory()).context("checking private SSH trust directory")?;
        let mut staged = tempfile::NamedTempFile::new_in(self.directory())?;
        writeln!(staged, "{observed}")?;
        staged.as_file().sync_all()?;
        match staged.persist_noclobber(&self.0) {
            Ok(_) => Ok(()),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                // Two windows/processes may have reviewed keys concurrently.
                // Do not overwrite either pin or authenticate a losing challenge.
                verify(
                    self.read()?.context("accepted SSH host pin disappeared")?,
                    observed,
                )
            }
            Err(e) => {
                Err(e.error).with_context(|| format!("saving SSH host pin {}", self.0.display()))
            }
        }
    }
}

pub(super) fn verify(expected: Fingerprint, observed: Fingerprint) -> Result<()> {
    ensure!(
        expected == observed,
        "SSH host key changed: expected {expected}, received {observed}; refusing connection"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn competing_acceptances_cannot_replace_a_host_pin() -> Result<()> {
        let root = crate::socket_test_dir()?;
        let dir = root.path().join("trust");
        let pin = || PinFile::new(&dir, "build.example", 2222);
        let (first, _) = pin().load()?;
        let (second, _) = pin().load()?;
        let original = Fingerprint::Sha256([1; 32]);
        let changed = Fingerprint::Sha256([2; 32]);
        first.install(original)?;
        assert!(second.install(changed).is_err());
        assert_eq!(pin().load()?.1, Some(original));
        assert_eq!(PinFile::new(&dir, "build.example", 22).load()?.1, None);
        Ok(())
    }
}
