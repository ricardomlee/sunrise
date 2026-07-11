use std::{net::IpAddr, net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use sunrise_protocol::{
    ServerInfo, applist_xml, cancel_xml, launch_xml, pair_xml, placeholder_app_png, resume_xml,
    serverinfo_xml,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

use crate::{
    AppState, control::ControlSessionKey, encoder::VideoEncodeTarget, identity::ServerIdentity,
};

pub async fn serve_https(
    addr: SocketAddr,
    identity: Arc<ServerIdentity>,
    state: AppState,
) -> Result<()> {
    let tls_config = Arc::new(identity.tls_config()?);
    let acceptor = TlsAcceptor::from(tls_config);
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed to bind HTTPS listener on {addr}"))?;

    info!(%addr, "HTTPS GameStream endpoint listening");
    info!(
        routes = "/serverinfo,/applist,/appasset,/launch,/resume,/cancel,/pair",
        "HTTPS GameStream routes enabled"
    );

    loop {
        let (stream, remote) = listener.accept().await.context("HTTPS accept failed")?;
        let acceptor = acceptor.clone();
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_tls_connection(acceptor, stream, remote, state).await {
                debug!(%remote, error = %err, "HTTPS connection ended");
            }
        });
    }
}

async fn handle_tls_connection(
    acceptor: TlsAcceptor,
    stream: TcpStream,
    remote: SocketAddr,
    state: AppState,
) -> Result<()> {
    let mut stream = acceptor
        .accept(stream)
        .await
        .context("TLS handshake failed")?;

    let mut buffer = vec![0_u8; 8192];
    let bytes_read = timeout(Duration::from_secs(5), stream.read(&mut buffer))
        .await
        .context("timed out reading HTTPS request")?
        .context("failed to read HTTPS request")?;
    if bytes_read == 0 {
        return Ok(());
    }

    let request = String::from_utf8_lossy(&buffer[..bytes_read]);
    let request_line = request.lines().next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let (path, query) = split_path_query(target);

    info!(%remote, path = %path, query = %query, "incoming HTTPS request");

    let http_response = if method == "GET" && path == "/serverinfo" {
        let unique_id = query_value(query, "uniqueid");
        let paired = match unique_id {
            Some(unique_id) => state.pairing.is_paired(unique_id).await,
            None => false,
        };
        let current_game = current_game_for_serverinfo(&state).await;
        let config = state.config.lock().await;
        let mut info = ServerInfo::from_config(&config, state.local_ip.as_str(), paired);
        info.current_game = current_game;
        if info.current_game != 0 {
            info.state = "SUNSHINE_SERVER_BUSY".to_string();
        }
        info!(paired = paired, "HTTPS serverinfo requested");
        HttpsResponse::xml("200 OK", serverinfo_xml(&info))
    } else if method == "GET" && path == "/applist" {
        info!("applist requested");
        HttpsResponse::xml("200 OK", applist_xml())
    } else if method == "GET" && path == "/appasset" {
        info!("appasset requested");
        HttpsResponse::png("200 OK", placeholder_app_png().to_vec())
    } else if method == "GET" && (path == "/launch" || path == "/resume") {
        let app_id = query_value(query, "appid")
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(1);
        state.rtsp.stop_streams().await;
        *state.current_game.lock().await = app_id;
        let video_target = parse_launch_video_target(query);
        state.rtsp.set_video_target(video_target).await;
        store_control_session_key(query, &state);
        let rtsp_url = rtsp_session_url(remote, &state).await;
        info!(app_id, ?video_target, %rtsp_url, route = %path, "launch/resume requested");
        let body = if path == "/resume" {
            resume_xml(&rtsp_url)
        } else {
            launch_xml(&rtsp_url)
        };
        HttpsResponse::xml("200 OK", body)
    } else if method == "GET" && path == "/cancel" {
        *state.current_game.lock().await = 0;
        state.rtsp.stop_streams().await;
        info!("cancel requested");
        HttpsResponse::xml("200 OK", cancel_xml())
    } else if method == "GET" && path == "/pair" && query.contains("phrase=pairchallenge") {
        info!("HTTPS pairchallenge requested");
        HttpsResponse::xml("200 OK", pair_xml([("paired", "1")]))
    } else {
        warn!(%remote, %method, %path, "HTTPS route not implemented");
        HttpsResponse::xml(
            "404 Not Found",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<root status_code=\"404\" />\n"
                .to_string(),
        )
    };

    let headers = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        http_response.status,
        http_response.content_type,
        http_response.body.len()
    );
    stream
        .write_all(headers.as_bytes())
        .await
        .context("failed to write HTTPS response headers")?;
    stream
        .write_all(&http_response.body)
        .await
        .context("failed to write HTTPS response body")?;
    stream.shutdown().await.ok();
    Ok(())
}

