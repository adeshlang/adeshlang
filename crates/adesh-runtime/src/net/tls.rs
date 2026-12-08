//! Phase 21 Secure TLS Transport (`std:crypto:tls`).
//!
//! Uses audited `rustls 0.23` (`ring` crypto provider) in Sans-I/O mode directly
//! over Phase 20's `TcpConnection` — zero Tokio dependency, zero blocking I/O,
//! TLS 1.2 & TLS 1.3 only, strict certificate chain & hostname verification by default.

use std::fmt;
use std::future::Future;
use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, Connection as RustlsConnection, DigitallySignedStruct,
    RootCertStore, ServerConfig, ServerConnection, SignatureScheme,
};
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::async_rt::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use crate::async_rt::scope::AsyncCancellationToken;
use crate::net::diagnostics::{NetTraceCategory, global_net_metrics};
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::tcp_udp::{TcpConnection, TcpServer};
use crate::net::transport::{
    Connection, ConnectionState, SecureStream, SocketConfig, run_with_timeout_and_cancel,
};

/// rustls 0.23.48 deprecates `ring::default_provider` (no post-quantum).
/// Keep ring until the TLS stack migrates to aws-lc-rs.
#[allow(deprecated)]
pub(crate) fn ring_crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Install `ring` as the default rustls crypto provider once per process.
pub fn ensure_tls_provider() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _ = ring_crypto_provider().install_default();
    });
}

/// Minimum TLS protocol version allowed by policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsMinVersion {
    Tls12,
    Tls13,
}

/// Parsed X.509 certificate summary returned by `AsyncTlsStream::peer_cert_info()`.
#[derive(Debug, Clone)]
pub struct TlsPeerCertInfo {
    pub subject: String,
    pub issuer: String,
    pub serial_hex: String,
    pub not_before: String,
    pub not_after: String,
    pub san_dns: Vec<String>,
    pub san_ips: Vec<String>,
    pub sha256_fingerprint: String,
    pub spki_sha256: String,
    pub is_ca: bool,
    pub version: u32,
}

/// Inspect a DER-encoded X.509 certificate using `x509-parser` and `ring::digest::SHA256`.
pub fn inspect_der_cert(der: &[u8]) -> NetResult<TlsPeerCertInfo> {
    let (_, cert) = X509Certificate::from_der(der).map_err(|e| {
        NetworkError::new(
            NetworkErrorKind::CertificateError,
            format!("failed to parse X.509 certificate DER: {e}"),
        )
    })?;
    let cert_sha = ring::digest::digest(&ring::digest::SHA256, der);
    let spki_sha =
        ring::digest::digest(&ring::digest::SHA256, cert.tbs_certificate.subject_pki.raw);

    let mut san_dns = Vec::new();
    let mut san_ips = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            match name {
                x509_parser::extensions::GeneralName::DNSName(d) => {
                    san_dns.push((*d).to_string());
                }
                x509_parser::extensions::GeneralName::IPAddress(bytes) => {
                    if bytes.len() == 4 {
                        san_ips.push(
                            std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])
                                .to_string(),
                        );
                    } else if bytes.len() == 16 {
                        let mut oct = [0u8; 16];
                        oct.copy_from_slice(bytes);
                        san_ips.push(std::net::Ipv6Addr::from(oct).to_string());
                    }
                }
                _ => {}
            }
        }
    }

    Ok(TlsPeerCertInfo {
        subject: cert.subject().to_string(),
        issuer: cert.issuer().to_string(),
        serial_hex: to_hex_lower(cert.raw_serial()),
        not_before: cert.validity().not_before.to_string(),
        not_after: cert.validity().not_after.to_string(),
        san_dns,
        san_ips,
        sha256_fingerprint: to_hex_lower(cert_sha.as_ref()),
        spki_sha256: to_hex_lower(spki_sha.as_ref()),
        is_ca: cert.is_ca(),
        version: cert.version().0 + 1,
    })
}

