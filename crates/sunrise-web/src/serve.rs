//! Foreground-only Tailscale Serve. Never use "reset", "off", "--bg" or Funnel.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    net::Ipv4Addr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Foreground(Child);
impl Drop for Foreground {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Endpoint {
    pub ip: Ipv4Addr,
    pub origin: String,
    child: Option<Foreground>,
}

fn port_used(value: &Value) -> bool {
    match value {
        Value::Object(obj) => obj
            .iter()
            .any(|(k, v)| k == "8444" || k.ends_with(":8444") || port_used(v)),
        Value::Array(values) => values.iter().any(port_used),
        Value::String(s) => s == "8444" || s.ends_with(":8444"),
        Value::Number(n) => n.as_u64() == Some(8444),
        _ => false,
    }
}

fn machine(status: &Value) -> Result<(Ipv4Addr, String)> {
    ensure!(
        status["BackendState"] == "Running",
        "Tailscale is not connected"
    );
    let host = status["Self"]["DNSName"]
        .as_str()
        .context("no MagicDNS name")?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    ensure!(
        host.ends_with(".ts.net")
            && host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')),
        "expected a Tailscale DNS name"
    );
    let ip = status["Self"]["TailscaleIPs"]
        .as_array()
        .context("no tailnet IPs")?
        .iter()
        .filter_map(|v| v.as_str()?.parse::<Ipv4Addr>().ok())
        .find(|ip| super::tailnet(*ip))
        .context("no Tailscale IPv4 address")?;
    Ok((ip, format!("https://{host}:8444")))
}

pub(super) fn cli() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("ProgramFiles").context("ProgramFiles not defined")?;
        let path = PathBuf::from(root).join("Tailscale").join("tailscale.exe");
        ensure!(path.is_file(), "Tailscale not found under Program Files");
        Ok(path)
    }
    #[cfg(not(windows))]
    Ok(PathBuf::from("tailscale"))
}

fn json(args: &[&str]) -> Result<Value> {
    let out = Command::new(cli()?)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("could not run Tailscale")?;
    ensure!(
        out.status.success(),
        "Tailscale status failed, check that you are signed in"
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

impl Endpoint {
    pub fn new(remote: bool) -> Result<Self> {
        if !remote {
            return Ok(Self {
                origin: format!("http://{}", super::LOCAL),
                ip: Ipv4Addr::LOCALHOST,
                child: None,
            });
        }
        let (ip, origin) = machine(&json(&["status", "--json"])?)?;
        let state = json(&["serve", "status", "--json"])?;
        ensure!(
            state.is_object() || state.is_null(),
            "unknown Tailscale Serve status"
        );
        ensure!(
            !port_used(&state),
            "8444 is already in use by Tailscale. Existing settings were left intact."
        );
        let child = Foreground(
            Command::new(cli()?)
                .args(["serve", "--https=8444", &format!("http://{}", super::LOCAL)])
                .stdin(Stdio::null())
                .spawn()
                .context("cannot start foreground Tailscale Serve")?,
        );
        std::thread::sleep(Duration::from_millis(650));
        let mut endpoint = Self {
            origin,
            ip,
            child: Some(child),
        };
        endpoint.check()?;
        Ok(endpoint)
    }

    fn check(&mut self) -> Result<()> {
        if let Some(child) = self.child.as_mut() {
            ensure!(
                child.0.try_wait()?.is_none(),
                "Tailscale Serve stopped. Check HTTPS and the port on this machine."
            );
        }
        Ok(())
    }

    pub async fn wait(mut self) -> Result<()> {
        loop {
            tokio::select! {
                r=tokio::signal::ctrl_c()=>{r?; return Ok(());}
                _=tokio::time::sleep(Duration::from_secs(1))=>self.check()?,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn keep_existing_routes() {
        assert!(!port_used(&json!({"TCP":{"8443":{"HTTPS":true}}})));
        assert!(port_used(&json!({"Web":{"host.example.ts.net:8444":{}}})));
        assert!(port_used(
            &json!({"Foreground":{"id":{"TCP":{"8444":{"HTTPS":true}}}}})
        ));
        assert!(port_used(
            &json!({"AllowFunnel":{"host.example.ts.net:8444":true}})
        ));
    }
    #[test]
    fn derive_private_origin() {
        let mut v = json!({"BackendState":"Running","Self":{"DNSName":"PC.lab.ts.net.","TailscaleIPs":["::1","100.88.1.12"]}});
        assert_eq!(
            machine(&v).unwrap(),
            (
                "100.88.1.12".parse().unwrap(),
                "https://pc.lab.ts.net:8444".into()
            )
        );
        v["BackendState"] = json!("Stopped");
        assert!(machine(&v).is_err());
    }
}
