//! Disposable lossless video delay fixture for the local Web benchmark.
//! The parent supplies its own loopback endpoint over stdin and arms once
//! after verifying motion. No disk I/O or inspection of encrypted payloads.
use std::{
    collections::VecDeque,
    io::{self, BufRead, Write},
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const MAX_PACKETS: usize = 22_000;

fn main() -> io::Result<()> {
    // Fixed profiles only. The parent learns the selected hold time
    // from the handshake, so its stats window stays aligned to release.
    let (hold_ms, batch, trickle) = match std::env::args().nth(1).as_deref() {
        None => (3260, 12, false),
        Some("--burst") => (3700, 25, false),
        Some("--trickle") => (3700, 25, true),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let hold = Duration::from_millis(hold_ms);
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let port: u16 = input
        .trim()
        .parse()
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    if port < 1024 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let host = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    socket.set_read_timeout(Some(Duration::from_millis(50)))?;
    println!("{} {hold_ms} {batch}", socket.local_addr()?.port());
    io::stdout().flush()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if line.as_deref().ok() != Some("hold") || tx.send(()).is_err() {
                break;
            }
        }
    });
    let mut buffer = [0u8; 2048];
    let mut peer = None;
    let mut started = None;
    let mut held = VecDeque::new();
    let (mut armed, mut draining, mut done) = (false, false, false);
    let (mut markers, mut held_ms, mut drained_ms) = (0, 0, 0);
    let mut release_one = Duration::from_millis(160);
    let until = Instant::now() + Duration::from_secs(45);
    while Instant::now() < until {
        match rx.try_recv() {
            Ok(()) => armed = true,
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let (n, from) = match socket.recv_from(&mut buffer) {
            Ok(packet) => packet,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            // A successful recovery closes the old socket before release.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => break,
            Err(e) => return Err(e),
        };
        if !from.ip().is_loopback() {
            continue;
        }
        let packet = &buffer[..n];
        if from != host {
            if peer.is_none() && n >= 20 && packet.starts_with(&[0, 1]) {
                peer = Some(from);
            }
            if peer == Some(from) {
                socket.send_to(packet, host)?;
            }
            continue;
        }
        let Some(client) = peer else { continue };
        // ICE, DTLS, RTCP and the separate companion stay live.
        let rtp = n >= 12 && packet[0] >> 6 == 2 && !(192..=223).contains(&packet[1]);
        if !rtp || !armed || done {
            socket.send_to(packet, client)?;
            continue;
        }
        let begin = started.get_or_insert_with(Instant::now);
        if !draining && begin.elapsed() >= hold {
            held_ms = begin.elapsed().as_millis();
            draining = true;
        }
        if held.len() == MAX_PACKETS {
            return Err(io::Error::other("fixture capacity exceeded"));
        }
        if !draining && packet[1] & 128 != 0 {
            markers += 1;
        }
        held.push_back(packet.to_vec());
        // Simulate a slow receiver: forward one old picture every 160 ms,
        // in order, while the independent companion and sender stay live.
        if trickle && !draining && begin.elapsed() >= release_one {
            while let Some(bytes) = held.pop_front() {
                socket.send_to(&bytes, client)?;
                if bytes[1] & 128 != 0 {
                    release_one = begin.elapsed() + Duration::from_millis(160);
                    markers -= 1;
                    break;
                }
            }
        }
        // Bound catch-up per incoming datagram.
        if draining {
            for _ in 0..batch {
                let Some(bytes) = held.pop_front() else { break };
                socket.send_to(&bytes, client)?;
            }
            if held.is_empty() {
                done = true;
                drained_ms = begin.elapsed().as_millis();
            }
        }
    }
    println!("{markers} {held_ms} {drained_ms}");
    Ok(())
}
