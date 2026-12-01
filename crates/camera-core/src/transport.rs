//! Unified PTP transport layer over `UsbTransport` (Linux/macOS/WinUSB) and
//! native Windows `WpdTransport` (zero-Zadig MTP pass-through).

use crate::error::CameraError;
use crate::ptp::Container;
use crate::usb::{UsbTransport, CANON_VENDOR_ID};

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
