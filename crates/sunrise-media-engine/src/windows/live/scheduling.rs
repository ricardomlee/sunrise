//! Adaptive GPU scheduling for the dedicated Sunrise UMDF host only.
//! Do not change the game, the CPU scheduler or any system-wide setting.
use crate::cadence::SECOND;

const IDLE: u64 = SECOND / 4;
const SAMPLE: u64 = SECOND / 2;

#[derive(Default)]
struct Pressure {
    recent: u8,
    last: u64,
    retry: u64,
}

impl Pressure {
    // Count three misses in four *real* pictures. A keyframe on connect,
    // idle refreshes and occasional preemption must not trigger a boost.
    fn slow(&mut self, now: u64, cost_us: u32, fps: u32) -> bool {
        if now < self.retry {
            return false;
        }
        if now.saturating_sub(self.last) >= IDLE {
            self.recent = 0;
        }
        self.last = now;
        let miss = u64::from(cost_us) * u64::from(fps) >= 2_000_000;
        self.recent = ((self.recent << 1) | u8::from(miss)) & 15;
        if self.recent.count_ones() >= 3 {
            self.recent = 0;
            return true;
        }
        false
    }
}

#[derive(Default)]
struct Monitor {
    at: u64,
    busy: Option<i64>,
    low: u8,
}

impl Monitor {
    // Node zero is the graphics engine on the tested adapter. Use this
    // counter only to *shorten* the boost, never to trigger it. An absent,
    // reset or incompatible counter must converge to normal scheduling.
    fn keep(&mut self, now: u64, busy: Option<i64>) -> bool {
        let elapsed = now.saturating_sub(self.at);
        let delta = self.busy.zip(busy).and_then(|(a, b)| b.checked_sub(a));
        self.at = now;
        self.busy = busy;
        // WDDM running time on the target is in 100 ns ticks, as is QPC
        // after Clock conversion. Allow for sampling at packet boundaries.
        if let Some(delta) = delta.and_then(|n| u64::try_from(n).ok())
            && (elapsed * 4 / 5..=elapsed + elapsed / 4).contains(&delta)
        {
            self.low = 0;
        } else {
            self.low = self.low.saturating_add(1);
        }
        self.low < 2
    }
}

#[cfg(feature = "driver-allocator")]
pub(super) use native::Schedule;

#[cfg(feature = "driver-allocator")]
mod native {
    use super::*;
    use crate::windows::gpu::Gpu;
    use ::windows::{
        Wdk::Graphics::Direct3D::*,
        Win32::{
            Foundation::LUID, Graphics::Dxgi::IDXGIDevice, System::Threading::GetCurrentProcess,
        },
        core::Interface,
    };

    const REALTIME: D3DKMT_SCHEDULINGPRIORITYCLASS = D3DKMT_SCHEDULINGPRIORITYCLASS_REALTIME;

