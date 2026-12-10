//! The camera: a claimed USB device with an open PTP session.
//!
//! PID handling: the 3000D product ID is measured 0x32d9
//! (2026-11-30, real camera via USB Mini-B) and is NOT hard-coded
//! anywhere in this crate. `Camera::open()` discovers the camera
//! instead: it scans USB for Canon VID 0x04a9, opens the device
//! when exactly one is found, and fails with `MultipleDevices`
//! (listing the PIDs seen) when more than one is present. Once the
//! user has run `lsusb` and knows the PID, `Camera::open_with_pid(pid)`
//! opens that exact device. Do not add a hard-coded PID here;
//! update the caller, not this file.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::CameraError;
use crate::liveview::{fetch_frame, start_live_view, stop_live_view};
use crate::ptp::{
    encode_eos_set_device_prop_value_ex, parse_device_info,
    parse_eos_transfer_requests, partial_chunk_plan, validate_jpeg_download,
    Container, DeviceInfo, EosTransferRequest, EOS_PROP_CAPTURE_TARGET,
    OBJECT_FORMAT_JPEG, OP_CLOSE_SESSION, OP_EOS_AF_CANCEL,
    OP_EOS_CANCEL_TRANSFER, OP_EOS_GET_DEVICE_INFO_EX, OP_EOS_GET_EVENT,
    OP_EOS_GET_OBJECT_INFO_EX, OP_EOS_GET_STORAGE_IDS,
    OP_EOS_GET_STORAGE_INFO, OP_EOS_PCHDD_CAPACITY,
    OP_EOS_REMOTE_RELEASE_OFF, OP_EOS_REMOTE_RELEASE_ON,
    OP_EOS_REQUEST_DEVICE_PROP_VALUE, OP_EOS_SET_DEVICE_PROP_VALUE_EX,
    OP_EOS_SET_EVENT_MODE, OP_EOS_SET_REMOTE_MODE,
    OP_EOS_SET_REQUEST_OLC_INFO_GROUP, OP_EOS_TRANSFER_COMPLETE,
    OP_GET_DEVICE_INFO, OP_GET_PARTIAL_OBJECT, OP_GET_STORAGE_IDS,
    OP_OPEN_SESSION, PREAMBLE_STORAGE_ID,
};
use crate::transport::Transport;

/// PTP session ID used for every session this crate opens.
const SESSION_ID: u32 = 1;

/// Result of a successful `capture_to`: the downloaded JPEG on
/// disk and its size. `bytes` is the file size in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureResult {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

/// Result of an in-memory still capture (`capture_bytes`) without disk I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Abstract camera operations used by the server coordinator and desktop UI
/// so they can be tested with deterministic fakes without Canon USB hardware.
pub trait CameraBackend: Send {
    /// Model string reported by the camera.
    fn model(&self) -> &str;
    /// Probe the camera connection with a round-trip check.
    fn ping(&self) -> Result<(), CameraError>;
    /// Start Live View streaming on the camera.
    fn start_live_view(&self) -> Result<(), CameraError>;
    /// Stop Live View streaming (best effort).
    fn stop_live_view(&self);
    /// Fetch a single Live View JPEG frame.
    fn live_view_frame(&self) -> Result<Vec<u8>, CameraError>;
    /// Capture a still photo and return the validated JPEG bytes in memory.
    fn capture_bytes(&self) -> Result<CapturedImage, CameraError>;
    /// Capture a still photo in memory, optionally skipping AF (`skip_af = true`)
    /// to fire immediately with non-AF release (`param2 = 1`).
    fn capture_bytes_with_options(&self, _skip_af: bool) -> Result<CapturedImage, CameraError> {
        self.capture_bytes()
    }
    /// Capture a still photo and write the JPEG to `path`.
    fn capture_to(&self, path: &Path) -> Result<CaptureResult, CameraError> {
        let image = self.capture_bytes()?;
        std::fs::write(path, &image.data).map_err(|err| {
            CameraError::Protocol(format!(
                "failed to write capture to {}: {err}",
                path.display()
            ))
        })?;
        Ok(CaptureResult {
            path: path.to_path_buf(),
            width: image.width,
            height: image.height,
            bytes: image.data.len() as u64,
        })
    }
}

/// How long to wait, in total, for the `0xC186` (`RequestObjectTransfer`)
/// event after firing the shutter: 300 polls x 50 ms = 15 s, matching
/// libgphoto2's ~50 ms EOS_GetEvent polling cadence in usbmon-gphoto2.txt.
const CAPTURE_EVENT_POLLS: usize = 300;
/// Initial poll window (80 x 50 ms = 4 s) after standard AF shutter release.
/// If no `0xC186` arrives within this window (for example when One-Shot AF
/// fails to lock on a close or dim subject and the camera silently refuses
/// shutter release), `capture_to` retries once with non-AF release (`param2 = 1`).
const PRIMARY_TRANSFER_POLLS: usize = 80;
const FALLBACK_TRANSFER_POLLS: usize = CAPTURE_EVENT_POLLS - PRIMARY_TRANSFER_POLLS;
const CAPTURE_EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Number of EOS_GetEvent drains between half-press and full-press,
/// matching usbmon-gphoto2.txt (tids 29-30), with a brief settle gap so
/// focus events finish arriving before full-press.
const INTER_RELEASE_DRAIN_POLLS: usize = 2;
const INTER_RELEASE_SETTLE_WAIT: Duration = Duration::from_millis(40);

