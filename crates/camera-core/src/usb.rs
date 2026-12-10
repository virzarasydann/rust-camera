//! USB transport for PTP, built on rusb.
//!
//! Endpoints are discovered from the device's interface descriptors,
//! never hard-coded: bulk IN, bulk OUT, and (if present) interrupt IN.
//! The interrupt IN endpoint is discovered but NOT armed by this
//! transport: fix round 6 (2026-11-30) added a reader thread arming
//! it for the whole session, run 10 still produced no photo, so fix
//! round 7 removed the arming again. libgphoto2 keeps async
//! interrupt transfers armed for the whole session (its debug log
//! cancels 3 of them at close). The PTP interface is the one with
//! class 6 (Imaging), subclass 1 (Still Image Capture), protocol 1
//! (PTP); interface 0 is the fallback if no descriptor matches.

use std::cell::Cell;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rusb::UsbContext;

use crate::error::CameraError;
use crate::ptp::{
    encode_command, encode_data_container, parse_container, Container,
    CONTAINER_DATA, CONTAINER_RESPONSE, RC_OK,
};

/// Canon vendor ID. Verified in the Task 0 research doc.
/// No product ID is hard-coded here: the PID is TO-VERIFY (Task 0 Q1)
///
/// and is discovered at runtime or supplied by the caller.
pub const CANON_VENDOR_ID: u16 = 0x04a9;

/// Timeout for a single PTP command / bulk transfer.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10);

/// Initial bulk IN read size matching libgphoto2 (usbmon, run 17):
/// small containers fit in one read, and larger containers reveal their
/// 12-byte PTP header length so subsequent reads scale up to 512 KiB.
const INITIAL_READ_BUFFER_SIZE: usize = 1024;
/// Maximum bulk IN read chunk once a container's declared length is known,
/// matching libgphoto2's 512 KiB transfers in usbmon-gphoto2.txt.
const MAX_BULK_READ_SIZE: usize = 524_288;
/// USB 2.0 High-Speed bulk max packet size; keeping reads >= 512 bytes
/// aligned to 512 avoids USB Overflow errors on non-final packets.
const USB_PACKET_SIZE: usize = 512;

#[cfg(any(target_os = "macos", test))]
const MACOS_PTP_DAEMONS: &[&str] = &["ptpcamerad", "PTPCamera", "mscamerad-xpc"];
#[cfg(any(target_os = "macos", test))]
const MACOS_ICDD_DAEMONS: &[&str] = &["icdd", "ptpcamerad", "PTPCamera", "mscamerad-xpc"];
#[cfg(any(target_os = "macos", test))]
const MACOS_STAGE1_RETRY_DELAYS: &[Duration] = &[
    Duration::from_millis(60),
    Duration::from_millis(140),
    Duration::from_millis(250),
];
#[cfg(any(target_os = "macos", test))]
const MACOS_STAGE2_RETRY_DELAYS: &[Duration] = &[
    Duration::from_millis(80),
    Duration::from_millis(180),
    Duration::from_millis(300),
];
#[cfg(any(target_os = "macos", test))]
const MACOS_AUTO_RELEASE_COOLDOWN: Duration = Duration::from_secs(10);

static LAST_MACOS_AUTO_RELEASE: Mutex<Option<Instant>> = Mutex::new(None);

fn reset_macos_auto_release_cooldown() {
    let mut guard = LAST_MACOS_AUTO_RELEASE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}

#[cfg(any(target_os = "macos", test))]
fn try_begin_macos_auto_release(now: Instant, cooldown: Duration) -> bool {
    let mut guard = LAST_MACOS_AUTO_RELEASE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(prev) = *guard {
        if now.saturating_duration_since(prev) < cooldown {
            return false;
        }
    }
    *guard = Some(now);
    true
}

#[cfg(target_os = "macos")]
fn terminate_macos_daemons(names: &[&str]) -> bool {
    let mut signaled = false;
    for &name in names {
        let ok = std::process::Command::new("/usr/bin/killall")
            .args(["-9", name])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        signaled |= ok;
    }
    signaled
}

