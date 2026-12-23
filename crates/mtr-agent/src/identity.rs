//! Agent identity: key and CSR generation, enrollment, certificate files and
//! the minimal HTTP client used to fetch and pin the server CA.
//!
//! Files live in `<data-dir>/identity/`: `key.pem` (0600), `cert.pem`,
//! `ca.pem` and `server.json`. All writes are atomic (temp file + rename).

use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use mtr_proto as pb;
use mtr_proto::agent_service_client::AgentServiceClient;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tonic::codegen::http::Uri;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity as TlsIdentity};

use crate::config::DataDir;
use crate::ownership::{self, DataDirPlan, Ownership};

/// Renew when the certificate expires within this many days.
pub const RENEW_BEFORE_DAYS: i64 = 10;
/// Upper bound for the downloaded CA document.
const MAX_CA_BYTES: usize = 256 * 1024;
/// Timeout for the whole CA download.
const CA_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum number of HTTP redirects followed when fetching the CA.
const MAX_REDIRECTS: usize = 3;

/// Content of `server.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerJson {
    /// gRPC server URL, e.g. `https://mtr.example.com:8443`.
    pub server_url: String,
    /// Agent id assigned at enrollment.
    pub agent_id: String,
    /// Region label given at enrollment (may be empty).
    #[serde(default)]
    pub region: String,
}

/// A loaded, enrolled identity.
#[derive(Clone)]
pub struct Identity {
    /// Server URL.
    pub server_url: String,
    /// Agent id.
    pub agent_id: String,
    /// Region label given at enrollment (may be empty).
    pub region: String,
    /// Private key (PEM).
    pub key_pem: String,
    /// Client certificate (PEM).
    pub cert_pem: String,
    /// CA certificate (PEM).
    pub ca_pem: String,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("server_url", &self.server_url)
            .field("agent_id", &self.agent_id)
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// Loads the identity from the data directory.
    ///
    /// # Errors
    /// Fails with an actionable message when the agent is not enrolled or the
    /// files are unreadable.
    pub fn load(dir: &DataDir) -> Result<Identity> {
        // Finish (or roll back) an install that a crash interrupted.
        if let Err(e) = recover_identity(dir) {
            tracing::warn!(error = %format!("{e:#}"), "recovering an interrupted identity update failed");
        }
        match std::fs::metadata(dir.server_json_path()) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                bail!(permission_denied(&dir.server_json_path(), dir))
            }
            Err(_) => bail!(
                "this agent is not enrolled in data directory {}: run `mtr-agent enroll --data-dir {}`, \
                 or point --data-dir / MTR_AGENT_DATA_DIR at the directory the agent was enrolled with",
                dir.root().display(),
                dir.root().display()
            ),
        }
        let read = |p: std::path::PathBuf| {
            std::fs::read_to_string(&p).map_err(|e| {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    anyhow!(permission_denied(&p, dir))
                } else {
                    anyhow::Error::new(e).context(format!(
                        "reading {} (the identity in {} is incomplete; re-enroll with `mtr-agent enroll --force`)",
                        p.display(),
                        dir.root().display()
                    ))
                }
            })
        };
        let server: ServerJson =
            serde_json::from_str(&read(dir.server_json_path())?).context("parsing server.json")?;
        let identity = Identity {
            server_url: server.server_url,
            agent_id: server.agent_id,
            region: server.region,
            key_pem: read(dir.key_path())?,
            cert_pem: read(dir.cert_path())?,
            ca_pem: read(dir.ca_path())?,
        };
        cert_matches_key(&identity.cert_pem, &identity.key_pem).with_context(|| {
            format!(
                "the identity in {} is inconsistent (re-enroll with `mtr-agent enroll --force`)",
                dir.identity_dir().display()
            )
        })?;
        Ok(identity)
    }

    /// Certificate expiry in milliseconds since the Unix epoch.
    ///
    /// # Errors
    /// Fails when the certificate cannot be parsed.
    pub fn not_after_ms(&self) -> Result<i64> {
        cert_not_after_ms(&self.cert_pem)
    }

    /// True when the certificate expires within [`RENEW_BEFORE_DAYS`].
    pub fn needs_renewal(&self, now_ms: i64) -> bool {
        match self.not_after_ms() {
            Ok(na) => na - now_ms < RENEW_BEFORE_DAYS * 24 * 3600 * 1000,
            Err(_) => false,
        }
    }

    /// Builds a mutual-TLS channel factory for the session.
    ///
    /// # Errors
    /// Fails when the server URL is invalid.
    pub fn endpoint(&self) -> Result<Endpoint> {
        let domain = server_domain(&self.server_url)?;
        let tls = ClientTlsConfig::new()
            .domain_name(domain)
            .ca_certificate(Certificate::from_pem(&self.ca_pem))
            .identity(TlsIdentity::from_pem(&self.cert_pem, &self.key_pem));
        Ok(Endpoint::from_shared(self.server_url.clone())
            .context("invalid server URL")?
            .tls_config(tls)
            .context("configuring TLS")?
            .connect_timeout(Duration::from_secs(10))
            .http2_keep_alive_interval(Duration::from_secs(20))
            .keep_alive_timeout(Duration::from_secs(10))
            .keep_alive_while_idle(true)
            .tcp_nodelay(true))
    }
}

/// The TLS server name (host part) of the server URL.
///
/// # Errors
/// Fails when the URL has no host or is not `https`.
pub fn server_domain(server_url: &str) -> Result<String> {
    let uri: Uri = server_url.parse().context("invalid server URL")?;
    if uri.scheme_str() != Some("https") {
        bail!("the server URL must use https:// (got {server_url})");
    }
    uri.host()
        .map(|h| h.trim_matches(|c| c == '[' || c == ']').to_string())
        .ok_or_else(|| anyhow!("server URL has no host: {server_url}"))
}

/// Parses the `notAfter` of a PEM certificate, in milliseconds.
///
/// # Errors
/// Fails when the PEM or the certificate is malformed.
pub fn cert_not_after_ms(cert_pem: &str) -> Result<i64> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(cert_pem.as_bytes())
        .map_err(|e| anyhow!("parsing certificate PEM: {e}"))?;
    let cert = pem
        .parse_x509()
        .map_err(|e| anyhow!("parsing certificate: {e}"))?;
    Ok(cert.validity().not_after.timestamp().saturating_mul(1000))
}

