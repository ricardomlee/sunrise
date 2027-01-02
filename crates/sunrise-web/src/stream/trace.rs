//! Opt-in benchmark counters, linked to browser draws by RTP timestamp.
//! No payloads, endpoint identifiers, credentials or wall clock values.
use crate::video::Frame;
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
    time::Instant,
};

static SESSION: AtomicU32 = AtomicU32::new(0);

// Differentiate a slow submit, delayed RTC output and a blocked UDP send.
// Thread cycles are diagnostic only. They are not a wall-clock duration.
#[cfg(all(windows, feature = "native-nvenc"))]
fn cycles() -> u64 {
    use windows::Win32::System::{
        Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime,
    };
    let mut value = 0;
    // SAFETY: pseudo-handle of the calling thread and a valid output.
    let _ = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut value) };
    value
}
#[cfg(not(all(windows, feature = "native-nvenc")))]
fn cycles() -> u64 {
    0
}

struct Unit {
    rtp: u32,
    submitted: Instant,
    last: Instant,
    cycles: u64,
    packets: u32,
    first_us: u128,
    max_gap_us: u128,
    max_poll_us: u128,
    max_send_us: u128,
    wait_us: u128,
    paced_us: u128,
    write_us: u128,
    dispatch_us: Option<u128>,
    due: bool,
}

pub(super) struct Trace {
    out: BufWriter<File>,
    wire: BufWriter<File>,
    epoch: Instant,
    markers: u32,
    packets: BufWriter<File>,
    pending: VecDeque<Unit>,
    rate_step: bool,
}

impl Trace {
    pub fn begin(label: &str, epoch: Instant) -> Option<Self> {
        if !matches!(label, "bench-iddcx" | "bench-iddcx-game" | "bench-vdd") {
            return None;
        }
        let dir = PathBuf::from(std::env::var_os("SUNRISE_BENCH_TRACE")?);
        let index = SESSION.fetch_add(1, Ordering::Relaxed);
        let file = File::create_new(dir.join(format!("sender-{index}.csv"))).ok()?;
        let mut out = BufWriter::new(file);
        let mut wire =
            BufWriter::new(File::create_new(dir.join(format!("wire-{index}.csv"))).ok()?);
        writeln!(wire, "rtp,sent_us").ok()?;
        let mut packets = BufWriter::with_capacity(
            64 * 1024,
            File::create_new(dir.join(format!("packets-{index}.csv"))).ok()?,
        );
        writeln!(packets, "rtp,packets,write_us,first_us,last_us,max_gap_us,max_poll_us,max_send_us,blocked_us,paced_us,thread_cycles,dispatch_us,due").ok()?;
        writeln!(
            out,
            "rtp,submit_us,acquired_us,capture_us,encode_us,queue_us,bytes,marker_count,target_bps"
        )
        .ok()?;
        Some(Self {
            out,
            wire,
            epoch,
            markers: 0,
            packets,
            pending: VecDeque::with_capacity(32),
            rate_step: std::env::var_os("SUNRISE_BENCH_RATE_STEP").as_deref() == Some("1".as_ref()),
        })
    }

    // One severe feedback sample. Only the traced loopback benchmark calls
    // this. Do not drop any RTP or keep overriding subsequent real feedback.
    pub fn rate_step(&mut self, now: Instant) -> bool {
        now.saturating_duration_since(self.epoch).as_secs() >= 6
            && std::mem::take(&mut self.rate_step)
    }

    pub fn written(&mut self) {
        if let Some(unit) = self.pending.back_mut() {
            unit.last = Instant::now();
            unit.write_us = unit.last.duration_since(unit.submitted).as_micros();
        }
    }

    pub fn dispatch(&mut self, requested: Instant, now: Instant) {
        if let Some(unit) = self.pending.back_mut() {
            unit.dispatch_us = Some(now.duration_since(unit.submitted).as_micros());
            unit.due = requested <= now;
        }
    }

    pub fn sent(
        &mut self,
        packet: &[u8],
        polled: Instant,
        ready: Instant,
        sending: Instant,
        blocked: bool,
    ) {
        if packet.len() < 12 {
            return;
        }
        let now = Instant::now();
        let stamp = u32::from_be_bytes(packet[4..8].try_into().unwrap());
        let marker = packet[1] & 0x80 != 0;
        // RTP marker on the last fragment. Count all markers separately
        // from the submitted access units, including any retransmissions.
        if marker {
            self.markers += 1;
            let _ = writeln!(
                self.wire,
                "{stamp},{}",
                now.duration_since(self.epoch).as_micros()
            );
        }
        let Some(i) = self.pending.iter().position(|f| f.rtp == stamp) else {
            return;
        };
        let f = &mut self.pending[i];
        if f.packets == 0 {
            f.first_us = now.duration_since(f.submitted).as_micros();
        }
        f.packets += 1;
        f.max_gap_us = f
            .max_gap_us
            .max(ready.saturating_duration_since(f.last).as_micros());
        f.max_poll_us = f.max_poll_us.max(ready.duration_since(polled).as_micros());
        f.paced_us += sending.duration_since(ready).as_micros();
        let call = now.duration_since(sending).as_micros();
        f.max_send_us = f.max_send_us.max(call);
        if blocked {
            f.wait_us += call;
        }
        f.last = now;
        if marker {
            let count = cycles().saturating_sub(f.cycles);
            let _ = writeln!(
                self.packets,
                "{stamp},{},{},{},{},{},{},{},{},{},{},{},{}",
                f.packets,
                f.write_us,
                f.first_us,
                now.duration_since(f.submitted).as_micros(),
                f.max_gap_us,
                f.max_poll_us,
                f.max_send_us,
                f.wait_us,
                f.paced_us,
                count,
                f.dispatch_us.unwrap_or_default(),
                u8::from(f.due)
            );
            self.pending.remove(i);
        }
    }

    pub fn frame(&mut self, rtp: u32, now: Instant, frame: &Frame, target_bps: u32) {
        // An unmarked frame remains visible in sender.csv. Bound diagnostics
        // if a peer stalls or the RTP writer drops a picture before emission.
        if self.pending.len() == 32 {
            self.pending.pop_front();
        }
        self.pending.push_back(Unit {
            rtp,
            submitted: now,
            last: now,
            cycles: cycles(),
            packets: 0,
            first_us: 0,
            max_gap_us: 0,
            max_poll_us: 0,
            max_send_us: 0,
            wait_us: 0,
            paced_us: 0,
            write_us: 0,
            dispatch_us: None,
            due: false,
        });
        let us = |t: Instant| t.saturating_duration_since(self.epoch).as_micros();
        let _ = writeln!(
            self.out,
            "{rtp},{},{},{},{},{},{},{},{target_bps}",
            us(now),
            frame.timing.sampled.map_or(0, us),
            frame.timing.capture.unwrap_or_default().as_micros(),
            frame.timing.encode.unwrap_or_default().as_micros(),
            now.saturating_duration_since(frame.ready).as_micros(),
            frame.data.len(),
            self.markers
        );
    }
}