#[cfg(any(target_os = "macos", test))]
fn open_with_release_policy<T>(
    stage1_delays: &[Duration],
    stage2_delays: &[Duration],
    mut open_once: impl FnMut() -> Result<T, CameraError>,
    mut try_begin_release: impl FnMut() -> bool,
    mut clear_cooldown: impl FnMut(),
    mut release_daemons: impl FnMut(&[&str]) -> bool,
    mut sleep: impl FnMut(Duration),
) -> Result<T, CameraError> {
    let first_err = match open_once() {
        Ok(val) => {
            clear_cooldown();
            return Ok(val);
        }
        Err(CameraError::NotFound) => {
            clear_cooldown();
            return Err(CameraError::NotFound);
        }
        Err(err @ CameraError::Claimed(_)) => err,
        Err(err) => return Err(err),
    };

    if !try_begin_release() {
        return Err(first_err);
    }

    let mut last_err = first_err;
    let stages: [(&[&str], &[Duration]); 2] = [
        (MACOS_PTP_DAEMONS, stage1_delays),
        (MACOS_ICDD_DAEMONS, stage2_delays),
    ];

    for (daemons, delays) in stages {
        let _ = release_daemons(daemons);
        for &delay in delays {
            sleep(delay);
            match open_once() {
                Ok(val) => {
                    clear_cooldown();
                    return Ok(val);
                }
                Err(CameraError::NotFound) => {
                    clear_cooldown();
                    return Err(CameraError::NotFound);
                }
                Err(err @ CameraError::Claimed(_)) => {
                    last_err = err;
                }
                Err(err) => return Err(err),
            }
        }
    }

    Err(last_err)
}

#[cfg(target_os = "macos")]
fn open_with_macos_release<T>(
    open_once: impl FnMut() -> Result<T, CameraError>,
) -> Result<T, CameraError> {
    open_with_release_policy(
        MACOS_STAGE1_RETRY_DELAYS,
        MACOS_STAGE2_RETRY_DELAYS,
        open_once,
        || try_begin_macos_auto_release(Instant::now(), MACOS_AUTO_RELEASE_COOLDOWN),
        reset_macos_auto_release_cooldown,
        terminate_macos_daemons,
        std::thread::sleep,
    )
}