/// Number of post-transfer EOS_GetEvent polls used to catch and cancel any
/// trailing non-JPEG (CR2) transfer request in RAW+JPEG mode.
const POST_TRANSFER_DRAIN_POLLS: usize = 5;
const POST_TRANSFER_DRAIN_WAIT: Duration = Duration::from_millis(25);

/// Retries for capture setup, release-off, and transfer commands when the
/// camera returns transient PTP Device Busy (0x2019).
const CAPTURE_BUSY_ATTEMPTS: usize = 10;
const CAPTURE_BUSY_DELAY: Duration = Duration::from_millis(100);
/// Settle wait after `EOS_AfCancel` before issuing the non-AF fallback shutter
/// so the lens AF motor stops cleanly and does not answer `0x2019`.
const AF_CANCEL_SETTLE_WAIT: Duration = Duration::from_millis(150);

/// Full-press retries when the camera answers PTP Device Busy (0x2019).
const FULL_PRESS_RETRIES: usize = 5;
const FULL_PRESS_RETRY_INTERVAL: Duration = Duration::from_millis(200);

/// Second parameter to `EOS_RemoteReleaseOn` (0x9128) per libgphoto2:
/// `0` = AF enabled, `1` = MF / non-AF release (fires without AF lock).
const REMOTE_RELEASE_AF: u32 = 0;
const REMOTE_RELEASE_NON_AF: u32 = 1;

/// True when the primary AF shutter release produced neither a JPEG nor
/// non-JPEG transfer request and no queued transfer requests are waiting,
/// meaning the camera likely refused shutter release on AF failure.
fn should_run_non_af_fallback(
    jpeg_found: bool,
    saw_non_jpeg: bool,
    pending_count: usize,
) -> bool {
    !jpeg_found && !saw_non_jpeg && pending_count == 0
}

/// PTP response code for Device Busy.
const RC_DEVICE_BUSY: u16 = 0x2019;

/// True when the error is a PTP Device Busy response (0x2019).
/// The full-press retry only retries this code; every other
/// error fails the capture at once.
fn is_device_busy(err: &CameraError) -> bool {
    matches!(err, CameraError::Ptp(RC_DEVICE_BUSY))
}

/// Partition Canon `0xC186` transfer requests into the first JPEG request
/// to download and all remaining handles (such as CR2 objects in RAW+JPEG
/// mode) to cancel via `EOS_CancelTransfer` (`0x9118`).
fn partition_transfer_requests(
    requests: &[EosTransferRequest],
) -> (Option<EosTransferRequest>, Vec<u32>) {
    let mut picked: Option<EosTransferRequest> = None;
    let mut cancels = Vec::new();
    for req in requests {
        if picked.is_none() && req.object_format == OBJECT_FORMAT_JPEG {
            picked = Some(req.clone());
        } else {
            cancels.push(req.handle);
        }
    }
    (picked, cancels)
}

/// Classify an `EOS_GetEvent` response during capture waiting: transient
/// PTP Device Busy (`0x2019`) returns `Ok(None)` so polling retries, while
/// USB disconnects, USB timeouts, and protocol errors propagate immediately.
fn classify_event_poll_result(
    res: Result<(Container, Option<Container>), CameraError>,
) -> Result<Option<Vec<u8>>, CameraError> {
    match res {
        Ok((_response, data)) => Ok(data.map(|container| container.payload)),
        Err(CameraError::Ptp(RC_DEVICE_BUSY)) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Disarmable RAII guard for an active SDRAM object handle. Cancels the
/// handle on drop unless disarmed after `EOS_TransferComplete` succeeds,
/// so mid-download errors never leave an object pinned in camera SDRAM.
struct TransferGuard<F: FnMut(u32)> {
    handle: Option<u32>,
    cancel: F,
}

impl<F: FnMut(u32)> TransferGuard<F> {
    fn new(handle: u32, cancel: F) -> Self {
        TransferGuard {
            handle: Some(handle),
            cancel,
        }
    }

    fn disarm(&mut self) {
        self.handle = None;
    }
}

impl<F: FnMut(u32)> Drop for TransferGuard<F> {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            (self.cancel)(handle);
        }
    }
}

/// Summarize an EOS_GetEvent payload as `[type(size) ...]` for opt-in
/// `CAMERA_DEBUG=1` diagnostics.
fn format_eos_event_summary(payload: Option<&[u8]>) -> String {
    let Some(bytes) = payload else {
        return "none".to_string();
    };
    let mut parts = Vec::new();
    let mut off = 0usize;
    while off + 8 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
        let ev = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap());
        if size < 8 || size > bytes.len() - off || ev == 0 {
            break;
        }
        if ev == 0xC189 && size >= 16 {
            let prop = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap());
            let val = u32::from_le_bytes(bytes[off + 12..off + 16].try_into().unwrap());
            parts.push(format!("0x{ev:04x}(prop=0x{prop:04x},val=0x{val:x})"));
        } else {
            parts.push(format!("0x{ev:04x}(len={size})"));
        }
        off += size;
    }
    if parts.is_empty() {
        format!("empty(len={})", bytes.len())
    } else {
        parts.join(", ")
    }
}

