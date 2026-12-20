//! TLS for SIP (tokio-rustls, aws-lc-rs). Client connections always verify the
//! registrar's certificate chain and name: there is no option to turn that off.
//! A server identity is optional (needed only to accept TLS from a PBX).

use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore, ServerConfig};

use crate::SipError;

/// One account's own trust roots for its TLS connection to its registrar or proxy (a
/// PBX whose certificate comes from a private CA), in place of the runtime's roots for
/// that connection only. They trust nothing else.
#[derive(Clone)]
pub struct TrustRoots {
    certs: Arc<Vec<CertificateDer<'static>>>,
    store: Arc<RootCertStore>,
}

impl std::fmt::Debug for TrustRoots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrustRoots")
            .field("certs", &self.certs.len())
            .field("store", &self.store.len())
            .finish()
    }
}

impl PartialEq for TrustRoots {
    fn eq(&self, other: &Self) -> bool {
        self.certs == other.certs
    }
}

impl Eq for TrustRoots {}

impl TrustRoots {
    /// Only these roots.
    ///
    /// # Errors
    /// [`SipError::Tls`] when the store would be empty, or any certificate is not a
    /// usable root (as [`TlsConfig::with_roots`]).
    pub fn new(certs: Vec<CertificateDer<'static>>) -> Result<Self, SipError> {
        let store = checked_store(certs.clone())?;
        Ok(Self {
            certs: Arc::new(certs),
            store: Arc::new(store),
        })
    }

    pub(crate) fn client(&self) -> Result<Arc<ClientConfig>, SipError> {
        client_config(&self.store)
    }
}

fn checked_store(certs: Vec<CertificateDer<'static>>) -> Result<RootCertStore, SipError> {
    let mut roots = RootCertStore::empty();
    let (_, ignored) = roots.add_parsable_certificates(certs);
    if ignored > 0 {
        return Err(SipError::Tls(format!(
            "{ignored} TLS root certificate(s) could not be used"
        )));
    }
    if roots.is_empty() {
        return Err(SipError::Tls("no TLS root certificate".to_owned()));
    }
    Ok(roots)
}

fn client_config(roots: &Arc<RootCertStore>) -> Result<Arc<ClientConfig>, SipError> {
    let cfg = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| SipError::Tls(e.to_string()))?
        .with_root_certificates(Arc::clone(roots))
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Trust roots and an optional server identity.
#[derive(Clone)]
pub struct TlsConfig {
    roots: Arc<RootCertStore>,
    identity: Option<Arc<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>>,
}

impl std::fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsConfig")
            .field("roots", &self.roots.len())
            .field("identity", &self.identity.is_some())
            .finish()
    }
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

impl TlsConfig {
    /// The Mozilla root set (webpki-roots).
    #[must_use]
    pub fn webpki() -> Self {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Self {
            roots: Arc::new(roots),
            identity: None,
        }
    }

    /// Only these roots (a private PBX CA, or a test CA).
    ///
    /// # Errors
    /// [`SipError::Tls`] when the store would be empty, or any certificate is not a
    /// usable root: a store missing the PBX's root fails every registration.
    pub fn with_roots(certs: Vec<CertificateDer<'static>>) -> Result<Self, SipError> {
        Ok(Self {
            roots: Arc::new(checked_store(certs)?),
            identity: None,
        })
    }

    /// Adds a certificate chain and key for the TLS listener.
    #[must_use]
    pub fn with_identity(
        mut self,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Self {
        self.identity = Some(Arc::new((chain, key)));
        self
    }

    pub(crate) fn client(&self) -> Result<Arc<ClientConfig>, SipError> {
        client_config(&self.roots)
    }

    pub(crate) fn server(&self) -> Result<Option<Arc<ServerConfig>>, SipError> {
        let Some(identity) = &self.identity else {
            return Ok(None);
        };
        let (chain, key) = identity.as_ref();
        let cfg = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| SipError::Tls(e.to_string()))?
            .with_no_client_auth()
            .with_single_cert(chain.clone(), key.clone_key())
            .map_err(|e| SipError::Tls(e.to_string()))?;
        Ok(Some(Arc::new(cfg)))
    }
}

/// The name a TLS client verifies: the configured name, else the address.
pub(crate) fn server_name(
    name: Option<&str>,
    addr: std::net::SocketAddr,
) -> Option<ServerName<'static>> {
    match name {
        Some(n) => ServerName::try_from(n.to_owned()).ok(),
        None => Some(ServerName::IpAddress(addr.ip().into())),
    }
}

/// 32 bytes from the OS for [`crate::SipStack::new`].
///
/// # Errors
/// [`SipError::Tls`] if the system random source fails.
pub fn os_seed() -> Result<[u8; 32], SipError> {
    let mut seed = [0u8; 32];
    rustls::crypto::aws_lc_rs::default_provider()
        .secure_random
        .fill(&mut seed)
        .map_err(|_| SipError::Tls("no system randomness".to_owned()))?;
    Ok(seed)
}
