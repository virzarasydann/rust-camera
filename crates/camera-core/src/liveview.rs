//! Live View frames for the Canon EOS 3000D.
//!
//! Sequence MEASURED on a real 3000D (gphoto2 --debug,
//! `--capture-preview`, 2026-11-30, log
//! `/home/virza/gphoto2-debug.log`):
//! SetRemoteMode (0x9114, 1), SetEventMode (0x9115, 1),
//! SetDevicePropValueEx (0x9110) property 0xD1B0 = 2 (Live View
//! output to PC), then loop EOS_GetEvent (0x9116) ->
//! GetViewFinderData (0x9153) with params (0x200000, 0, 0),
//! retrying on NotReady (0xA102). There is NO InitiateViewfinder
//! (0x9151) on this body, and no TerminateViewfinder (0x9152):
//! the teardown is AfCancel (0x9160) then 0x9110 property
//! 0xD11C = 2 (capture target back to card). The 0x9110 payload
//! is the EOS encoding: 12 bytes, (0x0c, property, value), sent
//! as a data-phase payload with no command params — verified
//! byte-for-byte from the debug log hexdump. The standard PTP
//! SetDevicePropValue (0x1016) is NOT used for this.
//!
//! Two values confirmed by the measured log (not emulator):
//! - The 0x9110 init sends property 0xD1B0 = 2. The camera's
//!   following GetEvent reports `prop d1b0 value == 0x80000002`
//!   (EOS_EVFOutputDevice); the 0x80000000 bit is the camera's
//!   own representation, the value sent is 2. digiCamControl
//!   confirms the same: StartLiveView sets 0xD1B0 = 2,
//!   StopLiveView sets it to 0.
//! - GetViewFinderData params are (0x200000, 0, 0). The
//!   digiCamControl PTP path uses 0x00100000 for the same call,
//!   but the measured value on this camera is 0x200000, so
//!   that is what is sent here.
//! - NotReady warm-up: the measured log shows 4 NotReady
//!   (0xA102) answers, the 5th attempt succeeding. The
//!   20-attempt budget covers this with room to spare.
//!
//! Frame size is never assumed: each frame's pixel size is read
//! from the JPEG SOF marker in the returned bytes (see
//! `parse_jpeg_dimensions` in `ptp.rs`). The measured frame is
//! 1056x704, but that figure appears nowhere in this file, not
//! even as a default.

use std::time::Duration;

use crate::error::CameraError;
use crate::ptp::{
    encode_eos_set_device_prop_value_ex, OP_EOS_GET_EVENT,
    OP_EOS_GET_VIEWFINDER_DATA, OP_EOS_SET_DEVICE_PROP_VALUE_EX,
    OP_EOS_SET_EVENT_MODE, OP_EOS_SET_REMOTE_MODE, RC_CANON_NOT_READY,
};
use crate::transport::Transport;

/// EOS viewfinder output device property (0xD1B0).
/// Measured: the preview debug log shows 0x9110 setting this
/// property to 2 before the first GetViewFinderData, and the
/// following GetEvent reports it as EOS_EVFOutputDevice.
/// digiCamControl confirms the same property and values.
pub const PROP_EOS_VF_OUTPUT: u16 = 0xD1B0;

/// Value meaning "PC" for `PROP_EOS_VF_OUTPUT`. Measured: the
/// 0x9110 data payload in the preview debug log is
/// (0x0c, 0xD1B0, 2). The camera then reports the property as
/// 0x80000002; the top bit is the camera's own representation,
/// not part of the value sent.
pub const VF_OUTPUT_PC: u32 = 2;

/// Value meaning "off" for `PROP_EOS_VF_OUTPUT`. Confirmed by
/// digiCamControl's StopLiveView (0xD1B0 = 0).
pub const VF_OUTPUT_OFF: u32 = 0;

/// First parameter of GetViewFinderData (0x9153). Measured:
/// the preview debug log sends (0x200000, 0x0, 0x0) on every
/// attempt. digiCamControl's PTP path uses 0x00100000 for the
/// same call; the measured value on this camera wins.
pub const VIEWFINDER_DATA_PARAM: u32 = 0x200000;

/// How many GetViewFinderData attempts one `fetch_frame` call
/// makes before giving up. The real 3000D warm-up is 4 NotReady
/// answers (measured 2026-11-30); the budget is generous.
pub const MAX_FRAME_ATTEMPTS: usize = 20;

/// Pause between GetViewFinderData attempts while waiting out a
/// NotReady / Device Busy burst or an empty frame.
pub const FRAME_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// PTP response code for Device Busy (transient during camera orientation
/// or metering adjustments while streaming Live View).
const RC_DEVICE_BUSY: u16 = 0x2019;

