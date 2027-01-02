#[cfg(feature = "bench")]
use crate::benchmark;
use crate::public_v6;
use anyhow::{Context, Result, ensure};
use std::net::Ipv6Addr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    LocalDev {
        native: bool,
    },
    Tailscale {
        native: bool,
    },
    TailnetDesktop,
    // Only the private test harness may create a desktop without a public bind.
    Ipv6Desktop(Option<Ipv6Addr>),
    #[cfg(feature = "bench")]
    Bench(benchmark::Workload),
}
impl Default for Mode {
    fn default() -> Self {
        Self::LocalDev { native: false }
    }
}
impl Mode {
    pub fn desktop(self) -> bool {
        matches!(self, Self::Ipv6Desktop(_) | Self::TailnetDesktop)
    }
    pub fn public_ip(self) -> Option<Ipv6Addr> {
        if let Self::Ipv6Desktop(ip) = self {
            ip
        } else {
            None
        }
    }
    pub fn remote(self) -> bool {
        matches!(self, Self::Tailscale { .. } | Self::TailnetDesktop)
    }
    pub fn native(self) -> bool {
        matches!(
            self,
            Self::LocalDev { native: true } | Self::Tailscale { native: true }
        )
    }
    // These sources use a capture-only worker and support paired probes.
    pub(crate) fn paired_probe(self) -> bool {
        #[cfg(feature = "bench")]
        if self == Self::Bench(benchmark::Workload::Game) {
            return true;
        }
        self.desktop()
    }

    pub(crate) fn benchmark(self) -> bool {
        #[cfg(feature = "bench")]
        return matches!(self, Self::Bench(_));
        #[cfg(not(feature = "bench"))]
        false
    }
    pub(crate) fn display_fixture(self) -> bool {
        #[cfg(feature = "bench")]
        return matches!(
            self,
            Self::Bench(
                benchmark::Workload::Vdd | benchmark::Workload::IddCx | benchmark::Workload::Split
            )
        );
        #[cfg(not(feature = "bench"))]
        false
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Options {
    #[cfg(feature = "bench")]
    pub(crate) network_fixture: bool,
    pub(crate) share_tailnet: bool,
    pub(crate) loopback_v6: bool,
    pub(crate) audio: bool,
    pub(crate) input: bool,
    pub(crate) admin_input: bool,
    pub(crate) gamepad: bool,
    pub(crate) rtc_immediate: bool,
    pub(crate) mode: Mode,
}

impl Options {
    pub(crate) fn tailnet_desktop(self) -> Self {
        Self {
            mode: Mode::TailnetDesktop,
            share_tailnet: false,
            ..self
        }
    }

    pub(crate) fn parse(args: impl Iterator<Item = String>) -> Result<Self> {
        let mut opts = Self::default();

        let (mut remote, mut native, mut address) = (false, false, None);
        let mut args = args;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--ipv6-desktop" => {
                    let ip = args
                        .next()
                        .context("expected a public IPv6 literal")?
                        .parse()?;
                    ensure!(
                        public_v6::usable(ip),
                        "expected a global unicast IPv6 address"
                    );

                    ensure!(address.replace(ip).is_none(), "select one desktop");
                }
                "--loopback-v6" => opts.loopback_v6 = true,
                "--tailscale" => remote = true,
                "--audio" => opts.audio = true,
                "--allow-input" => opts.input = true,
                "--admin-input" => opts.admin_input = true,
                "--gamepad" => opts.gamepad = true,
                "--rtc-immediate" => opts.rtc_immediate = true,

                "--native-vdd" if !native => native = true,
                _ => anyhow::bail!("unknown argument, see --help"),
            }
        }

        opts.mode = if let Some(ip) = address {
            ensure!(
                !native && !opts.loopback_v6,
                "select a single desktop interface"
            );
            opts.share_tailnet = remote;
            Mode::Ipv6Desktop(Some(ip))
        } else if remote {
            ensure!(
                !opts.loopback_v6,
                "--loopback-v6 requires a local streaming mode"
            );
            Mode::Tailscale { native }
        } else {
            Mode::LocalDev { native }
        };
        ensure!(
            !opts.gamepad || (opts.mode.desktop() && opts.input),
            "--gamepad requires a dedicated IPv6 desktop with --allow-input"
        );
        ensure!(
            !opts.admin_input || (opts.mode.desktop() && opts.input),
            "administrator input requires --ipv6-desktop ADDRESS --allow-input"
        );

