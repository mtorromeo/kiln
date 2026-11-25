//! The certificate checks that `credentials.toml` sets for a TLS server,
//! shared by HTTPS, WebDAV over HTTPS and FTPS.
//!
//! A login's `fingerprint` pins the server's certificate: the certificate
//! must have that SHA-256, and Kiln checks no chain, name or date, because
//! the user chose that certificate. `insecure = true` turns the check off.
//! A pin is a stricter check than none, so it wins over `insecure`.
//! Without either, the CA store of `SSL_CERT_FILE` checks the server.
//!
//! The handshake's signatures are always checked with the certificate's
//! key, so a copy of the certificate without its key does not pass.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::Digest as _;

use crate::finder::model::credentials::Login;

/// The connect timeout of a client of a server's own.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The SHA-256 of `sha256:<hex>`. The prefix may be in any case, and the
/// hex digits may have colons between them, as `openssl x509 -fingerprint`
/// prints them.
pub fn parse_fingerprint(text: &str) -> Result<[u8; 32]> {
    let text = text.trim();
    let hex = match text.get(..7) {
        Some(p) if p.eq_ignore_ascii_case("sha256:") => &text[7..],
        _ => bail!("the fingerprint {text:?} must start with sha256:"),
    };
    let digits: Vec<u32> = hex
        .chars()
        .filter(|&c| c != ':')
        .map(|c| c.to_digit(16))
        .collect::<Option<_>>()
        .with_context(|| format!("the fingerprint {text:?} has a character that is not hex"))?;
    ensure!(
        digits.len() == 64,
        "the fingerprint {text:?} must have 64 hex digits"
    );
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(digits.chunks(2)) {
        // Each digit is below 16, so the pair fits in a byte.
        *byte = (pair[0] * 16 + pair[1]) as u8;
    }
    Ok(out)
}

/// Whether `cert` is the certificate with the SHA-256 `pin`.
pub fn matches_pin(cert: &CertificateDer<'_>, pin: &[u8; 32]) -> bool {
    sha2::Sha256::digest(cert.as_ref()).as_slice() == pin
}

/// A rustls configuration that accepts only the certificate with the
/// SHA-256 `pin`.
pub fn pinned_config(pin: [u8; 32]) -> Result<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let algorithms = provider.signature_verification_algorithms;
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("setting up TLS")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned { pin, algorithms }))
        .with_no_client_auth())
}

/// The reqwest client for an HTTPS server with `login`: `shared`, the
/// worker's own, unless the login pins the certificate or turns the check
/// off. Either needs a client of its own, because a reqwest client has one
/// TLS configuration for every host.
pub fn reqwest_client(
    login: &Login,
    shared: &reqwest::Client,
    user_agent: &str,
) -> Result<reqwest::Client> {
    if login.fingerprint.is_none() && !login.insecure {
        return Ok(shared.clone());
    }
    let builder = reqwest::Client::builder()
        .user_agent(user_agent)
        .connect_timeout(CONNECT_TIMEOUT);
    let builder = match &login.fingerprint {
        Some(fp) => builder.tls_backend_preconfigured(pinned_config(parse_fingerprint(fp)?)?),
        None => builder.tls_danger_accept_invalid_certs(true),
    };
    builder
        .build()
        .context("building the HTTP client of the server")
}

/// The certificate check of a pinned server. It compares the server's
/// certificate with the pin, and checks the handshake's signatures with
/// the certificate's key as rustls does.
#[derive(Debug)]
pub struct Pinned {
    pub pin: [u8; 32],
    pub algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if matches_pin(end_entity, &self.pin) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use rustls::pki_types::PrivateKeyDer;
    use rustls::pki_types::pem::PemObject;

    use super::*;

