//! Unintegrated TLS server configuration for a future remote summary listener.
//! Does not read files, bind sockets, authenticate users, or validate HTTP.
//! Deployments must supply a certificate trusted by clients and secure the
//! private key. Building a config is not proof that remote exposure is safe.
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer},
    ServerConfig,
};
use std::{io, sync::Arc};

/// Build a bounded TLS server config from caller-owned DER material. No
/// insecure fallback is provided. rustls validates whether the key matches the
/// leaf certificate. The only advertised application protocol is HTTP/1.1.
pub fn server_config(
    certificates: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> io::Result<Arc<ServerConfig>> {
    if certificates.is_empty()
        || certificates.len() > 8
        || certificates.iter().any(|cert| cert.is_empty())
        || certificates
            .iter()
            .try_fold(0usize, |total, cert| total.checked_add(cert.len()))
            .is_none_or(|total| total > 512 * 1024)
        || key.secret_der().is_empty()
        || key.secret_der().len() > 64 * 1024
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid TLS material",
        ));
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid TLS protocol configuration",
            )
        })?
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid TLS certificate or key",
            )
        })?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}
