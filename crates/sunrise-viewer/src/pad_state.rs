//! W3C standard gamepad order to XInput. Guide and vendor buttons stay local.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Report {
    pub buttons: u16,
    pub triggers: [u8; 2],
    pub sticks: [i16; 4],
}

impl Report {
    pub fn button(&mut self, index: usize, value: f64) {
        const BITS: [u16; 16] = [
            0x1000, 0x2000, 0x4000, 0x8000, 0x100, 0x200, 0, 0, 0x20, 0x10, 0x40, 0x80, 1, 2, 4, 8,
        ];
        if !value.is_finite() {
            return;
        }
        if matches!(index, 6 | 7) {
            self.triggers[index - 6] = (value.clamp(0., 1.) * 255.).round() as u8;
        } else if value >= 0.5 {
            self.buttons |= BITS.get(index).copied().unwrap_or(0);
        }
    }

    pub fn stick(&mut self, side: usize, x: f64, y: f64) {
        // Preserve the travel of both axes. Browsers use positive Y down.
        if side > 1 || !x.is_finite() || !y.is_finite() || x.hypot(y) < 0.06 {
            return;
        }
        let axis =
            |v: f64| (v.clamp(-1., 1.) * if v < 0. { 32768. } else { 32767. }).round() as i16;
        self.sticks[side * 2] = axis(x);
        self.sticks[side * 2 + 1] = axis(-y);
    }

    pub fn message(self) -> String {
        let [lt, rt] = self.triggers;
        let [lx, ly, rx, ry] = self.sticks;
        format!("pad {} {lt} {rt} {lx} {ly} {rx} {ry}", self.buttons)
    }
}
