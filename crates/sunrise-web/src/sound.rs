//! Separate system and game render paths. No microphone. The bounded queue prevents a
//! slow socket from accumulating seconds of old audio on the capture thread.
use anyhow::Result;
use axum::body::Bytes;
use tokio::sync::mpsc;

#[cfg(any(test, all(windows, feature = "wasapi")))]
fn encode(samples: &[f32]) -> Bytes {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        let value = (sample.clamp(-1., 1.) * 32767.).round() as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.into()
}

#[cfg(all(windows, feature = "wasapi"))]
pub fn start() -> Result<mpsc::Receiver<Bytes>> {
    use crate::media::{PcmAudioCapture, WasapiLoopbackCapture};
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let (tx, rx) = mpsc::channel(3);
    thread::Builder::new()
        .name("sunrise-speakers".into())
        .spawn(move || {
            let capture = || -> Result<()> {
                let mut source = WasapiLoopbackCapture::new()?;
                let mut next = Instant::now();
                while !tx.is_closed() {
                    let frame = source.next_frame()?;
                    let bytes = encode(&frame.samples);
                    // During silence WASAPI can return less often than 50 Hz.
                    // Always pace queued frames after a gap.
                    let _ = tx.try_send(bytes);
                    next = (next + Duration::from_millis(20)).max(Instant::now());
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                }
                Ok(())
            };
            if let Err(e) = capture() {
                tracing::warn!("speaker capture ended: {e:#}");
            }
        })?;
    Ok(rx)
}

#[cfg(not(all(windows, feature = "wasapi")))]
pub fn start() -> Result<mpsc::Receiver<Bytes>> {
    anyhow::bail!("speaker capture unavailable")
}

#[cfg(not(all(windows, feature = "native-nvenc")))]
pub fn game() -> Result<mpsc::Receiver<Bytes>> {
    anyhow::bail!("game capture requires the pinned Windows game worker")
}

#[cfg(all(windows, feature = "native-nvenc"))]
pub fn game() -> Result<mpsc::Receiver<Bytes>> {
    let (pid, window) = crate::vdd::split::game_target(false)?;
    let (tx, rx) = mpsc::channel(3);
    std::thread::Builder::new()
        .name("sunrise-game-audio".into())
        .spawn(move || {
            let result = wasapi_loopback::initialize_mta()
                .ok()
                .map_err(anyhow::Error::from)
                .and_then(|_| {
                    let result = stream_game(pid, window, tx);
                    wasapi_loopback::deinitialize();
                    result
                });
            if let Err(e) = result {
                tracing::warn!("game audio unavailable: {e:#}");
            }
        })?;
    Ok(rx)
}

#[cfg(all(windows, feature = "native-nvenc"))]
fn stream_game(pid: u32, window: isize, tx: mpsc::Sender<Bytes>) -> Result<()> {
    use std::time::{Duration, Instant};
    use wasapi_loopback::{AudioClient, Direction, SampleType, StreamMode, WaveFormat};
    // Include only the operator-selected game and its children. Failure never
    // falls back to a system endpoint, even if the game has no active sound.
    let mut client = AudioClient::new_application_loopback_client(pid, true)?;
    let format = WaveFormat::new(16, 16, &SampleType::Int, 48_000, 2, None);
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 0,
    };
    client.initialize_client(&format, &Direction::Capture, &mode)?;
    let event = client.set_get_eventhandle()?;
    let stream = client.get_audiocaptureclient()?;
    client.start_stream()?;
    let mut check = Instant::now();
    const FRAME: usize = 480 * 4; // 10 ms, signed stereo PCM
    let mut packet = Vec::with_capacity(FRAME);
    let mut data = vec![0u8; 25 * FRAME]; // cap a single WASAPI read at 250 ms
    while !tx.is_closed() {
        let _ = event.wait_for_event(80);
        if Instant::now() >= check {
            crate::vdd::split::verify_game_window(window)?;
            check = Instant::now() + Duration::from_millis(100);
        }
        while !tx.is_closed() && stream.get_next_packet_size()?.unwrap_or(0) > 0 {
            let (frames, info) = stream.read_from_device(&mut data)?;
            if frames == 0 {
                break;
            }
            if info.flags.data_discontinuity {
                packet.clear();
            }
            let mut chunk = &mut data[..frames as usize * 4];
            if info.flags.silent {
                chunk.fill(0);
            }
            while !chunk.is_empty() {
                let (slice, rest) = chunk.split_at_mut((FRAME - packet.len()).min(chunk.len()));
                packet.extend_from_slice(slice);
                if packet.len() == FRAME {
                    let _ = tx.try_send(Bytes::copy_from_slice(&packet));
                    packet.clear();
                }
                chunk = rest;
            }
        }
    }
    client.stop_stream()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stereo_pcm_clips_without_wrapping() {
        assert_eq!(
            &encode(&[-2., 2., 0., f32::NAN])[..],
            &[1, 128, 255, 127, 0, 0, 0, 0]
        );
        assert_eq!(encode(&[0.; 960 * 2]).len(), 3840);
    }
}