/// Checks that the leaf certificate in `cert_pem` belongs to the private key
/// in `key_pem`.
///
/// # Errors
/// Fails when either is unparsable or the public keys differ.
pub fn cert_matches_key(cert_pem: &str, key_pem: &str) -> Result<()> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(cert_pem.as_bytes())
        .map_err(|e| anyhow!("parsing certificate PEM: {e}"))?;
    let cert = pem
        .parse_x509()
        .map_err(|e| anyhow!("parsing certificate: {e}"))?;
    let key = KeyPair::from_pem(key_pem).context("parsing private key")?;
    if cert.public_key().subject_public_key.data.as_ref() != key.public_key_raw() {
        bail!("the certificate does not belong to the private key");
    }
    Ok(())
}

/// Generates an ECDSA P-256 key and a CSR for it. Returns `(key_pem, csr_pem)`.
/// The server ignores subject and SANs of the CSR.
///
/// # Errors
/// Fails when key generation or CSR serialisation fails.
pub fn new_key_and_csr() -> Result<(String, String)> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).context("generating key")?;
    let mut params = CertificateParams::new(Vec::<String>::new()).context("csr params")?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "mtr-agent");
    params.distinguished_name = dn;
    let csr = params
        .serialize_request(&key)
        .context("building CSR")?
        .pem()
        .context("encoding CSR")?;
    Ok((key.serialize_pem(), csr))
}

/// Parses a PEM document that must hold exactly one `CERTIFICATE` block and
/// nothing else (only whitespace around it). Returns the certificate DER.
///
/// Anything looser would let a document smuggle extra trust anchors past the
/// pin: the pin covers one DER, but TLS stacks load every block they find.
///
/// # Errors
/// Fails on extra blocks, stray text, a wrong label or an unparsable
/// certificate.
pub fn single_cert_der(pem: &str) -> Result<Vec<u8>> {
    const BEGIN: &str = "-----BEGIN ";
    const BEGIN_CERT: &str = "-----BEGIN CERTIFICATE-----";
    const END_CERT: &str = "-----END CERTIFICATE-----";
    let trimmed = pem.trim();
    if pem.matches(BEGIN).count() != 1 || !trimmed.starts_with(BEGIN_CERT) {
        bail!("expected exactly one PEM CERTIFICATE block and nothing else");
    }
    if !trimmed.ends_with(END_CERT) || trimmed.matches(END_CERT).count() != 1 {
        bail!("expected exactly one PEM CERTIFICATE block and nothing else");
    }
    let (rest, block) = x509_parser::pem::parse_x509_pem(trimmed.as_bytes())
        .map_err(|e| anyhow!("no valid PEM certificate found: {e}"))?;
    if !rest.iter().all(u8::is_ascii_whitespace) {
        bail!("unexpected data after the PEM certificate");
    }
    if block.label != "CERTIFICATE" {
        bail!("unexpected PEM label {:?}", block.label);
    }
    block
        .parse_x509()
        .map_err(|e| anyhow!("parsing certificate: {e}"))?;
    Ok(block.contents)
}

