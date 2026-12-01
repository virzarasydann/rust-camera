//! Task 4 tests: Live View MJPEG frames.
//!
//! The brief's test is `live_view_frame_is_jpeg` verbatim. It needs
//! a real Canon EOS 3000D attached, dial in a photo mode, Wi-Fi off.
//! It is #[ignore]d in the default suite: on a machine with no camera
//! it would fail spuriously, and on the hardware machine it is the
//! test that proves live view works. Run it explicitly on the laptop
//! with the camera connected:
//! `cargo test -p camera-core --test liveview -- --ignored`
//! If no camera is attached when it runs, it returns early (skip)
//! instead of failing, and says so on stderr.
//!
//! The loop-rate test measures 5 frames after the first warm-up
//! frame and expects at least 5 frames per second, per the brief.
//! The rate is a hardware measurement, not an assumption: if the
//! camera is slower, this test records the real rate on stderr
//! instead of passing silently.
//!
//! The other tests in this file are deterministic and need no camera:
//! they cover `extract_jpeg_frame`, which pulls the JPEG out of a
//! GetViewFinderData payload. Frame size is read from the JPEG SOF
//! marker in the actual frame data, never assumed: no test here
//! uses 1056x704, the Task 0 analogy figure, as a fixture size.

use std::time::{Duration, Instant};

use camera_core::liveview::extract_jpeg_frame;
use camera_core::ptp::parse_jpeg_dimensions;
use camera_core::Camera;

#[test]
#[ignore]
fn live_view_frame_is_jpeg() {
    let camera = match Camera::open() {
        Ok(camera) => camera,
        Err(err) => {
            eprintln!("SKIP live_view_frame_is_jpeg: no camera: {err}");
            return;
        }
    };
    let frame = camera.live_view_frame().unwrap();
    assert_eq!(&frame[0..2], &[0xFF, 0xD8]);
}

#[test]
#[ignore]
fn live_view_loop_rate() {
    let camera = match Camera::open() {
        Ok(camera) => camera,
        Err(err) => {
            eprintln!("SKIP live_view_loop_rate: no camera: {err}");
            return;
        }
    };
    // First frame warms up live view (start + NotReady retries).
    let _first = camera.live_view_frame().unwrap();
    let start = Instant::now();
    for _ in 0..5 {
        let frame = camera.live_view_frame().unwrap();
        assert_eq!(&frame[0..2], &[0xFF, 0xD8]);
    }
    let elapsed = start.elapsed();
    eprintln!(
        "live view loop: 5 frames in {:?} ({:.1} fps)",
        elapsed,
        5.0 / elapsed.as_secs_f64()
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "live view slower than 5 fps: 5 frames took {elapsed:?}"
    );
}

/// Q7 (Task 4): measure the Live View frame rate over 10 s.
/// This is a measurement, not a rate assertion: it reports the
/// real fps on stderr and only fails if the camera produces
/// fewer than 1 frame per second (nothing streaming at all).
/// Run it alone, by name, so it does not share the camera with
/// the other ignored hardware tests in this file:
/// `cargo test -p camera-core --test liveview live_view_fps_10s -- --ignored`
#[test]
#[ignore]
fn live_view_fps_10s() {
    let camera = match Camera::open() {
        Ok(camera) => camera,
        Err(err) => {
            eprintln!("SKIP live_view_fps_10s: no camera: {err}");
            return;
        }
    };
    // Warm-up: first frame starts live view (NotReady retries).
    let first = camera.live_view_frame().unwrap();
    let (width, height) = parse_jpeg_dimensions(&first).unwrap();
    eprintln!("live view fps: first frame {width}x{height}");
    let start = Instant::now();
    let mut frames = 0usize;
    while start.elapsed() < Duration::from_secs(10) {
        let frame = camera.live_view_frame().unwrap();
        assert_eq!(&frame[0..2], &[0xFF, 0xD8]);
        frames += 1;
    }
    let elapsed = start.elapsed();
    eprintln!(
        "live view fps: {frames} frames in {:?} ({:.2} fps)",
        elapsed,
        frames as f64 / elapsed.as_secs_f64()
    );
    assert!(
        frames >= 10,
        "live view slower than 1 fps: {frames} frames in {elapsed:?}"
    );
}

/// Minimal JPEG: SOI, APP0, SOF0 with height 480, width 640, EOI.
/// The size is a fixture only; production code never assumes it.
fn minimal_jpeg() -> Vec<u8> {
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    jpeg.extend_from_slice(b"JFIF\0");
    jpeg.extend_from_slice(&[0u8; 9]);
    jpeg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    jpeg.extend_from_slice(&480u16.to_be_bytes());
    jpeg.extend_from_slice(&640u16.to_be_bytes());
    jpeg.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

#[test]
fn extract_frame_from_bare_jpeg() {
    let jpeg = minimal_jpeg();
    let frame = extract_jpeg_frame(&jpeg).unwrap();
    assert_eq!(frame, jpeg);
    assert_eq!(parse_jpeg_dimensions(&frame).unwrap(), (640, 480));
}

#[test]
fn extract_frame_skips_header_prefix() {
    // Some EOS payloads carry a small header before the JPEG.
    // The frame starts at the SOI marker, wherever it sits.
    let mut payload = vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
    let jpeg = minimal_jpeg();
    payload.extend_from_slice(&jpeg);
    let frame = extract_jpeg_frame(&payload).unwrap();
    assert_eq!(frame, jpeg);
    assert_eq!(parse_jpeg_dimensions(&frame).unwrap(), (640, 480));
}

#[test]
fn extract_frame_drops_trailing_bytes() {
    // Bytes after the EOI marker are not part of the frame.
    let mut payload = minimal_jpeg();
    payload.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
    let frame = extract_jpeg_frame(&payload).unwrap();
    assert_eq!(frame, minimal_jpeg());
}

#[test]
fn extract_frame_rejects_no_soi() {
    assert!(extract_jpeg_frame(b"not a jpeg payload").is_err());
}

#[test]
fn extract_frame_rejects_truncated_jpeg() {
    // SOI present but no EOI: a frame cut short must fail, not be
    // returned as a complete frame.
    let truncated = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    assert!(extract_jpeg_frame(&truncated).is_err());
}
