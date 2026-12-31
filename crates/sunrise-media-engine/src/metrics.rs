use serde_json::{Value, json};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

struct CountingAllocator;
#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;
thread_local! { static ALLOCS: Cell<u64> = const { Cell::new(0) }; }

pub fn allocations() -> u64 {
    ALLOCS.with(Cell::get)
}
fn count() {
    let _ = ALLOCS.try_with(|n| n.set(n.get().wrapping_add(1)));
}

// SAFETY: all allocation operations forward the same arguments to System.
// The counter is const-initialized TLS and does not allocate or log.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

pub fn distribution(mut values: Vec<u64>, divisor: f64) -> Value {
    values.sort_unstable();
    let at = |p: usize| values[(values.len() * p).div_ceil(100) - 1] as f64 / divisor;
    json!({"p50":at(50),"p95":at(95),"p99":at(99),"max":at(100)})
}

#[cfg(any(windows, test))]
#[derive(Debug, Default, Clone, Copy)]
pub struct Frame {
    // 100 ns QPC units. source is WGC's compositor timestamp or GPU draw start.
    pub source: u64,
    pub acquired: u64,
    pub ready: u64,
    pub submitted: u64,
    pub locked: u64,
    pub released: u64,
    pub bytes: usize,
    pub hw_status: u32,
}

#[cfg(any(windows, test))]
pub fn summary(frames: &[Frame]) -> anyhow::Result<Value> {
    anyhow::ensure!(frames.len() >= 2, "not enough frames");
    for f in frames {
        anyhow::ensure!(
            0 < f.source
                && f.source <= f.acquired
                && f.acquired <= f.ready
                && f.ready <= f.submitted
                && f.submitted <= f.locked
                && f.locked <= f.released
                && f.bytes != 0,
            "invalid timestamp or empty frame"
        );
    }
    anyhow::ensure!(
        frames
            .windows(2)
            .all(|pair| pair[0].source < pair[1].source && pair[0].released <= pair[1].released),
        "duplicated or reordered output"
    );
    let ms = |field: fn(&Frame) -> u64| distribution(frames.iter().map(field).collect(), 10_000.);
    let elapsed = frames.last().unwrap().released - frames[0].released;
    anyhow::ensure!(elapsed > 0, "empty sample interval");
    let bytes = frames.iter().map(|f| f.bytes as u64).sum::<u64>();
    let mut hardware = std::collections::BTreeMap::<u32, usize>::new();
    for f in frames {
        *hardware.entry(f.hw_status).or_default() += 1;
    }
    Ok(json!({
        "hw_status_counts":hardware,
        "frames":frames.len(), "bytes":bytes,
        "completed_fps":(frames.len()-1) as f64 * 10_000_000. / elapsed as f64,
        "ms":{
            "source_to_acquire":ms(|f|f.acquired-f.source),
            "draw_or_copy_enqueue":ms(|f|f.ready-f.acquired),
            "register_map_submit":ms(|f|f.submitted-f.ready),
            "submit_to_lock":ms(|f|f.locked-f.submitted),
            "consume_release":ms(|f|f.released-f.locked),
            "source_to_bitstream":ms(|f|f.locked-f.source),
            "acquire_to_bitstream":ms(|f|f.locked-f.acquired),
            "source_gap":distribution(frames.windows(2).map(|p|p[1].source-p[0].source).collect(),10_000.),
            "completion_gap":distribution(frames.windows(2).map(|p|p[1].released-p[0].released).collect(),10_000.),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nearest_rank() {
        let d = distribution((1..=100).rev().collect(), 1.);
        assert_eq!(d["p99"], 99.);
        assert_eq!(d["p50"], 50.);
    }
    fn sample(t: u64) -> Frame {
        Frame {
            source: t,
            acquired: t + 10_000,
            ready: t + 11_000,
            submitted: t + 12_000,
            locked: t + 30_000,
            released: t + 31_000,
            bytes: 10,
            hw_status: 2,
        }
    }
    #[test]
    fn measures_output_intervals_and_separates_compositor() {
        let d = summary(&[sample(1), sample(100001), sample(200001)]).unwrap();
        assert_eq!(d["completed_fps"], 100.);
        assert_eq!(d["hw_status_counts"]["2"], 3);
        assert_eq!(d["ms"]["source_gap"]["p50"], 10.);
        assert_eq!(d["ms"]["source_to_bitstream"]["p95"], 3.);
        assert_eq!(d["ms"]["acquire_to_bitstream"]["p99"], 2.);
    }
    #[test]
    fn rejects_duplicate_and_invalid_clock() {
        assert!(summary(&[sample(1), sample(1)]).is_err());
        assert!(
            summary(&[
                sample(1),
                Frame {
                    locked: 0,
                    ..sample(100001)
                }
            ])
            .is_err()
        );
    }
}