/// True when a GetViewFinderData PTP error is transient and should be
/// retried within `MAX_FRAME_ATTEMPTS` instead of killing Live View.
fn is_retryable_live_view_error(err: &CameraError) -> bool {
    matches!(
        err,
        CameraError::Ptp(code) if *code == RC_CANON_NOT_READY || *code == RC_DEVICE_BUSY
    )
}

/// Retries when starting Live View hits transient Device Busy (0x2019)
/// right after a still capture completes.
const START_LV_BUSY_ATTEMPTS: usize = 10;
const START_LV_BUSY_DELAY: Duration = Duration::from_millis(100);

/// Start live view on an already-open camera: remote mode on,
/// event mode on, then SetDevicePropValueEx (0x9110) property
/// 0xD1B0 = 2 (Live View output to PC). No InitiateViewfinder
/// (0x9151): the measured sequence has none on this body.
/// The dial must be in a photo mode; still shooting is invalid
/// in Movie mode.
pub fn start_live_view(transport: &Transport) -> Result<(), CameraError> {
    transport.command_no_data_retry_busy(
        OP_EOS_SET_REMOTE_MODE,
        &[1],
        START_LV_BUSY_ATTEMPTS,
        START_LV_BUSY_DELAY,
    )?;
    transport.command_no_data_retry_busy(
        OP_EOS_SET_EVENT_MODE,
        &[1],
        START_LV_BUSY_ATTEMPTS,
        START_LV_BUSY_DELAY,
    )?;
    // Measured init: EOS 0x9110, no command params, 12-byte
    // data payload (0x0c, property, value). The standard PTP
    // 0x1016 encoding is not what libgphoto2 sends here.
    let payload = encode_eos_set_device_prop_value_ex(
        PROP_EOS_VF_OUTPUT as u32,
        VF_OUTPUT_PC,
    );
    transport.command_with_data_out_retry_busy(
        OP_EOS_SET_DEVICE_PROP_VALUE_EX,
        &[],
        &payload,
        START_LV_BUSY_ATTEMPTS,
        START_LV_BUSY_DELAY,
    )?;
    Ok(())
}

/// Retries when stopping Live View hits transient Device Busy (0x2019)
/// right after a GetViewFinderData frame.
const STOP_LV_MAX_ATTEMPTS: usize = 5;
const STOP_LV_RETRY_INTERVAL: Duration = Duration::from_millis(50);
const STOP_LV_DRAIN_POLLS: usize = 2;

/// Retryable stop-Live-View helper: retries transient busy/not-ready errors
/// and drains camera events once `0xD1B0 = 0` succeeds so the mirror drop
/// completes cleanly before still capture starts.
fn stop_live_view_with(
    mut send_off: impl FnMut() -> Result<(), CameraError>,
    mut drain: impl FnMut(),
    mut sleep: impl FnMut(Duration),
) -> bool {
    for attempt in 0..STOP_LV_MAX_ATTEMPTS {
        match send_off() {
            Ok(()) => {
                for _ in 0..STOP_LV_DRAIN_POLLS {
                    drain();
                }
                return true;
            }
            Err(ref err) if is_retryable_live_view_error(err) => {
                if attempt + 1 < STOP_LV_MAX_ATTEMPTS {
                    sleep(STOP_LV_RETRY_INTERVAL);
                }
            }
            Err(_) => return false,
        }
    }
    false
}

/// Stop live view. Best effort: errors are ignored because this
/// also runs from `Camera::drop`. Sends 0x9110 property 0xD1B0
/// = 0 (Live View off), retrying transient `0x2019` Device Busy
/// responses and draining EOS events so the mirror drop finishes
/// cleanly before a still capture begins. No TerminateViewfinder
/// (0x9152): the measured sequence has none on this body.
pub fn stop_live_view(transport: &Transport) {
    let payload = encode_eos_set_device_prop_value_ex(
        PROP_EOS_VF_OUTPUT as u32,
        VF_OUTPUT_OFF,
    );
    let _ = stop_live_view_with(
        || {
            transport.command_with_data_out(
                OP_EOS_SET_DEVICE_PROP_VALUE_EX,
                &[],
                &payload,
            )
        },
        || poll_event(transport),
        std::thread::sleep,
    );
}

/// One EOS_GetEvent poll, best effort: the payload and any error
/// are ignored. The measured loop polls GetEvent before every
/// GetViewFinderData attempt; the poll only lets the camera
/// advance its event state, it never decides anything.
fn poll_event(transport: &Transport) {
    let _ = transport.command(OP_EOS_GET_EVENT, &[]);
}