fn to_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Generate a self-signed X.509 certificate + PKCS#8 private key PEM pair via `rcgen`
/// for local TLS / QUIC / HTTP3 development and testing.
pub fn generate_self_signed_cert(
    common_name: &str,
    subject_alt_names: &[String],
) -> NetResult<(Vec<u8>, Vec<u8>)> {
    let mut sans = subject_alt_names.to_vec();
    if sans.is_empty() {
        sans.push(common_name.to_string());
    }
    let certified = rcgen::generate_simple_self_signed(sans).map_err(|e| {
        NetworkError::new(
            NetworkErrorKind::CertificateError,
            format!("failed to generate self-signed certificate: {e}"),
        )
    })?;
    Ok((
        certified.cert.pem().into_bytes(),
        certified.key_pair.serialize_pem().into_bytes(),
    ))
}

/// TLS client configuration. Certificate & hostname verification are ALWAYS
/// enabled by default and can never be disabled silently.
#[derive(Clone)]
pub struct TlsClientConfig {
    pub use_system_roots: bool,
    pub custom_ca_pems: Vec<Vec<u8>>,
    pub alpn_protocols: Vec<Vec<u8>>,
    pub handshake_timeout: Option<Duration>,
    pub min_version: TlsMinVersion,
    /// Optional SPKI SHA-256 hex or base64 pins; always enforces full PKI verification first.
    pub spki_pins_sha256: Vec<String>,
    danger_disable_verify: bool,
}

impl Default for TlsClientConfig {
    fn default() -> Self {
        Self {
            use_system_roots: true,
            custom_ca_pems: Vec::new(),
            alpn_protocols: vec![b"http/1.1".to_vec()],
            handshake_timeout: Some(Duration::from_secs(15)),
            min_version: TlsMinVersion::Tls12,
            spki_pins_sha256: Vec::new(),
            danger_disable_verify: false,
        }
    }
}

impl fmt::Debug for TlsClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsClientConfig")
            .field("use_system_roots", &self.use_system_roots)
            .field("custom_ca_count", &self.custom_ca_pems.len())
            .field("alpn_protocols", &self.alpn_protocols)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("danger_disable_verify", &self.danger_disable_verify)
            .finish()
    }
}

impl TlsClientConfig {
    pub fn with_custom_ca_pem(mut self, pem: Vec<u8>) -> Self {
        self.custom_ca_pems.push(pem);
        self
    }

    pub fn with_alpn(mut self, protocols: Vec<Vec<u8>>) -> Self {
        self.alpn_protocols = protocols;
        self
    }

    pub fn with_handshake_timeout(mut self, dur: Option<Duration>) -> Self {
        self.handshake_timeout = dur;
        self
    }

    /// Require TLS 1.3 only (strict modern profile).
    pub fn with_tls13_only(mut self) -> Self {
        self.min_version = TlsMinVersion::Tls13;
        self
    }

    /// Add a SHA-256 SPKI pin (hex or base64). Enforces full WebPKI chain validation
    /// before checking the pin; never weakens certificate verification.
    pub fn with_spki_pin_sha256(mut self, pin: impl Into<String>) -> Self {
        self.spki_pins_sha256.push(pin.into());
        self
    }

    /// Explicitly disable certificate verification for local development only.
    /// Never enabled by default; callers must invoke this visibly named method.
    pub fn danger_disable_cert_verification_for_dev(mut self) -> Self {
        self.danger_disable_verify = true;
        self
    }

    pub fn is_verification_enabled(&self) -> bool {
        !self.danger_disable_verify
    }

