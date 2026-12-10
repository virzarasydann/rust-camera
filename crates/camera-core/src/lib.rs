/// Camera control core for the Canon EOS 3000D.
///
/// Pure Rust, no libgphoto2, no EDSDK. USB and PTP support lands in Task 2.
///
/// PID handling: the 3000D product ID is TO-VERIFY (Task 0 Q1) and is
/// NOT hard-coded anywhere in this crate. `Camera::open()` discovers
/// the single Canon device on USB; `Camera::open_with_pid(pid)` opens
/// a caller-supplied PID, for example one read from `lsusb`.
pub mod camera;
pub mod error;
pub mod liveview;
pub mod ptp;
pub mod transport;
pub mod usb;
pub mod wpd;

pub use camera::{Camera, CameraBackend, CaptureResult, CapturedImage};
pub use error::CameraError;
pub use ptp::DeviceInfo;
pub use usb::{release_macos_camera_daemons, CANON_VENDOR_ID};

pub fn version() -> &'static str {
    "0.1.0"
}