/// Request one live-view frame and return its JPEG bytes.
///
/// Each attempt is preceded by an EOS_GetEvent poll, as the
/// measured sequence does. Retries within the attempt budget
/// when the camera answers NotReady (0xA102) or returns a
/// payload with no complete JPEG (warm-up / transient empty
/// frame). A real transport or PTP error other than NotReady
/// is returned immediately. After the budget is exhausted,
/// returns `Protocol`: the camera never produced a frame.
pub fn fetch_frame(transport: &Transport) -> Result<Vec<u8>, CameraError> {
    for attempt in 0..MAX_FRAME_ATTEMPTS {
        poll_event(transport);
        match transport.command_with_data(
            OP_EOS_GET_VIEWFINDER_DATA,
            &[VIEWFINDER_DATA_PARAM, 0, 0],
        ) {
            Ok(payload) => {
                if let Ok(frame) = extract_jpeg_frame(&payload) {
                    return Ok(frame);
                }
                // Payload with no complete JPEG: warm-up or
                // transient empty frame. Retry within the budget.
            }
            Err(ref err) if is_retryable_live_view_error(err) => {
                // Camera warming up or momentarily busy (e.g. orientation/AE
                // shift while tilting): retry, never kill Live View here.
            }
            Err(err) => return Err(err),
        }
        if attempt + 1 < MAX_FRAME_ATTEMPTS {
            std::thread::sleep(FRAME_RETRY_INTERVAL);
        }
    }
    Err(CameraError::Protocol(format!(
        "GetViewFinderData returned no JPEG frame after {MAX_FRAME_ATTEMPTS} attempts"
    )))
}

/// Pull the JPEG frame out of a GetViewFinderData payload.
///
/// The payload may be a bare JPEG, or a JPEG with a small header
/// in front of it (the EOS viewfinder payload format is
/// TO-VERIFY on the 3000D). The frame starts at the first SOI
/// marker (0xFFD8) and ends at the last EOI marker (0xFFD9) after
/// it; bytes before the SOI and after the EOI are not part of the
/// frame. No frame size is assumed: the caller reads the size
/// from the returned JPEG's SOF marker.
pub fn extract_jpeg_frame(payload: &[u8]) -> Result<Vec<u8>, CameraError> {
    let start = payload
        .windows(2)
        .position(|w| w == [0xFF, 0xD8])
        .ok_or_else(|| {
            CameraError::Protocol(
                "live view payload contains no JPEG SOI marker".to_string(),
            )
        })?;
    let end = payload[start..]
        .windows(2)
        .rposition(|w| w == [0xFF, 0xD9])
        .ok_or_else(|| {
            CameraError::Protocol(
                "live view frame has no JPEG EOI marker (truncated frame)"
                    .to_string(),
            )
        })?;
    Ok(payload[start..start + end + 2].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_live_view_errors_include_not_ready_and_device_busy() {
        assert!(is_retryable_live_view_error(&CameraError::Ptp(
            RC_CANON_NOT_READY
        )));
        assert!(is_retryable_live_view_error(&CameraError::Ptp(0x2019)));
        assert!(!is_retryable_live_view_error(&CameraError::Ptp(0x2001)));
        assert!(!is_retryable_live_view_error(&CameraError::Ptp(0x2002)));
        assert!(!is_retryable_live_view_error(&CameraError::Protocol(
            "bad".to_string()
        )));
        assert!(!is_retryable_live_view_error(&CameraError::Usb(
            "No such device".to_string()
        )));
    }

    #[test]
    fn stop_live_view_retries_busy_and_drains_on_success() {
        let mut attempts = 0usize;
        let mut drains = 0usize;
        let mut sleeps = 0usize;
        let ok = stop_live_view_with(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(CameraError::Ptp(RC_DEVICE_BUSY))
                } else {
                    Ok(())
                }
            },
            || drains += 1,
            |_| sleeps += 1,
        );
        assert!(ok);
        assert_eq!(attempts, 3);
        assert_eq!(sleeps, 2);
        assert_eq!(drains, STOP_LV_DRAIN_POLLS);

        // Fatal USB disconnect stops immediately without sleeping or draining.
        let mut fatal_attempts = 0usize;
        let mut fatal_drains = 0usize;
        let mut fatal_sleeps = 0usize;
        let ok_fatal = stop_live_view_with(
            || {
                fatal_attempts += 1;
                Err(CameraError::Usb("No such device".to_string()))
            },
            || fatal_drains += 1,
            |_| fatal_sleeps += 1,
        );
        assert!(!ok_fatal);
        assert_eq!(fatal_attempts, 1);
        assert_eq!(fatal_sleeps, 0);
        assert_eq!(fatal_drains, 0);
    }
}
