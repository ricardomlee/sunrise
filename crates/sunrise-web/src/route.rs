//! Passive path classification. Only a fixed label leaves the host.
//! Never use a forwarded IP for authorization or as a command argument.
use serde_json::Value;
use std::{
    net::IpAddr,
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

fn classify(status: &Value, ip: IpAddr) -> Option<&'static str> {
    if status["BackendState"] != "Running" {
        return None;
    }
    let peer = status["Peer"].as_object()?.values().find(|p| {
        p["TailscaleIPs"].as_array().is_some_and(|addresses| {
            addresses
                .iter()
                .any(|v| v.as_str().and_then(|s| s.parse().ok()) == Some(ip))
        })
    })?;
    if peer["Active"] != true || peer["Online"] == false {
        return None;
    }
    let present = |key: &str| peer[key].as_str().is_some_and(|s| !s.is_empty());
    // A peer can have a home DERP region even while direct.
    if present("CurAddr") {
        Some("direct")
    } else if present("PeerRelay") {
        Some("peer")
    } else if present("Relay") && peer["CurAddr"] == "" {
        Some("derp")
    } else {
        None
    }
}

async fn lookup(ip: IpAddr) -> Option<&'static str> {
    let mut command = tokio::process::Command::new(crate::serve::cli().ok()?);
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let output = command
        .args(["status", "--json"])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    classify(&serde_json::from_slice(&output.stdout).ok()?, ip)
}

struct Sample {
    at: Instant,
    previous: &'static str,
    result: Arc<OnceLock<&'static str>>,
}
#[derive(Default)]
pub struct Route {
    ip: OnceLock<IpAddr>,
    sample: Mutex<Option<Sample>>,
}

impl Route {
    pub fn identify(&self, ip: IpAddr) {
        if match ip {
            IpAddr::V4(v4) => crate::tailnet(v4),
            IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        } {
            let _ = self.ip.set(ip);
        }
    }

    // Called only for an authenticated viewer with diagnostics visible.
    pub fn label(&self, remote: bool) -> &'static str {
        if !remote {
            return "local";
        }
        let (Some(&ip), Ok(mut slot)) = (self.ip.get(), self.sample.lock()) else {
            return "unknown";
        };
        if slot
            .as_ref()
            .is_none_or(|s| s.at.elapsed() >= Duration::from_secs(10))
        {
            let result = Arc::new(OnceLock::new());
            let previous = slot
                .as_ref()
                .filter(|s| s.at.elapsed() < Duration::from_secs(13))
                .and_then(|s| s.result.get())
                .copied()
                .unwrap_or("unknown");
            *slot = Some(Sample {
                at: Instant::now(),
                previous,
                result: result.clone(),
            });
            tokio::spawn(async move {
                let label = tokio::time::timeout(Duration::from_secs(2), lookup(ip))
                    .await
                    .ok()
                    .flatten();
                let _ = result.set(label.unwrap_or("unknown"));
            });
        }
        slot.as_ref()
            .map(|s| s.result.get().copied().unwrap_or(s.previous))
            .unwrap_or("unknown")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_active_media_peer_can_supply_a_route() {
        let ip = "100.80.1.2".parse().unwrap();
        let mut status = json!({"BackendState":"Running","Peer":{"a":{
            "TailscaleIPs":["100.80.1.2"],"Active":true,"CurAddr":"address","Relay":"region","PeerRelay":"peer"
        }}});
        assert_eq!(classify(&status, "100.80.1.3".parse().unwrap()), None);
        assert_eq!(classify(&status, ip), Some("direct"));
        status["Peer"]["a"]["CurAddr"] = json!("");
        assert_eq!(classify(&status, ip), Some("peer"));
        status["Peer"]["a"]["PeerRelay"] = json!("");
        assert_eq!(classify(&status, ip), Some("derp"));
        status["Peer"]["a"]["Active"] = json!(false);
        assert_eq!(classify(&status, ip), None);
    }

    #[test]
    fn no_address_or_invalid_network_stays_unknown() {
        let route = Route::default();
        route.identify("127.0.0.1".parse().unwrap());
        route.identify("192.168.0.1".parse().unwrap());
        assert_eq!(route.label(true), "unknown");
        assert_eq!(route.label(false), "local");
    }
}
