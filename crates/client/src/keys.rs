//! Local relay identities. References are public fingerprints, not paths or secrets.
//! Keychain operations are synchronous and may prompt the current OS user.

use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use astynomux_relay_protocol::{Identity, admission};
#[cfg(target_os = "macos")]
use keyring::macos as native;
#[cfg(target_os = "linux")]
use keyring::secret_service as native;
#[cfg(target_os = "windows")]
use keyring::windows as native;

const SERVICE: &str = "org.astynomux.relay.identity.v1";

fn entry(fingerprint: &str) -> Result<Box<keyring::Credential>> {
    ensure!(
        fingerprint.len() == 64
            && fingerprint
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "expected a lowercase SHA-256 relay identity fingerprint"
    );
    // Select the OS credential directly: never use keyring's default builder
    // (which is process-replaceable and falls back to a mock on other targets).
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        native::default_credential_builder()
            .build(None, SERVICE, fingerprint)
            .context("opening native relay identity store")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    anyhow::bail!("native relay identity storage is unavailable on this platform")
}

fn reference(id: &Identity) -> String {
    hex::encode(admission::fingerprint(id.public_key()))
}

/// Generate an independent identity in the native credential store. Return only its reference.
pub fn generate() -> Result<String> {
    let der = Identity::generate_pkcs8()?;
    let fingerprint = reference(&Identity::from_pkcs8_der(&der)?);
    entry(&fingerprint)?
        .set_secret(&der)
        .context("storing relay identity")?;
    Ok(fingerprint)
}

/// Load an identity and verify the store did not return a different key under this reference.
pub fn load(fingerprint: &str) -> Result<Identity> {
    let der = entry(fingerprint)?
        .get_secret()
        .context("reading relay identity")?;
    let identity = Identity::from_pkcs8(der).context("loading stored relay identity")?;
    ensure!(
        reference(&identity) == fingerprint,
        "stored relay identity fingerprint mismatch"
    );
    Ok(identity)
}

/// Resolve a previously exported public SPKI to its existing native identity.
/// This does not import private key material or create a missing credential.
pub fn from_public_file(path: &Path) -> Result<String> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        // A FIFO is not a pin file. Do not wait for a writer just to reject it.
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let mut file = options.open(path).context("opening relay public key")?;
    ensure!(
        file.metadata()?.is_file(),
        "expected a relay public key file"
    );
    let mut spki = [0; admission::SPKI_LEN];
    file.read_exact(&mut spki)
        .context("reading relay public key")?;
    ensure!(
        file.read(&mut [0])? == 0,
        "trailing data in relay public key file"
    );
    admission::validate_spki(&spki).context("invalid relay public key")?;
    let fingerprint = hex::encode(admission::fingerprint(&spki));
    let id = load(&fingerprint)?;
    ensure!(
        id.public_key() == spki.as_slice(),
        "relay public key does not match stored identity"
    );
    Ok(fingerprint)
}

/// Atomically write only the public DER SPKI, suitable for a remote peer's pin file.
pub fn export_public(fingerprint: &str, path: &Path) -> Result<()> {
    let identity = load(fingerprint)?;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    staged.write_all(identity.public_key())?;
    staged.as_file().sync_all()?;
    staged.persist(path).context("exporting relay public key")?;
    Ok(())
}

/// Delete this native credential. Existing in-memory identities are not revoked by deletion.
pub fn remove(fingerprint: &str) -> Result<()> {
    entry(fingerprint)?
        .delete_credential()
        .context("deleting relay identity")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_noncanonical_references_before_opening_store() {
        for bad in [
            "A".repeat(64),
            "../secret".into(),
            "a".repeat(63),
            "g".repeat(64),
        ] {
            assert!(entry(&bad).is_err());
        }
    }

    #[test]
    #[ignore = "requires a live, unlocked native credential store"]
    fn native_keychain_round_trip() -> Result<()> {
        // Ensure failures after generation do not leave a private test key behind.
        struct Cleanup(Option<String>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(fp) = &self.0 {
                    let _ = remove(fp);
                }
            }
        }
        let mut cleanup = Cleanup(Some(generate()?));
        let fp = cleanup.0.as_deref().unwrap();
        let id = load(fp)?;
        let dir = tempfile::tempdir()?;
        let pin = dir.path().join("peer.spki");
        export_public(fp, &pin)?;
        assert_eq!(from_public_file(&pin)?, fp);
        let public = std::fs::read(&pin)?;
        assert_eq!(hex::encode(admission::fingerprint(&public)), fp);
        File::options().append(true).open(&pin)?.write_all(&[0])?;
        assert!(from_public_file(&pin).is_err());
        export_public(fp, &pin)?;
        let mut hello = [0; 69];
        hello[..5].copy_from_slice(b"ASR1W");
        hello[5..37].copy_from_slice(&admission::fingerprint(&public));
        let nonce = admission::nonce()?;
        admission::verify(
            &public,
            &hello,
            &nonce,
            &admission::sign(&id, &hello, &nonce)?,
        )?;

        // Even a valid but misfiled replacement must not silently impersonate this reference.
        entry(fp)?.set_secret(&Identity::generate_pkcs8()?)?;
        assert!(load(fp).is_err());
        assert!(from_public_file(&pin).is_err());
        remove(fp)?;
        assert!(matches!(
            entry(fp)?.get_secret(),
            Err(keyring::Error::NoEntry)
        ));
        cleanup.0 = None;
        Ok(())
    }
}
