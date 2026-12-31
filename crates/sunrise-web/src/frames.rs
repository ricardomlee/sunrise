//! HTTP fallback. Each message is exactly one Annex B access unit.
//! Header: u32 length, u8 IDR, 3 bytes from SPS (AVC codec), u64 time in us. Little endian.
use crate::video::{Feed, Stream};
use anyhow::{Context, Result, ensure};
use axum::body::{Body, Bytes};
use std::{
    convert::Infallible,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

fn frame_bytes(data: Vec<u8>, timestamp: u64) -> Result<Bytes> {
    ensure!(
        (1..=16 * 1024 * 1024).contains(&data.len()),
        "invalid frame size"
    );
    let mut codec = [0; 3];
    let mut key = false;
    for (i, slice) in data.windows(4).enumerate() {
        if slice[..3] != [0, 0, 1] {
            continue;
        }
        match slice[3] & 0x1f {
            7 => codec.copy_from_slice(data.get(i + 4..i + 7).context("truncated SPS")?),
            5 => {
                key = true;
                break;
            }
            1 => break,
            _ => {}
        }
    }
    let mut bytes = Vec::with_capacity(16 + data.len());
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.push(key.into());
    bytes.extend_from_slice(&codec);
    bytes.extend_from_slice(&timestamp.to_le_bytes());
    bytes.extend_from_slice(&data);
    Ok(bytes.into())
}

pub fn pipe() -> (mpsc::Sender<Bytes>, Body) {
    let (tx, rx) = mpsc::channel(1);
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        let bytes = rx.recv().await?;
        Some((Ok::<_, Infallible>(bytes), rx))
    });
    (tx, Body::from_stream(stream))
}

// A zero length announces a terminal event, never H.264. Only send a
// category to the authenticated viewer. OS errors and file paths stay local.
#[derive(Clone, Copy)]
#[repr(u8)]
enum Stage {
    Teardown = 1,
    FirstFrame,
    Capture,
    Format,
    Timeout,
    Backpressure,
    Disconnected,
    DisplayUnavailable,
    ManagedUnavailable,
}
fn terminal(stage: Stage) -> Bytes {
    let mut header = [0; 16];
    header[4] = stage as u8;
    Bytes::copy_from_slice(&header)
}

pub async fn run(source: Stream, tx: mpsc::Sender<Bytes>) -> Result<()> {
    let mut stage = Stage::Teardown;
    let result = send_frames(source.clone(), &tx, &mut stage).await;
    if result.is_err() {
        if source.source.disconnected() {
            stage = Stage::Disconnected;
        } else if source
            .stats
            .display_error
            .load(std::sync::atomic::Ordering::Acquire)
        {
            stage = Stage::ManagedUnavailable;
        } else if source.source.verify_display().is_err() {
            stage = Stage::DisplayUnavailable;
        }
        let _ = tx
            .send_timeout(terminal(stage), Duration::from_millis(250))
            .await;
    }
    result
}

async fn send_frames(source: Stream, tx: &mpsc::Sender<Bytes>, stage: &mut Stage) -> Result<()> {
    let mut feed = Feed::start(source.clone()).await?;
    let start = Instant::now();
    let mut first = true;
    loop {
        *stage = Stage::Timeout;
        let next = tokio::select! {
            _=tx.closed()=>break,
            frame=tokio::time::timeout(Duration::from_secs(12),feed.frames.recv())=>frame?,
        };
        *stage = if first {
            Stage::FirstFrame
        } else {
            Stage::Capture
        };
        let frame = next.context("video worker stopped")??;
        *stage = Stage::Format;
        let stamp = start.elapsed().as_micros() as u64;
        source.stats.meter.record(frame.timing, frame.ready, stamp);
        let packet = frame_bytes(frame.data, stamp)?;
        if first {
            ensure!(
                packet[4] == 1 && packet[5] != 0,
                "first video frame needs SPS and IDR"
            );
            first = false;
        }
        *stage = Stage::Backpressure;
        match tx.send_timeout(packet, Duration::from_secs(5)).await {
            Ok(()) => {
                if let Some(log) = &source.stats.trial {
                    log.submitted();
                }
            }
            Err(mpsc::error::SendTimeoutError::Closed(_)) => break,
            Err(mpsc::error::SendTimeoutError::Timeout(_)) => {
                anyhow::bail!("viewer did not drain video data")
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_message_contains_no_host_details() {
        assert_eq!(terminal(Stage::Disconnected)[4], 7);
        assert_eq!(terminal(Stage::DisplayUnavailable)[4], 8);
        assert_eq!(terminal(Stage::ManagedUnavailable)[4], 9);
        let msg = terminal(Stage::FirstFrame);
        assert_eq!(msg.len(), 16);
        assert_eq!(&msg[..5], &[0, 0, 0, 0, 2]);
        assert!(msg[5..].iter().all(|v| *v == 0));
    }
    #[test]
    fn prefix_is_independent_of_network_chunking() {
        let data = vec![
            0, 0, 0, 1, 0x67, 0x42, 0xe0, 31, 0, 0, 1, 0x68, 42, 0, 0, 1, 0x65, 0x88,
        ];
        let result = frame_bytes(data.clone(), 777).unwrap();
        assert_eq!(&result[..8], &[18, 0, 0, 0, 1, 0x42, 0xe0, 31]);
        assert_eq!(&result[8..16], &777u64.to_le_bytes());
        assert_eq!(&result[16..], &data);
        assert!(frame_bytes(vec![0, 0, 1, 0x67], 0).is_err());
        assert_eq!(frame_bytes(vec![0, 0, 1, 0x41, 1], 50).unwrap()[4], 0);
    }
}
