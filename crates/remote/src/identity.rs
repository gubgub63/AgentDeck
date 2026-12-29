//! The certificate of this Mac, made once, and the secrets handed to phones.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, anyhow};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom as _, SystemRandom};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{self, ServerConfig};

pub struct Identity {
    cert: Vec<u8>,
    key: Vec<u8>,
    /// SHA-256 of the certificate, in hexadecimal.
    pub fingerprint: String,
}

impl Identity {
    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        let (cert_path, key_path) = (dir.join("certificate.der"), dir.join("key.der"));
        let (cert, key) = match (fs::read(&cert_path), fs::read(&key_path)) {
            (Ok(cert), Ok(key)) => (cert, key),
            // Paired phones know the old one: they will have to pair again.
            _ => {
                // The curve every phone knows.
                let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
                let made = rcgen::CertificateParams::new(vec!["agentdeck".to_string()])?.self_signed(&pair)?;
                let (cert, key) = (made.der().to_vec(), pair.serialize_der());
                write_private(&key_path, &key)?;
                write_private(&cert_path, &cert)?;
                (cert, key)
            }
        };
        let fingerprint = hash(&cert);
        Ok(Self { cert, key, fingerprint })
    }

    pub fn acceptor(&self) -> anyhow::Result<TlsAcceptor> {
        // Deprecated for want of post-quantum key exchange: the other provider needs a C toolchain of its own.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(self.cert.clone())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())),
            )?;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

/// 256 random bits, in hexadecimal.
pub fn secret() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| anyhow!("no random numbers"))?;
    Ok(hex(&bytes))
}

pub fn hash(bytes: &[u8]) -> String {
    hex(digest(&SHA256, bytes).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Write a file only its owner can read, whole or not at all.
pub fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let dir = path.parent().context("no folder")?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let draft = path.with_extension("new");
    let _ = fs::remove_file(&draft);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&draft)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&draft, path)?;
    Ok(())
}