/// Clear the `live_view_started` flag and invoke `stop` only when Live
/// View is currently active.
fn clear_live_view_state(live_view_started: &Cell<bool>, stop: impl FnOnce()) {
    if live_view_started.get() {
        stop();
        live_view_started.set(false);
    }
}

/// Best-effort teardown guard created once `EOS_CaptureDestination`
/// (`0xD11C`) is switched to `4` (Host/SDRAM). Always sends `EOS_AfCancel`
/// (`0x9160`), restores `0xD11C` back to `2` (SD card), and drains the
/// resulting property-changed events so errors never leave the camera stuck
/// in Host-only capture mode.
struct CaptureCleanupGuard<'a>(&'a Transport);

impl Drop for CaptureCleanupGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.command_no_data_retry_busy(
            OP_EOS_AF_CANCEL,
            &[],
            3,
            Duration::from_millis(50),
        );
        let payload = encode_eos_set_device_prop_value_ex(EOS_PROP_CAPTURE_TARGET, 2);
        let _ = self.0.command_with_data_out_retry_busy(
            OP_EOS_SET_DEVICE_PROP_VALUE_EX,
            &[],
            &payload,
            3,
            Duration::from_millis(50),
        );
        let _ = self.0.command(OP_EOS_GET_EVENT, &[]);
        let _ = self.0.command(OP_EOS_GET_EVENT, &[]);
    }
}

/// An open Canon camera: USB/WPD device claimed, PTP session open.
pub struct Camera {
    transport: Transport,
    info: DeviceInfo,
    /// True once live view has been started and not yet stopped.
    /// `Cell` because `live_view_frame` takes `&self`, like
    /// `capture_to`; the camera is single-threaded by design.
    live_view_started: Cell<bool>,
}

impl Camera {
    /// Discover and open the camera.
    ///
    /// Exactly one Canon device (VID 0x04a9) must be present.
    /// On Windows, uses native WPD (zero Zadig) first and falls back to
    /// `rusb` (`WinUSB`) if WPD sees no Canon device.
    /// No camera -> `NotFound`. Several -> `MultipleDevices`, with
    /// the product IDs, so the caller can pick one with
    /// `open_with_pid`.
    pub fn open() -> Result<Self, CameraError> {
        let transport = Transport::open_canon()?;
        Self::open_with_transport(transport)
    }

    /// Open the Canon device with the given product ID.
    /// The PID comes from the caller (for example from `lsusb` on the
    /// user's laptop); it is never guessed here.
    pub fn open_with_pid(product_id: u16) -> Result<Self, CameraError> {
        let transport = Transport::open_canon_with_pid(product_id)?;
        Self::open_with_transport(transport)
    }

    fn open_with_transport(transport: Transport) -> Result<Self, CameraError> {
        // If anything fails after the session opens, close the session
        // best effort (only when we own OpenSession/CloseSession).
        let manages_session = transport.manages_session();
        let result = (|| -> Result<DeviceInfo, CameraError> {
            if !manages_session {
                transport.command_no_data(OP_OPEN_SESSION, &[SESSION_ID])?;
            }
            let data = transport.command_with_data(OP_GET_DEVICE_INFO, &[])?;
            parse_device_info(&data)
        })();
        match result {
            Ok(info) => Ok(Camera {
                transport,
                info,
                live_view_started: Cell::new(false),
            }),
            Err(err) => {
                if !manages_session {
                    let _ = transport.command_no_data(OP_CLOSE_SESSION, &[]);
                }
                Err(err)
            }
        }
    }

    /// Device information read by GetDeviceInfo during `open`.
    /// `model` is the string the camera reports (expected
    /// "Canon EOS 3000D" once the hardware follow-up is done).
    /// Returns a clone of the info already read at open time; it
    /// cannot fail after a successful open.
    pub fn device_info(&self) -> Result<DeviceInfo, CameraError> {
        Ok(self.info.clone())
    }

    /// The model string reported by the camera.
    pub fn model(&self) -> &str {
        &self.info.model
    }

    /// Probe the camera with a real USB round-trip: GetDeviceInfo
    /// (0x1001), payload discarded. Used by the host's status probe
    /// to tell a live camera from a stale handle: `device_info()`
    /// only returns the cached info and cannot detect a disconnect,
    /// so a handle left over from before a cable bump would still
    /// look "connected". Returns the transport error when the
    /// device is gone (a disconnect-type error, see
    /// `CameraError::is_disconnect`).
    pub fn ping(&self) -> Result<(), CameraError> {
        let _ = self.transport.command_with_data(OP_GET_DEVICE_INFO, &[])?;
        Ok(())
    }

