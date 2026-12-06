use astynomux_relay_protocol::{Identity, admission::*};
use aws_lc_rs::signature::{ML_DSA_65, UnparsedPublicKey};
use pkcs8::{PrivateKeyInfo, der::Decode};

fn identity() -> Identity {
    Identity::from_pkcs8_der(&Identity::generate_pkcs8().unwrap()).unwrap()
}

fn hello(id: &Identity, peer: &Identity) -> [u8; 69] {
    let mut hello = [0; 69];
    hello[..5].copy_from_slice(b"ASR1D");
    hello[5..37].copy_from_slice(&fingerprint(id.public_key()));
    hello[37..].copy_from_slice(&fingerprint(peer.public_key()));
    hello
}

#[test]
fn generated_key_is_importable_seed_pkcs8_and_fits_windows_credentials() {
    let der = Identity::generate_pkcs8().unwrap();
    let info = PrivateKeyInfo::from_der(&der).unwrap();
    // RFC 9881 seed CHOICE [0] IMPLICIT OCTET STRING. An expanded key won't fit.
    assert_eq!(info.private_key.len(), 34);
    assert!(info.private_key.starts_with(&[0x80, 32]));
    assert!(der.len() <= 5 * 512); // CRED_MAX_CREDENTIAL_BLOB_SIZE
    let id = Identity::from_pkcs8_der(&der).unwrap();
    assert_eq!(id.public_key().len(), SPKI_LEN);
    assert_ne!(id.public_key(), identity().public_key());
}

#[test]
fn admission_is_domain_separated_and_binds_both_identities_role_and_nonce() {
    let (id, peer) = (identity(), identity());
    let hello = hello(&id, &peer);
    let challenge = nonce().unwrap();
    let sig = sign(&id, &hello, &challenge).unwrap();
    let spki = id.public_key();
    assert_eq!(sig.len(), SIGNATURE_LEN);
    verify(spki, &hello, &challenge, &sig).unwrap();
    // Check the wire transcript independently of the library's two endpoints.
    let mut wire = b"astynomux ASR1 admission\0".to_vec();
    wire.extend_from_slice(&hello);
    wire.extend_from_slice(&challenge);
    let key = UnparsedPublicKey::new(&ML_DSA_65, spki);
    key.verify(&wire, &sig).unwrap();
    assert!(key.verify(&wire[wire.len() - 101..], &sig).is_err());

    for role in [b'W', b'Q'] {
        let mut other = hello;
        other[4] = role;
        assert!(verify(spki, &other, &challenge, &sig).is_err());
        let other_sig = sign(&id, &other, &challenge).unwrap();
        verify(spki, &other, &challenge, &other_sig).unwrap();
        assert!(verify(spki, &hello, &challenge, &other_sig).is_err());
    }
    for i in [5, 36, 37, 68] {
        let mut other = hello;
        other[i] ^= 1;
        assert!(verify(spki, &other, &challenge, &sig).is_err());
    }
    let mut next = challenge;
    next[31] ^= 1;
    assert!(verify(spki, &hello, &next, &sig).is_err());
    assert!(sign(&peer, &hello, &challenge).is_err());
}

#[test]
fn reject_malformed_admission_proofs_and_routes() {
    // A malicious signer is not constrained by admission::sign's validation.
    // Use the backend directly to sign invalid routes and alternate SPKI encodings.
    use aws_lc_rs::signature::{ML_DSA_65_SIGNING, PqdsaKeyPair};
    let der = Identity::generate_pkcs8().unwrap();
    let signer = PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, &der).unwrap();
    let id = Identity::from_pkcs8_der(&der).unwrap();
    let peer = identity();
    let spki = id.public_key();
    let hello = hello(&id, &peer);
    let nonce = nonce().unwrap();
    let mut sig = sign(&id, &hello, &nonce).unwrap();
    assert!(verify(&spki[1..], &hello, &nonce, &sig).is_err());
    assert!(verify(spki, &hello, &nonce, &sig[1..]).is_err());
    sig.push(0);
    assert!(verify(spki, &hello, &nonce, &sig).is_err());
    sig.pop();
    sig[0] ^= 1;
    assert!(verify(spki, &hello, &nonce, &sig).is_err());
    let reject_even_if_signed = |key: &[u8], claimed: &[u8; 69]| {
        let wire = [b"astynomux ASR1 admission\0".as_slice(), claimed, &nonce].concat();
        let mut signed = vec![0; SIGNATURE_LEN];
        signer.sign(&wire, &mut signed).unwrap();
        assert!(verify(key, claimed, &nonce, &signed).is_err());
    };
    for (index, value) in [(0, b'Z'), (4, b'?')] {
        let mut bad = hello;
        bad[index] = value;
        assert!(sign(&id, &bad, &nonce).is_err());
        reject_even_if_signed(spki, &bad);
    }
    let mut self_route = hello;
    self_route.copy_within(5..37, 37);
    assert!(sign(&id, &self_route, &nonce).is_err());
    reject_even_if_signed(spki, &self_route);
    let mut false_claim = hello;
    false_claim[5] ^= 1;
    reject_even_if_signed(spki, &false_claim);

    // Verify the canonical DER itself even when its fingerprint is claimed
    // correctly and the trailing 1952 bytes are the signer's valid raw key.
    let mut malformed = spki.to_vec();
    malformed[0] ^= 1;
    false_claim[5..37].copy_from_slice(&fingerprint(&malformed));
    reject_even_if_signed(&malformed, &false_claim);
}
