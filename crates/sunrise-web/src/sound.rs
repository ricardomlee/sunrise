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
