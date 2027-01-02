//! The display device never accepts user addresses. All fields of its
//! 32-byte reply header are little-endian DWORDs, followed by bounded UTF-8.
use anyhow::{Result, ensure};
pub const SIZE: usize = 32 + 4096;

#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub struct Target(pub u32, pub i32, pub u32);

pub struct Reply<'a> {
    pub phase: u32,
    pub target: Target,
    pub generation: u32,
    pub _text: &'a str,
}

impl<'a> Reply<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        Self::decode(bytes, false)
    }

    // Only the explicit display-on diagnostic can inspect a dormant
    // target. It must also validate the OS topology before acting.
    pub fn for_wake(bytes: &'a [u8]) -> Result<Self> {
        Self::decode(bytes, true)
    }

    // Status-only QUERY during a display change. This never authorizes
    // a frame or a display-on command. Accept only a complete v1 reply
    // for an identified output with DXGI_ERROR_ACCESS_LOST.
    pub fn lost_chain(bytes: &[u8]) -> Option<Target> {
        let header: &[u8; 32] = bytes.try_into().ok()?;
        let get = |i: usize| u32::from_le_bytes(header[i * 4..][..4].try_into().unwrap());
        (get(0) == 1
            && get(1) == 0
            && get(6) == 0
            && get(7) == 0x887a_0026
            && (get(2) != 0 || get(3) != 0))
            .then(|| Target(get(2), get(3) as i32, get(4)))
    }

    fn decode(bytes: &'a [u8], allow_dormant: bool) -> Result<Self> {
        ensure!((32..=SIZE).contains(&bytes.len()), "bad driver reply size");
        let get = |i: usize| u32::from_le_bytes(bytes[(i * 4)..(i * 4 + 4)].try_into().unwrap());
        ensure!(
            get(0) == 1 && get(6) as usize == bytes.len() - 32,
            "invalid driver protocol"
        );
        let phase = get(1);
        ensure!(
            phase != 0 || (allow_dormant && get(7) == 0 && (get(2) != 0 || get(3) != 0)),
            "no active Sunrise swap chain, HRESULT {:#010x}",
            get(7)
        );
        ensure!(phase <= 6, "unknown driver phase");
        ensure!(
            matches!(phase, 4 | 5) == (get(6) > 0),
            "inconsistent payload"
        );
        Ok(Self {
            phase,
            target: Target(get(2), get(3) as i32, get(4)),
            generation: get(5),
            _text: std::str::from_utf8(&bytes[32..])?,
        })
    }
    #[cfg(any(test, feature = "bench"))]
    pub fn matches(&self, target: Target, generation: u32) -> Result<()> {
        ensure!(
            target == self.target && generation == self.generation,
            "target or benchmark changed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wake_only_accepts_identified_dormant_outputs_without_a_driver_fault() {
        let mut msg = [0u8; 32];
        msg[0] = 1;
        assert!(Reply::for_wake(&msg).is_err());
        msg[8] = 9;
        assert!(Reply::parse(&msg).is_err());
        assert_eq!(Reply::for_wake(&msg).unwrap().phase, 0);
        msg[31] = 128;
        assert!(Reply::for_wake(&msg).is_err());
        msg[31] = 0;
        msg[24] = 1;
        assert!(Reply::for_wake(&msg).is_err());
    }
    #[test]
    fn only_an_identified_lost_chain_is_retryable() {
        let header: Vec<_> = [1u32, 0, 3, 8, 17, 9, 0, 0x887a_0026]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        assert_eq!(Reply::lost_chain(&header), Some(Target(3, 8, 17)));
        assert!(Reply::for_wake(&header).is_err());
        assert!(Reply::parse(&header).is_err());
        for n in 0..header.len() {
            assert!(Reply::lost_chain(&header[..n]).is_none());
        }
        for (i, val) in [(0, 2), (1, 1), (6, 1), (7, 0), (7, 0x887a_0005u32)] {
            let mut bad = header.clone();
            bad[i * 4..][..4].copy_from_slice(&val.to_le_bytes());
            assert!(Reply::lost_chain(&bad).is_none());
        }
        let mut missing = header;
        missing[8..16].fill(0);
        assert!(Reply::lost_chain(&missing).is_none());
    }

    #[test]
    fn reject_truncation_reassignment_and_offline() {
        let mut msg = [0u8; 34];
        msg[0] = 1;
        assert!(Reply::parse(&msg[..32]).is_err());
        msg[4] = 4;
        msg[8] = 3;
        msg[16] = 17;
        msg[20] = 8;
        msg[24] = 2;
        msg[32..].copy_from_slice(b"{}");
        for n in 0..msg.len() {
            assert!(Reply::parse(&msg[..n]).is_err());
        }
        let reply = Reply::parse(&msg).unwrap();
        assert_eq!((reply.phase, reply._text), (4, "{}"));
        assert!(reply.matches(Target(3, 0, 17), 8).is_ok());
        assert!(reply.matches(Target(3, 0, 17), 9).is_err());
        assert!(reply.matches(Target(3, 0, 18), 8).is_err());
        msg[24] = 3;
        assert!(Reply::parse(&msg).is_err());
        msg[24] = 2;
        msg[4] = 2;
        assert!(Reply::parse(&msg).is_err());
    }
}
