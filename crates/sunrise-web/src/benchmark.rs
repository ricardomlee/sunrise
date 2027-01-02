//! Explicit lab-only inputs. Each benchmark process owns one immutable
//! configuration, including its synchronous capture and trace threads.
use super::{Mode, Options};
use anyhow::Result;
use std::{path::PathBuf, sync::OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workload {
    Gpu,
    Window,
    Replay,
    Vdd,
    IddCx,
    Split,
    Game,
    Network,
}

#[derive(Debug, Default)]
pub struct Config {
    pub clip: Option<PathBuf>,
    pub trace: Option<PathBuf>,
    pub clock_step: bool,
    pub rate_step: bool,
    pub routed_mtu: bool,
}
static CONFIG: OnceLock<Config> = OnceLock::new();
pub(crate) fn config() -> &'static Config {
    CONFIG.get_or_init(Config::default)
}
pub fn worker(_host: u32, _game: Option<u32>) -> Result<()> {
    #[cfg(windows)]
    return super::vdd::split::worker(_host, _game, false);
    #[cfg(not(windows))]
    anyhow::bail!("worker requires Windows")
}

pub fn run(kind: Workload, immediate: bool, ipv6: bool, config: Config) -> Result<()> {
    anyhow::ensure!(CONFIG.set(config).is_ok(), "already configured");
    let network = kind == Workload::Network;
    if network {
        anyhow::ensure!(
            std::env::var_os("SUNRISE_DOMAIN").is_none(),
            "isolated GPU fixture required"
        );
        #[cfg(windows)]
        super::controls::broker::require_standard_host()?;
    }
    super::run_web(Options {
        mode: if network {
            Mode::Ipv6Desktop(None)
        } else {
            Mode::Bench(kind)
        },
        network_fixture: network,
        loopback_v6: network || ipv6,
        rtc_immediate: network || immediate,
        ..Default::default()
    })
}