    /// A self-signed certificate for 127.0.0.1 and localhost, made with
    /// `openssl req -x509 -newkey ec`, valid until 2126.
    pub(crate) const CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBejCCASCgAwIBAgIUGH4XCcfUGyPFSPRm10KrHsqQBPowCgYIKoZIzj0EAwIw
FDESMBAGA1UEAwwJbG9jYWxob3N0MCAXDTI2MTExODE1MjgwM1oYDzIxMjYxMDI1
MTUyODAzWjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjO
PQMBBwNCAASNYzqLEHa8k73VD+vDiArKYJur6ZXeBAjTCpiOyAzIJL/yP54L23RI
HuTxXFORks8HWVQaqYky3DFliIhKGEMoo04wTDAdBgNVHQ4EFgQUHmYwJcSSIy8f
J+RJf9YeColxnIYwDwYDVR0TAQH/BAUwAwEB/zAaBgNVHREEEzARhwR/AAABggls
b2NhbGhvc3QwCgYIKoZIzj0EAwIDSAAwRQIhAMtFxmzXHWz7yhwKHyWHQw5VNVdV
M1jrdsL4nqbC1xN9AiBJZWEMLwnXs0714Hm6en4gLyhQjt0NQUYjw/U/nWS18Q==
-----END CERTIFICATE-----
";
    pub(crate) const KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgER3Swm6UmZ0EwrAy
iqfV5TGB6vMltmDAGgRAupvGnrOhRANCAASNYzqLEHa8k73VD+vDiArKYJur6ZXe
BAjTCpiOyAzIJL/yP54L23RIHuTxXFORks8HWVQaqYky3DFliIhKGEMo
-----END PRIVATE KEY-----
";
    /// `openssl x509 -fingerprint -sha256` of [`CERT`].
    pub(crate) const FINGERPRINT: &str = "sha256:57:56:B1:34:5D:8D:05:3D:8D:B4:96:39:73:9D:CF:5D:01:31:08:34:53:45:C2:4D:E6:C1:B9:2B:E5:39:2E:FF";

    /// The rustls configuration of a server with [`CERT`].
    pub(crate) fn server_config() -> Arc<rustls::ServerConfig> {
        let cert = CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap();
        Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
        )
    }

    /// An HTTPS server with [`CERT`] that answers every request with
    /// `response`, on its own thread, until the test ends. Returns its port.
    pub(crate) fn https_server(response: &'static [u8]) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = server_config();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(tcp) = conn else { return };
                let config = config.clone();
                std::thread::spawn(move || {
                    let Ok(server) = rustls::ServerConnection::new(config) else {
                        return;
                    };
                    let mut tls = rustls::StreamOwned::new(server, tcp);
                    let mut request = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tls.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let _ = tls.write_all(response);
                    let _ = tls.flush();
                    tls.conn.send_close_notify();
                    let _ = tls.flush();
                });
            }
        });
        port
    }

    #[test]
    fn parses_fingerprints() {
        let hex = "3f0a".repeat(16);
        let pin = parse_fingerprint(&format!("sha256:{hex}")).unwrap();
        assert_eq!(&pin[..2], &[0x3f, 0x0a]);
        let colons: Vec<String> = hex
            .as_bytes()
            .chunks(2)
            .map(|c| String::from_utf8(c.to_vec()).unwrap().to_uppercase())
            .collect();
        assert_eq!(
            parse_fingerprint(&format!("SHA256:{}", colons.join(":"))).unwrap(),
            pin
        );
        for bad in [
            "3f0a",
            "sha256:3f0a",
            "md5:00",
            &format!("sha256:{}zz", &hex[2..]),
        ] {
            assert!(parse_fingerprint(bad).is_err(), "{bad}");
        }
        let der = CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap();
        assert!(matches_pin(&der, &parse_fingerprint(FINGERPRINT).unwrap()));
    }

    #[test]
    fn the_pin_accepts_only_its_certificate() {
        let cert = CertificateDer::from(b"not a real certificate".to_vec());
        let pin: [u8; 32] = sha2::Sha256::digest(cert.as_ref()).into();
        let verifier = Pinned {
            pin,
            algorithms: rustls::crypto::aws_lc_rs::default_provider()
                .signature_verification_algorithms,
        };
        let name = ServerName::try_from("nas.local").unwrap();
        let now = UnixTime::now();
        assert!(
            verifier
                .verify_server_cert(&cert, &[], &name, &[], now)
                .is_ok()
        );
        let other = CertificateDer::from(b"another certificate".to_vec());
        assert!(
            verifier
                .verify_server_cert(&other, &[], &name, &[], now)
                .is_err()
        );
        assert!(!verifier.supported_verify_schemes().is_empty());
    }
}
