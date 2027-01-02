//! Native SDR modes shared by the IddCx shim, local host and browser.
//! The default remains entry zero so upgrades keep the known 1080p120 mode.
pub const SIZES: &[(u32, u32)] = &[
    (1920, 1080),
    (1280, 720),
    (1366, 768),
    (1600, 900),
    (2560, 1440),
    (3200, 1800),
    (3840, 2160),
    (1280, 800),
    (1440, 900),
    (1600, 1000),
    (1920, 1200),
    (2240, 1400),
    (2560, 1600),
    (2880, 1800),
    (3200, 2000),
    (3840, 2400),
];
pub const RATES: &[u32] = &[120, 60, 75, 90, 144, 165];
pub const COUNT: usize = SIZES.len() * RATES.len();
// IddCx verifier counts both callback lists. More than 200 combined
// entries takes the device offline during monitor arrival (Code 43).
const _: () = assert!(COUNT > 0 && 2 * COUNT <= 200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub size: (u32, u32),
    pub hz: u32,
}

impl Mode {
    pub fn from_id(id: u32) -> Option<Self> {
        let n = id as usize;
        Some(Self {
            size: *SIZES.get(n / RATES.len())?,
            hz: RATES[n % RATES.len()],
        })
    }
    pub fn id(self) -> Option<u32> {
        let size = SIZES.iter().position(|s| *s == self.size)?;
        let rate = RATES.iter().position(|r| *r == self.hz)?;
        Some((size * RATES.len() + rate) as u32)
    }
    pub fn parse(size: &str, rate: &str) -> Option<Self> {
        let (w, h) = size.split_once('x')?;
        let value = |s: &str| {
            (!s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u32>().ok())
                .flatten()
        };
        let mode = Self {
            size: (value(w)?, value(h)?),
            hz: value(rate)?,
        };
        mode.id()?;
        Some(mode)
    }
    // The direct encoder follows display arrivals. A non-integral divisor
    // needs independent sampling of the latest *raw* texture, before NVENC.
    pub fn needs_sampling(self, fps: u32) -> bool {
        self.hz > fps && self.hz.checked_rem(fps) != Some(0)
    }
    pub fn budget(self, direct: bool, fps: u32) -> u32 {
        if direct {
            return if fps == 120 { 45 } else { 24 };
        }
        let pixels = self.size.0 * self.size.1;
        let base = match pixels {
            ..=1_050_000 => 18,
            1_050_001..=1_600_000 => 28,
            1_600_001..=2_400_000 => 40,
            2_400_001..=4_100_000 => 56,
            _ => 72,
        };
        if fps == 120 {
            (base * 3 / 2).min(90)
        } else {
            base
        }
    }
}

pub fn closest_size(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return SIZES[0];
    }
    let (w, h) = (w.max(h) as f64, w.min(h) as f64);
    let ratio = (w / h).clamp(1.6, 16. / 9.);
    // Preserve aspect first. For unfamiliar screens prefer a similar pixel
    // count, without picking a larger mode just because the page was zoomed.
    *SIZES
        .iter()
        .min_by_key(|&&(x, y)| {
            let aspect = (f64::from(x) / f64::from(y) - ratio).abs();
            let scale = (f64::from(x * y) / (w * h)).ln().abs();
            ((aspect * 6. + scale) * 100000.) as u64
        })
        .unwrap()
}

pub fn measured_rate(intervals: &[f64]) -> Option<u32> {
    let mut times: Vec<_> = intervals
        .iter()
        .copied()
        .filter(|t| (3.0..=24.0).contains(t))
        .collect();
    if times.len() < 8 {
        return None;
    }
    times.sort_by(f64::total_cmp);
    let hz = 1000. / times[times.len() / 2];
    RATES
        .iter()
        .copied()
        .min_by_key(|r| ((f64::from(*r) - hz).abs() * 100.) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mode_table_is_bounded_unique_and_roundtrips() {
        assert_eq!(Mode::from_id(0), Mode::parse("1920x1080", "120"));
        for id in 0..COUNT as u32 {
            let m = Mode::from_id(id).unwrap();
            assert_eq!(m.id(), Some(id));
            let (w, h) = m.size;
            assert_eq!(closest_size(w, h), m.size);
            assert_eq!(closest_size(h, w), m.size);
            assert_eq!(Mode::parse(&format!("{w}x{h}"), &m.hz.to_string()), Some(m));
            assert!(w % 2 == 0 && h % 2 == 0 && w <= 3840 && h <= 2400);
        }
        assert!(Mode::from_id(COUNT as u32).is_none());
        assert!(Mode::from_id(u32::MAX).is_none());
        for (s, r) in [
            ("3840x2160", "0"),
            ("2560x1600", "143"),
            ("1920x1080", "+60"),
            ("01920x1080", "60"),
            ("7680x4320", "60"),
        ] {
            assert!(Mode::parse(s, r).is_none());
        }
    }
    #[test]
    fn sampling_keeps_the_familiar_direct_modes() {
        for &hz in RATES {
            let mode = Mode { size: SIZES[0], hz };
            assert_eq!(mode.needs_sampling(60), matches!(hz, 75 | 90 | 144 | 165));
            assert_eq!(mode.needs_sampling(120), matches!(hz, 144 | 165));
        }
    }
    #[test]
    fn auto_ignores_outliers_and_preserves_aspect() {
        assert_eq!(closest_size(2559, 1601), (2560, 1600));
        assert_eq!(closest_size(3840, 2160), (3840, 2160));
        assert_eq!(closest_size(0, 0), (1920, 1080));
        assert_eq!(
            measured_rate(&[16.7, 16.7, 16.6, 16.7, 16.6, 16.7, 16.7, 16.7, 35., 90.]),
            Some(60)
        );
        assert_eq!(measured_rate(&[6.94; 12]), Some(144));
        assert_eq!(measured_rate(&[8.33; 12]), Some(120));
        assert_eq!(measured_rate(&[100.; 12]), None);
    }
}