/// Canonical PEM encoding of one certificate DER (64-column base64, LF).
pub fn der_to_pem(der: &[u8]) -> String {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        // base64 output is ASCII, so every chunk is valid UTF-8
        out.push_str(&String::from_utf8_lossy(chunk));
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

/// SHA-256 of the DER of the single certificate in `pem`, lowercase hex.
///
/// # Errors
/// Fails when `pem` is not exactly one certificate.
pub fn pem_der_sha256(pem: &str) -> Result<String> {
    Ok(hex::encode(Sha256::digest(single_cert_der(pem)?)))
}

/// Normalises a user-supplied fingerprint (case, `:` separators, `sha256:`).
pub fn normalize_fingerprint(s: &str) -> String {
    s.trim()
        .trim_start_matches("sha256:")
        .trim_start_matches("SHA256:")
        .chars()
        .filter(|c| *c != ':' && !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// The message for a permission-denied error on `path` in the data directory.
pub fn permission_denied(path: &Path, dir: &DataDir) -> String {
    ownership::denied_message(path, dir.root(), &ownership::DeniedInfo::inspect(path))
}

/// Enrollment parameters.
#[derive(Debug, Clone)]
pub struct EnrollOptions {
    /// gRPC server URL.
    pub server: String,
    /// Enrollment token secret.
    pub token: String,
    /// URL to download the CA certificate from.
    pub ca_url: String,
    /// Expected SHA-256 of the CA's DER.
    pub ca_sha256: String,
    /// Optional region label.
    pub region: Option<String>,
    /// Overwrite an existing identity.
    pub force: bool,
}

/// Static agent info sent in `Hello` and `EnrollRequest`.
pub fn agent_info(region_hint: &str) -> pb::AgentInfo {
    pb::AgentInfo {
        hostname: gethostname::gethostname().to_string_lossy().into_owned(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        region_hint: region_hint.to_string(),
    }
}

/// Enrolls this agent and writes the identity files.
///
/// # Errors
/// Fails on download, pin mismatch, network, or server rejection.
pub async fn enroll(dir: &DataDir, opts: &EnrollOptions) -> Result<String> {
    let cert_exists = dir.cert_path().exists();
    if cert_exists && !opts.force {
        bail!(
            "this agent is already enrolled ({}); use --force to enroll again",
            dir.cert_path().display()
        );
    }
    let domain = server_domain(&opts.server)?;

    let ca_pem = fetch_ca(&opts.ca_url, &opts.ca_sha256).await?;
    let pin = normalize_fingerprint(&opts.ca_sha256);

    let (key_pem, csr_pem) = new_key_and_csr()?;
    let tls = ClientTlsConfig::new()
        .domain_name(domain)
        .ca_certificate(Certificate::from_pem(&ca_pem));
    let channel: Channel = Endpoint::from_shared(opts.server.clone())
        .context("invalid server URL")?
        .tls_config(tls)
        .context("configuring TLS")?
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .connect()
        .await
        .with_context(|| {
            format!(
                "connecting to the server at {} (the CA was downloaded from {}); the \
                 server certificate must be signed by that CA and valid for the server host name",
                opts.server, opts.ca_url
            )
        })?;
    let mut client = AgentServiceClient::new(channel);
    let resp = client
        .enroll(pb::EnrollRequest {
            token: opts.token.clone(),
            csr_pem,
            info: Some(agent_info(opts.region.as_deref().unwrap_or(""))),
        })
        .await
        .map_err(|s| {
            anyhow!(
                "enrollment rejected by server: {} ({:?})",
                s.message(),
                s.code()
            )
        })?
        .into_inner();

    if resp.agent_id.is_empty() || resp.cert_pem.is_empty() {
        bail!("server returned an incomplete enrollment response");
    }
    if !resp.ca_pem.is_empty() {
        let got = pem_der_sha256(&resp.ca_pem)?;
        if got != pin {
            bail!("the CA returned at enrollment does not match the pinned fingerprint");
        }
    }
    cert_not_after_ms(&resp.cert_pem).context("server returned an unusable certificate")?;
    cert_matches_key(&resp.cert_pem, &key_pem)
        .context("server returned a certificate for a different key")?;

    let server = ServerJson {
        server_url: opts.server.clone(),
        agent_id: resp.agent_id.clone(),
        region: opts.region.clone().unwrap_or_default(),
    };
    install_identity(dir, &ca_pem, &key_pem, &resp.cert_pem, &server)?;
    Ok(resp.agent_id)
}

/// Writes the complete new identity next to the live one and swaps the
/// directories, so a crash never leaves a mix of old and new files.
///
/// When this runs as root and the data directory belongs to another user
/// (the systemd service user), everything it creates is handed to that user.
fn install_identity(
    dir: &DataDir,
    ca_pem: &str,
    key_pem: &str,
    cert_pem: &str,
    server: &ServerJson,
) -> Result<()> {
    let plan = DataDirPlan::before(dir.root());
    dir.ensure()
        .with_context(|| format!("creating data directory {}", dir.root().display()))?;
    let live = dir.identity_dir();
    let staging = sibling(&live, "staging");
    remove_dir_if_exists(&staging)?;
    std::fs::create_dir_all(&staging).context("creating the staging identity directory")?;
    // The staging directory was just created by this process, so its owner
    // is the process's own.
    let own = Ownership::detect(&plan, &staging);
    if let Some(to) = own.target() {
        tracing::info!(
            uid = to.uid,
            gid = to.gid,
            data_dir = %dir.root().display(),
            "the data directory belongs to another user: giving the identity files to uid {} gid {}",
            to.uid,
            to.gid
        );
    }
    write_identity_dir(dir, &plan, &own, ca_pem, key_pem, cert_pem, server)
}

/// Fills the staging directory, hands everything to `own` and swaps it in.
fn write_identity_dir(
    dir: &DataDir,
    plan: &DataDirPlan,
    own: &Ownership,
    ca_pem: &str,
    key_pem: &str,
    cert_pem: &str,
    server: &ServerJson,
) -> Result<()> {
    let live = dir.identity_dir();
    let staging = sibling(&live, "staging");
    // Directories that creating the data directory added (outermost first),
    // then the identity directory being built.
    for created in &plan.to_create {
        own.apply_or_warn(created);
    }
    own.apply_or_warn(&staging);
    write_atomic_owned(
        &staging.join(file_name(&dir.ca_path())?),
        ca_pem.as_bytes(),
        0o644,
        own,
    )?;
    write_atomic_owned(
        &staging.join(file_name(&dir.key_path())?),
        key_pem.as_bytes(),
        0o600,
        own,
    )?;
    write_atomic_owned(
        &staging.join(file_name(&dir.cert_path())?),
        cert_pem.as_bytes(),
        0o644,
        own,
    )?;
    // server.json goes last: its presence marks a complete staging directory.
    write_atomic_owned(
        &staging.join(file_name(&dir.server_json_path())?),
        serde_json::to_string_pretty(server)?.as_bytes(),
        0o644,
        own,
    )?;
    swap_in(&live, &staging)
}

fn file_name(p: &Path) -> Result<&std::ffi::OsStr> {
    p.file_name()
        .ok_or_else(|| anyhow!("{} has no file name", p.display()))
}

/// `<path>.<suffix>` next to `path`.
fn sibling(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

fn remove_dir_if_exists(p: &Path) -> Result<()> {
    match std::fs::remove_dir_all(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", p.display())),
    }
}

/// Replaces the directory `live` with the complete directory `staging`.
fn swap_in(live: &Path, staging: &Path) -> Result<()> {
    let prev = sibling(live, "prev");
    remove_dir_if_exists(&prev)?;
    sync_dir(staging)?;
    if live.exists() {
        std::fs::rename(live, &prev).with_context(|| format!("moving {} aside", live.display()))?;
    }
    std::fs::rename(staging, live).with_context(|| format!("installing {}", live.display()))?;
    if let Some(parent) = live.parent() {
        sync_dir(parent)?;
    }
    // Best effort: a leftover `.prev` is removed on the next start.
    let _ = std::fs::remove_dir_all(&prev);
    Ok(())
}

/// Flushes a directory so renames and creations inside it survive power loss.
fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .with_context(|| format!("syncing directory {}", dir.display()))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Replaces the key and certificate after a successful renewal.
///
/// The pair is staged as `key.pem.next` / `cert.pem.next` and then promoted,
/// so a crash can never leave the new key next to the old certificate for
/// good: [`Identity::load`] finishes an interrupted promotion.
///
/// # Errors
/// Fails when the new certificate is unusable, does not belong to the key, or
/// files cannot be written.
pub fn install_renewed(dir: &DataDir, key_pem: &str, cert_pem: &str) -> Result<()> {
    cert_not_after_ms(cert_pem).context("renewed certificate is unusable")?;
    cert_matches_key(cert_pem, key_pem)
        .context("renewed certificate does not match the new key")?;
    write_atomic(&next_path(&dir.key_path()), key_pem.as_bytes(), 0o600)?;
    write_atomic(&next_path(&dir.cert_path()), cert_pem.as_bytes(), 0o644)?;
    promote_next(dir)
}

fn next_path(p: &Path) -> std::path::PathBuf {
    sibling(p, "next")
}

/// Moves staged `.next` files over the live ones (key first).
fn promote_next(dir: &DataDir) -> Result<()> {
    let identity_dir = dir.identity_dir();
    for live in [dir.key_path(), dir.cert_path()] {
        let next = next_path(&live);
        if next.exists() {
            std::fs::rename(&next, &live)
                .with_context(|| format!("replacing {}", live.display()))?;
            sync_dir(&identity_dir)?;
        }
    }
    Ok(())
}

/// Completes or rolls back identity updates interrupted by a crash.
///
/// # Errors
/// Fails on I/O errors while repairing.
pub fn recover_identity(dir: &DataDir) -> Result<()> {
    let live = dir.identity_dir();
    let staging = sibling(&live, "staging");
    let prev = sibling(&live, "prev");
    if !live.exists() {
        if staging.join(file_name(&dir.server_json_path())?).exists() {
            std::fs::rename(&staging, &live).context("completing an interrupted enrollment")?;
        } else if prev.exists() {
            std::fs::rename(&prev, &live).context("restoring the previous identity")?;
        }
    }
    if live.exists() {
        remove_dir_if_exists(&staging)?;
        remove_dir_if_exists(&prev)?;
        recover_next(dir)?;
    }
    Ok(())
}

fn recover_next(dir: &DataDir) -> Result<()> {
    let key_next = next_path(&dir.key_path());
    let cert_next = next_path(&dir.cert_path());
    let remove = |p: &Path| match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", p.display()))
        }
        _ => Ok(()),
    };
    if cert_next.exists() {
        // The key is promoted first, so the key to check against is the staged
        // one if it is still there and the live one otherwise.
        let key_src = if key_next.exists() {
            key_next.clone()
        } else {
            dir.key_path()
        };
        let complete = match (
            std::fs::read_to_string(&key_src),
            std::fs::read_to_string(&cert_next),
        ) {
            (Ok(k), Ok(c)) => cert_not_after_ms(&c).is_ok() && cert_matches_key(&c, &k).is_ok(),
            _ => false,
        };
        if complete {
            promote_next(dir)?;
            tracing::warn!("finished an interrupted certificate renewal");
        } else {
            remove(&cert_next)?;
            remove(&key_next)?;
        }
    } else {
        // Without a staged certificate the staged key was never usable.
        remove(&key_next)?;
    }
    Ok(())
}

/// Writes `data` to `path` atomically with the given Unix mode.
///
/// # Errors
/// Fails on any I/O error; the destination is never left half-written.
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    write_atomic_owned(path, data, mode, &Ownership::none())
}

/// [`write_atomic`] that also gives the new file to `own` before it is
/// renamed into place, so it never exists under the wrong owner.
///
/// # Errors
/// Fails on any I/O error; the destination is never left half-written.
pub fn write_atomic_owned(path: &Path, data: &[u8], mode: u32, own: &Ownership) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    std::fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| anyhow!("{} has no file name", path.display()))?;
    let tmp = parent.join(format!(".{name}.tmp"));
    let result = (|| -> Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        // `create_new` never follows a symbolic link: root enrolls into a
        // directory that the unprivileged service user can write to.
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("removing {}", tmp.display()));
            }
            _ => {}
        }
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        own.apply_or_warn(&tmp);
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        // The rename is only durable once the directory entry is flushed.
        sync_dir(parent)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