    /// Start Live View in photo mode. Safe to call twice: the
    /// second call is a no-op. The dial must be in a photo mode;
    /// still shooting is invalid in Movie mode. See `liveview.rs`
    /// for the measured sequence (0x9110 0xD1B0 = 2 init, then
    /// GetEvent + GetViewFinderData; no 0x9151).
    pub fn start_live_view(&self) -> Result<(), CameraError> {
        if self.live_view_started.get() {
            return Ok(());
        }
        start_live_view(&self.transport)?;
        self.live_view_started.set(true);
        Ok(())
    }

    /// Stop Live View. Best effort; safe to call when not started.
    pub fn stop_live_view(&self) {
        clear_live_view_state(&self.live_view_started, || {
            stop_live_view(&self.transport);
        });
    }

    /// Request one Live View frame and return its JPEG bytes.
    ///
    /// Starts Live View on the first call, then returns one JPEG
    /// frame per call. No CLI polling: the server in Task 6 calls
    /// this in a loop to build the MJPEG stream. Frame size is read
    /// from the JPEG SOF marker in the returned bytes, never
    /// assumed; the 1056x704 analogy figure from Task 0 is not a
    /// default anywhere in this path. A NotReady answer (0xA102)
    /// while live view warms up is retried inside `fetch_frame`,
    /// not returned as an error. If a fetch fails after the retry
    /// budget, live view stays started: the next call retries a
    /// frame without a full restart.
    pub fn live_view_frame(&self) -> Result<Vec<u8>, CameraError> {
        self.start_live_view()?;
        fetch_frame(&self.transport)
    }

    /// Capture one still to camera SDRAM (`0xD11C = 4`) and download the
    /// 18MP JPEG to `path`.
    ///
    /// Matches libgphoto2's measured capture stream on the Canon EOS 3000D
    /// (`usbmon-gphoto2.txt` and `gphoto2-control3-debug.log`):
    /// 1. Setup remote/event mode, OLC info, property requests, DeviceInfoEx,
    ///    `EOS_CaptureDestination (0xD11C) = 4` (Host/SDRAM only),
    ///    `EOS_PCHDDCapacity (0x911A)`, and EOS storage enumeration.
    /// 2. Shutter release: `EOS_RemoteReleaseOn (1, 0)` -> 2x `EOS_GetEvent`
    ///    -> `EOS_RemoteReleaseOn (2, 0)` (retrying `0x2019` Device Busy) ->
    ///    `EOS_RemoteReleaseOff (2)` -> `EOS_GetEvent` ->
    ///    `EOS_RemoteReleaseOff (1)` -> `EOS_GetEvent`.
    /// 3. Poll `EOS_GetEvent (0x9116)` every 50 ms (up to 15 s) for Canon's
    ///    `0xC186` (`RequestObjectTransfer`) carrying `(handle, format, size)`.
    ///    Non-JPEG objects (e.g. CR2 `0xB103` in RAW+JPEG mode) are cancelled
    ///    via `EOS_CancelTransfer (0x9118)`.
    /// 4. Download the JPEG via `GetPartialObject (0x101B)` in 1 MiB chunks,
    ///    acknowledge with `EOS_TransferComplete (0x9117)`, validate SOI/SOF
    ///    and exact byte length, and write to `path`.
    /// 5. Best-effort teardown via `CaptureCleanupGuard` always runs
    ///    `EOS_AfCancel (0x9160)` and restores `0xD11C = 2` (SD card), even
    ///    when an error occurs mid-capture.
    pub fn capture_to(&self, path: &Path) -> Result<CaptureResult, CameraError> {
        let image = self.capture_bytes()?;
        std::fs::write(path, &image.data).map_err(|err| {
            CameraError::Protocol(format!(
                "failed to write capture to {}: {err}",
                path.display()
            ))
        })?;
        Ok(CaptureResult {
            path: path.to_path_buf(),
            width: image.width,
            height: image.height,
            bytes: image.data.len() as u64,
        })
    }

/// Capture one still to camera SDRAM (`0xD11C = 4`) and return validated
    /// JPEG bytes in memory without touching local disk.
    pub fn capture_bytes(&self) -> Result<CapturedImage, CameraError> {
        self.capture_bytes_with_options(false)
    }