/// Release macOS PTP camera daemons owned by the current user and clear the
/// automatic release cooldown so the next open retries immediately.
///
/// Returns `true` when at least one daemon process was signaled on macOS;
/// always returns `false` on other platforms.
pub fn release_macos_camera_daemons() -> bool {
    reset_macos_auto_release_cooldown();
    #[cfg(target_os = "macos")]
    {
        let first = terminate_macos_daemons(MACOS_ICDD_DAEMONS);
        std::thread::sleep(Duration::from_millis(80));
        let second = terminate_macos_daemons(MACOS_PTP_DAEMONS);
        first || second
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// A claimed USB device with its PTP endpoints and a transaction counter.
pub struct UsbTransport {
    handle: rusb::DeviceHandle<rusb::Context>,
    interface_number: u8,
    bulk_in: u8,
    bulk_out: u8,
    transaction_id: Cell<u32>,
}

impl UsbTransport {
    /// Open the device with the given vendor/product IDs and claim its
    /// PTP interface. Returns NotFound when no such device is present.
    pub fn open(vendor_id: u16, product_id: u16) -> Result<Self, CameraError> {
        #[cfg(target_os = "macos")]
        {
            return open_with_macos_release(|| Self::open_once(vendor_id, product_id));
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::open_once(vendor_id, product_id)
        }
    }

    fn open_once(vendor_id: u16, product_id: u16) -> Result<Self, CameraError> {
        let context = rusb::Context::new()?;
        let devices = context.devices()?;
        for device in devices.iter() {
            let desc = device.device_descriptor()?;
            if desc.vendor_id() == vendor_id && desc.product_id() == product_id {
                return Self::open_device(device);
            }
        }
        Err(CameraError::NotFound)
    }

    /// List the product IDs of all devices with the given vendor ID.
    pub fn product_ids_for_vendor(vendor_id: u16) -> Result<Vec<u16>, CameraError> {
        let context = rusb::Context::new()?;
        let devices = context.devices()?;
        let mut pids = Vec::new();
        for device in devices.iter() {
            let desc = device.device_descriptor()?;
            if desc.vendor_id() == vendor_id {
                pids.push(desc.product_id());
            }
        }
        if pids.is_empty() {
            reset_macos_auto_release_cooldown();
        }
        Ok(pids)
    }

    fn open_device(device: rusb::Device<rusb::Context>) -> Result<Self, CameraError> {
        let (interface_number, bulk_in, bulk_out) = find_ptp_endpoints(&device)?;
        let handle = device.open()?;
        // Kernel-driver detach is Linux-only in libusb/rusb: on
        // Windows/macOS kernel_driver_active returns NotSupported, so
        // detaching there would fail open() before the interface is
        // claimed. Only detach on Linux; other platforms claim
        // directly (on Windows the WinUSB driver is installed via Zadig).
        #[cfg(target_os = "linux")]
        {
            if handle.kernel_driver_active(interface_number)? {
                handle.detach_kernel_driver(interface_number)?;
            }
        }
        handle.claim_interface(interface_number)?;
        Ok(UsbTransport {
            handle,
            interface_number,
            bulk_in,
            bulk_out,
            transaction_id: Cell::new(0),
        })
    }

    /// Next transaction ID, starting at 0 (matching libgphoto2:
    /// its first transaction, OpenSession, is 0).
    fn next_transaction_id(&self) -> u32 {
        let current = self.transaction_id.get();
        self.transaction_id.set(current.wrapping_add(1));
        current
    }

    /// Send one PTP command and read its response.
    /// Returns the response container. If the camera sends a data
    /// container first, it is returned as well (in `data`).
    pub fn command(
        &self,
        code: u16,
        params: &[u32],
    ) -> Result<(Container, Option<Container>), CameraError> {
        let transaction_id = self.next_transaction_id();
        let request = encode_command(code, transaction_id, params);
        self.write_all(&request)?;
        let mut data = None;
        loop {
            let container = self.read_container()?;
            if container.transaction_id != transaction_id {
                return Err(CameraError::Protocol(format!(
                    "transaction ID mismatch: expected {transaction_id}, \
                     got {}",
                    container.transaction_id
                )));
            }
            match container.container_type {
                CONTAINER_DATA => {
                    if data.is_some() {
                        return Err(CameraError::Protocol(
                            "unexpected second data container".to_string(),
                        ));
                    }
                    data = Some(container);
                }
                CONTAINER_RESPONSE => {
                    if container.code != RC_OK {
                        return Err(CameraError::Ptp(container.code));
                    }
                    return Ok((container, data));
                }
                other => {
                    return Err(CameraError::Protocol(format!(
                        "unexpected container type {other}"
                    )));
                }
            }
        }
    }

    /// Send a command that returns a data payload, and return the payload.
    pub fn command_with_data(
        &self,
        code: u16,
        params: &[u32],
    ) -> Result<Vec<u8>, CameraError> {
        let (_response, data) = self.command(code, params)?;
        match data {
            Some(container) => Ok(container.payload),
            None => Err(CameraError::Protocol(
                "command returned no data container".to_string(),
            )),
        }
    }

    /// Send a command that returns no data, checking only the response.
    pub fn command_no_data(&self, code: u16, params: &[u32]) -> Result<(), CameraError> {
        let (_response, _data) = self.command(code, params)?;
        Ok(())
    }

    /// Send a command whose data phase flows host to camera (for
    /// example SetDevicePropValue), then read its response. The
    /// data container is sent after the command container, under
    /// the same transaction ID. Only a response container is
    /// expected back; anything else is a protocol error.
    pub fn command_with_data_out(
        &self,
        code: u16,
        params: &[u32],
        data: &[u8],
    ) -> Result<(), CameraError> {
        let transaction_id = self.next_transaction_id();
        let request = encode_command(code, transaction_id, params);
        self.write_all(&request)?;
        let data_container =
            encode_data_container(code, transaction_id, data);
        self.write_all(&data_container)?;
        loop {
            let container = self.read_container()?;
            if container.transaction_id != transaction_id {
                return Err(CameraError::Protocol(format!(
                    "transaction ID mismatch: expected {transaction_id}, \
                     got {}",
                    container.transaction_id
                )));
            }
            match container.container_type {
                CONTAINER_RESPONSE => {
                    if container.code != RC_OK {
                        return Err(CameraError::Ptp(container.code));
                    }
                    return Ok(());
                }
                other => {
                    return Err(CameraError::Protocol(format!(
                        "unexpected container type {other}"
                    )));
                }
            }
        }
    }

    fn write_all(&self, mut buf: &[u8]) -> Result<(), CameraError> {
        while !buf.is_empty() {
            let written = self
                .handle
                .write_bulk(self.bulk_out, buf, TRANSFER_TIMEOUT)?;
            if written == 0 {
                return Err(CameraError::Protocol(
                    "USB bulk write returned 0 bytes".to_string(),
                ));
            }
            buf = &buf[written..];
        }
        Ok(())
    }

    /// Read one whole container, looping over bulk reads until its
    /// declared length has arrived. Uses an initial 1024-byte header
    /// read, then 512-byte-aligned reads up to 512 KiB, then the exact
    /// `< 512` tail (matching libgphoto2 in usbmon-gphoto2.txt).
    fn read_container(&self) -> Result<Container, CameraError> {
        read_container_with(|dst| {
            Ok(self.handle.read_bulk(self.bulk_in, dst, TRANSFER_TIMEOUT)?)
        })
    }

    /// Release the claimed interface. Best effort; errors are ignored
    /// because this runs from Drop.
    fn release(&self) {
        let _ = self.handle.release_interface(self.interface_number);
    }
}

impl Drop for UsbTransport {
    fn drop(&mut self) {
        self.release();
    }
}

/// Parse and validate the declared byte length from the first 4 bytes of
/// a PTP container header. Rejects values under the 12-byte header size.
fn parse_declared_container_len(header: &[u8]) -> Result<usize, CameraError> {
    if header.len() < 4 {
        return Err(CameraError::Protocol(format!(
            "container header too short: {} bytes",
            header.len()
        )));
    }
    let len = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    if len < 12 {
        return Err(CameraError::Protocol(format!(
            "container length too small: {len}"
        )));
    }
    Ok(len)
}

/// Compute the next bulk IN transfer size for `read_container`, matching
/// libgphoto2's measured schedule: 1024 bytes until the 12-byte header
/// arrives, then 512-byte-aligned reads up to 512 KiB, then the exact
/// `< 512` byte remainder.
fn next_bulk_read_len(declared_len: Option<usize>, received: usize) -> usize {
    match declared_len {
        None => INITIAL_READ_BUFFER_SIZE,
        Some(total) => {
            let remaining = total.saturating_sub(received);
            if remaining >= USB_PACKET_SIZE {
                (remaining.min(MAX_BULK_READ_SIZE) / USB_PACKET_SIZE) * USB_PACKET_SIZE
            } else {
                remaining
            }
        }
    }
}

/// Assemble one PTP container from bulk IN reads using `libgphoto2`'s
/// chunking schedule. Skips at most one leading USB Zero-Length Packet
/// (`n == 0` when `buf` is empty, which the 3000D emits after any
/// 512-byte-aligned container) and validates declared length as soon as
/// the first 4 bytes arrive so corrupt `< 12`-byte packets fail without
/// stalling for a USB timeout.
fn read_container_with<F>(mut read_chunk: F) -> Result<Container, CameraError>
where
    F: FnMut(&mut [u8]) -> Result<usize, CameraError>,
{
    let mut buf = Vec::new();
    let mut chunk = Vec::new();
    let mut declared_len: Option<usize> = None;
    let mut skipped_leading_zlp = false;
    loop {
        let to_read = next_bulk_read_len(declared_len, buf.len());
        chunk.resize(to_read, 0);
        let n = read_chunk(&mut chunk)?;
        if n == 0 {
            if buf.is_empty() && !skipped_leading_zlp {
                skipped_leading_zlp = true;
                continue;
            }
            return Err(CameraError::Protocol(
                "USB bulk read returned 0 bytes".to_string(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if declared_len.is_none() && buf.len() >= 4 {
            declared_len = Some(parse_declared_container_len(&buf[0..4])?);
        }
        if let Some(len) = declared_len {
            if buf.len() >= len {
                let (container, _used) = parse_container(&buf)?;
                return Ok(container);
            }
        }
    }
}

/// Find the PTP interface and its bulk endpoints on a device.
/// Returns (interface number, bulk IN address, bulk OUT address).
fn find_ptp_endpoints(
    device: &rusb::Device<rusb::Context>,
) -> Result<(u8, u8, u8), CameraError> {
    let config = device.config_descriptor(0)?;
    // First pass: the PTP still-image interface (class 6, subclass 1).
    // Second pass: interface 0, so a camera with unusual descriptors
    // can still be tried instead of failing outright.
    for wanted_ptp in [true, false] {
        for interface in config.interfaces() {
            for desc in interface.descriptors() {
                let is_ptp = desc.class_code() == 6
                    && desc.sub_class_code() == 1
                    && desc.protocol_code() == 1;
                if wanted_ptp && !is_ptp {
                    continue;
                }
                if !wanted_ptp && is_ptp {
                    continue;
                }
                let mut bulk_in = None;
                let mut bulk_out = None;
                for endpoint in desc.endpoint_descriptors() {
                    if endpoint.transfer_type()
                        != rusb::TransferType::Bulk
                    {
                        continue;
                    }
                    match endpoint.direction() {
                        rusb::Direction::In => bulk_in = Some(endpoint.address()),
                        rusb::Direction::Out => bulk_out = Some(endpoint.address()),
                    }
                }
                if let (Some(in_ep), Some(out_ep)) = (bulk_in, bulk_out) {
                    return Ok((desc.interface_number(), in_ep, out_ep));
                }
            }
        }
    }
    Err(CameraError::Protocol(
        "device has no PTP bulk endpoints".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_schedule(total_len: usize) -> Vec<usize> {
        let mut schedule = Vec::new();
        let mut received = 0usize;
        let first = next_bulk_read_len(None, 0);
        schedule.push(first);
        received += first.min(total_len);
        while received < total_len {
            let step = next_bulk_read_len(Some(total_len), received);
            assert!(step > 0);
            schedule.push(step);
            received += step;
        }
        schedule
    }

    #[test]
    fn bulk_read_schedule_matches_measured_libgphoto2_transfers() {
        // usbmon-gphoto2.txt lines 65-70: 5,780-byte EOS_GetEvent payload
        assert_eq!(read_schedule(5_780), vec![1024, 4608, 148]);
        // usbmon-gphoto2.txt lines 267-274: 1 MiB GetPartialObject container (12 + 0x100000)
        assert_eq!(read_schedule(1_048_588), vec![1024, 524_288, 523_264, 12]);
        // usbmon-gphoto2.txt lines 327-334: last JPEG chunk (583,922 bytes)
        assert_eq!(read_schedule(583_922), vec![1024, 524_288, 58_368, 242]);
        // Exact multiple of 512 after header read
        assert_eq!(read_schedule(1024 + 1024), vec![1024, 1024]);
    }

    #[test]
    fn parse_declared_container_len_rejects_under_12_bytes() {
        let header = 8u32.to_le_bytes();
        assert!(matches!(
            parse_declared_container_len(&header),
            Err(CameraError::Protocol(_))
        ));
        assert_eq!(
            parse_declared_container_len(&12u32.to_le_bytes()).unwrap(),
            12
        );
    }

    #[test]
    fn read_container_with_skips_single_leading_zlp_and_rejects_second() {
        let mut resp = Vec::new();
        resp.extend_from_slice(&12u32.to_le_bytes());
        resp.extend_from_slice(&CONTAINER_RESPONSE.to_le_bytes());
        resp.extend_from_slice(&RC_OK.to_le_bytes());
        resp.extend_from_slice(&7u32.to_le_bytes());

        // One leading ZLP (from a preceding 512-aligned container) followed by response.
        let mut chunks: Vec<&[u8]> = vec![&[], &resp];
        let mut idx = 0;
        let container = read_container_with(|dst| {
            let src = chunks[idx];
            idx += 1;
            dst[..src.len()].copy_from_slice(src);
            Ok(src.len())
        })
        .unwrap();
        assert_eq!(container.container_type, CONTAINER_RESPONSE);
        assert_eq!(container.code, RC_OK);
        assert_eq!(container.transaction_id, 7);

        // Two consecutive ZLPs must fail with Protocol instead of spinning.
        chunks = vec![&[], &[]];
        idx = 0;
        let err = read_container_with(|_dst| {
            let len = chunks[idx].len();
            idx += 1;
            Ok(len)
        })
        .unwrap_err();
        assert!(matches!(err, CameraError::Protocol(_)));

        // A ZLP mid-container (after partial bytes) must fail with Protocol.
        let partial = &resp[..6];
        chunks = vec![partial, &[]];
        idx = 0;
        let err = read_container_with(|dst| {
            let src = chunks[idx];
            idx += 1;
            dst[..src.len()].copy_from_slice(src);
            Ok(src.len())
        })
        .unwrap_err();
        assert!(matches!(err, CameraError::Protocol(_)));
    }

    #[test]
    fn read_container_with_rejects_short_declared_len_before_12_bytes() {
        let corrupt: [u8; 8] = [8, 0, 0, 0, 3, 0, 1, 0x20];
        let mut calls = 0;
        let err = read_container_with(|dst| {
            calls += 1;
            assert_eq!(calls, 1, "must reject len < 12 without issuing a second read");
            dst[..corrupt.len()].copy_from_slice(&corrupt);
            Ok(corrupt.len())
        })
        .unwrap_err();
        assert!(matches!(err, CameraError::Protocol(_)));
        assert_eq!(calls, 1);
    }

    #[test]
    fn macos_release_policy_skips_daemons_when_first_open_succeeds_or_not_claimed() {
        let mut release_calls = 0usize;
        let mut sleeps = 0usize;
        let mut cleared = 0usize;

        let ok = open_with_release_policy(
            MACOS_STAGE1_RETRY_DELAYS,
            MACOS_STAGE2_RETRY_DELAYS,
            || Ok(7usize),
            || panic!("cooldown must not be checked on success"),
            || cleared += 1,
            |_| {
                release_calls += 1;
                true
            },
            |_| sleeps += 1,
        )
        .unwrap();
        assert_eq!(ok, 7);
        assert_eq!(cleared, 1);
        assert_eq!(release_calls, 0);
        assert_eq!(sleeps, 0);

        let err = open_with_release_policy::<()>(
            MACOS_STAGE1_RETRY_DELAYS,
            MACOS_STAGE2_RETRY_DELAYS,
            || Err(CameraError::NotFound),
            || panic!("cooldown must not be checked on NotFound"),
            || cleared += 1,
            |_| {
                release_calls += 1;
                true
            },
            |_| sleeps += 1,
        )
        .unwrap_err();
        assert!(matches!(err, CameraError::NotFound));
        assert_eq!(cleared, 2);
        assert_eq!(release_calls, 0);

        let usb_err = open_with_release_policy::<()>(
            MACOS_STAGE1_RETRY_DELAYS,
            MACOS_STAGE2_RETRY_DELAYS,
            || Err(CameraError::Usb("Input/Output Error".to_string())),
            || panic!("cooldown must not be checked on non-Claimed USB error"),
            || cleared += 1,
            |_| {
                release_calls += 1;
                true
            },
            |_| sleeps += 1,
        )
        .unwrap_err();
        assert!(matches!(usb_err, CameraError::Usb(_)));
        assert_eq!(cleared, 2);
        assert_eq!(release_calls, 0);
    }

    #[test]
    fn macos_release_policy_recovers_in_stage1_without_killing_icdd() {
        let mut attempts = 0usize;
        let mut stages_seen: Vec<Vec<String>> = Vec::new();
        let mut sleeps: Vec<Duration> = Vec::new();
        let mut cleared = 0usize;

        let val = open_with_release_policy(
            MACOS_STAGE1_RETRY_DELAYS,
            MACOS_STAGE2_RETRY_DELAYS,
            || {
                attempts += 1;
                if attempts <= 2 {
                    Err(CameraError::Claimed("Access denied".to_string()))
                } else {
                    Ok("claimed-ok")
                }
            },
            || true,
            || cleared += 1,
            |daemons| {
                stages_seen.push(daemons.iter().map(|s| (*s).to_string()).collect());
                true
            },
            |d| sleeps.push(d),
        )
        .unwrap();

        assert_eq!(val, "claimed-ok");
        assert_eq!(attempts, 3);
        let expected_stage1: Vec<String> = MACOS_PTP_DAEMONS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(stages_seen, vec![expected_stage1]);
        assert_eq!(
            sleeps,
            vec![MACOS_STAGE1_RETRY_DELAYS[0], MACOS_STAGE1_RETRY_DELAYS[1]]
        );
        assert_eq!(cleared, 1);
    }

    #[test]
    fn macos_release_policy_escalates_to_icdd_when_stage1_remains_claimed() {
        let mut attempts = 0usize;
        let mut stages_seen: Vec<Vec<String>> = Vec::new();
        let mut cleared = 0usize;

        let val = open_with_release_policy(
            MACOS_STAGE1_RETRY_DELAYS,
            MACOS_STAGE2_RETRY_DELAYS,
            || {
                attempts += 1;
                // Initial attempt + 3 stage1 retries stay Claimed; first stage2 retry succeeds.
                if attempts <= 4 {
                    Err(CameraError::Claimed("Resource busy".to_string()))
                } else {
                    Ok("recovered-after-icdd")
                }
            },
            || true,
            || cleared += 1,
            |daemons| {
                stages_seen.push(daemons.iter().map(|s| (*s).to_string()).collect());
                true
            },
            |_| {},
        )
        .unwrap();

        assert_eq!(val, "recovered-after-icdd");
        assert_eq!(attempts, 5);
        let expected_stage1: Vec<String> = MACOS_PTP_DAEMONS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let expected_stage2: Vec<String> = MACOS_ICDD_DAEMONS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(stages_seen, vec![expected_stage1, expected_stage2]);
        assert_eq!(cleared, 1);
    }

    #[test]
    fn macos_release_policy_respects_cooldown_and_aborts_if_camera_unplugged() {
        let mut release_calls = 0usize;
        let err = open_with_release_policy::<()>(
            MACOS_STAGE1_RETRY_DELAYS,
            MACOS_STAGE2_RETRY_DELAYS,
            || Err(CameraError::Claimed("Resource busy".to_string())),
            || false,
            || panic!("cooldown must not be cleared on suppressed Claimed"),
            |_| {
                release_calls += 1;
                true
            },
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, CameraError::Claimed(_)));
        assert_eq!(release_calls, 0);

        let mut attempts = 0usize;
        let mut cleared = 0usize;
        let unplugged = open_with_release_policy::<()>(
            MACOS_STAGE1_RETRY_DELAYS,
            MACOS_STAGE2_RETRY_DELAYS,
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(CameraError::Claimed("Resource busy".to_string()))
                } else {
                    Err(CameraError::NotFound)
                }
            },
            || true,
            || cleared += 1,
            |_| {
                release_calls += 1;
                true
            },
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(unplugged, CameraError::NotFound));
        assert_eq!(attempts, 2);
        assert_eq!(release_calls, 1);
        assert_eq!(cleared, 1);
    }

    #[test]
    fn macos_auto_release_cooldown_blocks_within_window_and_allows_after_expiry_or_reset() {
        reset_macos_auto_release_cooldown();
        let t0 = Instant::now();
        assert!(try_begin_macos_auto_release(t0, MACOS_AUTO_RELEASE_COOLDOWN));
        assert!(!try_begin_macos_auto_release(
            t0 + Duration::from_secs(3),
            MACOS_AUTO_RELEASE_COOLDOWN
        ));
        assert!(try_begin_macos_auto_release(
            t0 + MACOS_AUTO_RELEASE_COOLDOWN,
            MACOS_AUTO_RELEASE_COOLDOWN
        ));
        reset_macos_auto_release_cooldown();
        assert!(try_begin_macos_auto_release(t0, MACOS_AUTO_RELEASE_COOLDOWN));
        reset_macos_auto_release_cooldown();
    }
}
