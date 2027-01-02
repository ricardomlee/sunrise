//! Convert both DXGI LastPresentTime and local counters to 100 ns QPC units.
pub fn ticks_100ns(ticks: u64, hz: u64) -> u64 {
    if hz == 10_000_000 {
        ticks
    } else {
        (u128::from(ticks) * 10_000_000 / u128::from(hz)) as u64
    }
}

#[cfg(any(test, feature = "bench"))]
#[derive(Default, Clone, Copy, Debug)]
pub struct DesktopUpdates {
    pub acquired: u64,
    pub pointer_only: u64,
    pub without_stamp: u64,
    pub stale: u64,
    pub accumulated_extra: u64,
    pub timeouts: u64,
}

#[cfg(any(test, feature = "bench"))]
impl DesktopUpdates {
    // A successful AcquireNextFrame can contain only a cursor update.
    // Count OS-side coalescing separately from images delivered to NVENC.
    pub fn picture(&mut self, stamp: u64, previous: u64, accumulated: u32) -> bool {
        self.acquired += 1;
        if stamp == 0 {
            if accumulated == 0 {
                self.pointer_only += 1;
            } else {
                self.without_stamp += 1;
            }
            return false;
        }
        if stamp <= previous {
            self.stale += 1;
            return false;
        }
        self.accumulated_extra += u64::from(accumulated.saturating_sub(1));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn converts_qpc_once_without_intermediate_overflow() {
        assert_eq!(ticks_100ns(987654321, 10_000_000), 987654321);
        assert_eq!(
            ticks_100ns(3_000_000_000_000_000, 3_000_000),
            10_000_000_000_000_000
        );
        assert_eq!(ticks_100ns(12_345, 1_000_000), 123_450);
    }
    #[test]
    fn unclocked_updates_do_not_count_as_cursor_or_picture() {
        let mut c = DesktopUpdates::default();
        assert!(!c.picture(0, 100, 1));
        assert_eq!((c.acquired, c.pointer_only, c.without_stamp), (1, 0, 1));
    }
    #[test]
    fn dxgi_rejects_cursor_only_duplicate_and_reordered_updates() {
        let mut c = DesktopUpdates::default();
        c.timeouts += 1;
        assert!(!c.picture(0, 0, 0));
        assert!(c.picture(123, 0, 1));
        assert!(!c.picture(123, 123, 1));
        assert!(!c.picture(122, 123, 1));
        assert!(c.picture(124, 123, 4));
        assert_eq!(c.timeouts, 1);
        assert_eq!(
            (c.acquired, c.pointer_only, c.stale, c.accumulated_extra),
            (5, 1, 2, 3)
        );
    }
}
