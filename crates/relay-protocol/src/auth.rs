use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use ::aws_lc_rs::signature::{ML_DSA_65_SIGNING, PqdsaKeyPair};
use pkcs8::der::Decode;
use pkcs8::{AlgorithmIdentifierRef, ObjectIdentifier, PrivateKeyInfo, SubjectPublicKeyInfoRef};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{AlwaysResolvesClientRawPublicKeys, Resumption};
use rustls::crypto::{
    CryptoProvider, WebPkiSupportedAlgorithms, aws_lc_rs, verify_tls13_signature_with_raw_key,
};
use rustls::pki_types::{
    CertificateDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime,
};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{AlwaysResolvesServerRawPublicKeys, NoServerSessionStorage};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, Connection, DigitallySignedStruct,
    DistinguishedName, Error, ServerConfig, ServerConnection, SignatureScheme,
};
use zeroize::Zeroizing;

pub(crate) const ALPN: &[u8] = b"astynomux-relay/1";
const SCHEME: SignatureScheme = SignatureScheme::ML_DSA_65;
// RFC 9881: id-ml-dsa-65, absent parameters, 1952 octets of public key.
const ML_DSA_65: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.3.18");

fn check_algorithm(alg: AlgorithmIdentifierRef<'_>) -> Result<(), Error> {
    if alg.oid != ML_DSA_65 || alg.parameters.is_some() {
        return Err(Error::General("expected an ML-DSA-65 key".into()));
    }
    Ok(())
}

pub(crate) fn public_bytes(spki: &[u8]) -> Result<&[u8], Error> {
    let bad = || Error::InvalidCertificate(CertificateError::BadEncoding);
    let key = SubjectPublicKeyInfoRef::from_der(spki).map_err(|_| bad())?;
    check_algorithm(key.algorithm)?;
    key.subject_public_key
        .as_bytes()
        .filter(|k| k.len() == 1952)
        .ok_or_else(bad)
}

/// An endpoint's ML-DSA-65 signing key. Distribute only the public SPKI to its peer.
#[derive(Clone)]
pub struct Identity(Arc<CertifiedKey>);

impl Identity {
    /// Generate a fresh ML-DSA-65 identity in RFC 9881 seed-only PKCS#8 format.
    pub fn generate_pkcs8() -> io::Result<Zeroizing<Vec<u8>>> {
        let pair = PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).map_err(io::Error::other)?;
        let der = pair.to_pkcs8v1().map_err(io::Error::other)?;
        Ok(Zeroizing::new(der.as_ref().to_vec()))
    }

    /// Import one DER-encoded PKCS#8 private key, deriving the advertised SPKI from it.
    pub fn from_pkcs8(der: Vec<u8>) -> Result<Self, Error> {
        Self::from_pkcs8_der(&Zeroizing::new(der))
    }

    /// Import a borrowed PKCS#8 key. The caller is responsible for wiping its input.
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self, Error> {
        let info = PrivateKeyInfo::from_der(der)
            .map_err(|_| Error::General("invalid PKCS#8 DER".into()))?;
        check_algorithm(info.algorithm)?;
        let key = aws_lc_rs::sign::any_supported_type(&PrivatePkcs8KeyDer::from(der).into())?;
        if key.choose_scheme(&[SCHEME]).is_none() {
            return Err(Error::General("key cannot sign with ML-DSA-65".into()));
        }
        let public = key
            .public_key()
            .ok_or_else(|| Error::General("signing key has no SPKI".into()))?;
        let raw = public_bytes(public.as_ref())?;
        if info.public_key.is_some_and(|declared| declared != raw) {
            return Err(Error::General("inconsistent PKCS#8 public key".into()));
        }
        // rustls represents the RFC 7250 Certificate message as a singleton SPKI, not an X.509 chain.
        let cert = CertificateDer::from(public.as_ref().to_vec());
        Ok(Self(Arc::new(CertifiedKey::new(vec![cert], key))))
    }

    /// Return the canonical DER SubjectPublicKeyInfo to pin out of band.
    pub fn public_key(&self) -> &[u8] {
        self.0.cert[0].as_ref()
    }

    pub(crate) fn sign_admission_message(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        self.0
            .key
            .choose_scheme(&[SCHEME])
            .expect("validated ML-DSA-65 signing key")
            .sign(message)
    }
}