    fn running_time(adapter: LUID) -> Option<i64> {
        let mut q = D3DKMT_QUERYSTATISTICS {
            Type: D3DKMT_QUERYSTATISTICS_NODE,
            AdapterLuid: adapter,
            ..Default::default()
        };
        q.Anonymous.QueryNode = D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: 0 };
        // SAFETY: the in/out buffer is writable, zero initialized and the
        // result variant matches the successful node query.
        unsafe {
            D3DKMTQueryStatistics(&raw mut q).ok().ok()?;
            Some(q.QueryResult.NodeInformation.GlobalInformation.RunningTime)
        }
    }

    fn priority() -> Option<D3DKMT_SCHEDULINGPRIORITYCLASS> {
        let mut class = D3DKMT_SCHEDULINGPRIORITYCLASS::default();
        // SAFETY: pseudo handle for this process and a writable output.
        unsafe { D3DKMTGetProcessSchedulingPriorityClass(GetCurrentProcess(), &mut class) }
            .ok()
            .ok()?;
        Some(class)
    }

    fn set(class: D3DKMT_SCHEDULINGPRIORITYCLASS) -> bool {
        // SAFETY: no process handles are opened or sent by the client.
        unsafe { D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), class) }.is_ok()
    }

    struct Boost {
        original: D3DKMT_SCHEDULINGPRIORITYCLASS,
        adapter: LUID,
        monitor: Monitor,
    }

    impl Boost {
        fn start(gpu: &Gpu, now: u64) -> Option<Self> {
            let original = priority()?;
            if original == REALTIME {
                return None;
            }
            let dxgi: IDXGIDevice = gpu.device.cast().ok()?;
            // SAFETY: the worker owns the device for the entire lease.
            let adapter = unsafe { dxgi.GetAdapter().ok()?.GetDesc().ok()?.AdapterLuid };
            let monitor = Monitor {
                at: now,
                busy: running_time(adapter),
                low: 0,
            };
            if !set(REALTIME) {
                return None;
            }
            Some(Self {
                original,
                adapter,
                monitor,
            })
        }
    }

    impl Drop for Boost {
        fn drop(&mut self) {
            // Do not overwrite a later external scheduling change.
            if priority().is_none_or(|p| p == REALTIME) {
                set(self.original);
            }
        }
    }

    // One swap-chain pump, one outstanding picture. The INF isolates this
    // process with DeviceGroupId. No work is submitted just to keep it busy.
    #[derive(Default)]
    pub(in crate::windows::live) struct Schedule {
        active: Option<Boost>,
        pressure: Pressure,
    }

    impl Schedule {
        pub(in crate::windows::live) fn poll(&mut self, now: u64) {
            let Some(active) = &mut self.active else {
                return;
            };
            if now.saturating_sub(self.pressure.last) >= IDLE
                || (now.saturating_sub(active.monitor.at) >= SAMPLE
                    && !active.monitor.keep(now, running_time(active.adapter)))
            {
                self.active = None;
                self.pressure = Pressure::default();
            }
        }

        pub(in crate::windows::live) fn picture(
            &mut self,
            gpu: &Gpu,
            now: u64,
            cost_us: u32,
            fps: u32,
        ) {
            if !self.pressure.slow(now, cost_us, fps) {
                return;
            }
            // Back off on denied requests or if priority did not help.
            if self.active.is_none() {
                self.active = Boost::start(gpu, now);
                if self.active.is_some() {
                    return;
                }
            }
            self.active = None;
            self.pressure.retry = now + 5 * SECOND;
        }
    }
    #[cfg(test)]
    #[test]
    #[ignore = "run alone in an isolated process with a hardware D3D11 adapter"]
    fn restores_gpu_class_on_idle_failure_and_drop() {
        let gpu = Gpu::for_adapter(true, None).unwrap();
        let original = priority().unwrap();
        assert_ne!(original, REALTIME);
        let activate = || {
            let mut s = Schedule::default();
            for n in 1..=3 {
                s.picture(&gpu, n * 500_000, 50_000, 120);
            }
            assert_eq!(priority(), Some(REALTIME));
            assert!(s.active.as_ref().unwrap().monitor.busy.is_some());
            s
        };
        let mut idle = activate();
        idle.poll(1_500_000 + IDLE);
        assert_eq!(priority(), Some(original));
        let mut slow = activate();
        for n in 4..=6 {
            slow.picture(&gpu, n * 500_000, 50_000, 120);
        }
        assert_eq!(priority(), Some(original));
        drop(activate());
        assert_eq!(priority(), Some(original));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_sustained_misses_at_the_requested_rate() {
        let mut p = Pressure::default();
        for i in 0..10 {
            assert!(!p.slow(i * 100_000, 16_666, 120));
        }
        assert!(!p.slow(1_000_000, 55_000, 120));
        assert!(!p.slow(1_500_000, 1_400, 120));
        assert!(!p.slow(1_600_000, 55_000, 120));
        assert!(p.slow(2_100_000, 55_000, 120));
        for i in 1..12 {
            assert!(!p.slow(2_100_000 + i * 200_000, 24_000, 60));
        }
    }

    #[test]
    fn old_or_denied_misses_do_not_accumulate() {
        let mut p = Pressure {
            retry: SECOND,
            ..Default::default()
        };
        for i in 0..10 {
            assert!(!p.slow(i * 500_000, 55_000, 120));
        }
        assert!(!p.slow(SECOND, 55_000, 120));
        assert!(!p.slow(SECOND + IDLE, 55_000, 120));
        assert!(!p.slow(SECOND + IDLE + 500_000, 55_000, 120));
        assert!(p.slow(SECOND + IDLE + 1_000_000, 55_000, 120));
    }

    #[test]
    fn headroom_or_missing_counters_end_rescue() {
        let mut m = Monitor {
            busy: Some(0),
            ..Default::default()
        };
        assert!(m.keep(SAMPLE, Some(4_900_000)));
        assert!(m.keep(2 * SAMPLE, Some(6_000_000)));
        assert!(m.keep(3 * SAMPLE, Some(10_900_000)));
        assert!(m.keep(4 * SAMPLE, Some(11_000_000)));
        assert!(!m.keep(5 * SAMPLE, Some(11_100_000)));
        let mut m = Monitor::default();
        assert!(m.keep(SAMPLE, None));
        assert!(!m.keep(2 * SAMPLE, None));
    }
}