    /// Build a validated `rustls::ClientConfig` enforcing TLS 1.2/1.3 (or TLS 1.3 only).
    pub fn build_rustls_config(&self) -> NetResult<Arc<ClientConfig>> {
        ensure_tls_provider();
        let provider = Arc::new(ring_crypto_provider());
        let versions: &[&'static rustls::SupportedProtocolVersion] = match self.min_version {
            TlsMinVersion::Tls13 => &[&rustls::version::TLS13],
            TlsMinVersion::Tls12 => &[&rustls::version::TLS13, &rustls::version::TLS12],
        };
        let builder = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .map_err(|e| NetworkError::new(NetworkErrorKind::TlsError, e.to_string()))?;

        let mut cfg = if self.danger_disable_verify {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoCertificateVerification))
                .with_no_client_auth()
        } else {
            let mut roots = RootCertStore::empty();
            let mut loaded_any = false;

            // Load custom CAs first so private CAs & local test CAs always validate.
            for pem in &self.custom_ca_pems {
                let mut reader = BufReader::new(pem.as_slice());
                let certs = rustls_pemfile::certs(&mut reader)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| {
                        NetworkError::new(
                            NetworkErrorKind::CertificateError,
                            format!("failed to parse custom CA PEM: {e}"),
                        )
                    })?;
                if certs.is_empty() {
                    return Err(NetworkError::new(
                        NetworkErrorKind::CertificateError,
                        "custom CA PEM contained no certificates",
                    ));
                }
                for cert in certs {
                    roots.add(cert).map_err(|e| {
                        NetworkError::new(
                            NetworkErrorKind::CertificateError,
                            format!("invalid custom CA certificate: {e}"),
                        )
                    })?;
                    loaded_any = true;
                }
            }

            if self.use_system_roots {
                if let Ok(certs) = rustls_native_certs::load_native_certs() {
                    for cert in certs {
                        if roots.add(cert).is_ok() {
                            loaded_any = true;
                        }
                    }
                }
                if !loaded_any {
                    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                    loaded_any = true;
                }
            }

            if !loaded_any {
                return Err(NetworkError::new(
                    NetworkErrorKind::CertificateError,
                    "no trusted root CA certificates configured",
                ));
            }

            if self.spki_pins_sha256.is_empty() {
                builder.with_root_certificates(roots).with_no_client_auth()
            } else {
                let inner = WebPkiServerVerifier::builder(Arc::new(roots))
                    .build()
                    .map_err(|e| {
                        NetworkError::new(
                            NetworkErrorKind::CertificateError,
                            format!("failed to construct WebPKI verifier: {e}"),
                        )
                    })?;
                let pinned = PinnedServerCertVerifier {
                    inner,
                    pins: self.spki_pins_sha256.clone(),
                };
                builder
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(pinned))
                    .with_no_client_auth()
            }
        };

        cfg.alpn_protocols = self.alpn_protocols.clone();
        Ok(Arc::new(cfg))
    }
}

/// TLS server configuration. Private key bytes are never formatted or logged.
#[derive(Clone)]
pub struct TlsServerConfig {
    pub cert_chain_pem: Vec<u8>,
    private_key_pem: Vec<u8>,
    pub alpn_protocols: Vec<Vec<u8>>,
    pub handshake_timeout: Option<Duration>,
}

impl fmt::Debug for TlsServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsServerConfig")
            .field("cert_chain_bytes", &self.cert_chain_pem.len())
            .field("private_key", &"[REDACTED]")
            .field("alpn_protocols", &self.alpn_protocols)
            .field("handshake_timeout", &self.handshake_timeout)
            .finish()
    }
}

impl TlsServerConfig {
    pub fn from_pem(cert_chain_pem: Vec<u8>, private_key_pem: Vec<u8>) -> Self {
        Self {
            cert_chain_pem,
            private_key_pem,
            alpn_protocols: vec![b"http/1.1".to_vec()],
            handshake_timeout: Some(Duration::from_secs(15)),
        }
    }

    pub fn from_pem_files(cert_path: &str, key_path: &str) -> NetResult<Self> {
        let cert_pem = std::fs::read(cert_path).map_err(|e| {
            NetworkError::new(
                NetworkErrorKind::CertificateError,
                format!("failed to read TLS certificate file '{cert_path}': {e}"),
            )
        })?;
        let key_pem = std::fs::read(key_path).map_err(|e| {
            NetworkError::new(
                NetworkErrorKind::CertificateError,
                format!("failed to read TLS private key file: {e}"),
            )
        })?;
        Ok(Self::from_pem(cert_pem, key_pem))
    }

    pub fn with_alpn(mut self, protocols: Vec<Vec<u8>>) -> Self {
        self.alpn_protocols = protocols;
        self
    }

    pub fn with_handshake_timeout(mut self, dur: Option<Duration>) -> Self {
        self.handshake_timeout = dur;
        self
    }