    /// Capture one still to camera SDRAM (`0xD11C = 4`) in memory. When
    /// `skip_af` is true, sends non-AF release (`param2 = 1`) directly
    /// without waiting for an AF lock or the 4 s AF fallback timeout.
    pub fn capture_bytes_with_options(&self, skip_af: bool) -> Result<CapturedImage, CameraError> {
        let debug = std::env::var_os("CAMERA_DEBUG").is_some();
        let t0 = std::time::Instant::now();
        // Stop Live View if a previous preview/stream left it active on
        // this session (Live View active during still capture triggers
        // 0x2019 Device Busy on the 3000D).
        self.stop_live_view();
        // Measured capture setup (usbmon-gphoto2.txt tids 2-27), retrying
        // transient 0x2019 Device Busy responses after Live View or prior shot.
        self.transport.command_no_data_retry_busy(
            OP_EOS_SET_REMOTE_MODE,
            &[1],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        let _ = self.transport.command_with_data_retry_busy(
            OP_GET_STORAGE_IDS,
            &[],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        let _ = self.transport.command_with_data_retry_busy(
            OP_GET_STORAGE_IDS,
            &[],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        let _ = self.transport.command_with_data_retry_busy(
            OP_EOS_GET_OBJECT_INFO_EX,
            &[PREAMBLE_STORAGE_ID, 0xFFFF_FFFF, 0x100000],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        let _ = self.transport.command_with_data_retry_busy(
            OP_EOS_GET_OBJECT_INFO_EX,
            &[PREAMBLE_STORAGE_ID, 0xFFFF_FFFF, 0x100000],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        self.transport.command_no_data_retry_busy(
            OP_EOS_SET_REMOTE_MODE,
            &[1],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        self.transport.command_no_data_retry_busy(
            OP_EOS_SET_EVENT_MODE,
            &[1],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        self.transport.command_no_data_retry_busy(
            OP_EOS_SET_REQUEST_OLC_INFO_GROUP,
            &[0x1fff],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        self.drain_events(2);
        for prop in [0xd115, 0xd1d0, 0xd1d1, 0xd1af] {
            self.transport.command_no_data_retry_busy(
                OP_EOS_REQUEST_DEVICE_PROP_VALUE,
                &[prop],
                CAPTURE_BUSY_ATTEMPTS,
                CAPTURE_BUSY_DELAY,
            )?;
        }
        let _ = self.transport.command_with_data_retry_busy(
            OP_EOS_GET_DEVICE_INFO_EX,
            &[],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        self.drain_events(2);
        self.set_capture_target(4)?;
        let _cleanup = CaptureCleanupGuard(&self.transport);
        self.transport.command_no_data_retry_busy(
            OP_EOS_PCHDD_CAPACITY,
            &[0x0fff_ffff, 0x1000, 0x1],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        self.drain_events(2);
        let _ = self.transport.command_with_data_retry_busy(
            OP_GET_DEVICE_INFO,
            &[],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        let _ = self.transport.command_with_data_retry_busy(
            OP_EOS_GET_STORAGE_IDS,
            &[],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        let _ = self.transport.command_with_data_retry_busy(
            OP_EOS_GET_STORAGE_INFO,
            &[PREAMBLE_STORAGE_ID],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        self.drain_events(2);
        if debug {
            eprintln!("[cam +{}ms] setup done", t0.elapsed().as_millis());
        }

        let mut pending_requests = Vec::new();
        let mut saw_non_jpeg = false;
        let jpeg_request = if skip_af {
            self.trigger_shutter(REMOTE_RELEASE_NON_AF, &mut pending_requests, debug, &t0)?;
            self.poll_for_jpeg_transfer(
                &mut pending_requests,
                &mut saw_non_jpeg,
                CAPTURE_EVENT_POLLS,
                debug,
                &t0,
            )?
        } else {
            let primary_busy =
                match self.trigger_shutter(REMOTE_RELEASE_AF, &mut pending_requests, debug, &t0) {
                    Ok(()) => false,
                    Err(err) if is_device_busy(&err) => {
                        if debug {
                            eprintln!(
                                "[cam +{}ms] AF release returned 0x2019 Device Busy; falling back to non-AF release",
                                t0.elapsed().as_millis()
                            );
                        }
                        true
                    }
                    Err(err) => return Err(err),
                };

            let primary_req = if primary_busy {
                None
            } else {
                self.poll_for_jpeg_transfer(
                    &mut pending_requests,
                    &mut saw_non_jpeg,
                    PRIMARY_TRANSFER_POLLS,
                    debug,
                    &t0,
                )?
            };

            if should_run_non_af_fallback(
                primary_req.is_some(),
                saw_non_jpeg,
                pending_requests.len(),
            ) {
                if debug && !primary_busy {
                    eprintln!(
                        "[cam +{}ms] no 0xC186 after AF release; retrying non-AF release",
                        t0.elapsed().as_millis()
                    );
                }
                let _ = self.transport.command_no_data_retry_busy(
                    OP_EOS_AF_CANCEL,
                    &[],
                    3,
                    Duration::from_millis(50),
                );
                std::thread::sleep(AF_CANCEL_SETTLE_WAIT);
                for _ in 0..INTER_RELEASE_DRAIN_POLLS {
                    self.poll_transfer_requests_logged(
                        &mut pending_requests,
                        debug,
                        &t0,
                        "af-cancel",
                    )?;
                }
                if pending_requests.is_empty() {
                    if let Err(err) = self.trigger_shutter(
                        REMOTE_RELEASE_NON_AF,
                        &mut pending_requests,
                        debug,
                        &t0,
                    ) {
                        if err.is_disconnect() {
                            return Err(err);
                        }
                        if debug {
                            eprintln!(
                                "[cam +{}ms] non-AF fallback release error (ignored): {err}",
                                t0.elapsed().as_millis()
                            );
                        }
                    }
                }
                self.poll_for_jpeg_transfer(
                    &mut pending_requests,
                    &mut saw_non_jpeg,
                    FALLBACK_TRANSFER_POLLS,
                    debug,
                    &t0,
                )?
            } else {
                primary_req
            }
        };

        let req = jpeg_request.ok_or_else(|| {
            if saw_non_jpeg {
                CameraError::Protocol(
                    "capture produced only non-JPEG objects (set camera quality to JPEG or RAW+JPEG)"
                        .to_string(),
                )
            } else {
                CameraError::Protocol(
                    "capture produced no transfer request from camera (AF may have failed to lock; check subject distance or lighting)"
                        .to_string(),
                )
            }
        })?;

        // Guard the SDRAM handle so any size error, mid-download USB/PTP
        // error, or TransferComplete failure cancels it instead of pinning
        // camera SDRAM across future captures.
        let mut transfer_guard = TransferGuard::new(req.handle, |handle| {
            let _ = self
                .transport
                .command_no_data(OP_EOS_CANCEL_TRANSFER, &[handle]);
        });
        let total = req.compressed_size;
        if total == 0 || total > 64 * 1024 * 1024 {
            return Err(CameraError::Protocol(format!(
                "capture object reports implausible size {total}"
            )));
        }
        let mut data = Vec::with_capacity(total as usize);
        for (offset, len) in partial_chunk_plan(total) {
            let chunk = self.transport.command_with_data_retry_busy(
                OP_GET_PARTIAL_OBJECT,
                &[req.handle, offset, len],
                5,
                CAPTURE_BUSY_DELAY,
            )?;
            data.extend_from_slice(&chunk);
        }
        self.transport.command_no_data_retry_busy(
            OP_EOS_TRANSFER_COMPLETE,
            &[req.handle],
            5,
            CAPTURE_BUSY_DELAY,
        )?;
        transfer_guard.disarm();

        // Drain post-transfer events and cancel any trailing non-JPEG
        // transfer request (e.g. CR2 in RAW+JPEG mode) so SDRAM stays free.
        self.drain_and_cancel_trailing_transfers();

        let (width, height) = validate_jpeg_download(&data, req.compressed_size)?;
        Ok(CapturedImage {
            data,
            width,
            height,
        })
    }

    /// Set the EOS capture-target property (0xD11C) via
    /// EOS_SetDevicePropValueEx (0x9110). Measured values: 4 (Host/SDRAM)
    /// while capturing, 2 (SD card) otherwise.
    fn set_capture_target(&self, value: u32) -> Result<(), CameraError> {
        let payload = encode_eos_set_device_prop_value_ex(EOS_PROP_CAPTURE_TARGET, value);
        self.transport.command_with_data_out_retry_busy(
            OP_EOS_SET_DEVICE_PROP_VALUE_EX,
            &[],
            &payload,
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )
    }

    /// One EOS_GetEvent poll, returning the event payload when
    /// the camera reports pending events. Returns None when the
    /// event queue is empty or the poll fails; a poll error is
    /// non-fatal here, it only means this poll saw nothing.
    fn get_event_payload(&self) -> Option<Vec<u8>> {
        match self.transport.command(OP_EOS_GET_EVENT, &[]) {
            Ok((_response, data)) => data.map(|container| container.payload),
            Err(_) => None,
        }
    }

    /// Execute half-press, inter-release focus settle, full-press (with
    /// `0x2019` Device Busy retries), and button releases while preserving
    /// any `0xC186` transfer requests seen in `EOS_GetEvent` payloads.
    fn trigger_shutter(
        &self,
        af_mode: u32,
        pending_requests: &mut Vec<EosTransferRequest>,
        debug: bool,
        t0: &std::time::Instant,
    ) -> Result<(), CameraError> {
        let hp_start = std::time::Instant::now();
        self.transport.command_no_data_retry_busy(
            OP_EOS_REMOTE_RELEASE_ON,
            &[1, af_mode],
            CAPTURE_BUSY_ATTEMPTS,
            CAPTURE_BUSY_DELAY,
        )?;
        if debug {
            eprintln!(
                "[cam +{}ms] half-press(af={af_mode}) OK in {}ms",
                t0.elapsed().as_millis(),
                hp_start.elapsed().as_millis()
            );
        }
        for i in 0..INTER_RELEASE_DRAIN_POLLS {
            if i > 0 {
                std::thread::sleep(INTER_RELEASE_SETTLE_WAIT);
            }
            self.poll_transfer_requests_logged(
                pending_requests,
                debug,
                t0,
                "inter-release",
            )?;
        }
        let mut attempt = 0;
        let fp_start = std::time::Instant::now();
        let full_press = loop {
            match self
                .transport
                .command_no_data(OP_EOS_REMOTE_RELEASE_ON, &[2, af_mode])
            {
                Ok(()) => {
                    if debug {
                        eprintln!(
                            "[cam +{}ms] full-press(af={af_mode}) OK in {}ms (retries={attempt})",
                            t0.elapsed().as_millis(),
                            fp_start.elapsed().as_millis()
                        );
                    }
                    break Ok(());
                }
                Err(err) if is_device_busy(&err) && attempt < FULL_PRESS_RETRIES => {
                    attempt += 1;
                    if debug {
                        eprintln!(
                            "[cam +{}ms] full-press(af={af_mode}) BUSY, retry {attempt}",
                            t0.elapsed().as_millis()
                        );
                    }
                    std::thread::sleep(FULL_PRESS_RETRY_INTERVAL);
                    for _ in 0..INTER_RELEASE_DRAIN_POLLS {
                        self.poll_transfer_requests_logged(
                            pending_requests,
                            debug,
                            t0,
                            "fp-retry",
                        )?;
                    }
                }
                Err(err) => break Err(err),
            }
        };
        if let Err(err) = full_press {
            let _ = self
                .transport
                .command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[2]);
            let _ = self
                .transport
                .command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[1]);
            return Err(err);
        }
        self.transport.command_no_data_retry_busy(
            OP_EOS_REMOTE_RELEASE_OFF,
            &[2],
            5,
            CAPTURE_BUSY_DELAY,
        )?;
        self.poll_transfer_requests_logged(pending_requests, debug, t0, "off-2")?;
        self.transport.command_no_data_retry_busy(
            OP_EOS_REMOTE_RELEASE_OFF,
            &[1],
            5,
            CAPTURE_BUSY_DELAY,
        )?;
        self.poll_transfer_requests_logged(pending_requests, debug, t0, "off-1")?;
        Ok(())
    }

    /// Poll `EOS_GetEvent` up to `rounds` times (50 ms cadence) for a JPEG
    /// `0xC186` transfer request, cancelling any non-JPEG handles along the way.
    fn poll_for_jpeg_transfer(
        &self,
        pending_requests: &mut Vec<EosTransferRequest>,
        saw_non_jpeg: &mut bool,
        rounds: usize,
        debug: bool,
        t0: &std::time::Instant,
    ) -> Result<Option<EosTransferRequest>, CameraError> {
        for round in 0..rounds {
            if !pending_requests.is_empty() {
                let (picked, cancels) = partition_transfer_requests(pending_requests);
                pending_requests.clear();
                for handle in cancels {
                    *saw_non_jpeg = true;
                    let _ = self
                        .transport
                        .command_no_data(OP_EOS_CANCEL_TRANSFER, &[handle]);
                }
                if picked.is_some() {
                    return Ok(picked);
                }
            }
            if round + 1 < rounds {
                std::thread::sleep(CAPTURE_EVENT_POLL_INTERVAL);
                self.poll_transfer_requests_logged(pending_requests, debug, t0, "poll")?;
            }
        }
        Ok(None)
    }

    /// Poll EOS_GetEvent `count` times and discard payloads so camera
    /// event state advances the way libgphoto2 does during setup.
    fn drain_events(&self, count: usize) {
        for _ in 0..count {
            let _ = self.get_event_payload();
        }
    }

    /// Poll EOS_GetEvent once and append any `0xC186` transfer requests
    /// found in the payload to `out`. Propagates USB/protocol errors
    /// immediately while treating transient `0x2019` Device Busy as empty.
    fn poll_transfer_requests_logged(
        &self,
        out: &mut Vec<EosTransferRequest>,
        debug: bool,
        t0: &std::time::Instant,
        label: &str,
    ) -> Result<(), CameraError> {
        if let Some(payload) =
            classify_event_poll_result(self.transport.command(OP_EOS_GET_EVENT, &[]))?
        {
            if debug && payload.len() > 8 {
                eprintln!(
                    "[cam +{}ms] {label}: {}",
                    t0.elapsed().as_millis(),
                    format_eos_event_summary(Some(&payload))
                );
            }
            out.extend(parse_eos_transfer_requests(&payload));
        }
        Ok(())
    }

    /// Drain post-transfer EOS_GetEvent responses briefly and cancel any
    /// trailing `0xC186` transfer requests (such as CR2 in RAW+JPEG mode).
    fn drain_and_cancel_trailing_transfers(&self) {
        let mut waited_once = false;
        for _ in 0..POST_TRANSFER_DRAIN_POLLS {
            match self.get_event_payload() {
                Some(payload) => {
                    let requests = parse_eos_transfer_requests(&payload);
                    for req in &requests {
                        let _ = self
                            .transport
                            .command_no_data(OP_EOS_CANCEL_TRANSFER, &[req.handle]);
                    }
                    if payload.len() <= 8 {
                        if waited_once {
                            break;
                        }
                        waited_once = true;
                        std::thread::sleep(POST_TRANSFER_DRAIN_WAIT);
                    }
                }
                None => break,
            }
        }
    }
}

impl CameraBackend for Camera {
    fn model(&self) -> &str {
        Camera::model(self)
    }

    fn ping(&self) -> Result<(), CameraError> {
        Camera::ping(self)
    }

    fn start_live_view(&self) -> Result<(), CameraError> {
        Camera::start_live_view(self)
    }

    fn stop_live_view(&self) {
        Camera::stop_live_view(self);
    }

    fn live_view_frame(&self) -> Result<Vec<u8>, CameraError> {
        Camera::live_view_frame(self)
    }

    fn capture_bytes(&self) -> Result<CapturedImage, CameraError> {
        Camera::capture_bytes(self)
    }

    fn capture_bytes_with_options(&self, skip_af: bool) -> Result<CapturedImage, CameraError> {
        Camera::capture_bytes_with_options(self, skip_af)
    }

    fn capture_to(&self, path: &Path) -> Result<CaptureResult, CameraError> {
        Camera::capture_to(self, path)
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // Best effort: stop live view first so the camera is not left
        // streaming, then run libgphoto2's measured EOS remote/event
        // teardown (usbmon-gphoto2.txt tids 62-66, gphoto2-debug.log
        // lines 17648-17693) before CloseSession so the camera finishes
        // its internal post-capture / mirror-drop cleanup before the
        // next session opens. Neither step must panic on teardown.
        if self.live_view_started.get() {
            stop_live_view(&self.transport);
        }
        let _ = self
            .transport
            .command_no_data(OP_EOS_SET_REMOTE_MODE, &[0]);
        let _ = self
            .transport
            .command_no_data(OP_EOS_SET_REMOTE_MODE, &[1]);
        let _ = self
            .transport
            .command_no_data(OP_EOS_SET_EVENT_MODE, &[0]);
        let _ = self
            .transport
            .command_no_data(OP_EOS_SET_REMOTE_MODE, &[1]);
        if !self.transport.manages_session() {
            let _ = self.transport.command_no_data(OP_CLOSE_SESSION, &[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CameraError;

    #[test]
    fn device_busy_matches_only_0x2019() {
        assert!(is_device_busy(&CameraError::Ptp(0x2019)));
        assert!(!is_device_busy(&CameraError::Ptp(0x2001)));
        assert!(!is_device_busy(&CameraError::NotFound));
    }

    #[test]
    fn partition_transfer_requests_picks_jpeg_and_cancels_non_jpegs() {
        let cr2 = EosTransferRequest {
            handle: 0x3004_dfc1,
            object_format: 0xB103,
            compressed_size: 21_685_257,
        };
        let jpg = EosTransferRequest {
            handle: 0x3004_dfc2,
            object_format: OBJECT_FORMAT_JPEG,
            compressed_size: 3_099_666,
        };
        let (picked, cancels) = partition_transfer_requests(&[cr2.clone(), jpg.clone()]);
        assert_eq!(picked, Some(jpg));
        assert_eq!(cancels, vec![0x3004_dfc1]);

        // Only non-JPEG present: return None and cancel it so polling continues.
        let (picked, cancels) = partition_transfer_requests(&[cr2]);
        assert_eq!(picked, None);
        assert_eq!(cancels, vec![0x3004_dfc1]);
    }

    #[test]
    fn classify_event_poll_propagates_usb_errors_and_retries_device_busy() {
        use crate::ptp::{Container, CONTAINER_DATA, CONTAINER_RESPONSE, RC_OK};

        let resp = Container {
            container_type: CONTAINER_RESPONSE,
            code: RC_OK,
            transaction_id: 1,
            payload: vec![],
        };
        let data = Container {
            container_type: CONTAINER_DATA,
            code: OP_EOS_GET_EVENT,
            transaction_id: 1,
            payload: vec![1, 2, 3, 4],
        };
        assert_eq!(
            classify_event_poll_result(Ok((resp, Some(data)))).unwrap(),
            Some(vec![1, 2, 3, 4])
        );
        assert_eq!(
            classify_event_poll_result(Err(CameraError::Ptp(RC_DEVICE_BUSY))).unwrap(),
            None
        );
        assert!(matches!(
            classify_event_poll_result(Err(CameraError::Usb("No such device".to_string()))),
            Err(CameraError::Usb(_))
        ));
        assert!(matches!(
            classify_event_poll_result(Err(CameraError::Usb("Operation timed out".to_string()))),
            Err(CameraError::Usb(_))
        ));
        assert!(matches!(
            classify_event_poll_result(Err(CameraError::Protocol("bad".to_string()))),
            Err(CameraError::Protocol(_))
        ));
    }

    #[test]
    fn transfer_guard_cancels_on_drop_unless_disarmed() {
        let cancelled = Cell::new(None);
        {
            let _guard = TransferGuard::new(0x3004_e1a2, |h| cancelled.set(Some(h)));
        }
        assert_eq!(cancelled.get(), Some(0x3004_e1a2));

        let cancelled2 = Cell::new(None);
        {
            let mut guard = TransferGuard::new(0x3004_e1a2, |h| cancelled2.set(Some(h)));
            guard.disarm();
        }
        assert_eq!(cancelled2.get(), None);
    }

    #[test]
    fn stop_live_view_flag_clears_and_invokes_stop_only_when_active() {
        let active = Cell::new(true);
        let calls = Cell::new(0);
        clear_live_view_state(&active, || calls.set(calls.get() + 1));
        assert!(!active.get());
        assert_eq!(calls.get(), 1);

        clear_live_view_state(&active, || calls.set(calls.get() + 1));
        assert!(!active.get());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn camera_backend_trait_is_object_safe_and_implemented_for_camera() {
        fn assert_backend<T: CameraBackend + Send>() {}
        assert_backend::<Camera>();
        let _boxed: Option<Box<dyn CameraBackend>> = None;
    }

    #[test]
    fn non_af_fallback_runs_only_when_no_transfer_requests_arrived() {
        assert!(should_run_non_af_fallback(false, false, 0));
        assert!(!should_run_non_af_fallback(true, false, 0));
        assert!(!should_run_non_af_fallback(false, true, 0));
        assert!(!should_run_non_af_fallback(false, false, 1));
    }
}
