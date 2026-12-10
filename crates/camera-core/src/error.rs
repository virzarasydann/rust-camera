//! Error type for camera control.
//!
//! No error variant carries a guessed PID or a fabricated camera fact.
//! `Claimed` always carries the Windows Zadig hint required by the plan.

use std::fmt;

/// Errors from opening a camera or talking PTP to it.
#[derive(Debug)]
pub enum CameraError {
    /// No device with Canon VID 0x04a9 was found on USB.
    NotFound,
    /// More than one Canon device was found; the caller must pick a PID.
    /// Holds the product IDs seen, so the caller can choose one.
    MultipleDevices(Vec<u16>),
    /// Another driver holds the device (for example the Canon driver on
    /// Windows, or a kernel driver on Linux).
    Claimed(String),
    /// A USB transport error from rusb.
    Usb(String),
    /// The camera answered a PTP command with a non-OK response code.
    Ptp(u16),
    /// A PTP container or dataset did not parse as expected.
    Protocol(String),
}

impl CameraError {
    /// True when this error means the USB device went away (or was
    /// never there): the host should drop its handle, re-enumerate
    /// USB, and reopen rather than keep failing on the stale handle.
    /// Covers `NotFound` and the rusb errors for a vanished device.
    /// rusb's messages are the only signal available at this level:
    /// `NoDevice` displays as "No such device", `Timeout` as
    /// "Operation timed out", and `Io` as "Input/Output Error"
    /// (all three seen when the 3000D's cable is bumped or the
    /// device is deauthorized and the camera re-enumerates with a
    /// new device number). A missed classification only means no
    /// reconnect is attempted (the safe fallback). A PTP response
    /// code, a protocol error, or a `Claimed` device is NOT a
    /// disconnect: the device answered, or another driver holds
    /// it, so reopening would not help.
    pub fn is_disconnect(&self) -> bool {
        match self {
            CameraError::NotFound => true,
            CameraError::Usb(detail) => {
                detail.contains("No such device")
                    || detail.contains("Operation timed out")
                    || detail.contains("Input/Output Error")
            }
            _ => false,
        }
    }
}

impl fmt::Display for CameraError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CameraError::NotFound => write!(
                f,
                "no Canon camera found on USB (vendor 04a9); \
                 connect the camera via USB Mini-B and check with lsusb"
            ),
            CameraError::MultipleDevices(pids) => write!(
                f,
                "multiple Canon devices found on USB (product IDs: {}); \
                 call Camera::open_with_pid with the PID from lsusb",
                pids.iter()
                    .map(|p| format!("{p:04x}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            CameraError::Claimed(detail) => {
                if cfg!(target_os = "macos") {
                    write!(
                        f,
                        "camera is claimed by another process: {detail}. \
                         On macOS, close Photos, Image Capture, or Canon EOS Utility \
                         and click Release macOS Camera (or run `killall -9 ptpcamerad mscamerad-xpc icdd`)"
                    )
                } else {
                    write!(
                        f,
                        "camera is claimed by another driver: {detail}. \
                         On Windows, install the WinUSB driver for the camera \
                         with Zadig and retry"
                    )
                }
            }
            CameraError::Usb(detail) => write!(f, "USB error: {detail}"),
            CameraError::Ptp(code) => {
                write!(f, "camera returned PTP response code 0x{code:04X}")
            }
            CameraError::Protocol(detail) => {
                write!(f, "PTP protocol error: {detail}")
            }
        }
    }
}

impl std::error::Error for CameraError {}

impl From<rusb::Error> for CameraError {
    fn from(err: rusb::Error) -> Self {
        match err {
            rusb::Error::Access | rusb::Error::Busy => {
                CameraError::Claimed(err.to_string())
            }
            rusb::Error::NotFound => CameraError::NotFound,
            other => CameraError::Usb(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_disconnect_not_found() {
        assert!(CameraError::NotFound.is_disconnect());
    }

    #[test]
    fn is_disconnect_usb_no_such_device() {
        // rusb::Error::NoDevice displays as "No such device".
        assert!(CameraError::Usb("No such device".to_string()).is_disconnect());
    }

    #[test]
    fn is_disconnect_usb_operation_timed_out() {
        // rusb::Error::Timeout displays as "Operation timed out".
        assert!(
            CameraError::Usb("Operation timed out".to_string()).is_disconnect()
        );
    }

    #[test]
    fn is_disconnect_usb_input_output_error() {
        // rusb::Error::Io displays as "Input/Output Error".
        // Seen when the device is deauthorized mid-session.
        assert!(
            CameraError::Usb("Input/Output Error".to_string()).is_disconnect()
        );
    }

    #[test]
    fn is_disconnect_rejects_other_errors() {
        // The device answered, or another driver holds it: reopening
        // would not help, so these must not trigger a reconnect.
        assert!(!CameraError::Ptp(0x2001).is_disconnect());
        assert!(!CameraError::Ptp(0x2019).is_disconnect());
        assert!(!CameraError::Protocol("bad container".to_string()).is_disconnect());
        assert!(!CameraError::Claimed("busy".to_string()).is_disconnect());
        assert!(!CameraError::MultipleDevices(vec![0x32d9]).is_disconnect());
        assert!(!CameraError::Usb("Input/output error".to_string()).is_disconnect());
        assert!(!CameraError::Usb(
            "Access denied (insufficient permissions)".to_string()
        )
        .is_disconnect());
    }
}