    pub fn build_rustls_config(&self) -> NetResult<Arc<ServerConfig>> {
        ensure_tls_provider();
        let mut cert_reader = BufReader::new(self.cert_chain_pem.as_slice());
        let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                NetworkError::new(
                    NetworkErrorKind::CertificateError,
                    format!("failed to parse server certificate PEM: {e}"),
                )
            })?;
        if certs.is_empty() {
            return Err(NetworkError::new(
                NetworkErrorKind::CertificateError,
                "server certificate PEM contained no certificates",
            ));
        }

        let mut key_reader = BufReader::new(self.private_key_pem.as_slice());
        let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)
            .map_err(|_| {
                NetworkError::new(
                    NetworkErrorKind::CertificateError,
                    "failed to parse server private key PEM",
                )
            })?
            .ok_or_else(|| {
                NetworkError::new(
                    NetworkErrorKind::CertificateError,
                    "server private key PEM contained no private key",
                )
            })?;

        let provider = Arc::new(ring_crypto_provider());
        let mut cfg = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(|e| NetworkError::new(NetworkErrorKind::TlsError, e.to_string()))?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|e| {
                NetworkError::new(
                    NetworkErrorKind::CertificateError,
                    format!("TLS server cert/key mismatch or invalid key: {e}"),
                )
            })?;

        cfg.alpn_protocols = self.alpn_protocols.clone();
        Ok(Arc::new(cfg))
    }
}

/// Asynchronous TLS stream driving Sans-I/O `rustls::Connection` over `TcpConnection`.
pub struct AsyncTlsStream {
    tcp: TcpConnection,
    tls: RustlsConnection,
    verified: bool,
    state: ConnectionState,
    read_eof: bool,
    read_buf: Vec<u8>,
    read_pos: usize,
    write_buf: Vec<u8>,
    write_pos: usize,
}

impl AsyncTlsStream {
    /// Perform an asynchronous TLS client handshake over an established `TcpConnection`.
    pub async fn connect_over_tcp(
        tcp: TcpConnection,
        server_name: &str,
        config: &TlsClientConfig,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Self> {
        let started = Instant::now();
        let rustls_cfg = config.build_rustls_config()?;
        let sni = ServerName::try_from(server_name.to_string()).map_err(|_| {
            NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid TLS SNI server name: '{server_name}'"),
            )
        })?;
        let client_conn =
            ClientConnection::new(rustls_cfg, sni).map_err(|e| map_rustls_error(&e))?;

        let mut stream = Self {
            tcp,
            tls: RustlsConnection::Client(client_conn),
            verified: config.is_verification_enabled(),
            state: ConnectionState::Connecting,
            read_eof: false,
            read_buf: Vec::new(),
            read_pos: 0,
            write_buf: Vec::with_capacity(8192),
            write_pos: 0,
        };

        let hs_res = run_with_timeout_and_cancel(
            stream.complete_handshake(),
            config.handshake_timeout,
            NetworkErrorKind::ConnectionTimeout,
            cancel,
            "tls_client_handshake",
        )
        .await;

        let elapsed_us = started.elapsed().as_micros() as u64;
        let metrics = global_net_metrics();
        match hs_res {
            Ok(()) => {
                stream.state = ConnectionState::Connected;
                metrics
                    .tls_handshakes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                metrics
                    .tls_handshake_duration_us
                    .fetch_add(elapsed_us, std::sync::atomic::Ordering::Relaxed);
                metrics.record_trace(
                    NetTraceCategory::Tls,
                    "client_handshake",
                    server_name,
                    elapsed_us,
                    "ok",
                );
                Ok(stream)
            }
            Err(e) => {
                stream.state = ConnectionState::Faulted;
                metrics
                    .connection_errors
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                metrics.record_trace(
                    NetTraceCategory::Tls,
                    "client_handshake",
                    server_name,
                    elapsed_us,
                    e.code(),
                );
                Err(e)
            }
        }
    }