async fn current_game_for_serverinfo(state: &AppState) -> u32 {
    let current_game = *state.current_game.lock().await;
    if current_game == 0 {
        return 0;
    }

    if state.rtsp.has_running_streams().await {
        return current_game;
    }

    *state.current_game.lock().await = 0;
    info!(
        previous_game = current_game,
        "cleared stale GameStream session before serverinfo"
    );
    0
}

struct HttpsResponse {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl HttpsResponse {
    fn xml(status: &'static str, body: String) -> Self {
        Self {
            status,
            content_type: "application/xml; charset=utf-8",
            body: body.into_bytes(),
        }
    }

    fn png(status: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: "image/png",
            body,
        }
    }
}

fn split_path_query(target: &str) -> (&str, &str) {
    target.split_once('?').unwrap_or((target, ""))
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then_some(value)
    })
}

fn store_control_session_key(query: &str, state: &AppState) {
    match (query_value(query, "rikeyid"), query_value(query, "rikey")) {
        (Some(rikeyid), Some(rikey)) => {
            match ControlSessionKey::from_launch_query(rikeyid, rikey) {
                Ok(key) => state.rtsp.set_control_key(key),
                Err(err) => warn!(error = %err, "failed to parse launch control RI key"),
            }
        }
        _ => warn!("launch request did not include rikey/rikeyid; control decrypt disabled"),
    }
}

fn parse_launch_video_target(query: &str) -> Option<VideoEncodeTarget> {
    let mode = query_value(query, "mode")?;
    let mut parts = mode.split('x');
    let width = parts.next()?.parse::<u32>().ok()?;
    let height = parts.next()?.parse::<u32>().ok()?;
    let fps = parts.next()?.parse::<u32>().ok()?;
    if width == 0 || height == 0 || fps == 0 {
        return None;
    }
    Some(VideoEncodeTarget { width, height, fps })
}

async fn rtsp_session_url(remote: SocketAddr, state: &AppState) -> String {
    let config = state.config.lock().await;
    let host = if remote.ip().is_loopback() {
        remote.ip().to_string()
    } else {
        state.local_ip.to_string()
    };
    format!("rtsp://{}:{}", format_rtsp_host(&host), config.rtsp_port)
}

fn format_rtsp_host(host: &str) -> String {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(_)) => format!("[{host}]"),
        _ => host.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_launch_mode_as_video_target() {
        let target =
            parse_launch_video_target("appid=1&mode=1280x720x60&additionalStates=1&sops=1")
                .unwrap();

        assert_eq!(target.width, 1280);
        assert_eq!(target.height, 720);
        assert_eq!(target.fps, 60);
    }

    #[test]
    fn ignores_missing_or_invalid_launch_mode() {
        assert_eq!(parse_launch_video_target("appid=1"), None);
        assert_eq!(parse_launch_video_target("mode=0x720x60"), None);
        assert_eq!(parse_launch_video_target("mode=1280x0x60"), None);
        assert_eq!(parse_launch_video_target("mode=1280x720x0"), None);
        assert_eq!(parse_launch_video_target("mode=1280x720"), None);
        assert_eq!(parse_launch_video_target("mode=widextallx60"), None);
    }
}
