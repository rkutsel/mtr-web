//! The internal certificate authority.
//!
//! The CA (ECDSA P-256, 10 years) lives in `<data dir>/ca/`. It issues the
//! gRPC server certificate and the agent client certificates. Agent identity
//! is carried in a URI SAN `urn:mtrapp:agent:<uuid>`; the certificate serial
//! is stored in `agents.cert_serial` so that older certs are revoked once a
//! renewed one is used.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rcgen::string::Ia5String;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, SanType, SerialNumber, SubjectPublicKeyInfo,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use x509_parser::certification_request::X509CertificationRequest;
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::{FromDer, X509Certificate};

/// Prefix of the agent URI SAN.
pub const AGENT_URI_PREFIX: &str = "urn:mtrapp:agent:";

const CA_VALIDITY_DAYS: i64 = 3650;
const SERVER_CERT_VALIDITY_DAYS: i64 = 365;
/// A server certificate closer than this to its expiry is reissued.
const SERVER_CERT_RENEW_BEFORE_DAYS: i64 = 30;
/// Certificates are backdated a little to tolerate clock skew.
const BACKDATE_MINUTES: i64 = 5;

/// Errors of CA operations.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
    /// Reading or writing the CA files failed.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// Certificate or key generation/parsing failed.
    #[error("certificate error: {0}")]
    Cert(#[from] rcgen::Error),
    /// The stored CA material is inconsistent.
    #[error("CA state is corrupt: {0}")]
    Corrupt(String),
    /// The submitted CSR is unacceptable. Safe to show to the client.
    #[error("invalid CSR: {0}")]
    InvalidCsr(String),
    /// The presented client certificate is unacceptable.
    #[error("invalid client certificate: {0}")]
    InvalidClientCert(String),
    /// No usable TLS names were configured.
    #[error("at least one gRPC TLS name is required")]
    NoNames,
}

fn io_err(context: impl Into<String>) -> impl FnOnce(io::Error) -> CaError {
    let context = context.into();
    move |source| CaError::Io { context, source }
}

/// The server's TLS identity in PEM form.
#[derive(Debug, Clone)]
pub struct ServerIdentity {
    /// Server certificate (leaf).
    pub cert_pem: String,
    /// Private key (PKCS#8).
    pub key_pem: String,
}

/// A certificate freshly issued to an agent.
#[derive(Debug, Clone)]
pub struct IssuedCert {
    /// Leaf certificate in PEM form.
    pub cert_pem: String,
    /// Lowercase hex of the certificate serial.
    pub serial: String,
    /// End of validity.
    pub not_after: DateTime<Utc>,
}

/// Identity extracted from a verified client certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentity {
    /// Agent id from the URI SAN.
    pub agent_id: Uuid,
    /// Lowercase hex of the certificate serial.
    pub serial: String,
}

/// The internal CA: signs server and agent certificates.
pub struct CertAuthority {
    dir: PathBuf,
    cert_pem: String,
    cert_der: Vec<u8>,
    sha256_hex: String,
    issuer: Issuer<'static, KeyPair>,
}

impl std::fmt::Debug for CertAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertAuthority")
            .field("dir", &self.dir)
            .field("sha256", &self.sha256_hex)
            .finish_non_exhaustive()
    }
}

impl CertAuthority {
    /// Whether any CA file exists under `<data_dir>/ca/`.
    pub fn files_exist(data_dir: &Path) -> bool {
        let dir = data_dir.join("ca");
        dir.join("ca.key.pem").exists() || dir.join("ca.cert.pem").exists()
    }