    /// Perform an asynchronous TLS server handshake over an accepted `TcpConnection`.
    pub async fn accept_over_tcp(
        tcp: TcpConnection,
        rustls_cfg: Arc<ServerConfig>,
        handshake_timeout: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Self> {
        let started = Instant::now();
        let peer_str = tcp
            .peer_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        let server_conn = ServerConnection::new(rustls_cfg).map_err(|e| map_rustls_error(&e))?;

        let mut stream = Self {
            tcp,
            tls: RustlsConnection::Server(server_conn),
            verified: true,
            state: ConnectionState::Connecting,
            read_eof: false,
            read_buf: Vec::new(),
            read_pos: 0,
            write_buf: Vec::with_capacity(8192),
            write_pos: 0,
        };

        let hs_res = run_with_timeout_and_cancel(
            stream.complete_handshake(),
            handshake_timeout,
            NetworkErrorKind::ConnectionTimeout,
            cancel,
            "tls_server_handshake",
        )
        .await;

        let elapsed_us = started.elapsed().as_micros() as u64;
        let metrics = global_net_metrics();
        match hs_res {
            Ok(()) => {
                stream.state = ConnectionState::Connected;
                metrics
                    .tls_handshakes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                metrics
                    .tls_handshake_duration_us
                    .fetch_add(elapsed_us, std::sync::atomic::Ordering::Relaxed);
                metrics.record_trace(
                    NetTraceCategory::Tls,
                    "server_handshake",
                    &peer_str,
                    elapsed_us,
                    "ok",
                );
                Ok(stream)
            }
            Err(e) => {
                stream.state = ConnectionState::Faulted;
                metrics
                    .connection_errors
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                metrics.record_trace(
                    NetTraceCategory::Tls,
                    "server_handshake",
                    &peer_str,
                    elapsed_us,
                    e.code(),
                );
                Err(e)
            }
        }
    }

    /// Feed any buffered ciphertext in `read_buf` into rustls without dropping trailing bytes.
    fn feed_read_buf_into_tls(&mut self) -> Result<bool, rustls::Error> {
        let mut progressed = false;
        while self.read_pos < self.read_buf.len() {
            let mut slice = &self.read_buf[self.read_pos..];
            let before = slice.len();
            match self.tls.read_tls(&mut slice) {
                Ok(0) => break,
                Ok(_) => {
                    let consumed = before - slice.len();
                    self.read_pos += consumed;
                    progressed = true;
                    self.tls.process_new_packets()?;
                }
                Err(_) => break,
            }
        }
        if self.read_pos >= self.read_buf.len() {
            self.read_buf.clear();
            self.read_pos = 0;
        }
        Ok(progressed)
    }

    /// Drive the Sans-I/O rustls state machine until `is_handshaking()` is false.
    async fn complete_handshake(&mut self) -> NetResult<()> {
        let mut read_tmp = [0u8; 16_384];
        while self.tls.is_handshaking() {
            // Flush any TLS handshake flight waiting to be sent.
            self.flush_tls_output_async().await?;
            if !self.tls.is_handshaking() {
                break;
            }
            if self.read_pos < self.read_buf.len() {
                if let Err(err) = self.feed_read_buf_into_tls() {
                    let _ = self.flush_tls_output_async().await;
                    return Err(map_rustls_error(&err));
                }
                continue;
            }
            if self.tls.wants_read() {
                let n = self
                    .tcp
                    .read(&mut read_tmp)
                    .await
                    .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::TlsError))?;
                if n == 0 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::TlsError,
                        "unexpected EOF during TLS handshake",
                    ));
                }
                self.read_buf.extend_from_slice(&read_tmp[..n]);
                if let Err(err) = self.feed_read_buf_into_tls() {
                    // Best-effort flush of alert record before returning error.
                    let _ = self.flush_tls_output_async().await;
                    return Err(map_rustls_error(&err));
                }
            }
        }
        // Flush final client Finished / server Finished bytes.
        self.flush_tls_output_async().await?;
        Ok(())
    }

    async fn flush_tls_output_async(&mut self) -> NetResult<()> {
        self.drain_tls_to_write_buf()?;
        while self.write_pos < self.write_buf.len() {
            let n = self
                .tcp
                .write(&self.write_buf[self.write_pos..])
                .await
                .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::WriteError))?;
            if n == 0 {
                return Err(NetworkError::new(
                    NetworkErrorKind::BrokenPipe,
                    "TCP closed while flushing TLS records",
                ));
            }
            self.write_pos += n;
        }
        self.write_buf.clear();
        self.write_pos = 0;
        Ok(())
    }

    fn drain_tls_to_write_buf(&mut self) -> NetResult<()> {
        while self.tls.wants_write() {
            self.tls.write_tls(&mut self.write_buf).map_err(|e| {
                NetworkError::new(
                    NetworkErrorKind::TlsError,
                    format!("TLS write_tls error: {e}"),
                )
            })?;
        }
        Ok(())
    }

    fn poll_flush_write_buf(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Err(e) = self.drain_tls_to_write_buf() {
            return Poll::Ready(Err(io::Error::other(e.to_string())));
        }
        while self.write_pos < self.write_buf.len() {
            match Pin::new(&mut self.tcp).poll_write(cx, &self.write_buf[self.write_pos..]) {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "TCP closed while writing TLS bytes",
                    )));
                }
                Poll::Ready(Ok(n)) => {
                    self.write_pos += n;
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
        self.write_buf.clear();
        self.write_pos = 0;
        Poll::Ready(Ok(()))
    }

    pub fn is_alive(&self) -> bool {
        self.state == ConnectionState::Connected && self.tcp.is_alive()
    }

    /// Upgrade an existing plaintext `TcpConnection` to TLS client (STARTTLS).
    pub async fn wrap_tcp_client(
        tcp: TcpConnection,
        server_name: &str,
        config: &TlsClientConfig,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Self> {
        Self::connect_over_tcp(tcp, server_name, config, cancel).await
    }

    /// Upgrade an existing plaintext `TcpConnection` to TLS server (STARTTLS).
    pub async fn wrap_tcp_server(
        tcp: TcpConnection,
        config: &TlsServerConfig,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Self> {
        let rustls_cfg = config.build_rustls_config()?;
        Self::accept_over_tcp(tcp, rustls_cfg, config.handshake_timeout, cancel).await
    }

    /// Inspect the peer's end-entity X.509 certificate if presented.
    pub fn peer_cert_info(&self) -> Option<TlsPeerCertInfo> {
        let certs = self.tls.peer_certificates()?;
        let first = certs.first()?;
        inspect_der_cert(first.as_ref()).ok()
    }

    /// Return the full peer certificate chain length.
    pub fn peer_chain_len(&self) -> usize {
        self.tls.peer_certificates().map(|c| c.len()).unwrap_or(0)
    }

    /// Negotiated TLS cipher suite name.
    pub fn cipher_suite_name(&self) -> Option<String> {
        self.tls
            .negotiated_cipher_suite()
            .map(|c| format!("{:?}", c.suite()))
    }
}

impl AsyncRead for AsyncTlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        loop {
            // 1. Drain any already-decrypted plaintext first.
            match self.tls.reader().read(buf) {
                Ok(n) if n > 0 => return Poll::Ready(Ok(n)),
                Ok(_) => {
                    // 0 bytes means close_notify already received & drained.
                    self.state = ConnectionState::Closed;
                    return Poll::Ready(Ok(0));
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Poll::Ready(Err(e)),
            }

            if self.read_eof {
                self.state = ConnectionState::Closed;
                return Poll::Ready(Ok(0));
            }

            // Flush any pending TLS responses (e.g. KeyUpdate / alerts) before reading more.
            if self.tls.wants_write() || self.write_pos < self.write_buf.len() {
                let _ = self.poll_flush_write_buf(cx);
            }

            // 1b. If we have buffered ciphertext left over from a previous read, feed it first.
            if self.read_pos < self.read_buf.len() {
                match self.feed_read_buf_into_tls() {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(err) => {
                        self.state = ConnectionState::Faulted;
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            map_rustls_error(&err).to_string(),
                        )));
                    }
                }
            }

            // 2. Read encrypted records from underlying Phase 20 TcpConnection.
            let mut raw = [0u8; 16_384];
            match Pin::new(&mut self.tcp).poll_read(cx, &mut raw) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => {
                    self.state = ConnectionState::Faulted;
                    return Poll::Ready(Err(e));
                }
                Poll::Ready(Ok(0)) => {
                    self.read_eof = true;
                    // Check if rustls already saw clean close_notify vs abrupt EOF.
                    match self.tls.reader().read(buf) {
                        Ok(n) => {
                            if n == 0 {
                                self.state = ConnectionState::Closed;
                            }
                            return Poll::Ready(Ok(n));
                        }
                        Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                            self.state = ConnectionState::Closed;
                            return Poll::Ready(Ok(0));
                        }
                        Err(e) => return Poll::Ready(Err(e)),
                    }
                }
                Poll::Ready(Ok(n)) => {
                    self.read_buf.extend_from_slice(&raw[..n]);
                    if let Err(err) = self.feed_read_buf_into_tls() {
                        self.state = ConnectionState::Faulted;
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            map_rustls_error(&err).to_string(),
                        )));
                    }
                }
            }
        }
    }
}

