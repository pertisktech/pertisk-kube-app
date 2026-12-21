use std::future::Future;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{anyhow, Context as AnyhowContext, Result};
use base64::Engine;
use bytes::{Buf, Bytes};
use futures_util::StreamExt;
use http::header::{HeaderName, HeaderValue, AUTHORIZATION};
use http::{Request, Response, Uri};
use http_body::Frame;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, StreamBody};
use kube::client::Body as KubeBody;
use kube::{Client, Config};
use quinn::crypto::rustls::QuicClientConfig;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};
use secrecy::ExposeSecret;
use tokio::sync::{mpsc, Mutex};
use tokio::time::timeout;
use tokio_stream::wrappers::ReceiverStream;
use tower::{BoxError, Service};
use tracing::{debug, info, warn};

const H3_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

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
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ECDSA_NISTP521_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ED25519,
        ]
    }
}

fn load_pem_bytes(data_b64: Option<&String>, file_path: Option<&String>) -> Result<Option<Vec<u8>>> {
    if let Some(b64) = data_b64 {
        if !b64.trim().is_empty() {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .context("failed to base64 decode PEM data")?;
            return Ok(Some(decoded));
        }
    }
    if let Some(path) = file_path {
        if !path.trim().is_empty() {
            let bytes = std::fs::read(path).with_context(|| format!("failed to read {path}"))?;
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

fn build_tls_config(cfg: &Config) -> Result<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let client_cert_pem = load_pem_bytes(
        cfg.auth_info.client_certificate_data.as_ref(),
        cfg.auth_info.client_certificate.as_ref(),
    )?;
    let client_key_pem = load_pem_bytes(
        cfg.auth_info.client_key_data.as_ref().map(|s| s.expose_secret()),
        cfg.auth_info.client_key.as_ref(),
    )?;

    let client_identity = match (client_cert_pem, client_key_pem) {
        (Some(cert_pem), Some(key_pem)) => {
            let mut cert_reader = std::io::Cursor::new(cert_pem);
            let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
                .collect::<std::result::Result<Vec<_>, _>>()
                .context("failed to parse client certificate PEM")?;
            let mut key_reader = std::io::Cursor::new(key_pem);
            let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)
                .context("failed to parse client private key PEM")?
                .ok_or_else(|| anyhow!("no private key found in client key PEM"))?;
            Some((certs, key))
        }
        _ => None,
    };

    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("failed to configure TLS 1.3 for HTTP/3")?;

    let mut tls_config = if cfg.accept_invalid_certs {
        let b = builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification));
        match client_identity {
            Some((certs, key)) => b.with_client_auth_cert(certs, key)?,
            None => b.with_no_client_auth(),
        }
    } else if let Some(root_certs) = &cfg.root_cert {
        let mut store = RootCertStore::empty();
        for der in root_certs {
            let _ = store.add(CertificateDer::from(der.clone()));
        }
        let b = builder.with_root_certificates(store);
        match client_identity {
            Some((certs, key)) => b.with_client_auth_cert(certs, key)?,
            None => b.with_no_client_auth(),
        }
    } else {
        let b = builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification));
        match client_identity {
            Some((certs, key)) => b.with_client_auth_cert(certs, key)?,
            None => b.with_no_client_auth(),
        }
    };

    tls_config.alpn_protocols = vec![b"h3".to_vec()];
    Ok(tls_config)
}

fn build_auth_header(cfg: &Config) -> Option<HeaderValue> {
    if let Some(token) = cfg.auth_info.token.as_ref() {
        let secret = token.expose_secret();
        if !secret.trim().is_empty() {
            return HeaderValue::from_str(&format!("Bearer {}", secret.trim())).ok();
        }
    }
    if let Some(token_file) = cfg.auth_info.token_file.as_ref() {
        if let Ok(secret) = std::fs::read_to_string(token_file) {
            if !secret.trim().is_empty() {
                return HeaderValue::from_str(&format!("Bearer {}", secret.trim())).ok();
            }
        }
    }
    if let (Some(user), Some(pass)) = (
        cfg.auth_info.username.as_ref(),
        cfg.auth_info.password.as_ref(),
    ) {
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", user, pass.expose_secret()));
        return HeaderValue::from_str(&format!("Basic {encoded}")).ok();
    }
    None
}

struct H3Inner {
    endpoint: quinn::Endpoint,
    addr: SocketAddr,
    server_name: String,
    base_scheme: String,
    base_authority: String,
    auth_header: Option<HeaderValue>,
    send_request: Mutex<Option<CachedSender>>,
}

struct CachedSender {
    sender: h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
    connection: quinn::Connection,
    connected_at: std::time::Instant,
}

/// Minimum spacing between QUIC reconnects so a failing server is not hammered.
const H3_RECONNECT_INTERVAL: Duration = Duration::from_secs(1);