    /// Loads the CA from `<data_dir>/ca/`, creating it on first start.
    ///
    /// # Errors
    /// Fails when the directory cannot be used or the stored material is
    /// invalid (for example only one of the two files exists).
    pub fn load_or_create(data_dir: &Path) -> Result<Self, CaError> {
        let dir = data_dir.join("ca");
        create_private_dir(&dir).map_err(io_err(format!("creating {}", dir.display())))?;
        let key_path = dir.join("ca.key.pem");
        let cert_path = dir.join("ca.cert.pem");
        match (key_path.exists(), cert_path.exists()) {
            (false, false) => {
                let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
                let mut params = CertificateParams::default();
                let mut dn = DistinguishedName::new();
                dn.push(DnType::CommonName, "mtrapp internal CA");
                dn.push(DnType::OrganizationName, "mtrapp");
                params.distinguished_name = dn;
                params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
                params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
                let now = time::OffsetDateTime::now_utc();
                params.not_before = now - time::Duration::minutes(BACKDATE_MINUTES);
                params.not_after = now + time::Duration::days(CA_VALIDITY_DAYS);
                params.serial_number = Some(random_serial());
                let cert = params.self_signed(&key)?;
                write_private_file(&key_path, key.serialize_pem().as_bytes())
                    .map_err(io_err(format!("writing {}", key_path.display())))?;
                fs::write(&cert_path, cert.pem())
                    .map_err(io_err(format!("writing {}", cert_path.display())))?;
                tracing::info!(path = %cert_path.display(), "created internal CA");
            }
            (true, true) => {}
            _ => {
                return Err(CaError::Corrupt(format!(
                    "{} and {} must exist together",
                    key_path.display(),
                    cert_path.display()
                )));
            }
        }
        restrict_permissions(&key_path).map_err(io_err("restricting CA key permissions"))?;
        let key_pem = fs::read_to_string(&key_path)
            .map_err(io_err(format!("reading {}", key_path.display())))?;
        let cert_pem = fs::read_to_string(&cert_path)
            .map_err(io_err(format!("reading {}", cert_path.display())))?;
        let key = KeyPair::from_pem(&key_pem)?;
        let cert_der = pem_to_der(&cert_pem, "CERTIFICATE")
            .ok_or_else(|| CaError::Corrupt("ca.cert.pem is not a PEM certificate".into()))?;
        let (_, parsed) = X509Certificate::from_der(&cert_der)
            .map_err(|e| CaError::Corrupt(format!("ca.cert.pem: {e}")))?;
        if !parsed.validity().is_valid() {
            return Err(CaError::Corrupt("the CA certificate has expired".into()));
        }
        let issuer = Issuer::from_ca_cert_pem(&cert_pem, key)?;
        let sha256_hex = hex::encode(Sha256::digest(&cert_der));
        Ok(Self {
            dir,
            cert_pem,
            cert_der,
            sha256_hex,
            issuer,
        })
    }

    /// The CA certificate in PEM form.
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// The CA certificate in DER form.
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// Hex SHA-256 of the CA certificate DER (the enrollment pin).
    pub fn sha256_hex(&self) -> &str {
        &self.sha256_hex
    }