impl AsyncWrite for AsyncTlsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        // Flush any previously buffered ciphertext before accepting more plaintext.
        if self.write_pos < self.write_buf.len() {
            match self.poll_flush_write_buf(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(())) => {}
            }
        }
        let n = self.tls.writer().write(buf)?;
        let _ = self.poll_flush_write_buf(cx)?;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.tls.writer().flush()?;
        match self.poll_flush_write_buf(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Ready(Ok(())) => Pin::new(&mut self.tcp).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.state != ConnectionState::ShuttingDown && self.state != ConnectionState::Closed {
            self.state = ConnectionState::ShuttingDown;
            self.tls.send_close_notify();
        }
        match self.poll_flush_write_buf(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Ready(Ok(())) => {
                self.state = ConnectionState::Closed;
                Pin::new(&mut self.tcp).poll_shutdown(cx)
            }
        }
    }
}

impl Connection for AsyncTlsStream {
    fn local_addr(&self) -> NetResult<SocketAddr> {
        self.tcp.local_addr()
    }

    fn peer_addr(&self) -> NetResult<SocketAddr> {
        self.tcp.peer_addr()
    }

    fn state(&self) -> ConnectionState {
        self.state
    }

    fn shutdown_graceful(&mut self) -> Pin<Box<dyn Future<Output = NetResult<()>> + Send + '_>> {
        Box::pin(async move {
            self.state = ConnectionState::ShuttingDown;
            self.tls.send_close_notify();
            let _ = self.flush_tls_output_async().await;
            self.state = ConnectionState::Closed;
            self.tcp.shutdown(Shutdown::Both)
        })
    }
}