// ---------------------------------------------------------------------------
// Minimal HTTP client for the CA download
// ---------------------------------------------------------------------------

/// Downloads the CA from `url` and verifies its SHA-256 (of the DER) against
/// `expected_sha256`. The document must be exactly one certificate. The
/// returned PEM is re-encoded from the pinned DER, so what gets trusted is
/// byte-for-byte what was pinned, whatever the server sent around it.
///
/// # Errors
/// Fails on network errors, non-200 answers, a document that is not a single
/// certificate or a fingerprint mismatch.
pub async fn fetch_ca(url: &str, expected_sha256: &str) -> Result<String> {
    let body = tokio::time::timeout(CA_FETCH_TIMEOUT, http_get(url))
        .await
        .map_err(|_| anyhow!("timed out downloading the CA from {url}"))??;
    let text = String::from_utf8(body).context("the CA document is not valid UTF-8 PEM")?;
    let der = single_cert_der(&text)
        .with_context(|| format!("the document at {url} is not a single PEM certificate"))?;
    let actual = hex::encode(Sha256::digest(&der));
    let expected = normalize_fingerprint(expected_sha256);
    if actual != expected {
        bail!(
            "CA fingerprint mismatch for {url}: expected {expected}, downloaded certificate has {actual}"
        );
    }
    Ok(der_to_pem(&der))
}

/// A parsed HTTP/1.1 response.
#[derive(Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Header (lowercased name, value) pairs.
    pub headers: Vec<(String, String)>,
    /// Decoded body.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// First header with `name` (lowercase).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Parses a complete HTTP/1.x response (connection was closed after it).
///
/// # Errors
/// Fails on malformed status lines, headers or chunked bodies.
pub fn parse_http_response(raw: &[u8]) -> Result<HttpResponse> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response: no header terminator"))?;
    let head = std::str::from_utf8(&raw[..split]).context("non-UTF-8 HTTP headers")?;
    let body_raw = &raw[split + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        bail!("malformed HTTP status line: {status_line}");
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("malformed HTTP status line: {status_line}"))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked {
        decode_chunked(body_raw)?
    } else if let Some(len) = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse::<usize>().ok())
    {
        if body_raw.len() < len {
            bail!("truncated HTTP body ({} of {len} bytes)", body_raw.len());
        }
        body_raw[..len].to_vec()
    } else {
        body_raw.to_vec()
    };
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| anyhow!("malformed chunked body"))?;
        let size_str = std::str::from_utf8(&data[..eol])
            .context("malformed chunk size")?
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let size = usize::from_str_radix(size_str, 16).context("malformed chunk size")?;
        data = &data[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len().checked_sub(2).is_none_or(|len| len < size) {
            bail!("truncated chunked body");
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
        if out.len() > MAX_CA_BYTES {
            bail!("HTTP body too large");
        }
    }
}

async fn http_get(url: &str) -> Result<Vec<u8>> {
    let mut current = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let resp = http_get_once(&current)
            .await
            .with_context(|| format!("downloading the CA from {current}"))?;
        match resp.status {
            200 => return Ok(resp.body),
            301 | 302 | 303 | 307 | 308 => {
                let loc = resp
                    .header("location")
                    .ok_or_else(|| anyhow!("redirect without Location header"))?;
                current = resolve_location(&current, loc)?;
            }
            s => bail!("GET {current} returned HTTP {s}"),
        }
    }
    bail!("too many redirects fetching the CA")
}

