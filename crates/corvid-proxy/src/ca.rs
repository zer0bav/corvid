//! Root CA management and on-the-fly leaf certificate minting.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{Datelike, Duration, Utc};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, SanType, SerialNumber,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

use crate::Result;

pub const CA_COMMON_NAME: &str = "corvid CA";

pub struct CertificateAuthority {
    cert_pem: String,
    cert_der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
    leaf_key: KeyPair,
    leaf_signing: Arc<dyn rustls::sign::SigningKey>,
    cache: Mutex<LeafCache>,
}

/// Most leaf certificates kept in memory; the least recently used one is evicted.
const LEAF_CACHE_CAP: usize = 4096;

/// A small LRU of minted leaves keyed by host. Eviction scans for the oldest entry,
/// which is cheap next to minting a certificate (it only happens on a miss when full).
#[derive(Default)]
struct LeafCache {
    map: HashMap<String, (Arc<CertifiedKey>, u64)>,
    tick: u64,
}

impl LeafCache {
    fn get(&mut self, host: &str) -> Option<Arc<CertifiedKey>> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(host).map(|(k, t)| {
            *t = tick;
            k.clone()
        })
    }

    fn insert(&mut self, host: String, key: Arc<CertifiedKey>, cap: usize) {
        self.tick += 1;
        if !self.map.contains_key(&host) && self.map.len() >= cap {
            if let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(h, _)| h.clone())
            {
                self.map.remove(&oldest);
            }
        }
        self.map.insert(host, (key, self.tick));
    }
}

fn date(d: chrono::DateTime<Utc>) -> time::OffsetDateTime {
    rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8)
}

impl CertificateAuthority {
    /// Generate a fresh CA (PEM certificate, PEM private key).
    pub fn generate_pem() -> Result<(String, String)> {
        let key = KeyPair::generate()?;
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, CA_COMMON_NAME);
        dn.push(DnType::OrganizationName, "corvid");
        params.distinguished_name = dn;
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.not_before = date(Utc::now() - Duration::days(2));
        params.not_after = date(Utc::now() + Duration::days(3650));
        let cert = params.self_signed(&key)?;
        Ok((cert.pem(), key.serialize_pem()))
    }

    pub fn from_pem(cert_pem: &str, key_pem: &str) -> Result<Self> {
        let key = KeyPair::from_pem(key_pem)?;
        let issuer = Issuer::from_ca_cert_pem(cert_pem, key)?;
        let cert_der = rustls::pki_types::pem::PemObject::from_pem_slice(cert_pem.as_bytes())
            .map_err(|e| crate::Error::Http(format!("CA certificate: {e}")))?;
        let leaf_key = KeyPair::generate()?;
        let leaf_signing = rustls::crypto::ring::sign::any_supported_type(&PrivateKeyDer::Pkcs8(
            PrivatePkcs8KeyDer::from(leaf_key.serialize_der()),
        ))?;
        Ok(CertificateAuthority {
            cert_pem: cert_pem.to_string(),
            cert_der,
            issuer,
            leaf_key,
            leaf_signing,
            cache: Mutex::new(LeafCache::default()),
        })
    }

    /// Load `ca.crt`/`ca.key` from `dir`, generating them on first use.
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (crt, key) = (dir.join("ca.crt"), dir.join("ca.key"));
        if !crt.exists() || !key.exists() {
            let (c, k) = Self::generate_pem()?;
            std::fs::write(&crt, c)?;
            write_private(&key, k.as_bytes())?;
        }
        Self::from_pem(
            &std::fs::read_to_string(crt)?,
            &std::fs::read_to_string(key)?,
        )
    }

    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// Leaf certificate for `host` (DNS name or IP), cached.
    pub fn leaf(&self, host: &str) -> Result<Arc<CertifiedKey>> {
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if let Some(k) = self.cache.lock().unwrap().get(&host) {
            return Ok(k.clone());
        }
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        params.subject_alt_names = vec![match host.parse::<IpAddr>() {
            Ok(ip) => SanType::IpAddress(ip),
            Err(_) => SanType::DnsName(host.clone().try_into()?),
        }];
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host.as_str());
        params.distinguished_name = dn;
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.not_before = date(Utc::now() - Duration::days(2));
        params.not_after = date(Utc::now() + Duration::days(365));
        params.serial_number = Some(SerialNumber::from_slice(uuid::Uuid::new_v4().as_bytes()));
        let cert = params.signed_by(&self.leaf_key, &self.issuer)?;
        let ck = Arc::new(CertifiedKey::new(
            vec![cert.der().clone(), self.cert_der.clone()],
            self.leaf_signing.clone(),
        ));
        self.cache
            .lock()
            .unwrap()
            .insert(host, ck.clone(), LEAF_CACHE_CAP);
        Ok(ck)
    }

    /// rustls server config that presents a leaf for the SNI name, or `fallback_host`.
    pub fn server_config(
        self: &Arc<Self>,
        fallback_host: &str,
        alpn: &[&[u8]],
    ) -> Arc<rustls::ServerConfig> {
        let resolver = Arc::new(LeafResolver {
            ca: self.clone(),
            fallback: fallback_host.to_string(),
        });
        let mut cfg = rustls::ServerConfig::builder_with_provider(crate::crypto_provider())
            .with_safe_default_protocol_versions()
            .expect("ring supports default protocol versions")
            .with_no_client_auth()
            .with_cert_resolver(resolver);
        cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
        Arc::new(cfg)
    }
}

#[derive(Debug)]
struct LeafResolver {
    ca: Arc<CertificateAuthority>,
    fallback: String,
}

impl std::fmt::Debug for CertificateAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertificateAuthority")
            .finish_non_exhaustive()
    }
}

impl ResolvesServerCert for LeafResolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = hello.server_name().unwrap_or(&self.fallback);
        match self.ca.leaf(host) {
            Ok(k) => Some(k),
            Err(e) => {
                tracing::warn!(host, error = %e, "failed to mint leaf certificate");
                None
            }
        }
    }
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(data)
    }
    #[cfg(not(unix))]
    std::fs::write(path, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_cache_is_bounded_lru() {
        let (c, k) = CertificateAuthority::generate_pem().unwrap();
        let ca = CertificateAuthority::from_pem(&c, &k).unwrap();
        let key = ca.leaf("a.test").unwrap();
        let mut cache = LeafCache::default();
        for i in 0..5 {
            cache.insert(format!("h{i}"), key.clone(), 3);
            // Keep h0 hot so it survives eviction.
            cache.get("h0");
        }
        assert_eq!(cache.map.len(), 3);
        assert!(cache.get("h0").is_some());
        assert!(cache.get("h4").is_some());
        assert!(cache.get("h1").is_none());
    }
}