impl SecureStream for AsyncTlsStream {
    fn alpn_protocol(&self) -> Option<String> {
        self.tls
            .alpn_protocol()
            .and_then(|p| std::str::from_utf8(p).ok())
            .map(ToString::to_string)
    }

    fn tls_version(&self) -> Option<&'static str> {
        self.tls.protocol_version().map(|v| match v {
            rustls::ProtocolVersion::TLSv1_3 => "TLSv1.3",
            rustls::ProtocolVersion::TLSv1_2 => "TLSv1.2",
            _ => "TLS-other",
        })
    }

    fn peer_verified(&self) -> bool {
        self.verified
    }
}

/// Async TLS server wrapping `TcpServer` + `rustls::ServerConfig`.
pub struct AsyncTlsListener {
    tcp: TcpServer,
    rustls_cfg: Arc<ServerConfig>,
    handshake_timeout: Option<Duration>,
}

impl AsyncTlsListener {
    pub fn bind(
        addr: SocketAddr,
        socket_cfg: SocketConfig,
        max_connections: usize,
        tls_cfg: &TlsServerConfig,
    ) -> NetResult<Self> {
        let rustls_cfg = tls_cfg.build_rustls_config()?;
        let tcp = TcpServer::bind(addr, socket_cfg, max_connections)?;
        Ok(Self {
            tcp,
            rustls_cfg,
            handshake_timeout: tls_cfg.handshake_timeout,
        })
    }

    pub fn local_addr(&self) -> NetResult<SocketAddr> {
        self.tcp.local_addr()
    }

    pub fn initiate_shutdown(&self) {
        self.tcp.initiate_shutdown();
    }

    pub fn shutdown_token(&self) -> AsyncCancellationToken {
        self.tcp.shutdown_token()
    }