fn resolve_location(base: &str, loc: &str) -> Result<String> {
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return Ok(loc.to_string());
    }
    let uri: Uri = base.parse().context("invalid URL")?;
    let scheme = uri.scheme_str().unwrap_or("http");
    let authority = uri
        .authority()
        .ok_or_else(|| anyhow!("URL has no authority: {base}"))?;
    if loc.starts_with('/') {
        Ok(format!("{scheme}://{authority}{loc}"))
    } else {
        bail!("unsupported relative redirect target {loc}")
    }
}

async fn http_get_once(url: &str) -> Result<HttpResponse> {
    let uri: Uri = url.parse().with_context(|| format!("invalid URL {url}"))?;
    let tls = match uri.scheme_str() {
        Some("https") => true,
        Some("http") => false,
        _ => bail!("the CA URL must be http:// or https:// (got {url})"),
    };
    let host = uri
        .host()
        .ok_or_else(|| anyhow!("URL has no host: {url}"))?
        .trim_matches(|c| c == '[' || c == ']')
        .to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    let host_header = uri
        .authority()
        .map_or_else(|| host.clone(), ToString::to_string);
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: mtr-agent/{}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        env!("CARGO_PKG_VERSION")
    );

    let tcp = TcpStream::connect((host.as_str(), port))
        .await
        .with_context(|| format!("connecting to {host}:{port}"))?;
    let raw = if tls {
        let connector = pinned_tls_connector()?;
        let name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|e| anyhow!("invalid TLS server name {host}: {e}"))?;
        let stream = connector
            .connect(name, tcp)
            .await
            .with_context(|| format!("TLS handshake with {host}:{port}"))?;
        exchange(stream, &request).await?
    } else {
        exchange(tcp, &request).await?
    };
    parse_http_response(&raw)
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    request: &str,
) -> Result<Vec<u8>> {
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > MAX_CA_BYTES + 16 * 1024 {
                    bail!("HTTP response too large");
                }
            }
            // Many servers close TLS without close_notify; the data is complete
            // enough to parse and the fingerprint check authenticates it.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(raw)
}

