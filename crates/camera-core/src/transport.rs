//! Unified PTP transport layer over `UsbTransport` (Linux/macOS/WinUSB) and
//! native Windows `WpdTransport` (zero-Zadig MTP pass-through).

use std::time::Duration;

use crate::error::CameraError;
use crate::ptp::{Container, OP_EOS_GET_EVENT};
use crate::usb::{UsbTransport, CANON_VENDOR_ID};

const RC_DEVICE_BUSY: u16 = 0x2019;

/// Retry an operation when the camera answers PTP Device Busy (`0x2019`).
///
/// Calls `on_busy(delay)` between retries (typically sleeping and polling
/// `EOS_GetEvent` so the camera advances its internal state). Non-`0x2019`
/// errors return immediately without retrying.
pub fn retry_on_busy_with<T>(
    max_attempts: usize,
    delay: Duration,
    mut op: impl FnMut() -> Result<T, CameraError>,
    mut on_busy: impl FnMut(Duration),
) -> Result<T, CameraError> {
    let attempts = max_attempts.max(1);
    let mut attempt = 0usize;
    loop {
        match op() {
            Ok(val) => return Ok(val),
            Err(CameraError::Ptp(RC_DEVICE_BUSY)) if attempt + 1 < attempts => {
                attempt += 1;
                on_busy(delay);
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(windows)]
use crate::wpd::WpdTransport;

/// Active PTP transport backing an open [`crate::Camera`].
pub enum Transport {
    Usb(UsbTransport),
    #[cfg(windows)]
    Wpd(WpdTransport),
}

impl Transport {
    /// Discover and open a single Canon camera.
    ///
    /// On Windows, tries native WPD (`IPortableDevice`, no Zadig required)
    /// first and automatically falls back to `rusb` (`WinUSB`) when no WPD
    /// Canon device is present (for example if the user installed WinUSB).
    pub fn open_canon() -> Result<Self, CameraError> {
        #[cfg(windows)]
        {
            match WpdTransport::open_canon(None) {
                Ok(wpd) => return Ok(Transport::Wpd(wpd)),
                Err(CameraError::NotFound) => {
                    // Camera may be bound to WinUSB (Zadig) rather than WPD; fall back to rusb.
                }
                Err(wpd_err) => {
                    // If WinUSB works despite a WPD open issue, prefer a working connection;
                    // otherwise surface the more informative WPD error.
                    if let Ok(usb) = open_usb_canon(None) {
                        return Ok(Transport::Usb(usb));
                    }
                    return Err(wpd_err);
                }
            }
        }
        open_usb_canon(None).map(Transport::Usb)
    }

    /// Open the Canon camera with a specific USB product ID.
    pub fn open_canon_with_pid(product_id: u16) -> Result<Self, CameraError> {
        #[cfg(windows)]
        {
            match WpdTransport::open_canon(Some(product_id)) {
                Ok(wpd) => return Ok(Transport::Wpd(wpd)),
                Err(CameraError::NotFound) => {}
                Err(wpd_err) => {
                    if let Ok(usb) = open_usb_canon(Some(product_id)) {
                        return Ok(Transport::Usb(usb));
                    }
                    return Err(wpd_err);
                }
            }
        }
        open_usb_canon(Some(product_id)).map(Transport::Usb)
    }

    /// True when the OS driver already owns PTP `OpenSession` / `CloseSession`
    /// lifecycle (Windows WPD). `Camera` skips `OpenSession` on open and
    /// `CloseSession` on drop when this returns `true`.
    pub fn manages_session(&self) -> bool {
        match self {
            Transport::Usb(_) => false,
            #[cfg(windows)]
            Transport::Wpd(_) => true,
        }
    }

    pub fn command(
        &self,
        opcode: u16,
        params: &[u32],
    ) -> Result<(Container, Option<Container>), CameraError> {
        match self {
            Transport::Usb(usb) => usb.command(opcode, params),
            #[cfg(windows)]
            Transport::Wpd(wpd) => wpd.command(opcode, params),
        }
    }

    pub fn command_no_data(&self, opcode: u16, params: &[u32]) -> Result<(), CameraError> {
        match self {
            Transport::Usb(usb) => usb.command_no_data(opcode, params),
            #[cfg(windows)]
            Transport::Wpd(wpd) => wpd.command_no_data(opcode, params),
        }
    }

    pub fn command_with_data(&self, opcode: u16, params: &[u32]) -> Result<Vec<u8>, CameraError> {
        match self {
            Transport::Usb(usb) => usb.command_with_data(opcode, params),
            #[cfg(windows)]
            Transport::Wpd(wpd) => wpd.command_with_data(opcode, params),
        }
    }

    pub fn command_with_data_out(
        &self,
        opcode: u16,
        params: &[u32],
        data: &[u8],
    ) -> Result<(), CameraError> {
        match self {
            Transport::Usb(usb) => usb.command_with_data_out(opcode, params, data),
            #[cfg(windows)]
            Transport::Wpd(wpd) => wpd.command_with_data_out(opcode, params, data),
        }
    }

    /// Run `op`, retrying up to `max_attempts` total on PTP `0x2019` Device Busy
    /// with a `delay` sleep and best-effort `EOS_GetEvent` poll between tries.
    pub fn retry_on_busy<T>(
        &self,
        max_attempts: usize,
        delay: Duration,
        op: impl FnMut() -> Result<T, CameraError>,
    ) -> Result<T, CameraError> {
        retry_on_busy_with(max_attempts, delay, op, |d| {
            std::thread::sleep(d);
            let _ = self.command(OP_EOS_GET_EVENT, &[]);
        })
    }

    pub fn command_no_data_retry_busy(
        &self,
        opcode: u16,
        params: &[u32],
        max_attempts: usize,
        delay: Duration,
    ) -> Result<(), CameraError> {
        self.retry_on_busy(max_attempts, delay, || self.command_no_data(opcode, params))
    }

    pub fn command_with_data_retry_busy(
        &self,
        opcode: u16,
        params: &[u32],
        max_attempts: usize,
        delay: Duration,
    ) -> Result<Vec<u8>, CameraError> {
        self.retry_on_busy(max_attempts, delay, || {
            self.command_with_data(opcode, params)
        })
    }

    pub fn command_with_data_out_retry_busy(
        &self,
        opcode: u16,
        params: &[u32],
        data: &[u8],
        max_attempts: usize,
        delay: Duration,
    ) -> Result<(), CameraError> {
        self.retry_on_busy(max_attempts, delay, || {
            self.command_with_data_out(opcode, params, data)
        })
    }
}

fn open_usb_canon(target_pid: Option<u16>) -> Result<UsbTransport, CameraError> {
    match target_pid {
        Some(pid) => UsbTransport::open(CANON_VENDOR_ID, pid),
        None => {
            let pids = UsbTransport::product_ids_for_vendor(CANON_VENDOR_ID)?;
            match pids.len() {
                0 => Err(CameraError::NotFound),
                1 => UsbTransport::open(CANON_VENDOR_ID, pids[0]),
                _ => Err(CameraError::MultipleDevices(pids)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_on_busy_with_retries_0x2019_and_propagates_other_errors() {
        let mut tries = 0usize;
        let mut busy_callbacks = 0usize;
        let ok = retry_on_busy_with(
            4,
            Duration::from_millis(10),
            || {
                tries += 1;
                if tries < 3 {
                    Err(CameraError::Ptp(RC_DEVICE_BUSY))
                } else {
                    Ok(42usize)
                }
            },
            |_| busy_callbacks += 1,
        )
        .unwrap();
        assert_eq!(ok, 42);
        assert_eq!(tries, 3);
        assert_eq!(busy_callbacks, 2);

        // Exhausting retries returns the last 0x2019 error.
        let mut exhausted_tries = 0usize;
        let err = retry_on_busy_with::<()>(
            3,
            Duration::from_millis(10),
            || {
                exhausted_tries += 1;
                Err(CameraError::Ptp(RC_DEVICE_BUSY))
            },
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, CameraError::Ptp(RC_DEVICE_BUSY)));
        assert_eq!(exhausted_tries, 3);

        // Non-busy errors fail immediately on attempt 1.
        let mut fatal_tries = 0usize;
        let fatal = retry_on_busy_with::<()>(
            5,
            Duration::from_millis(10),
            || {
                fatal_tries += 1;
                Err(CameraError::Usb("No such device".to_string()))
            },
            |_| {},
        )
        .unwrap_err();
        assert!(fatal.is_disconnect());
        assert_eq!(fatal_tries, 1);
    }
}