    /// Returns the gRPC server identity, reissuing it when missing, close to
    /// expiry, signed by another CA, or when the SAN list changed.
    ///
    /// # Errors
    /// Fails on I/O or certificate generation errors, or without any names.
    pub fn ensure_server_identity(&self, names: &[String]) -> Result<ServerIdentity, CaError> {
        let names: Vec<String> = names
            .iter()
            .map(|n| n.trim())
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .collect();
        if names.is_empty() {
            return Err(CaError::NoNames);
        }
        let cert_path = self.dir.join("server.cert.pem");
        let key_path = self.dir.join("server.key.pem");
        if let (Ok(cert_pem), Ok(key_pem)) = (
            fs::read_to_string(&cert_path),
            fs::read_to_string(&key_path),
        ) && self.server_cert_is_current(&cert_pem, &names)
        {
            return Ok(ServerIdentity { cert_pem, key_pem });
        }

        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let mut params = CertificateParams::new(names)?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, "mtr-server");
        params.distinguished_name = dn;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::minutes(BACKDATE_MINUTES);
        params.not_after = now + time::Duration::days(SERVER_CERT_VALIDITY_DAYS);
        params.serial_number = Some(random_serial());
        let cert = params.signed_by(&key, &self.issuer)?;
        let identity = ServerIdentity {
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
        };
        write_private_file(&key_path, identity.key_pem.as_bytes())
            .map_err(io_err(format!("writing {}", key_path.display())))?;
        fs::write(&cert_path, &identity.cert_pem)
            .map_err(io_err(format!("writing {}", cert_path.display())))?;
        tracing::info!(path = %cert_path.display(), "issued gRPC server certificate");
        Ok(identity)
    }

    fn server_cert_is_current(&self, cert_pem: &str, names: &[String]) -> bool {
        let Some(der) = pem_to_der(cert_pem, "CERTIFICATE") else {
            return false;
        };
        let Ok((_, cert)) = X509Certificate::from_der(&der) else {
            return false;
        };
        let Ok(ca) = self.parsed_ca() else {
            return false;
        };
        if cert.verify_signature(Some(ca.public_key())).is_err() {
            return false;
        }
        let renew_at = chrono::Utc::now().timestamp() + SERVER_CERT_RENEW_BEFORE_DAYS * 86_400;
        if cert.validity().not_after.timestamp() <= renew_at || !cert.validity().is_valid() {
            return false;
        }
        let wanted: BTreeSet<String> = names.iter().map(|n| normalise_name(n)).collect();
        san_names(&cert) == wanted
    }

    fn parsed_ca(&self) -> Result<X509Certificate<'_>, CaError> {
        X509Certificate::from_der(&self.cert_der)
            .map(|(_, c)| c)
            .map_err(|e| CaError::Corrupt(format!("CA certificate: {e}")))
    }

    /// Signs a client certificate for `agent_id` over the public key of the
    /// CSR. The CSR subject and extensions are ignored; only the key is used,
    /// after checking the CSR signature (proof of possession) and that the key
    /// is ECDSA P-256.
    ///
    /// # Errors
    /// [`CaError::InvalidCsr`] for unacceptable CSRs, other variants for
    /// internal failures.
    pub fn issue_agent_cert(
        &self,
        agent_id: Uuid,
        csr_pem: &str,
        valid_days: u32,
    ) -> Result<IssuedCert, CaError> {
        let spki = parse_csr_key(csr_pem)?;
        let uri = Ia5String::try_from(format!("{AGENT_URI_PREFIX}{agent_id}"))
            .map_err(|e| CaError::InvalidCsr(e.to_string()))?;
        let mut params = CertificateParams::default();
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, format!("agent-{agent_id}"));
        params.distinguished_name = dn;
        params.subject_alt_names = vec![SanType::URI(uri)];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::minutes(BACKDATE_MINUTES);
        params.not_after = now + time::Duration::days(i64::from(valid_days));
        params.serial_number = Some(random_serial());
        let cert = params.signed_by(&spki, &self.issuer)?;
        let (_, parsed) = X509Certificate::from_der(cert.der())
            .map_err(|e| CaError::Corrupt(format!("issued certificate: {e}")))?;
        let not_after = DateTime::from_timestamp(parsed.validity().not_after.timestamp(), 0)
            .ok_or_else(|| CaError::Corrupt("certificate expiry out of range".into()))?;
        Ok(IssuedCert {
            cert_pem: cert.pem(),
            serial: hex::encode(parsed.raw_serial()),
            not_after,
        })
    }

    /// Verifies that `der` is a currently valid certificate signed by this CA
    /// and extracts the agent identity from it. The TLS layer already checked
    /// the chain; this is defence in depth and the only place that reads the
    /// URI SAN.
    ///
    /// # Errors
    /// [`CaError::InvalidClientCert`] when any check fails.
    pub fn verify_client_cert(&self, der: &[u8]) -> Result<ClientIdentity, CaError> {
        let bad = |msg: &str| CaError::InvalidClientCert(msg.to_owned());
        let (rest, cert) =
            X509Certificate::from_der(der).map_err(|_| bad("cannot parse certificate"))?;
        if !rest.is_empty() {
            return Err(bad("trailing data after certificate"));
        }
        let ca = self.parsed_ca()?;
        if cert.issuer() != ca.subject() {
            return Err(bad("not issued by the internal CA"));
        }
        cert.verify_signature(Some(ca.public_key()))
            .map_err(|_| bad("signature does not verify against the internal CA"))?;
        if !cert.validity().is_valid() {
            return Err(bad("outside its validity period"));
        }
        let mut ids = Vec::new();
        if let Ok(Some(san)) = cert.subject_alternative_name() {
            for name in &san.value.general_names {
                if let GeneralName::URI(uri) = name
                    && let Some(id) = uri.strip_prefix(AGENT_URI_PREFIX)
                {
                    ids.push(id);
                }
            }
        }
        let [id] = ids.as_slice() else {
            return Err(bad("expected exactly one agent URI SAN"));
        };
        let agent_id = Uuid::parse_str(id).map_err(|_| bad("agent URI SAN is not a UUID"))?;
        Ok(ClientIdentity {
            agent_id,
            serial: hex::encode(cert.raw_serial()),
        })
    }
}