/// TLS connector for the CA download. It deliberately does not validate the
/// server certificate chain: the downloaded document is public and its
/// authenticity comes from the pinned SHA-256 (checked by [`fetch_ca`]), which
/// is what makes bootstrap possible against a private CA.
fn pinned_tls_connector() -> Result<tokio_rustls::TlsConnector> {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};

    #[derive(Debug)]
    struct PinOnly(Arc<rustls::crypto::CryptoProvider>);

    impl ServerCertVerifier for PinOnly {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    // Only classic signature verification is needed to check a pinned CA, so
    // the deprecation (no post-quantum key exchange) does not matter here.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .context("selecting TLS versions")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinOnly(provider)))
        .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_chunk_sizes_are_an_error() {
        let raw = format!("{:x}\r\nabc\r\n", usize::MAX);
        assert!(decode_chunked(raw.as_bytes()).is_err());
        assert_eq!(
            decode_chunked(b"3\r\nabc\r\n0\r\n\r\n").expect("ok"),
            b"abc"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_does_not_follow_a_planted_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "untouched").expect("victim");
        std::os::unix::fs::symlink(&victim, dir.path().join(".key.pem.tmp")).expect("symlink");
        let key = dir.path().join("key.pem");
        write_atomic(&key, b"secret", 0o600).expect("write");
        assert_eq!(std::fs::read(&victim).expect("read"), b"untouched");
        assert_eq!(std::fs::read(&key).expect("read"), b"secret");
    }
    use tokio::net::TcpListener;

    fn self_signed_ca_pem() -> String {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("key");
        let mut params = CertificateParams::new(vec!["localhost".into()]).expect("params");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.self_signed(&key).expect("cert").pem()
    }

    #[test]
    fn fingerprint_normalisation() {
        assert_eq!(normalize_fingerprint(" SHA256:AB:cd:EF "), "abcdef");
        assert_eq!(normalize_fingerprint("abcdef"), "abcdef");
    }

    #[test]
    fn csr_and_key_are_pem() {
        let (key, csr) = new_key_and_csr().expect("csr");
        assert!(key.contains("PRIVATE KEY"));
        assert!(csr.contains("CERTIFICATE REQUEST"));
    }

    #[test]
    fn cert_expiry_is_parsed() {
        let pem = self_signed_ca_pem();
        let na = cert_not_after_ms(&pem).expect("not_after");
        assert!(na > crate::config::now_ms());
        assert!(cert_not_after_ms("junk").is_err());
    }

    #[test]
    fn server_domain_requires_https() {
        assert_eq!(
            server_domain("https://mtr.example.com:8443").expect("d"),
            "mtr.example.com"
        );
        assert!(server_domain("http://mtr.example.com").is_err());
        assert!(server_domain("not a url").is_err());
    }

    #[test]
    fn parses_plain_and_chunked_responses() {
        let r =
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello").expect("r");
        assert_eq!((r.status, r.body.as_slice()), (200, b"hello".as_slice()));
        let r = parse_http_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        )
        .expect("r");
        assert_eq!(r.body, b"abcde");
        assert!(parse_http_response(b"garbage").is_err());
        assert!(parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort").is_err());
    }

    #[test]
    fn atomic_write_sets_mode_and_replaces() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("sub").join("key.pem");
        write_atomic(&p, b"one", 0o600).expect("write");
        write_atomic(&p, b"two", 0o600).expect("rewrite");
        assert_eq!(std::fs::read(&p).expect("read"), b"two");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(!dir.path().join("sub").join(".key.pem.tmp").exists());
    }

    /// Serves `responses` (one per connection) over plain HTTP.
    async fn serve_http(responses: Vec<Vec<u8>>) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let h = tokio::spawn(async move {
            for resp in responses {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(&resp).await;
                let _ = s.shutdown().await;
            }
        });
        (port, h)
    }

    fn ok_response(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn fetch_ca_verifies_pin_over_http_with_redirect() {
        let ca = self_signed_ca_pem();
        let pin = pem_der_sha256(&ca).expect("pin");
        let (port, h) = serve_http(vec![
            b"HTTP/1.1 302 Found\r\nLocation: /real/ca.pem\r\nContent-Length: 0\r\n\r\n".to_vec(),
            ok_response(&ca),
        ])
        .await;
        let got = fetch_ca(&format!("http://127.0.0.1:{port}/ca.pem"), &pin)
            .await
            .expect("fetch");
        assert_eq!(got, der_to_pem(&single_cert_der(&ca).expect("der")));
        h.abort();
    }

    #[tokio::test]
    async fn fetch_ca_rejects_wrong_pin() {
        let ca = self_signed_ca_pem();
        let (port, h) = serve_http(vec![ok_response(&ca)]).await;
        let err = fetch_ca(&format!("http://127.0.0.1:{port}/ca.pem"), &"00".repeat(32))
            .await
            .expect_err("mismatch");
        assert!(err.to_string().contains("fingerprint mismatch"), "{err}");
        h.abort();
    }

    #[tokio::test]
    async fn fetch_ca_works_over_https_with_pin_only() {
        // An HTTPS server with a throw-away certificate that is not chained to
        // anything the client knows: authenticity comes from the pin alone.
        let ca = self_signed_ca_pem();
        let pin = pem_der_sha256(&ca).expect("pin");
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("key");
        let cert = CertificateParams::new(vec!["localhost".into()])
            .expect("params")
            .self_signed(&key)
            .expect("cert");
        let cert_der = cert.der().clone();
        let key_der =
            rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).expect("key der");
        // Only classic signature verification is needed to check a pinned CA, so
        // the deprecation (no post-quantum key exchange) does not matter here.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .expect("server cfg");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let body = ca.clone();
        let h = tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut s) = acceptor.accept(tcp).await else {
                return;
            };
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(&ok_response(&body)).await;
            let _ = s.shutdown().await;
        });
        let got = fetch_ca(&format!("https://localhost:{port}/ca.pem"), &pin)
            .await
            .expect("fetch");
        assert_eq!(got, der_to_pem(&single_cert_der(&ca).expect("der")));
        h.abort();
    }

    /// A document with the pinned certificate plus extra blocks or text must
    /// not be trusted as a whole: the pin only covers one certificate.
    #[tokio::test]
    async fn fetch_ca_rejects_bundles_and_trailing_data() {
        let ca = self_signed_ca_pem();
        let extra = self_signed_ca_pem();
        let pin = pem_der_sha256(&ca).expect("pin");
        for doc in [
            format!("{ca}{extra}"),
            format!("{extra}{ca}"),
            format!("{ca}\n-----BEGIN GARBAGE-----\nAAAA\n-----END GARBAGE-----\n"),
            format!("{ca}trailing text"),
            format!("leading text\n{ca}"),
        ] {
            let (port, h) = serve_http(vec![ok_response(&doc)]).await;
            let err = fetch_ca(&format!("http://127.0.0.1:{port}/ca.pem"), &pin)
                .await
                .expect_err("must be rejected");
            assert!(
                format!("{err:#}").contains("single PEM certificate")
                    || format!("{err:#}").contains("exactly one"),
                "{err:#}"
            );
            h.abort();
        }
    }

    #[test]
    fn single_cert_accepts_surrounding_whitespace_only() {
        let ca = self_signed_ca_pem();
        let der = single_cert_der(&format!("\n  {ca}\n\n")).expect("whitespace is fine");
        assert_eq!(
            der_to_pem(&der),
            der_to_pem(&single_cert_der(&ca).expect("d"))
        );
        assert!(single_cert_der("").is_err());
        assert!(single_cert_der(&ca.replace("CERTIFICATE", "TRUSTED CERTIFICATE")).is_err());
        // the canonical form round-trips and hashes identically
        assert_eq!(
            pem_der_sha256(&der_to_pem(&der)).expect("h"),
            pem_der_sha256(&ca).expect("h")
        );
    }

    fn key_and_cert() -> (String, String) {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("key");
        let cert = CertificateParams::new(vec!["localhost".into()])
            .expect("params")
            .self_signed(&key)
            .expect("cert");
        (key.serialize_pem(), cert.pem())
    }

    fn write_identity(dir: &DataDir, key: &str, cert: &str) {
        write_atomic(&dir.key_path(), key.as_bytes(), 0o600).expect("key");
        write_atomic(&dir.cert_path(), cert.as_bytes(), 0o644).expect("cert");
        write_atomic(&dir.ca_path(), self_signed_ca_pem().as_bytes(), 0o644).expect("ca");
        write_atomic(
            &dir.server_json_path(),
            br#"{"server_url":"https://x.example:1","agent_id":"a1"}"#,
            0o644,
        )
        .expect("server.json");
    }

    #[test]
    fn cert_must_match_key() {
        let (k1, c1) = key_and_cert();
        let (k2, c2) = key_and_cert();
        cert_matches_key(&c1, &k1).expect("pair 1");
        cert_matches_key(&c2, &k2).expect("pair 2");
        assert!(cert_matches_key(&c1, &k2).is_err());
        let tmp = tempfile::tempdir().expect("dir");
        let dd = DataDir::new(tmp.path());
        write_identity(&dd, &k1, &c2);
        let err = Identity::load(&dd).expect_err("mismatched pair must not load");
        assert!(format!("{err:#}").contains("inconsistent"), "{err:#}");
    }

    #[test]
    fn install_renewed_refuses_a_foreign_certificate() {
        let tmp = tempfile::tempdir().expect("dir");
        let dd = DataDir::new(tmp.path());
        let (k1, c1) = key_and_cert();
        write_identity(&dd, &k1, &c1);
        let (k2, c2) = key_and_cert();
        assert!(install_renewed(&dd, &k1, &c2).is_err());
        assert!(install_renewed(&dd, &k2, &c1).is_err());
        let loaded = Identity::load(&dd).expect("old identity intact");
        assert_eq!(
            (loaded.key_pem.as_str(), loaded.cert_pem.as_str()),
            (k1.as_str(), c1.as_str())
        );
        assert!(!next_path(&dd.key_path()).exists());
        install_renewed(&dd, &k2, &c2).expect("matching pair");
        let loaded = Identity::load(&dd).expect("new identity");
        assert_eq!(
            (loaded.key_pem.as_str(), loaded.cert_pem.as_str()),
            (k2.as_str(), c2.as_str())
        );
    }

    /// Crash after both files were staged but before (or between) the renames:
    /// the next load must end up with a consistent pair, never new key + old
    /// certificate.
    #[test]
    fn interrupted_renewal_is_completed_on_load() {
        let (k1, c1) = key_and_cert();
        let (k2, c2) = key_and_cert();
        // (staged key, staged cert, live key, live cert)
        type Case<'a> = (Option<&'a str>, Option<&'a str>, &'a str, &'a str);
        let cases: [Case; 2] = [
            // both staged, nothing promoted yet
            (Some(&k2), Some(&c2), &k1, &c1),
            // key already promoted, certificate still staged
            (None, Some(&c2), &k2, &c1),
        ];
        for (key_next, cert_next, key, cert) in cases {
            let tmp = tempfile::tempdir().expect("dir");
            let dd = DataDir::new(tmp.path());
            write_identity(&dd, key, cert);
            if let Some(k) = key_next {
                write_atomic(&next_path(&dd.key_path()), k.as_bytes(), 0o600).expect("k");
            }
            if let Some(c) = cert_next {
                write_atomic(&next_path(&dd.cert_path()), c.as_bytes(), 0o644).expect("c");
            }
            let id = Identity::load(&dd).expect("recovered");
            assert_eq!(id.cert_pem, c2);
            assert_eq!(id.key_pem, k2);
            assert!(!next_path(&dd.key_path()).exists());
            assert!(!next_path(&dd.cert_path()).exists());
        }
    }

    #[test]
    fn unusable_staged_files_are_discarded_on_load() {
        let (k1, c1) = key_and_cert();
        let (k2, _c2) = key_and_cert();
        let (_k3, c3) = key_and_cert();
        let tmp = tempfile::tempdir().expect("dir");
        let dd = DataDir::new(tmp.path());
        write_identity(&dd, &k1, &c1);
        // only the key was staged
        write_atomic(&next_path(&dd.key_path()), k2.as_bytes(), 0o600).expect("k");
        let id = Identity::load(&dd).expect("load");
        assert_eq!(
            (id.key_pem.as_str(), id.cert_pem.as_str()),
            (k1.as_str(), c1.as_str())
        );
        assert!(!next_path(&dd.key_path()).exists());
        // a staged pair that does not match is dropped
        write_atomic(&next_path(&dd.key_path()), k2.as_bytes(), 0o600).expect("k");
        write_atomic(&next_path(&dd.cert_path()), c3.as_bytes(), 0o644).expect("c");
        let id = Identity::load(&dd).expect("load");
        assert_eq!(id.cert_pem, c1);
        assert!(!next_path(&dd.cert_path()).exists());
        assert!(!next_path(&dd.key_path()).exists());
    }

    #[test]
    fn directory_swap_replaces_the_whole_identity_and_recovers() {
        let (k1, c1) = key_and_cert();
        let (k2, c2) = key_and_cert();
        let tmp = tempfile::tempdir().expect("dir");
        let dd = DataDir::new(tmp.path());
        write_identity(&dd, &k1, &c1);
        let live = dd.identity_dir();
        let staging = sibling(&live, "staging");
        let write_into = |d: &Path, k: &str, c: &str| {
            std::fs::create_dir_all(d).expect("mkdir");
            std::fs::write(d.join("key.pem"), k).expect("k");
            std::fs::write(d.join("cert.pem"), c).expect("c");
        };
        write_into(&staging, &k2, &c2);
        swap_in(&live, &staging).expect("swap");
        assert!(!staging.exists() && !sibling(&live, "prev").exists());
        assert_eq!(std::fs::read_to_string(dd.key_path()).expect("k"), k2);
        assert!(
            !dd.server_json_path().exists(),
            "old files do not survive the swap"
        );

        // crash between the two renames: identity missing, complete staging
        std::fs::rename(&live, sibling(&live, "prev")).expect("mv");
        write_into(&staging, &k2, &c2);
        std::fs::write(staging.join("server.json"), "{}").expect("sj");
        recover_identity(&dd).expect("recover");
        assert!(live.join("server.json").exists());
        assert!(!staging.exists());

        // crash after moving the old identity aside but with an incomplete staging dir
        std::fs::rename(&live, sibling(&live, "prev")).expect("mv");
        write_into(&staging, &k2, &c2);
        recover_identity(&dd).expect("recover");
        assert!(live.exists() && !staging.exists() && !sibling(&live, "prev").exists());
    }

    /// A port nobody listens on.
    async fn closed_port() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        l.local_addr().expect("addr").port()
    }

    #[tokio::test]
    async fn fetch_ca_errors_name_the_url() {
        // Connection refused.
        let url = format!("http://127.0.0.1:{}/ca.pem", closed_port().await);
        let err = fetch_ca(&url, &"00".repeat(32)).await.expect_err("refused");
        assert!(format!("{err:#}").contains(&url), "{err:#}");

        // Not found, with the URL that actually answered.
        let (port, h) = serve_http(vec![
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ])
        .await;
        let url = format!("http://127.0.0.1:{port}/ca.pem");
        let err = fetch_ca(&url, &"00".repeat(32)).await.expect_err("404");
        let text = format!("{err:#}");
        assert!(text.contains(&url) && text.contains("404"), "{text}");
        h.abort();

        // Fingerprint mismatch.
        let ca = self_signed_ca_pem();
        let (port, h) = serve_http(vec![ok_response(&ca)]).await;
        let url = format!("http://127.0.0.1:{port}/ca.pem");
        let err = fetch_ca(&url, &"00".repeat(32)).await.expect_err("pin");
        assert!(err.to_string().contains(&url), "{err}");
        h.abort();
    }

    #[tokio::test]
    async fn enroll_errors_name_server_and_ca_url() {
        let ca = self_signed_ca_pem();
        let pin = pem_der_sha256(&ca).expect("pin");
        let (port, h) = serve_http(vec![ok_response(&ca)]).await;
        let ca_url = format!("http://127.0.0.1:{port}/ca.pem");
        let server = format!("https://localhost:{}", closed_port().await);
        let tmp = tempfile::tempdir().expect("tmp");
        let dd = DataDir::new(tmp.path().join("agent"));
        let err = enroll(
            &dd,
            &EnrollOptions {
                server: server.clone(),
                token: "t".into(),
                ca_url: ca_url.clone(),
                ca_sha256: pin,
                region: None,
                force: false,
            },
        )
        .await
        .expect_err("server is down");
        let text = format!("{err:#}");
        assert!(text.contains(&server) && text.contains(&ca_url), "{text}");
        h.abort();
    }

    #[test]
    fn load_names_the_data_dir_when_not_enrolled() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dd = DataDir::new(tmp.path().join("elsewhere"));
        let err = Identity::load(&dd).expect_err("not enrolled");
        let text = format!("{err:#}");
        assert!(text.contains("not enrolled"), "{text}");
        assert!(text.contains(&dd.root().display().to_string()), "{text}");
        assert!(text.contains("--data-dir"), "{text}");
        // Loading must not create the directory it complains about.
        assert!(!dd.root().exists());
    }

    fn server_json() -> ServerJson {
        ServerJson {
            server_url: "https://x.example:1".into(),
            agent_id: "a1".into(),
            region: String::new(),
        }
    }

    /// Runs the install steps of `install_identity` with a chosen `Ownership`.
    fn install_with(dd: &DataDir, own: &Ownership) {
        let plan = DataDirPlan::before(dd.root());
        dd.ensure().expect("ensure");
        let staging = sibling(&dd.identity_dir(), "staging");
        std::fs::create_dir_all(&staging).expect("staging");
        let (key, cert) = key_and_cert();
        write_identity_dir(
            dd,
            &plan,
            own,
            &self_signed_ca_pem(),
            &key,
            &cert,
            &server_json(),
        )
        .expect("install");
    }

    #[test]
    fn install_hands_every_created_path_to_the_data_dir_owner() {
        use std::sync::{Arc, Mutex};
        let tmp = tempfile::tempdir().expect("tmp");
        let dd = DataDir::new(tmp.path().join("state").join("mtr-agent"));
        let calls: Arc<Mutex<Vec<(std::path::PathBuf, crate::ownership::Owner)>>> = Arc::default();
        let log = Arc::clone(&calls);
        let svc = crate::ownership::Owner {
            uid: 61234,
            gid: 61234,
        };
        let own = Ownership::with_chown(Some(svc), move |p, o| {
            log.lock().expect("lock").push((p.to_path_buf(), o));
            Ok(())
        });
        install_with(&dd, &own);

        let calls = calls.lock().expect("lock");
        assert!(calls.iter().all(|(_, o)| *o == svc));
        let has = |p: std::path::PathBuf| calls.iter().any(|(c, _)| *c == p);
        // Directories that were created for the data directory.
        assert!(has(tmp.path().join("state")));
        assert!(has(dd.root().to_path_buf()));
        // The staging directory (which becomes the identity directory).
        let staging = sibling(&dd.identity_dir(), "staging");
        assert!(has(staging.clone()));
        // Every file is handed over while it is still a temp file.
        for name in ["ca.pem", "key.pem", "cert.pem", "server.json"] {
            assert!(has(staging.join(format!(".{name}.tmp"))), "{name}");
        }
        // The live identity is complete and keeps its modes.
        Identity::load(&dd).expect("loadable");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: std::path::PathBuf| {
                std::fs::metadata(p).expect("meta").permissions().mode() & 0o777
            };
            assert_eq!(mode(dd.key_path()), 0o600);
            assert_eq!(mode(dd.cert_path()), 0o644);
            assert_eq!(mode(dd.root().to_path_buf()), 0o700);
        }
    }

    #[test]
    fn install_without_a_target_changes_no_ownership() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let tmp = tempfile::tempdir().expect("tmp");
        let dd = DataDir::new(tmp.path().join("state"));
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        let own = Ownership::with_chown(None, move |_, _| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        install_with(&dd, &own);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        Identity::load(&dd).expect("loadable");
    }

    #[test]
    fn a_refused_chown_does_not_lose_the_identity() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dd = DataDir::new(tmp.path().join("state"));
        let own =
            Ownership::with_chown(Some(crate::ownership::Owner { uid: 1, gid: 1 }), |_, _| {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            });
        install_with(&dd, &own);
        Identity::load(&dd).expect("loadable");
    }

    #[cfg(unix)]
    fn running_as_root() -> bool {
        crate::ownership::current_uid() == Some(0)
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_key_gets_the_permission_message_not_the_incomplete_one() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            return;
        }
        let tmp = tempfile::tempdir().expect("tmp");
        let dd = DataDir::new(tmp.path().join("state"));
        let (key, cert) = key_and_cert();
        dd.ensure().expect("ensure");
        write_identity(&dd, &key, &cert);
        std::fs::set_permissions(dd.key_path(), std::fs::Permissions::from_mode(0o000))
            .expect("chmod");
        let err = Identity::load(&dd).expect_err("denied");
        let text = format!("{err:#}");
        assert!(text.contains("permission denied"), "{text}");
        assert!(
            text.contains(&dd.key_path().display().to_string()),
            "{text}"
        );
        assert!(text.contains("owned by uid"), "{text}");
        // The current uid is only known where /proc exists.
        assert_eq!(
            text.contains("runs as uid"),
            crate::ownership::current_uid().is_some(),
            "{text}"
        );
        assert!(text.contains("chown -R"), "{text}");
        assert!(!text.contains("incomplete"), "{text}");
        assert!(!text.contains("not enrolled"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn closed_data_dir_is_reported_as_permission_denied_not_as_not_enrolled() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            return;
        }
        let tmp = tempfile::tempdir().expect("tmp");
        let dd = DataDir::new(tmp.path().join("state"));
        let (key, cert) = key_and_cert();
        dd.ensure().expect("ensure");
        write_identity(&dd, &key, &cert);
        std::fs::set_permissions(dd.root(), std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let result = Identity::load(&dd);
        std::fs::set_permissions(dd.root(), std::fs::Permissions::from_mode(0o700))
            .expect("restore");
        let text = format!("{:#}", result.expect_err("denied"));
        assert!(text.contains("permission denied"), "{text}");
        assert!(
            text.contains(&format!("The directory {}", dd.root().display())),
            "{text}"
        );
        assert!(!text.contains("not enrolled"), "{text}");
    }

    #[test]
    fn a_missing_file_keeps_the_incomplete_message() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dd = DataDir::new(tmp.path().join("state"));
        let (key, cert) = key_and_cert();
        dd.ensure().expect("ensure");
        write_identity(&dd, &key, &cert);
        std::fs::remove_file(dd.key_path()).expect("rm");
        let text = format!("{:#}", Identity::load(&dd).expect_err("incomplete"));
        assert!(text.contains("incomplete"), "{text}");
        assert!(text.contains("enroll --force"), "{text}");
        assert!(!text.contains("permission denied"), "{text}");
    }
}