        opts.rtc_immediate |= opts.mode.desktop() || native;
        Ok(opts)
    }
}

pub(crate) const DESKTOP_HELP: &str = "Sunrise for Windows
  sunrise-web [--tailscale] [--allow-input] [--audio]
  sunrise-web --ipv6-desktop ADDRESS [--tailscale] [--allow-input [--admin-input] [--gamepad]] [--audio]
  sunrise-web --desktop-worker PID
  sunrise-web --desktop-input-worker PID [--password-file PATH]
  sunrise-web --set-admin-password PATH
  sunrise-web --pair-device DOMAIN | --cancel-pairing DOMAIN
  sunrise-web --trusted-devices DOMAIN | --revoke-device DOMAIN ID
  sunrise-web --wake-vdd
  sunrise-web --version | --help

Start from a standard console with Start-Sunrise.ps1. The desktop needs
a dedicated Sunrise VDD. Set SUNRISE_DOMAIN for TLS and passkey sign-in.";

#[cfg(any(test, feature = "desktop-release"))]
pub(crate) fn desktop_command(args: &[&str]) -> bool {
    match args {
        [] | ["--tailscale"] => true,
        [first, ..] if matches!(*first, "--tailscale" | "--audio" | "--allow-input") => args
            .iter()
            .all(|arg| matches!(*arg, "--tailscale" | "--allow-input" | "--audio")),
        ["--ipv6-desktop", _, options @ ..] => options.iter().all(|arg| {
            matches!(
                *arg,
                "--allow-input" | "--admin-input" | "--gamepad" | "--audio" | "--tailscale"
            )
        }),
        [
            "--desktop-worker" | "--desktop-input-worker" | "--set-admin-password",
            _,
        ]
        | ["--desktop-input-worker", _, "--password-file", _]
        | ["--wake-vdd"]
        | [
            "--pair-device" | "--cancel-pairing" | "--trusted-devices",
            _,
        ]
        | ["--revoke-device", _, _] => true,
        _ => false,
    }
}

pub(crate) enum Command {
    Help,
    Version,
    Serve(Options),
    DeviceAdmin(Vec<String>),
    #[cfg(all(windows, feature = "native-nvenc"))]
    Worker(u32),
    #[cfg(all(windows, feature = "native-nvenc"))]
    InputWorker(u32, Option<std::path::PathBuf>),
    #[cfg(all(windows, feature = "native-nvenc"))]
    SetPassword(std::path::PathBuf),
    #[cfg(all(windows, feature = "native-nvenc"))]
    Wake,
}

pub(crate) fn parse(args: Vec<String>) -> Result<Command> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["--version" | "-V"] => return Ok(Command::Version),
        ["--help" | "-h"] => return Ok(Command::Help),
        _ => {}
    }
    #[cfg(feature = "desktop-release")]
    ensure!(desktop_command(&words), "{DESKTOP_HELP}");
    Ok(match words.as_slice() {
        [
            "--pair-device" | "--cancel-pairing" | "--trusted-devices",
            _,
        ]
        | ["--revoke-device", _, _] => Command::DeviceAdmin(args),
        #[cfg(all(windows, feature = "native-nvenc"))]
        ["--desktop-worker", pid] => Command::Worker(pid.parse()?),
        #[cfg(all(windows, feature = "native-nvenc"))]
        ["--desktop-input-worker", pid] => Command::InputWorker(pid.parse()?, None),
        #[cfg(all(windows, feature = "native-nvenc"))]
        ["--desktop-input-worker", pid, "--password-file", path] => {
            Command::InputWorker(pid.parse()?, Some(path.into()))
        }
        #[cfg(all(windows, feature = "native-nvenc"))]
        ["--set-admin-password", path] => Command::SetPassword(path.into()),
        #[cfg(all(windows, feature = "native-nvenc"))]
        ["--wake-vdd"] => Command::Wake,
        _ => {
            let options = Options::parse(args.into_iter())?;
            #[cfg(all(feature = "native-nvenc", not(feature = "monitor-test")))]
            let options = {
                let mut opts = options;
                if !opts.mode.desktop() && std::env::var_os("SUNRISE_VIDEO_SOURCE").is_none() {
                    opts.mode = match opts.mode {
                        Mode::Tailscale { .. } => Mode::Tailscale { native: true },
                        _ => Mode::LocalDev { native: true },
                    };
                    opts.rtc_immediate = true;
                }
                opts
            };
            Command::Serve(options)
        }
    })
}
