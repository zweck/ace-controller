//! Opt-in HTTPS for the embedded UI. Only this listener can mark a request as
//! secure. Forwarding headers never select a scheme or confer local access.
use crate::{
    chats::{Error, bad, internal},
    state::AppState,
};
use ace_core::auth::{generate_token, hash_token, pairing_info};
use ace_protocol::PairingInfo;
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::State,
    serve::{Listener, ListenerExt},
};
use futures_util::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        client::verify_server_name,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, DnsName, PrivateKeyDer, ServerName, pem::PemObject},
        server::ParsedCertificate,
    },
    server::TlsStream,
};

#[derive(Default)]
pub struct PwaOptions {
    pub bind: Option<SocketAddr>,
    pub host: Option<String>,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
}

fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || matches!(v4.octets(), [100, 64..=127, ..])
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
    }
}

#[derive(Clone)]
pub(crate) struct Origin(pub String);

impl Origin {
    // Separate store namespaces keep both invitations and device credentials
    // unusable on the legacy HTTP and Direct listeners, or at a changed origin.
    pub fn invite(&self, token: &str) -> String {
        format!("pwa-invite:{}", hash_token(&format!("{}:{token}", self.0)))
    }

    pub fn device(&self, token: &str) -> String {
        format!("pwa-device:{}", hash_token(&format!("{}:{token}", self.0)))
    }
}

#[derive(Clone, serde::Serialize)]
pub(crate) struct Status {
    origin: Option<String>,
    pub(crate) local_only: bool,
}

pub(crate) async fn status(Extension(status): Extension<Status>) -> Json<Status> {
    Json(status)
}

pub(crate) async fn pair(
    State(state): State<Arc<AppState>>,
    Extension(status): Extension<Status>,
) -> Result<Json<PairingInfo>, Error> {
    let origin = Origin(
        status
            .origin
            .ok_or_else(|| bad("Start ACE with private HTTPS enabled to pair an iPhone."))?,
    );
    let token = generate_token();
    let info = pairing_info(
        format!("{}/#pair={token}", origin.0),
        token,
        vec![origin.0.clone()],
        None,
    );
    state
        .store
        .issue_invite(&origin.invite(&info.token), info.expires_at.timestamp())
        .map_err(internal)?;
    Ok(Json(info))
}

type Connection = (TlsStream<TcpStream>, SocketAddr);

pub(crate) struct Https {
    listener: TcpListener,
    tls: TlsAcceptor,
    origin: Origin,
    handshakes: FuturesUnordered<BoxFuture<'static, Option<Connection>>>,
}

impl Https {
    pub async fn bind(options: PwaOptions, admin: SocketAddr) -> Result<Option<Self>> {
        let PwaOptions {
            bind,
            host,
            cert,
            key,
        } = options;
        if bind.is_none() && host.is_none() && cert.is_none() && key.is_none() {
            return Ok(None);
        }
        let (Some(addr), Some(host), Some(cert), Some(key)) = (bind, host, cert, key) else {
            anyhow::bail!("Provide --pwa-bind, --pwa-host, --pwa-cert and --pwa-key together");
        };
        ensure!(
            admin.ip().is_loopback(),
            "Keep the ACE admin listener on loopback with --pwa-bind"
        );
        ensure!(
            private(addr.ip()) && addr.port() != 0 && addr.port() != admin.port(),
            "Use a specific private LAN, VPN or loopback IP and a separate nonzero port for --pwa-bind"
        );
        let host = host.to_ascii_lowercase();
        let name = DnsName::try_from(host.as_str())
            .context("Use a DNS name without a scheme or port for --pwa-host")?;
        ensure!(
            !host.ends_with('.') && !host.contains('_'),
            "Use a canonical DNS name for --pwa-host"
        );
        let certificates = CertificateDer::pem_file_iter(cert)
            .context("Could not read --pwa-cert")?
            .collect::<Result<Vec<_>, _>>()?;
        let leaf = certificates
            .first()
            .context("Missing PEM certificate in --pwa-cert")?;
        verify_server_name(
            &ParsedCertificate::try_from(leaf)?,
            &ServerName::DnsName(name),
        )
        .context("The certificate does not cover --pwa-host")?;
        let key = PrivateKeyDer::from_pem_file(key).context("Could not load --pwa-key")?;
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(certificates, key)?;
        let origin = if addr.port() == 443 {
            format!("https://{host}")
        } else {
            format!("https://{host}:{}", addr.port())
        };
        Ok(Some(Self {
            listener: TcpListener::bind(addr)
                .await
                .with_context(|| format!("Could not bind private HTTPS at {addr}"))?,
            tls: TlsAcceptor::from(Arc::new(config)),
            origin: Origin(origin),
            handshakes: FuturesUnordered::new(),
        }))
    }

    pub fn status(listener: Option<&Self>) -> Status {
        Status {
            origin: listener.map(|l| l.origin.0.clone()),
            local_only: listener
                .is_some_and(|l| l.listener.local_addr().is_ok_and(|a| a.ip().is_loopback())),
        }
    }

    pub async fn serve(self, app: Router) {
        tracing::info!("ACE private web app listening at {}", self.origin.0);
        let app = app.layer(Extension(self.origin.clone()));
        let listener = self.tap_io(|stream| {
            let _ = stream.get_ref().0.set_nodelay(true);
        });
        if let Err(error) = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        {
            tracing::error!("Private HTTPS stopped: {error}");
        }
    }
}

// Keep stalled handshakes off the path of other clients, with bounded work.
impl Listener for Https {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    async fn accept(&mut self) -> Connection {
        loop {
            tokio::select! {
                result = self.handshakes.next(), if !self.handshakes.is_empty() => {
                    if let Some(Some(conn)) = result { return conn; }
                }
                (tcp, peer) = Listener::accept(&mut self.listener), if self.handshakes.len() < 32 => {
                    if !private(peer.ip()) { continue; }
                    let tls = self.tls.clone();
                    self.handshakes.push(Box::pin(async move {
                        let stream = timeout(Duration::from_secs(10), tls.accept(tcp)).await.ok()?.ok()?;
                        Some((stream, peer))
                    }));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_ips_and_loopback() {
        for addr in [
            "127.0.0.1",
            "::1",
            "192.168.1.2",
            "172.16.0.1",
            "10.2.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "fd7a:115c:a1e0::1",
        ] {
            assert!(private(addr.parse().unwrap()), "{addr}");
        }
        for addr in [
            "0.0.0.0",
            "::",
            "::ffff:127.0.0.1",
            "100.63.0.1",
            "100.128.0.1",
            "1.1.1.1",
            "2001:db8::1",
            "224.0.0.1",
        ] {
            assert!(!private(addr.parse().unwrap()), "{addr}");
        }
    }

    #[test]
    fn pairing_scoped_to_transport_and_origin() {
        let a = Origin("https://host.test".to_owned());
        let b = Origin("https://host.test:8443".to_owned());
        let token = generate_token();
        assert_ne!(a.invite(&token), hash_token(&token));
        assert_ne!(a.device(&token), hash_token(&token));
        assert_ne!(a.device(&token), a.invite(&token));
        assert_ne!(a.invite(&token), b.invite(&token));
        assert_ne!(a.device(&token), b.device(&token));
    }
}
