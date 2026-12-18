//! Connections shared by IMAP and SMTP: TCP with keepalive, and TLS that
//! checks certificates against the system's (or a CA file you name).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls;

pub fn tls_config(ca_file: Option<&Path>) -> Result<rustls::ClientConfig, String> {
    // ring keeps the build free of cmake and C toolchains beyond cc; its
    // provider lacks post-quantum key exchange, which rustls now flags.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let config = match ca_file {
        Some(path) => {
            use rustls::pki_types::{CertificateDer, pem::PemObject};
            let mut roots = rustls::RootCertStore::empty();
            for cert in CertificateDer::pem_file_iter(path).map_err(|e| format!("{}: {e}", path.display()))? {
                let cert = cert.map_err(|e| format!("{}: {e}", path.display()))?;
                roots.add(cert).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            builder.with_root_certificates(roots).with_no_client_auth()
        }
        None => {
            let verifier =
                rustls_platform_verifier::Verifier::new(provider).map_err(|e| format!("certificates: {e}"))?;
            builder.dangerous().with_custom_certificate_verifier(Arc::new(verifier)).with_no_client_auth()
        }
    };
    Ok(config)
}

/// Connect, with a timeout, and keepalive so a connection that died
/// quietly (sleep, a Wi-Fi change) is noticed within a couple of minutes.
pub async fn tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    let tcp = tokio::time::timeout(Duration::from_secs(20), TcpStream::connect((host, port)))
        .await
        .map_err(|_| format!("{host} didn't answer"))?
        .map_err(|e| format!("{host}: {e}"))?;
    let _ = tcp.set_nodelay(true);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(60))
        .with_interval(Duration::from_secs(15))
        .with_retries(4);
    let _ = socket2::SockRef::from(&tcp).set_tcp_keepalive(&keepalive);
    Ok(tcp)
}

/// Wrap a connection in TLS, checking the certificate is `host`'s.
pub async fn tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    host: &str,
    ca_file: Option<&Path>,
) -> Result<TlsStream<S>, String> {
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config(ca_file)?));
    let name =
        rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| format!("bad server name {host}"))?;
    tokio::time::timeout(Duration::from_secs(20), connector.connect(name, stream))
        .await
        .map_err(|_| "TLS handshake timed out".to_string())?
        .map_err(|e| format!("TLS: {e}"))
}
