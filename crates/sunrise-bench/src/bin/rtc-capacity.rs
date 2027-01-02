//! Test fixture only. One IPv6 loopback WebRTC peer, no external destinations.
//! Simulate a finite FIFO in the video direction. The reverse path has its
//! own timer so large video frames cannot artificially delay feedback.
use std::{
    io::{self, Write},
    net::{Ipv6Addr, SocketAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
type Packet = (Instant, SocketAddr, Vec<u8>);
fn worker(socket: UdpSocket) -> mpsc::SyncSender<Packet> {
    let (send, recv) = mpsc::sync_channel::<Packet>(2048);
    thread::spawn(move || {
        for (at, addr, data) in recv {
            let wait = at.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                thread::sleep(wait)
            }
            if socket.send_to(&data, addr).is_err() {
                break;
            }
        }
    });
    send
}
fn main() -> io::Result<()> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let port: u16 = line
        .trim()
        .parse()
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    if port < 1024 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let server = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
    let relay = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0))?;
    relay.set_read_timeout(Some(Duration::from_secs(10)))?;
    let down = worker(relay.try_clone()?);
    let up = worker(relay.try_clone()?);
    let capacity = Arc::new(AtomicU32::new(80));

    let limit = capacity.clone();
    thread::spawn(move || {
        for cmd in io::stdin().lines().map_while(Result::ok) {
            match cmd.parse::<u32>() {
                Ok(n @ 2..=200) => limit.store(n, Ordering::Relaxed),
                _ => break,
            }
        }
        std::process::exit(0);
    });
    // Only the first local STUN binding request can select the browser peer.
    let mut peer = None;
    let mut buf = [0; 4096];
    let start = Instant::now();
    let mut last = start;
    let latency = Duration::from_millis(10);
    println!("{}", relay.local_addr()?.port());
    io::stdout().flush()?;
    while start.elapsed() < Duration::from_secs(90) {
        let (n, from) = relay.recv_from(&mut buf)?;
        if !from.ip().is_loopback() {
            continue;
        }
        let now = Instant::now();
        let (sender, dest, due) = if from == server {
            let Some(client) = peer else { continue };
            let service = Duration::from_nanos(
                ((n + 48) as u64 * 8000).div_ceil(u64::from(capacity.load(Ordering::Relaxed))),
            );
            let finish = last.max(now) + service;
            if finish - now > Duration::from_millis(48) {
                continue;
            }
            last = finish;
            (&down, client, finish + latency)
        } else {
            if peer.is_none()
                && n >= 20
                && buf[..2] == [0, 1]
                && buf[4..8] == [0x21, 0x12, 0xa4, 0x42]
            {
                peer = Some(from)
            }
            if Some(from) != peer {
                continue;
            }
            (&up, server, now + latency)
        };
        sender
            .try_send((due, dest, buf[..n].to_vec()))
            .map_err(|_| io::Error::other("loopback timer overflow"))?;
    }
    Ok(())
}
