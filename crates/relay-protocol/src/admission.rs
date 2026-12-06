//! Proof of possession for an ASR1 carrier with a configured identity registry.
//! The wire response to `C || nonce` is `SPKI || signature`, with no length fields.
//! The signature authenticates `domain || hello || nonce`, not any later TLS records.

use std::io;

use aws_lc_rs::{
    digest::{SHA256, digest},
    rand,
    signature::{ML_DSA_65, UnparsedPublicKey},
};

use crate::{Identity, auth::public_bytes, invalid};

/// RFC 9881 SPKI: outer SEQUENCE header, AlgorithmIdentifier, BIT STRING header,
/// unused-bits octet, and the raw ML-DSA-65 public key, respectively.
pub const SPKI_LEN: usize = 4 + 13 + 4 + 1 + 1952;
pub const SIGNATURE_LEN: usize = 3309;
const DOMAIN: &[u8] = b"astynomux ASR1 admission\0";

/// Require a canonical DER SubjectPublicKeyInfo for an ML-DSA-65 public key.
pub fn validate_spki(spki: &[u8]) -> io::Result<()> {
    public_bytes(spki).map(|_| ()).map_err(invalid)
}

/// SHA-256 of the exact DER SPKI, as used in both ASR1 routing fields.
pub fn fingerprint(spki: &[u8]) -> [u8; 32] {
    digest(&SHA256, spki).as_ref().try_into().expect("SHA-256")
}

/// Generate a fresh challenge for this single registration attempt.
pub fn nonce() -> io::Result<[u8; 32]> {
    let mut nonce = [0; 32];
    rand::fill(&mut nonce).map_err(io::Error::other)?;
    Ok(nonce)
}

fn validate(spki: &[u8], hello: &[u8; 69]) -> io::Result<()> {
    if spki.len() != SPKI_LEN
        || &hello[..4] != b"ASR1"
        || !matches!(hello[4], b'W' | b'D' | b'Q')
        || hello[5..37] == hello[37..]
        || hello[5..37] != fingerprint(spki)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid ASR1 identity or route",
        ));
    }
    Ok(())
}

fn transcript(hello: &[u8; 69], nonce: &[u8; 32]) -> [u8; DOMAIN.len() + 69 + 32] {
    let mut bytes = [0; DOMAIN.len() + 69 + 32];
    let (domain, rest) = bytes.split_at_mut(DOMAIN.len());
    domain.copy_from_slice(DOMAIN);
    let (preface, challenge) = rest.split_at_mut(hello.len());
    preface.copy_from_slice(hello);
    challenge.copy_from_slice(nonce);
    bytes
}

/// Return only the signature. The authenticated identity's SPKI precedes it on the wire.
pub fn sign(id: &Identity, hello: &[u8; 69], nonce: &[u8; 32]) -> io::Result<Vec<u8>> {
    validate(id.public_key(), hello)?;
    id.sign_admission_message(&transcript(hello, nonce))
        .map_err(invalid)
}

/// Validate the exact wire encodings, claimed fingerprint and proof of possession.
/// Registry authorization of **both** fingerprints is a separate, mandatory check.
pub fn verify(spki: &[u8], hello: &[u8; 69], nonce: &[u8; 32], sig: &[u8]) -> io::Result<()> {
    if sig.len() != SIGNATURE_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid ASR1 signature length",
        ));
    }
    validate(spki, hello)?;
    let raw = public_bytes(spki).map_err(invalid)?;
    UnparsedPublicKey::new(&ML_DSA_65, raw)
        .verify(&transcript(hello, nonce), sig)
        .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "invalid ASR1 signature"))
}