/// Parses a PEM CSR, verifies its signature and returns its P-256 public key.
fn parse_csr_key(csr_pem: &str) -> Result<SubjectPublicKeyInfo, CaError> {
    let invalid = |msg: &str| CaError::InvalidCsr(msg.to_owned());
    let der = x509_parser::pem::parse_x509_pem(csr_pem.as_bytes())
        .ok()
        .filter(|(_, pem)| {
            pem.label == "CERTIFICATE REQUEST" || pem.label == "NEW CERTIFICATE REQUEST"
        })
        .map(|(_, pem)| pem.contents)
        .ok_or_else(|| invalid("not a PEM encoded PKCS#10 request"))?;
    let (rest, csr) = X509CertificationRequest::from_der(&der)
        .map_err(|_| invalid("cannot parse certificate request"))?;
    if !rest.is_empty() {
        return Err(invalid("trailing data after certificate request"));
    }
    csr.verify_signature()
        .map_err(|_| invalid("signature does not verify (no proof of possession)"))?;
    let spki = SubjectPublicKeyInfo::from_der(csr.certification_request_info.subject_pki.raw)
        .map_err(|_| invalid("unsupported public key"))?;
    if rcgen::PublicKeyData::algorithm(&spki) != &rcgen::PKCS_ECDSA_P256_SHA256 {
        return Err(invalid("the public key must be ECDSA P-256"));
    }
    Ok(spki)
}

/// 16 random bytes with the top bit clear and the next one set, so the DER
/// integer never needs a padding byte and is never short.
fn random_serial() -> SerialNumber {
    let mut bytes: [u8; 16] = rand::random();
    bytes[0] = (bytes[0] & 0x7f) | 0x40;
    SerialNumber::from_slice(&bytes)
}

fn normalise_name(name: &str) -> String {
    match name.parse::<IpAddr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => name.to_ascii_lowercase(),
    }
}

