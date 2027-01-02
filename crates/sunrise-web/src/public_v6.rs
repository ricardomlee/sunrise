//! HTTPS on a single, explicit IPv6 address.
//! No proxy headers, system certificate installs, or IPv4 fallback.
use anyhow::{Result, ensure};
use axum::{
    Router,
    http::{StatusCode, header},
    response::IntoResponse,
};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
};
use tower::ServiceExt;

pub const PORT: u16 = 48443;

#[derive(Clone, Copy)]
pub struct Peer(pub IpAddr);

// Global unicast only. In particular never accept a wildcard, a mapped
// IPv4 address, a link-local address, a ULA, or a Teredo/6to4 tunnel.
pub fn usable(ip: Ipv6Addr) -> bool {
    let [a, b, ..] = ip.segments();
    a & 0xe000 == 0x2000
        && a != 0x2002
        && !(a == 0x2001 && (b == 0 || b == 0xdb8))
        && !(a == 0x3fff && b < 0x1000)
}

fn identity(ip: Ipv6Addr, desktop: bool) -> Result<TlsAcceptor> {
    let key = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::new(vec![ip.to_string()])?;
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::minutes(5);
    params.not_after = now
        + if desktop {
            time::Duration::days(365)
        } else {
            time::Duration::minutes(20)
        };
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(
        rcgen::DnType::CommonName,
        if desktop {
            "Sunrise Desktop"
        } else {
            "Sunrise IPv6 Trial"
        },
    );
    let cert = params.self_signed(&key)?;
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )?;
    println!(
        "Certificate SHA-256 {}",
        hex::encode_upper(Sha256::digest(cert.der().as_ref()))
    );
    Ok(TlsAcceptor::from(Arc::new(config)))
}

pub async fn serve(
    listener: TcpListener,
    app: Router,
    ip: Ipv6Addr,
    desktop: bool,
    site: Option<crate::identity::Site>,
) -> Result<()> {
    let local = listener.local_addr()?;
    let isolated = site.is_some() && ip.is_loopback() && !desktop;
    ensure!(
        local.ip() == ip && (isolated || (usable(ip) && local.port() == PORT)),
        "invalid IPv6 listener"
    );
    let authority = Arc::new(
        site.as_ref()
            .map(|s| s.authority(local.port()))
            .unwrap_or_else(|| local.to_string()),
    );
    let tls = match site {
        Some(s) => s.watch()?,
        None => tokio::sync::watch::channel(identity(ip, desktop)?).1,
    };
    let limit = Arc::new(Semaphore::new(32));
    loop {
        let (socket, peer) = listener.accept().await?;
        if !matches!(peer.ip(), IpAddr::V6(v6) if if isolated {v6.is_loopback()}else{usable(v6)}) {
            continue;
        }
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            continue;
        };
        let _ = socket.set_nodelay(true);
        let tls = tls.borrow().clone();
        let app = app.clone();
        let host = authority.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(Ok(socket)) = timeout(Duration::from_secs(5), tls.accept(socket)).await else {
                return;
            };
            let service = service_fn(move |mut request: hyper::Request<hyper::body::Incoming>| {
                let app = app.clone();
                let host = host.clone();
                async move {
                    if request.headers().get(header::HOST).map(|h| h.as_bytes())
                        != Some(host.as_bytes())
                        || request.headers().get_all(header::HOST).iter().count() != 1
                        || request.uri().authority().is_some()
                    {
                        return Ok::<_, std::convert::Infallible>(
                            StatusCode::BAD_REQUEST.into_response(),
                        );
                    }
                    request.extensions_mut().insert(Peer(peer.ip()));
                    match timeout(Duration::from_secs(10), app.oneshot(request)).await {
                        Ok(response) => response,
                        Err(_) => Ok(StatusCode::REQUEST_TIMEOUT.into_response()),
                    }
                }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .max_buf_size(32 * 1024)
                .serve_connection(TokioIo::new(socket), service)
                .with_upgrades()
                .await;
        });
    }
}
