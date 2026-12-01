//! Task 2 tests: opening a USB device and starting a PTP session.
//!
//! The first test is the brief's test verbatim. It assumes no Canon
//! camera is attached to the machine running it, so it is #[ignore]d
//! in the default suite: it would fail spuriously on the hardware
//! machine it is meant to verify. Run it explicitly, with no camera
//! attached, with `cargo test -p camera-core --test usb_open -- --ignored`.
//! The second test is deterministic regardless of hardware: PID 0xFFFF
//! does not exist, so opening it must fail with NotFound.

use camera_core::{Camera, CameraError};

#[test]
#[ignore]
fn open_returns_error_when_no_camera() {
    let result = Camera::open();
    assert!(result.is_err());
}

#[test]
fn open_with_pid_unknown_returns_not_found() {
    let result = Camera::open_with_pid(0xFFFF);
    assert!(matches!(result, Err(CameraError::NotFound)));
}

#[test]
fn not_found_error_names_canon_vendor() {
    match Camera::open_with_pid(0xFFFF) {
        Err(err) => assert!(err.to_string().contains("04a9"), "{err}"),
        Ok(_) => panic!("opening PID 0xFFFF should fail"),
    }
}