fn san_names(cert: &X509Certificate<'_>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            match name {
                GeneralName::DNSName(d) => {
                    out.insert(normalise_name(d));
                }
                GeneralName::IPAddress(raw) => {
                    if let Ok(v4) = <[u8; 4]>::try_from(*raw) {
                        out.insert(IpAddr::from(v4).to_string());
                    } else if let Ok(v6) = <[u8; 16]>::try_from(*raw) {
                        out.insert(IpAddr::from(v6).to_string());
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn pem_to_der(pem: &str, label: &str) -> Option<Vec<u8>> {
    let (_, parsed) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).ok()?;
    (parsed.label == label).then_some(parsed.contents)
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

/// Writes a secret file atomically with mode 0600 (on unix).
fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)?.permissions().mode() & 0o777;
    if mode != 0o600 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn csr_for(alg: &'static rcgen::SignatureAlgorithm) -> (String, KeyPair) {
        let key = KeyPair::generate_for(alg).expect("key");
        let params = CertificateParams::new(Vec::<String>::new()).expect("params");
        let csr = params.serialize_request(&key).expect("csr");
        (csr.pem().expect("csr pem"), key)
    }

    fn new_ca() -> (tempfile::TempDir, CertAuthority) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ca = CertAuthority::load_or_create(dir.path()).expect("ca");
        (dir, ca)
    }

    #[test]
    fn ca_is_created_once_and_reloaded() {
        let (dir, ca) = new_ca();
        let again = CertAuthority::load_or_create(dir.path()).expect("reload");
        assert_eq!(ca.sha256_hex(), again.sha256_hex());
        assert_eq!(ca.sha256_hex().len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join("ca/ca.key.pem"))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn half_initialised_ca_is_rejected() {
        let (dir, _ca) = new_ca();
        fs::remove_file(dir.path().join("ca/ca.cert.pem")).expect("remove");
        assert!(matches!(
            CertAuthority::load_or_create(dir.path()),
            Err(CaError::Corrupt(_))
        ));
    }

    #[test]
    fn server_identity_is_reused_until_names_change() {
        let (_dir, ca) = new_ca();
        let names = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
        let first = ca.ensure_server_identity(&names).expect("first");
        let second = ca.ensure_server_identity(&names).expect("second");
        assert_eq!(first.cert_pem, second.cert_pem);
        let reordered = vec!["127.0.0.1".to_owned(), "LOCALHOST".to_owned()];
        let third = ca.ensure_server_identity(&reordered).expect("third");
        assert_eq!(
            first.cert_pem, third.cert_pem,
            "order and case do not matter"
        );
        let more = vec!["localhost".to_owned(), "mtr.example.com".to_owned()];
        let fourth = ca.ensure_server_identity(&more).expect("fourth");
        assert_ne!(first.cert_pem, fourth.cert_pem);
        assert!(matches!(
            ca.ensure_server_identity(&[" ".to_owned()]),
            Err(CaError::NoNames)
        ));
    }

    #[test]
    fn agent_cert_roundtrip() {
        let (_dir, ca) = new_ca();
        let id = Uuid::new_v4();
        let (csr, _key) = csr_for(&rcgen::PKCS_ECDSA_P256_SHA256);
        let issued = ca.issue_agent_cert(id, &csr, 30).expect("issue");
        let der = pem_to_der(&issued.cert_pem, "CERTIFICATE").expect("der");
        let identity = ca.verify_client_cert(&der).expect("verify");
        assert_eq!(identity.agent_id, id);
        assert_eq!(identity.serial, issued.serial);
        assert_eq!(issued.serial.len(), 32);
        assert!(issued.serial.starts_with(['4', '5', '6', '7']));
        let days = (issued.not_after - Utc::now()).num_days();
        assert!((29..=30).contains(&days), "validity was {days} days");
    }

    #[test]
    fn serials_are_unique() {
        let (_dir, ca) = new_ca();
        let (csr, _key) = csr_for(&rcgen::PKCS_ECDSA_P256_SHA256);
        let a = ca.issue_agent_cert(Uuid::new_v4(), &csr, 1).expect("a");
        let b = ca.issue_agent_cert(Uuid::new_v4(), &csr, 1).expect("b");
        assert_ne!(a.serial, b.serial);
    }

    #[test]
    fn foreign_certificates_are_rejected() {
        let (_d1, ca) = new_ca();
        let (_d2, other) = new_ca();
        let (csr, _key) = csr_for(&rcgen::PKCS_ECDSA_P256_SHA256);
        let issued = other
            .issue_agent_cert(Uuid::new_v4(), &csr, 1)
            .expect("issue");
        let der = pem_to_der(&issued.cert_pem, "CERTIFICATE").expect("der");
        assert!(matches!(
            ca.verify_client_cert(&der),
            Err(CaError::InvalidClientCert(_))
        ));
        assert!(ca.verify_client_cert(b"garbage").is_err());
    }

    #[test]
    fn server_certs_are_not_client_identities() {
        let (_dir, ca) = new_ca();
        let server = ca
            .ensure_server_identity(&["localhost".to_owned()])
            .expect("server");
        let der = pem_to_der(&server.cert_pem, "CERTIFICATE").expect("der");
        assert!(ca.verify_client_cert(&der).is_err(), "no agent URI SAN");
    }

    #[test]
    fn bad_csrs_are_rejected() {
        let (_dir, ca) = new_ca();
        let id = Uuid::new_v4();
        let (p384, _key) = csr_for(&rcgen::PKCS_ECDSA_P384_SHA384);
        for bad in ["", "not pem", &p384] {
            assert!(
                matches!(ca.issue_agent_cert(id, bad, 1), Err(CaError::InvalidCsr(_))),
                "{bad:?} must be rejected"
            );
        }
    }
}
