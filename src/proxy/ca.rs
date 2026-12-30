use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use thiserror::Error;
use tracing::warn;
use uuid::Uuid;

use crate::domain::TargetHost;

const SYSTEM_CA_CANDIDATES: &[&str] = &[
    "/etc/ssl/cert.pem",
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
];

#[derive(Debug, Error)]
pub enum CaError {
    #[error("certificate generation error: {0}")]
    Rcgen(#[from] rcgen::Error),
    #[error("TLS server config error: {0}")]
    Rustls(#[from] rustls::Error),
    #[error("io error writing CA bundle: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct CaBundlePaths {
    pub ca_pem_path: PathBuf,
    pub merged_bundle_path: PathBuf,
}

#[derive(Clone)]
struct CachedLeaf {
    config: Arc<ServerConfig>,
    cert_der: Vec<u8>,
}

/// Ephemeral in-memory root CA that mints and caches leaf TLS configs for allowlisted AI hosts.
///
/// The CA private key never leaves process memory.
pub struct CertificateAuthority {
    ca_cert: Certificate,
    ca_key: KeyPair,
    leaf_key: KeyPair,
    ca_pem: String,
    leaf_cache: Mutex<HashMap<TargetHost, CachedLeaf>>,
}

impl CertificateAuthority {
    pub fn generate() -> Result<Self, CaError> {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        let now = SystemTime::now();
        params.not_before = (now - Duration::from_secs(300)).into();
        params.not_after = (now + Duration::from_secs(7 * 24 * 3600)).into();
        params
            .distinguished_name
            .push(DnType::CommonName, "subrun Local Ephemeral CA");
        params
            .distinguished_name
            .push(DnType::OrganizationName, "subrun");
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.use_authority_key_identifier_extension = true;

        let ca_key = KeyPair::generate()?;
        let leaf_key = KeyPair::generate()?;
        let ca_cert = params.self_signed(&ca_key)?;
        let ca_pem = ca_cert.pem();

        Ok(Self {
            ca_cert,
            ca_key,
            leaf_key,
            ca_pem,
            leaf_cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn ca_cert_pem(&self) -> &str {
        &self.ca_pem
    }

    pub fn ca_cert_der(&self) -> &[u8] {
        self.ca_cert.der()
    }

    /// Returns the DER-encoded leaf certificate for `host` (minting and caching on first use).
    ///
    /// All allowlisted hosts share the same ephemeral in-memory `leaf_key` so Chromium/Electron's
    /// `--ignore-certificate-errors-spki-list=<leaf_spki>` matches every intercepted AI host.
    pub fn leaf_cert_der(&self, host: TargetHost) -> Result<Vec<u8>, CaError> {
        Ok(self.get_or_mint_leaf(host)?.cert_der)
    }

    /// Returns a cached TLS `ServerConfig` for an allowlisted AI host, minting on first use.
    pub fn server_config_for(&self, host: TargetHost) -> Result<Arc<ServerConfig>, CaError> {
        Ok(self.get_or_mint_leaf(host)?.config)
    }

    fn get_or_mint_leaf(&self, host: TargetHost) -> Result<CachedLeaf, CaError> {
        if let Ok(cache) = self.leaf_cache.lock()
            && let Some(existing) = cache.get(&host)
        {
            return Ok(existing.clone());
        }

        let mut leaf_params = CertificateParams::new(vec![host.as_str().to_owned()])?;
        let now = SystemTime::now();
        leaf_params.not_before = (now - Duration::from_secs(300)).into();
        leaf_params.not_after = (now + Duration::from_secs(7 * 24 * 3600)).into();
        leaf_params
            .distinguished_name
            .push(DnType::CommonName, host.as_str());
        leaf_params.is_ca = IsCa::NoCa;
        leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        leaf_params.use_authority_key_identifier_extension = true;

        let leaf_cert = leaf_params.signed_by(&self.leaf_key, &self.ca_cert, &self.ca_key)?;
        let cert_der = leaf_cert.der().to_vec();

        let cert_chain = vec![
            CertificateDer::from(cert_der.clone()),
            CertificateDer::from(self.ca_cert.der().to_vec()),
        ];
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.leaf_key.serialize_der()));

        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(cert_chain, key_der)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];

        let entry = CachedLeaf {
            config: Arc::new(config),
            cert_der,
        };
        if let Ok(mut cache) = self.leaf_cache.lock() {
            cache.insert(host, entry.clone());
        }
        Ok(entry)
    }

    /// Writes the public CA certificate and a merged system+ephemeral CA bundle into `dir`.
    pub fn write_bundle(&self, dir: &Path) -> Result<CaBundlePaths, CaError> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755))?;
        }
        let ca_pem_path = dir.join("subrun-ca.pem");
        let merged_bundle_path = dir.join("subrun-ca-bundle.pem");

        write_public_file(&ca_pem_path, self.ca_pem.as_bytes())?;

        let mut merged = match read_system_ca_bundle() {
            Some(system_pem) => system_pem,
            None => {
                warn!("no system CA bundle found; writing ephemeral CA certificate alone");
                String::new()
            }
        };
        if !merged.is_empty() && !merged.ends_with('\n') {
            merged.push('\n');
        }
        merged.push_str(&self.ca_pem);
        write_public_file(&merged_bundle_path, merged.as_bytes())?;

        Ok(CaBundlePaths {
            ca_pem_path,
            merged_bundle_path,
        })
    }
}

fn read_system_ca_bundle() -> Option<String> {
    for candidate in SYSTEM_CA_CANDIDATES {
        if let Ok(contents) = fs::read_to_string(candidate)
            && !contents.trim().is_empty()
        {
            return Some(contents);
        }
    }
    None
}

fn write_public_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent"))?;
    let tmp_name = format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("subrun-ca"),
        Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(0o644))?;
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    fs::rename(&tmp_path, path)
}
