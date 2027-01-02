//! Foreground-only Tailscale Serve. Never use "reset", "off", "--bg" or Funnel.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    net::Ipv4Addr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

#[derive(Clone, Copy)]
pub(super) struct Ports {
    pub local: &'static str,
    pub https: u16,
    pub udp: u16,
}

pub(super) const NORMAL: Ports = Ports {
    local: "127.0.0.1:18091",
    https: 8444,
    udp: 48124,
};

struct Foreground {
    child: Child,
    #[cfg(all(windows, feature = "capture-windows"))]
    _job: Option<std::os::windows::io::OwnedHandle>,
}

impl Foreground {
    fn launch(ports: Ports) -> Result<Self> {
        let mut command = Command::new(cli()?);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let child = command
            .args([
                "serve",
                &format!("--https={}", ports.https),
                &format!("http://{}", ports.local),
            ])
            .stdin(Stdio::null())
            .spawn()
            .context("cannot start foreground Tailscale Serve")?;
        let process = Self {
            child,
            #[cfg(all(windows, feature = "capture-windows"))]
            _job: None,
        };
        #[cfg(all(windows, feature = "capture-windows"))]
        let process = process.bind_lifetime()?;
        Ok(process)
    }

    // The package launcher can stop the host without running destructors.
    // Never leave a foreground HTTPS proxy pointing at a reusable local port.
    #[cfg(all(windows, feature = "capture-windows"))]
    fn bind_lifetime(mut self) -> Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows::Win32::{Foundation::HANDLE, System::JobObjects::*};
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: private, non-inheritable job, owned until the child exits.
        unsafe {
            let job = CreateJobObjectW(None, None)?;
            self._job = Some(OwnedHandle::from_raw_handle(job.0));
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            )?;
            AssignProcessToJobObject(job, HANDLE(self.child.as_raw_handle()))?;
        }
        Ok(self)
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Endpoint {
    pub ip: Ipv4Addr,
    pub origin: String,
    child: Option<Foreground>,
}

fn port_used(value: &Value, port: u16) -> bool {
    let matches = |s: &str| s.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()) == Some(port);
    match value {
        Value::Object(obj) => obj.iter().any(|(k, v)| matches(k) || port_used(v, port)),
        Value::Array(values) => values.iter().any(|v| port_used(v, port)),
        Value::String(s) => matches(s),
        Value::Number(n) => n.as_u64() == Some(port.into()),
        _ => false,
    }
}

fn machine(status: &Value, port: u16) -> Result<(Ipv4Addr, String)> {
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
    Ok((ip, format!("https://{host}:{port}")))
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
    pub fn new(remote: bool, ports: Ports) -> Result<Self> {
        if !remote {
            return Ok(Self {
                origin: format!("http://{}", ports.local),
                ip: Ipv4Addr::LOCALHOST,
                child: None,
            });
        }
        let (ip, origin) = machine(&json(&["status", "--json"])?, ports.https)?;
        let state = json(&["serve", "status", "--json"])?;
        ensure!(
            state.is_object() || state.is_null(),
            "unknown Tailscale Serve status"
        );
        ensure!(
            !port_used(&state, ports.https),
            "Tailscale port {} is already in use. Existing settings were left intact.",
            ports.https
        );
        let child = Foreground::launch(ports)?;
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
                child.child.try_wait()?.is_none(),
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
        for (used, free) in [(8444, 8445), (8445, 8444)] {
            let authority = format!("host.example.ts.net:{used}");
            for state in [
                json!({"Web":{&authority:{}}}),
                json!({"Foreground":{"id":{"TCP":{used.to_string():{"HTTPS":true}}}}}),
                json!({"AllowFunnel":{&authority:true}}),
                json!({"port":used}),
            ] {
                assert!(port_used(&state, used));
                assert!(!port_used(&state, free));
            }
        }
    }
    #[test]
    fn derive_private_origin() {
        let mut v = json!({"BackendState":"Running","Self":{"DNSName":"PC.lab.ts.net.","TailscaleIPs":["::1","100.88.1.12"]}});
        assert_eq!(
            machine(&v, 8444).unwrap(),
            (
                "100.88.1.12".parse().unwrap(),
                "https://pc.lab.ts.net:8444".into()
            )
        );
        v["BackendState"] = json!("Stopped");
        assert!(machine(&v, 8444).is_err());
    }
}
