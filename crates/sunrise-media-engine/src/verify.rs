//! Optional independent validation of a few warmup pictures. Keep all data
//! in memory and never run a decoder inside the measured interval.
use anyhow::{Context, Result, ensure};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

pub const COUNT: usize = 8;

pub fn decode(path: &Path, annex_b: &[u8]) -> Result<()> {
    ensure!(path.is_absolute(), "provide an absolute path to FFmpeg");
    let mut child = Command::new(path)
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-xerror",
            "-err_detect",
            "explode",
            "-threads",
            "1",
            "-protocol_whitelist",
            "pipe",
            "-f",
            "h264",
            "-i",
            "pipe:0",
            "-map",
            "0:v:0",
            "-an",
            "-fps_mode",
            "passthrough",
            "-threads",
            "1",
            "-f",
            "framecrc",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start warmup decoder")?;
    // Only eight framecrc rows are returned. Close stdin before waiting.
    let sent = child
        .stdin
        .take()
        .context("decoder stdin")?
        .write_all(annex_b);
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "warmup decode failed");
    sent?;
    validate_crc(std::str::from_utf8(&out.stdout)?)
}

fn validate_crc(text: &str) -> Result<()> {
    let mut first = None;
    let mut changed = false;
    let mut count = 0;
    for line in text
        .lines()
        .filter(|s| !s.starts_with('#') && !s.trim().is_empty())
    {
        let crc = line
            .split(',')
            .nth(5)
            .context("missing frame checksum")?
            .trim();
        let value = u32::from_str_radix(crc.trim_start_matches("0x"), 16)?;
        changed |= *first.get_or_insert(value) != value;
        count += 1;
    }
    ensure!(count == COUNT, "decoded {count} of {COUNT} warmup pictures");
    ensure!(changed, "all decoded warmup pictures are identical");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_missing_and_frozen_frames() {
        let mut crc = "0,0,0,1,100,0xAABBCCDD\n".repeat(COUNT - 1);
        assert!(validate_crc(&crc).is_err());
        assert!(validate_crc(&(crc.clone() + "0,7,7,1,100,0xAABBCCDD\n")).is_err());
        crc.push_str("0,7,7,1,100,0xFF123456\r\n");
        validate_crc(&crc).unwrap();
    }
    #[test]
    #[ignore = "requires FFMPEG_PATH and SUNRISE_WARMUP_8 containing eight Annex B frames"]
    fn decode_warmup() {
        let ffmpeg = std::env::var("FFMPEG_PATH").unwrap();
        let path = std::env::var("SUNRISE_WARMUP_8").unwrap();
        decode(Path::new(&ffmpeg), &std::fs::read(path).unwrap()).unwrap();
        assert!(decode(Path::new(&ffmpeg), &[0; 20]).is_err());
    }
}