    /// Accept a TCP connection and complete the async TLS server handshake.
    pub async fn accept(
        &self,
        timeout_dur: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<(AsyncTlsStream, SocketAddr)> {
        let (tcp_conn, peer) = self.tcp.accept(timeout_dur, cancel).await?;
        let tls_stream = AsyncTlsStream::accept_over_tcp(
            tcp_conn,
            Arc::clone(&self.rustls_cfg),
            self.handshake_timeout,
            cancel,
        )
        .await?;
        Ok((tls_stream, peer))
    }
}

/// Unified transport stream (plaintext TCP or encrypted TLS) for HTTP/1.1, HTTP/2, and WebSocket.
#[allow(clippy::large_enum_variant)]
pub enum NetStream {
    Plain(TcpConnection),
    Tls(Box<AsyncTlsStream>),
}

impl NetStream {
    pub fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }

    pub fn alpn_protocol(&self) -> Option<String> {
        match self {
            Self::Plain(_) => None,
            Self::Tls(t) => t.alpn_protocol(),
        }
    }

    pub fn is_alive(&self) -> bool {
        match self {
            Self::Plain(t) => t.is_alive(),
            Self::Tls(t) => t.is_alive(),
        }
    }

    pub async fn shutdown_graceful(&mut self) -> NetResult<()> {
        match self {
            Self::Plain(t) => t.shutdown_graceful().await,
            Self::Tls(t) => t.shutdown_graceful().await,
        }
    }
}

impl AsyncRead for NetStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        match &mut *self {
            Self::Plain(t) => Pin::new(t).poll_read(cx, buf),
            Self::Tls(t) => Pin::new(&mut **t).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for NetStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut *self {
            Self::Plain(t) => Pin::new(t).poll_write(cx, buf),
            Self::Tls(t) => Pin::new(&mut **t).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Plain(t) => Pin::new(t).poll_flush(cx),
            Self::Tls(t) => Pin::new(&mut **t).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Plain(t) => Pin::new(t).poll_shutdown(cx),
            Self::Tls(t) => Pin::new(&mut **t).poll_shutdown(cx),
        }
    }
}

/// Map `rustls::Error` into structured `CertificateError` vs `TlsError`.
fn map_rustls_error(err: &rustls::Error) -> NetworkError {
    match err {
        rustls::Error::InvalidCertificate(cert_err) => NetworkError::new(
            NetworkErrorKind::CertificateError,
            format!("TLS certificate verification failed: {cert_err:?}"),
        ),
        rustls::Error::NoCertificatesPresented => NetworkError::new(
            NetworkErrorKind::CertificateError,
            "TLS peer presented no certificates",
        ),
        other => NetworkError::new(NetworkErrorKind::TlsError, format!("TLS error: {other}")),
    }
}

/// Explicit-only dangerous verifier used solely when the caller explicitly invokes
/// `TlsClientConfig::danger_disable_cert_verification_for_dev()`.
#[derive(Debug)]
struct NoCertificateVerification;

impl ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ring_crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Composite certificate verifier that runs full WebPKI chain + hostname validation
/// FIRST and then verifies the end-entity certificate's SPKI SHA-256 (or full cert SHA-256)
/// against at least one configured pin.
#[derive(Debug)]
struct PinnedServerCertVerifier {
    inner: Arc<WebPkiServerVerifier>,
    pins: Vec<String>,
}

impl ServerCertVerifier for PinnedServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        let info = inspect_der_cert(end_entity.as_ref()).map_err(|_| {
            rustls::Error::General("failed to parse peer X.509 for SPKI pin".into())
        })?;
        let spki_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            hex_to_bytes(&info.spki_sha256),
        );
        let matched = self.pins.iter().any(|p| {
            let norm = p.trim().strip_prefix("sha256/").unwrap_or(p.trim());
            norm.eq_ignore_ascii_case(&info.spki_sha256)
                || norm.eq_ignore_ascii_case(&info.sha256_fingerprint)
                || norm == spki_b64
        });
        if !matched {
            return Err(rustls::Error::General(
                "TLS SPKI pin mismatch (PKI valid, pin did not match)".into(),
            ));
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex.len() / 2);
    let b = hex.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if let Ok(v) = u8::from_str_radix(&hex[i..i + 2], 16) {
            out.push(v);
        }
        i += 2;
    }
    out
}
