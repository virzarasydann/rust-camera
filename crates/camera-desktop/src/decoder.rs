//! Background JPEG decoder for the desktop Live View preview and capture thumbnails.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use camera_server::coordinator::LiveSubscription;

const RECV_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const CLOSED_SLEEP_SLICE: Duration = Duration::from_millis(20);

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decode raw JPEG bytes into tightly packed RGBA8 pixels.
pub fn decode_jpeg_bytes(seq: u64, jpeg: &[u8]) -> Result<DecodedFrame, String> {
    let img = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)
        .map_err(|err| format!("failed to decode JPEG frame: {err}"))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(DecodedFrame {
        seq,
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

/// Decode a still JPEG file and downscale it on the caller's thread for thumbnail display.
pub fn decode_thumbnail_bytes(
    seq: u64,
    jpeg: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<DecodedFrame, String> {
    let img = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)
        .map_err(|err| format!("failed to decode capture thumbnail: {err}"))?;
    let thumb = img.thumbnail(max_width.max(1), max_height.max(1));
    let rgba = thumb.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(DecodedFrame {
        seq,
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

/// Background worker decoding Live View JPEG frames with O(1) latest-frame retention.
pub struct PreviewDecoder {
    stop_flag: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<DecodedFrame>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl PreviewDecoder {
    pub fn start(mut sub: LiveSubscription, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new(None));

        let stop_clone = Arc::clone(&stop_flag);
        let latest_clone = Arc::clone(&latest);

        let worker = std::thread::Builder::new()
            .name("preview-decoder".to_string())
            .spawn(move || {
                while !stop_clone.load(Ordering::SeqCst) {
                    let started = Instant::now();
                    let Some(frame) = sub.recv_blocking(RECV_POLL_TIMEOUT) else {
                        if !stop_clone.load(Ordering::SeqCst)
                            && started.elapsed() < RECV_POLL_TIMEOUT / 2
                        {
                            std::thread::sleep(CLOSED_SLEEP_SLICE);
                        }
                        continue;
                    };

                    if stop_clone.load(Ordering::SeqCst) {
                        break;
                    }

                    if let Ok(decoded) = decode_jpeg_bytes(frame.seq, &frame.jpeg) {
                        {
                            let mut guard =
                                latest_clone.lock().unwrap_or_else(|e| e.into_inner());
                            *guard = Some(decoded);
                        }
                        repaint();
                    }
                }
            })
            .ok();

        Self {
            stop_flag,
            latest,
            worker,
        }
    }

    pub fn take_latest(&self) -> Option<DecodedFrame> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PreviewDecoder {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn decode_jpeg_bytes_returns_rgba_dimensions_and_rejects_corrupt() {
        let img = image::RgbImage::from_fn(4, 3, |x, y| {
            image::Rgb([(x * 60) as u8, (y * 80) as u8, 128])
        });
        let mut jpeg_bytes = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut jpeg_bytes), image::ImageFormat::Jpeg)
            .expect("encode valid test JPEG");

        let decoded = decode_jpeg_bytes(42, &jpeg_bytes).expect("decode valid JPEG");
        assert_eq!(decoded.seq, 42);
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 3);
        assert_eq!(decoded.rgba.len(), 4 * 3 * 4);

        let err = decode_jpeg_bytes(43, b"not a valid jpeg payload")
            .expect_err("corrupt payload must fail cleanly");
        assert!(!err.is_empty());
    }
}
