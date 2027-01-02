//! Loopback-only lab harness. No desktop grants or public listener.
use anyhow::{Context, Result, ensure};
use std::env;
use sunrise_web::benchmark::{self, Config, Workload};

#[derive(Debug, PartialEq)]
enum Command {
    Host(Workload, bool, bool),
    Worker(u32, Option<u32>),
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Command> {
    let (mut kind, mut immediate, mut ipv6) = (None, false, false);
    while let Some(arg) = args.next() {
        let next = match arg.as_str() {
            "--rtc-immediate" => {
                immediate = true;
                continue;
            }
            "--loopback-v6" => {
                ipv6 = true;
                continue;
            }
            "--bench-gpu" => Workload::Gpu,
            "--bench-window" => Workload::Window,
            "--bench-replay" => Workload::Replay,
            "--bench-vdd" => Workload::Vdd,
            "--bench-iddcx" => Workload::IddCx,
            "--bench-iddcx-split" => Workload::Split,
            "--bench-iddcx-game" => Workload::Game,
            "--bench-network" => Workload::Network,
            "--bench-iddcx-worker" if kind.is_none() && !immediate && !ipv6 => {
                let host = args.next().context("missing host PID")?.parse()?;
                let game = match args.next().as_deref() {
                    None => None,
                    Some("--game-pid") => Some(args.next().context("missing game PID")?.parse()?),
                    _ => anyhow::bail!("expected --game-pid PID"),
                };
                ensure!(args.next().is_none(), "extra worker arguments");
                return Ok(Command::Worker(host, game));
            }
            _ => anyhow::bail!("unknown lab argument"),
        };
        ensure!(kind.replace(next).is_none(), "choose one workload");
    }
    Ok(Command::Host(
        kind.context("missing benchmark workload")?,
        immediate,
        ipv6,
    ))
}

fn main() -> Result<()> {
    let config = Config {
        clip: env::var_os("SUNRISE_TEST_BGRA").map(Into::into),
        trace: env::var_os("SUNRISE_BENCH_TRACE").map(Into::into),
        rate_step: env::var_os("SUNRISE_BENCH_RATE_STEP").as_deref() == Some("1".as_ref()),
        clock_step: env::var_os("SUNRISE_BENCH_CLOCK_STEP").as_deref() == Some("1".as_ref()),
        routed_mtu: env::var_os("SUNRISE_BENCH_ROUTED_MTU").is_some(),
    };
    match parse(env::args().skip(1))? {
        Command::Worker(host, game) => benchmark::worker(host, game),
        Command::Host(kind, immediate, ipv6) => benchmark::run(kind, immediate, ipv6, config),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workloads_are_local_and_exclusive() {
        let flags = [
            "--bench-gpu",
            "--bench-window",
            "--bench-replay",
            "--bench-vdd",
            "--bench-iddcx",
            "--bench-iddcx-split",
            "--bench-iddcx-game",
            "--bench-network",
        ];
        for flag in flags {
            assert!(parse([flag, "--loopback-v6"].into_iter().map(String::from)).is_ok());
            for other in flags.into_iter().chain([
                "--audio",
                "--tailscale",
                "--allow-input",
                "--gamepad",
                "--admin-input",
                "--ipv6-desktop",
                "--desktop-worker",
                "--bench-iddcx-worker",
            ]) {
                assert!(parse([flag, other].into_iter().map(String::from)).is_err());
            }
        }
        assert_eq!(
            parse(
                ["--bench-iddcx-worker", "2", "--game-pid", "3"]
                    .into_iter()
                    .map(String::from)
            )
            .unwrap(),
            Command::Worker(2, Some(3))
        );
    }
}
