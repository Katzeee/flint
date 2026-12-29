//! Ephemeral in-memory TLS 1.3 identity and SPKI SHA-256 certificate pinning for Peer sessions.
//!
//! Each backend generates an ephemeral ECDSA P-256 keypair and self-signed certificate in memory.
//! Invites carry the SPKI SHA-256 fingerprint (`fp`); helpers pin `fp` during the TLS 1.3 handshake
//! before sending any secret or credential. 0-RTT early data and TLS 1.2 are disabled.

use anyhow::{Context, Result};
use flint_contracts::remote::{constant_time_eq, sha256_base64url};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error as TlsError, OtherError, ServerConfig,
    SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
};
use std::fmt;

// `ring` builds on Windows MSVC without external CMake/NASM toolchains; scoped allow for
// rustls 0.23's post-quantum deprecation notice.
#[allow(deprecated)]
fn crypto_provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}
use std::sync::Arc;
use tokio_rustls::{TlsAcceptor, TlsConnector};

pub(super) const PEER_TLS_SERVER_NAME: &str = "flint-peer.local";

#[derive(Clone)]
pub(super) struct PeerTlsIdentity {
    fingerprint: String,
    acceptor: TlsAcceptor,
}

impl PeerTlsIdentity {
    pub(super) fn generate() -> Result<Self> {
        let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
            .context("cannot generate ephemeral peer TLS keypair")?;
        let spki_der = key_pair.public_key_der();
        let fingerprint = sha256_base64url(&spki_der);

        let mut params = rcgen::CertificateParams::new(vec![PEER_TLS_SERVER_NAME.to_string()])
            .context("cannot configure ephemeral peer certificate")?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        let cert = params
            .self_signed(&key_pair)
            .context("cannot self-sign ephemeral peer certificate")?;
        let cert_der = cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(key_pair.serialize_der().into());

        let mut server_config = ServerConfig::builder_with_provider(Arc::new(crypto_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .context("cannot configure TLS 1.3 server")?
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .context("cannot attach ephemeral peer certificate")?;
        // Disable 0-RTT early data to prevent RFC 8446 §8 replay.
        server_config.max_early_data_size = 0;

        Ok(Self {
            fingerprint,
            acceptor: TlsAcceptor::from(Arc::new(server_config)),
        })
    }

    pub(super) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(super) fn acceptor(&self) -> TlsAcceptor {
        self.acceptor.clone()
    }
}

pub(super) fn connector_for_fingerprint(expected_fp: String) -> Result<TlsConnector> {
    let verifier = Arc::new(PinnedSpkiVerifier { expected_fp });
    let mut client_config = ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("cannot configure TLS 1.3 client")?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    client_config.enable_early_data = false;
    Ok(TlsConnector::from(Arc::new(client_config)))
}

pub(super) fn server_name() -> ServerName<'static> {
    ServerName::try_from(PEER_TLS_SERVER_NAME).expect("static peer server name is valid")
}

#[derive(Debug)]
pub(super) struct FingerprintMismatchError {
    pub(super) expected: String,
    pub(super) actual: String,
}

impl fmt::Display for FingerprintMismatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let exp = &self.expected[..self.expected.len().min(12)];
        let act = &self.actual[..self.actual.len().min(12)];
        write!(
            f,
            "server public-key fingerprint mismatch (expected {exp}…, got {act}…)"
        )
    }
}

impl std::error::Error for FingerprintMismatchError {}

#[derive(Debug)]
struct PinnedSpkiVerifier {
    expected_fp: String,
}

impl ServerCertVerifier for PinnedSpkiVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        let spki_der = extract_spki_der(end_entity.as_ref())
            .ok_or_else(|| TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
        let actual_fp = sha256_base64url(spki_der);
        if !constant_time_eq(actual_fp.as_bytes(), self.expected_fp.as_bytes()) {
            return Err(TlsError::InvalidCertificate(CertificateError::Other(OtherError(
                Arc::new(FingerprintMismatchError {
                    expected: self.expected_fp.clone(),
                    actual: actual_fp,
                }),
            ))));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::InvalidMessage(rustls::InvalidMessage::InvalidContentType))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &crypto_provider().signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        crypto_provider().signature_verification_algorithms.supported_schemes()
    }
}

