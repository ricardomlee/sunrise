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
    validate_tags(&decode_cells(path, annex_b, width, height, false)?)
}

pub fn channel(id: u32, swatch: usize) -> usize {
    (swatch + id as usize) % 3
}

pub fn decode_pipeline(path: &Path, annex_b: &[u8], width: u32, height: u32) -> Result<()> {
    validate_pipeline(&decode_cells(path, annex_b, width, height, true)?)
}

fn decode_cells(
    path: &Path,
    annex_b: &[u8],
    width: u32,
    height: u32,
    color: bool,
) -> Result<Vec<u8>> {
    // A zero-sized crop fails if FFmpeg decoded a different resolution.
    // A smaller frame could otherwise pass on the top-left tag alone.
    let (h, filters, format) = if color {
        (64, "format=rgb24,scale=16:2:flags=area", "rgb24")
    } else {
        (32, "scale=16:1:flags=area", "gray")
    };
    let filter =
        format!("crop='512*eq(iw,{width})':'{h}*eq(ih,{height})':0:0,{filters},format={format}");
    run_decoder(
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
            format,
            "-f",
            "rawvideo",
        ],
    )
    .with_context(|| format!("verify {width}x{height} decoded warmup"))
}

// Achromatic tags alone cannot detect an inverted UV plane or lost chroma.
// Sample the middle of each 128-pixel patch. Check dominance, not PSNR.
fn validate_pipeline(cells: &[u8]) -> Result<()> {
    const ROW: usize = 16 * 3;
    ensure!(
        cells.len() == TAGGED_FRAMES as usize * ROW * 2,
        "incomplete color warmup"
    );
    let mut tags = Vec::with_capacity(TAGGED_FRAMES as usize * 16);
    for (id, picture) in cells.chunks_exact(ROW * 2).enumerate() {
        tags.extend(picture[..ROW].chunks_exact(3).map(|p| p[1]));
        for patch in 0..3 {
            let start = ROW + (4 * patch + 2) * 3;
            let rgb = &picture[start..start + 3];
            let expected = channel(id as u32, patch);
            ensure!(
                rgb.iter().enumerate().all(|(i, &v)| if i == expected {
                    v >= 155
                } else {
                    v <= 100
                }),
                "decoded color mismatch at frame {id}, swatch {patch}"
            );
        }
    }
    validate_tags(&tags)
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
    fn pattern() -> Vec<u8> {
        let mut bytes = vec![];
        for id in 0..TAGGED_FRAMES {
            for bit in 0..16 {
                bytes.extend_from_slice(&[if tag(id) & (1 << bit) != 0 { 255 } else { 0 }; 3]);
            }
            for i in 0..16 {
                let mut rgb = [0; 3];
                rgb[((id as usize) + i / 4) % 3] = 255;
                bytes.extend_from_slice(&rgb);
            }
        }
        bytes
    }

    #[test]
    fn refuses_missing_stale_or_swapped_chroma_and_corrupt_tags() {
        let original = pattern();
        validate_pipeline(&original).unwrap();
        assert!(validate_pipeline(&original[96..]).is_err());
        for (a, b) in [(54, 56), (96 + 54, 96 + 55)] {
            let mut swapped = original.clone();
            swapped.swap(a, b);
            assert!(validate_pipeline(&swapped).is_err());
        }
        let mut stale = original.clone();
        stale.copy_within(48..96, 144);
        assert!(validate_pipeline(&stale).is_err());
        let mut gray = original.clone();
        gray[48..96].fill(120);
        assert!(validate_pipeline(&gray).is_err());
        let mut bad = original;
        bad[1] ^= 255;
        assert!(validate_pipeline(&bad).is_err());
    }

    #[test]
    #[ignore = "requires FFMPEG_PATH with libx264"]
    fn check_pipeline_chroma_with_ffmpeg() {
        let exe = std::env::var("FFMPEG_PATH").unwrap();
        let mut encoder = Command::new(&exe)
            .args([
                "-v",
                "error",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-s",
                "16x2",
                "-framerate",
                "240",
                "-i",
                "pipe:0",
                "-vf",
                "scale=512:64:flags=neighbor,format=yuv420p",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-f",
                "h264",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = encoder.stdin.take().unwrap();
        let writer = std::thread::spawn(move || stdin.write_all(&pattern()));
        let stream = encoder.wait_with_output().unwrap();
        writer.join().unwrap().unwrap();
        assert!(stream.status.success());
        decode_pipeline(Path::new(&exe), &stream.stdout, 512, 64).unwrap();
        assert!(decode_pipeline(Path::new(&exe), &stream.stdout, 512, 128).is_err());
    }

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