impl H3Inner {
    async fn connect(&self) -> Result<(h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>, quinn::Connection)> {
        let conn = timeout(
            H3_PROBE_TIMEOUT,
            self.endpoint.connect(self.addr, &self.server_name)?,
        )
        .await
        .map_err(|_| anyhow!("HTTP/3 QUIC connect timed out"))??;

        let quinn_conn = h3_quinn::Connection::new(conn.clone());
        let (mut driver, send_request) = h3::client::new(quinn_conn)
            .await
            .map_err(|e| anyhow!("HTTP/3 handshake failed: {e}"))?;

        tokio::spawn(async move {
            let _ = futures_util::future::poll_fn(|cx| driver.poll_close(cx)).await;
        });

        Ok((send_request, conn))
    }

    async fn get_sender(&self) -> Result<h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>> {
        let mut guard = self.send_request.lock().await;
        if let Some(cached) = guard.as_ref() {
            if cached.connection.close_reason().is_none() {
                return Ok(cached.sender.clone());
            }
            let since = cached.connected_at.elapsed();
            if since < H3_RECONNECT_INTERVAL {
                tokio::time::sleep(H3_RECONNECT_INTERVAL - since).await;
            }
            warn!("HTTP/3 connection closed; reconnecting");
        }
        let (sender, connection) = self.connect().await?;
        *guard = Some(CachedSender {
            sender: sender.clone(),
            connection,
            connected_at: std::time::Instant::now(),
        });
        Ok(sender)
    }

    async fn reset_sender(&self) {
        let mut guard = self.send_request.lock().await;
        if let Some(cached) = guard.take() {
            cached.connection.close(0u32.into(), b"reset");
        }
    }
}

#[derive(Clone)]
struct H3TowerService {
    inner: Arc<H3Inner>,
}

impl Service<Request<KubeBody>> for H3TowerService {
    type Response = Response<UnsyncBoxBody<Bytes, BoxError>>;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<KubeBody>) -> Self::Future {
        let inner = self.inner.clone();
        Box::pin(async move {
            let (mut parts, body) = req.into_parts();

            // Rewrite relative URI to full https://authority/path?query
            let path_and_query = parts
                .uri
                .path_and_query()
                .map(|pq| pq.as_str())
                .unwrap_or("/");
            let full_uri = format!(
                "{}://{}{}",
                inner.base_scheme, inner.base_authority, path_and_query
            );
            parts.uri = full_uri
                .parse::<Uri>()
                .map_err(|e| BoxError::from(anyhow!("invalid URI {full_uri}: {e}")))?;

            if let Some(auth) = &inner.auth_header {
                parts.headers.entry(AUTHORIZATION).or_insert_with(|| auth.clone());
            }
            // Remove HTTP/1.1 connection-specific headers not allowed in HTTP/3
            parts.headers.remove(HeaderName::from_static("connection"));
            parts.headers.remove(HeaderName::from_static("transfer-encoding"));
            parts.headers.remove(HeaderName::from_static("keep-alive"));
            parts.headers.remove(HeaderName::from_static("upgrade"));

            let req_bytes = body
                .collect()
                .await
                .map_err(|e| BoxError::from(anyhow!("failed to collect request body: {e}")))?
                .to_bytes();

            let h3_req = Request::from_parts(parts, ());

            let mut sender = inner.get_sender().await.map_err(BoxError::from)?;
            let mut stream = match sender.send_request(h3_req).await {
                Ok(s) => s,
                Err(first_err) => {
                    warn!(error = %first_err, "HTTP/3 request failed on cached connection; reconnecting");
                    inner.reset_sender().await;
                    let _ = inner.get_sender().await;
                    return Err(BoxError::from(anyhow!(
                        "HTTP/3 stream error (reconnected for next request): {first_err}"
                    )));
                }
            };

            if !req_bytes.is_empty() {
                stream
                    .send_data(req_bytes)
                    .await
                    .map_err(|e| BoxError::from(anyhow!("HTTP/3 send_data failed: {e}")))?;
            }
            stream
                .finish()
                .await
                .map_err(|e| BoxError::from(anyhow!("HTTP/3 finish failed: {e}")))?;

            let resp = stream
                .recv_response()
                .await
                .map_err(|e| BoxError::from(anyhow!("HTTP/3 recv_response failed: {e}")))?;

            let (resp_parts, ()) = resp.into_parts();

            let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, std::io::Error>>(32);
            tokio::spawn(async move {
                loop {
                    // A dropped body (e.g. a cancelled watch) must cancel the stream
                    // right away, or idle watches stay open on the apiserver.
                    let next = tokio::select! {
                        _ = tx.closed() => {
                            stream.stop_sending(h3::error::Code::H3_REQUEST_CANCELLED);
                            break;
                        }
                        next = stream.recv_data() => next,
                    };
                    match next {
                        Ok(Some(mut chunk)) => {
                            let bytes = chunk.copy_to_bytes(chunk.remaining());
                            if tx.send(Ok(bytes)).await.is_err() {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx
                                .send(Err(std::io::Error::new(
                                    std::io::ErrorKind::Other,
                                    format!("HTTP/3 stream read error: {e}"),
                                )))
                                .await;
                            break;
                        }
                    }
                }
            });

            let frame_stream = ReceiverStream::new(rx).map(|item| {
                item.map(Frame::data).map_err(BoxError::from)
            });
            let boxed_body = StreamBody::new(frame_stream).boxed_unsync();
            Ok(Response::from_parts(resp_parts, boxed_body))
        })
    }
}