/// Extracts the raw DER-encoded `SubjectPublicKeyInfo` TLV from a DER X.509 certificate.
///
/// X.509 Certificate ::= SEQUENCE {
///   tbsCertificate SEQUENCE {
///     [0] EXPLICIT version OPTIONAL,
///     serialNumber INTEGER,
///     signature AlgorithmIdentifier,
///     issuer Name,
///     validity Validity,
///     subject Name,
///     subjectPublicKeyInfo SubjectPublicKeyInfo,
///     ...
///   },
///   ...
/// }
pub(super) fn extract_spki_der(cert_der: &[u8]) -> Option<&[u8]> {
    let (cert_tag, cert_val, _) = read_tlv(cert_der)?;
    if cert_tag != 0x30 {
        return None;
    }
    let (tbs_tag, mut cursor, _) = read_tlv(cert_val)?;
    if tbs_tag != 0x30 {
        return None;
    }
    // Optional [0] EXPLICIT version
    if cursor.first() == Some(&0xA0) {
        let (_, _, rest) = read_tlv(cursor)?;
        cursor = rest;
    }
    // Skip serialNumber, signature, issuer, validity, subject (5 elements)
    for _ in 0..5 {
        let (_, _, rest) = read_tlv(cursor)?;
        cursor = rest;
    }
    // Next TLV is subjectPublicKeyInfo (SEQUENCE, tag 0x30)
    let (spki_tag, _, rest) = read_tlv(cursor)?;
    if spki_tag != 0x30 {
        return None;
    }
    let spki_len = cursor.len() - rest.len();
    Some(&cursor[..spki_len])
}

fn read_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let &tag = input.first()?;
    let &len_byte = input.get(1)?;
    let (len, header_len) = if (len_byte & 0x80) == 0 {
        (usize::from(len_byte), 2usize)
    } else {
        let num_bytes = usize::from(len_byte & 0x7F);
        if num_bytes == 0 || num_bytes > 4 {
            return None;
        }
        let len_slice = input.get(2..2 + num_bytes)?;
        let mut len = 0usize;
        for &b in len_slice {
            len = (len << 8) | usize::from(b);
        }
        (len, 2 + num_bytes)
    };
    let end = header_len.checked_add(len)?;
    let value = input.get(header_len..end)?;
    let rest = input.get(end..)?;
    Some((tag, value, rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    #[test]
    fn spki_extractor_matches_rcgen_public_key_der() -> Result<()> {
        let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let params = rcgen::CertificateParams::new(vec![PEER_TLS_SERVER_NAME.to_string()])?;
        let cert = params.self_signed(&key_pair)?;
        let extracted = extract_spki_der(cert.der().as_ref()).expect("SPKI extracted");
        assert_eq!(extracted, key_pair.public_key_der().as_slice());
        Ok(())
    }

    #[tokio::test]
    async fn tls13_pinning_accepts_matching_fp_and_rejects_mismatch() -> Result<()> {
        let identity = PeerTlsIdentity::generate()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        // 1. Matching fingerprint succeeds
        let acceptor = identity.acceptor();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await?;
            let mut tls = acceptor.accept(sock).await?;
            let mut buf = [0u8; 4];
            tls.read_exact(&mut buf).await?;
            tls.write_all(b"pong").await?;
            tls.shutdown().await?;
            Result::<_>::Ok((listener, buf))
        });

        let connector = connector_for_fingerprint(identity.fingerprint().to_string())?;
        let mut client = connector
            .connect(server_name(), TcpStream::connect(addr).await?)
            .await?;
        client.write_all(b"ping").await?;
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).await?;
        assert_eq!(&reply, b"pong");
        let (listener, received) = server.await??;
        assert_eq!(&received, b"ping");

        // 2. Wrong fingerprint is rejected during handshake before any data flows
        let acceptor = identity.acceptor();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await?;
            let _ = acceptor.accept(sock).await;
            Result::<()>::Ok(())
        });
        let wrong_fp = sha256_base64url(b"not-the-right-key");
        let bad_connector = connector_for_fingerprint(wrong_fp)?;
        let handshake = bad_connector
            .connect(server_name(), TcpStream::connect(addr).await?)
            .await;
        assert!(handshake.is_err(), "mismatched fingerprint must fail TLS handshake");
        let _ = server.await;
        Ok(())
    }
}
