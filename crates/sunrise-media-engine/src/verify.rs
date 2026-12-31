//! Optional independent validation of a few warmup pictures. Keep all data
//! in memory and never run a decoder inside the measured interval.
use anyhow::{Context, Result, ensure};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

pub const COUNT: usize = 8;
pub const TAGGED_FRAMES: u32 = 96;

// Sixteen 32x32 cells. Every bit has a complementary cell, so neither
// a uniform image nor a partially cleared strip can stand in for frame 0.
pub fn tag(id: u32) -> u16 {
    let byte = (id as u8) ^ 0xa5;
    u16::from_le_bytes([byte, !byte])
}

pub fn decode(path: &Path, annex_b: &[u8]) -> Result<()> {
    let rows = run_decoder(path, annex_b, &["-f", "framecrc"])?;
    validate_crc(std::str::from_utf8(&rows)?)
}

pub fn decode_tags(path: &Path, annex_b: &[u8], width: u32, height: u32) -> Result<()> {
    // A zero-sized crop fails if FFmpeg decoded a different resolution.
    // A smaller frame could otherwise pass on the top-left tag alone.
    let filter = format!(
        "crop='512*eq(iw,{width})':'32*eq(ih,{height})':0:0,scale=16:1:flags=area,format=gray"
    );
    let cells = run_decoder(
        path,
        annex_b,
        // Raw H.264 has no container time base. Keep the validation muxer
        // from rounding distinct high-rate timestamps to the same tick.
        &[
            "-vf",
            &filter,
            "-enc_time_base",
            "1:1000000",
            "-pix_fmt",
            "gray",
            "-f",
            "rawvideo",
        ],
    )
    .with_context(|| format!("verify {width}x{height} decoded warmup"))?;
    validate_tags(&cells)
}

fn validate_tags(cells: &[u8]) -> Result<()> {
    const {
        assert!(TAGGED_FRAMES <= 256);
    }
    ensure!(
        cells.len() == 16 * TAGGED_FRAMES as usize,
        "expected {TAGGED_FRAMES} complete frame tags, got {} bytes",
        cells.len()
    );
    for (id, row) in cells.chunks_exact(16).enumerate() {
        let expected = tag(id as u32);
        for (bit, &gray) in row.iter().enumerate() {
            let white = expected & (1 << bit) != 0;
            ensure!(
                if white { gray >= 180 } else { gray <= 75 },
                "decoded frame tag mismatch at frame {id}, bit {bit}"
            );
        }
    }
    Ok(())
}

fn run_decoder(path: &Path, annex_b: &[u8], output: &[&str]) -> Result<Vec<u8>> {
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
        ])
        .args(output)
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start warmup decoder")?;
    // Drain the output while feeding input, including on small Windows pipes.
    let mut stdin = child.stdin.take().context("decoder stdin")?;
    let (out, sent) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(annex_b));
        let result = child.wait_with_output();
        (result, writer.join())
    });
    let out = out?;
    ensure!(out.status.success(), "warmup decode failed");
    sent.map_err(|_| anyhow::anyhow!("decoder input thread failed"))??;
    Ok(out.stdout)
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
    fn tags_reject_stale_swapped_truncated_or_ambiguous_frames() {
        let good: Vec<u8> = (0..TAGGED_FRAMES)
            .flat_map(|id| (0..16).map(move |bit| if tag(id) & (1 << bit) != 0 { 230 } else { 18 }))
            .collect();
        validate_tags(&good).unwrap();
        assert!(validate_tags(&good[16..]).is_err());
        assert!(validate_tags(&good[1..]).is_err());
        let mut stale = good.clone();
        stale.copy_within(0..16, 48);
        assert!(validate_tags(&stale).is_err());
        let mut swapped = good.clone();
        swapped[..32].rotate_left(16);
        assert!(validate_tags(&swapped).is_err());
        let mut gray = good;
        gray[117] = 128;
        assert!(validate_tags(&gray).is_err());
    }

    #[test]
    #[ignore = "requires FFMPEG_PATH with libx264"]
    fn decode_tagged_sequence() {
        let exe = std::env::var("FFMPEG_PATH").unwrap();
        let mut encoder = Command::new(&exe)
            .args([
                "-v",
                "error",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "gray",
                "-s",
                "16x1",
                "-framerate",
                "165",
                "-i",
                "pipe:0",
                "-vf",
                "scale=512:32:flags=neighbor",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "h264",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = encoder.stdin.take().unwrap();
        for id in 0..TAGGED_FRAMES {
            let cells: [u8; 16] =
                std::array::from_fn(|bit| if tag(id) & (1 << bit) == 0 { 0 } else { 255 });
            input.write_all(&cells).unwrap();
        }
        drop(input);
        let stream = encoder.wait_with_output().unwrap();
        assert!(stream.status.success());
        decode_tags(Path::new(&exe), &stream.stdout, 512, 32).unwrap();
        assert!(decode_tags(Path::new(&exe), &stream.stdout, 2560, 32).is_err());
        assert!(decode_tags(Path::new(&exe), &stream.stdout, 512, 2160).is_err());
    }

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