#[derive(Debug)]
struct PeerPin {
    spki: Box<[u8]>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl PeerPin {
    fn verify_pin(
        &self,
        cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
    ) -> Result<(), Error> {
        if !intermediates.is_empty() || cert.as_ref() != self.spki.as_ref() {
            return Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(())
    }
}

// rustls splits verifiers by role, but both roles must use identical CertificateVerify policy.
macro_rules! pinned_signatures {
    () => {
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SCHEME]
        }
        fn requires_raw_public_keys(&self) -> bool {
            true
        }

        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Err(Error::General("TLS 1.2 is not supported".into()))
        }

        fn verify_tls13_signature(
            &self,
            msg: &[u8],
            cert: &CertificateDer<'_>,
            sig: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            if sig.scheme != SCHEME {
                return Err(
                    rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into(),
                );
            }
            verify_tls13_signature_with_raw_key(
                msg,
                &SubjectPublicKeyInfoDer::from(cert.as_ref()),
                sig,
                &self.algorithms,
            )
        }
    };
}

impl ServerCertVerifier for PeerPin {
    pinned_signatures!();

    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.verify_pin(cert, intermediates)?;
        Ok(ServerCertVerified::assertion())
    }
}

impl ClientCertVerifier for PeerPin {
    pinned_signatures!();

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.verify_pin(cert, intermediates)?;
        Ok(ClientCertVerified::assertion())
    }
}

fn profile(
    identity: &Identity,
    peer_spki: &[u8],
) -> Result<(Arc<CryptoProvider>, Arc<PeerPin>), Error> {
    public_bytes(peer_spki)?;
    if peer_spki == identity.public_key() {
        return Err(Error::General("peer pin is the local signing key".into()));
    }
    let provider = CryptoProvider {
        cipher_suites: vec![aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384],
        kx_groups: vec![aws_lc_rs::kx_group::X25519MLKEM768],
        ..aws_lc_rs::default_provider()
    };
    let pin = PeerPin {
        spki: peer_spki.into(),
        algorithms: provider.signature_verification_algorithms,
    };
    Ok((Arc::new(provider), Arc::new(pin)))
}

pub(crate) fn client(identity: &Identity, peer_spki: &[u8]) -> Result<Connection, Error> {
    ClientConnection::new(client_config(identity, peer_spki)?, server_name())
        .map(Connection::Client)
}

// Required by rustls; neither used as an identifier nor transmitted via SNI.
pub(crate) fn server_name() -> ServerName<'static> {
    ServerName::from(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

pub(crate) fn client_config(
    identity: &Identity,
    peer_spki: &[u8],
) -> Result<Arc<ClientConfig>, Error> {
    let (provider, pin) = profile(identity, peer_spki)?;
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(pin)
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(
            identity.0.clone(),
        )));
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.resumption = Resumption::disabled();
    config.enable_sni = false;
    config.enable_early_data = false;
    Ok(Arc::new(config))
}

pub(crate) fn server(identity: &Identity, peer_spki: &[u8]) -> Result<Connection, Error> {
    ServerConnection::new(server_config(identity, peer_spki)?).map(Connection::Server)
}

pub(crate) fn server_config(
    identity: &Identity,
    peer_spki: &[u8],
) -> Result<Arc<ServerConfig>, Error> {
    let (provider, pin) = profile(identity, peer_spki)?;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(pin)
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(
            identity.0.clone(),
        )));
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    Ok(Arc::new(config))
}