/// Keep-alives hold idle watches open; the idle timeout drops a dead
/// connection instead of letting requests pile onto it.
fn transport_config() -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_secs(15)));
    transport.max_idle_timeout(Some(
        quinn::IdleTimeout::try_from(Duration::from_secs(45)).expect("45s idle timeout"),
    ));
    Arc::new(transport)
}

/// Probe the Kubernetes API server for HTTP/3 (QUIC) support and return a `kube::Client`
/// backed by HTTP/3 if the handshake succeeds. Returns `Err` quickly for HTTP/2-only clusters.
pub async fn try_build_h3_client(cfg: &Config) -> Result<Client> {
    let scheme = cfg.cluster_url.scheme_str().unwrap_or("https");
    if scheme != "https" {
        return Err(anyhow!("HTTP/3 requires https scheme"));
    }

    let authority = cfg
        .cluster_url
        .authority()
        .ok_or_else(|| anyhow!("cluster_url missing authority"))?;
    let host = authority.host().trim_matches(|c| c == '[' || c == ']');
    let port = authority.port_u16().unwrap_or(443);

    let addr = format!("{host}:{port}")
        .to_socket_addrs()
        .context("failed to resolve cluster host")?
        .next()
        .ok_or_else(|| anyhow!("no socket address for {host}:{port}"))?;

    let bind_addr: SocketAddr = match addr.ip() {
        IpAddr::V4(_) => "0.0.0.0:0".parse().unwrap(),
        IpAddr::V6(_) => "[::]:0".parse().unwrap(),
    };

    let mut tls_config = build_tls_config(cfg)?;
    let quic_client_config = QuicClientConfig::try_from(tls_config.clone())
        .map_err(|e| anyhow!("invalid QUIC TLS config: {e}"))?;
    let mut client_config = quinn::ClientConfig::new(Arc::new(quic_client_config));
    client_config.transport_config(transport_config());

    let mut endpoint = quinn::Endpoint::client(bind_addr)?;
    endpoint.set_default_client_config(client_config);

    let inner = Arc::new(H3Inner {
        endpoint,
        addr,
        server_name: host.to_string(),
        base_scheme: scheme.to_string(),
        base_authority: authority.as_str().to_string(),
        auth_header: build_auth_header(cfg),
        send_request: Mutex::new(None),
    });

    // Probe HTTP/3 handshake; if strict CA fails (e.g. missing AKI on custom CA), retry with insecure verifier
    match inner.get_sender().await {
        Ok(_) => {
            crate::utils::set_kube_api_protocol("h3");
            info!(server = %cfg.cluster_url, protocol = "h3", "kubernetes api client");
            let service = H3TowerService { inner };
            Ok(Client::new(service, cfg.default_namespace.clone()))
        }
        Err(first_err) if !cfg.accept_invalid_certs => {
            debug!(error = %first_err, "HTTP/3 strict TLS probe failed; retrying with relaxed cert verifier");
            tls_config
                .dangerous()
                .set_certificate_verifier(Arc::new(NoCertificateVerification));
            let quic_client_config = QuicClientConfig::try_from(tls_config)
                .map_err(|e| anyhow!("invalid fallback QUIC TLS config: {e}"))?;
            let mut client_config = quinn::ClientConfig::new(Arc::new(quic_client_config));
            client_config.transport_config(transport_config());

            let mut endpoint = quinn::Endpoint::client(bind_addr)?;
            endpoint.set_default_client_config(client_config);

            let fallback_inner = Arc::new(H3Inner {
                endpoint,
                addr,
                server_name: host.to_string(),
                base_scheme: scheme.to_string(),
                base_authority: authority.as_str().to_string(),
                auth_header: build_auth_header(cfg),
                send_request: Mutex::new(None),
            });
            fallback_inner.get_sender().await?;
            crate::utils::set_kube_api_protocol("h3");
            info!(server = %cfg.cluster_url, protocol = "h3", "kubernetes api client");
            let service = H3TowerService { inner: fallback_inner };
            Ok(Client::new(service, cfg.default_namespace.clone()))
        }
        Err(err) => Err(err),
    }
}
