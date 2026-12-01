//! Long-hold capture test (Canon EOS 3000D).
//!
//! Hypothesis (Task 3 rework, reopened 2026-12-01): run 23 — the
//! user heard ONE shutter click during our standard capture test,
//! but no file appeared on the card (checked immediately and after
//! 2.5 min, both 122 files, latest IMG_4305). So the shutter fires
//! mechanically, but the image is not saved to the card. The
//! diagnosis is reframed: the trigger works; the problem is the
//! save path. The new hypothesis is that ReleaseOff is sent too
//! fast after the full-press, interrupting the camera before it
//! finishes writing the image. This test holds the full-press for
//! 3 seconds with NO command sent (no GetEvent, no ReleaseOff —
//! just a sleep) before releasing, to give the camera time to
//! finish the exposure and start writing.
//!
//! Note: the timed replay (run 20) matched libgphoto2's command
//! gaps and still failed, so this is a weaker hypothesis than the
//! replay — but it is a clean, isolated test of the hold time,
//! and the user authorized it.
//!
//! This is a test, not a production change: it does NOT call
//! `capture_to` and does NOT change it. The production capture
//! path is untouched at HEAD 3c82fbe. The setup is the standard
//! capture-path setup (same as `capture_to` / replay.rs), so the
//! only variable is the 3 s hold after the full-press.
//!
//! Needs a real Canon EOS 3000D attached, dial in a photo mode,
//! Wi-Fi off. It is #[ignore]d in the default suite. Run it
//! explicitly on the laptop with the camera connected:
//! `cargo test -p camera-core --test long_hold -- --ignored --nocapture`
//! It fails loudly if no camera is attached or the camera cannot
//! be opened.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use camera_core::ptp::{
    encode_eos_set_device_prop_value_ex, parse_device_info, parse_object_handles,
    parse_object_info, partial_chunk_plan, validate_jpeg_download,
    EOS_PROP_CAPTURE_TARGET, OBJECT_FORMAT_JPEG, OP_CLOSE_SESSION,
    OP_EOS_GET_DEVICE_INFO_EX, OP_EOS_GET_EVENT, OP_EOS_GET_OBJECT_INFO_EX,
    OP_EOS_GET_STORAGE_IDS, OP_EOS_GET_STORAGE_INFO, OP_EOS_PCHDD_CAPACITY,
    OP_EOS_REMOTE_RELEASE_OFF, OP_EOS_REMOTE_RELEASE_ON,
    OP_EOS_REQUEST_DEVICE_PROP_VALUE, OP_EOS_SET_DEVICE_PROP_VALUE_EX,
    OP_EOS_SET_EVENT_MODE, OP_EOS_SET_REMOTE_MODE,
    OP_EOS_SET_REQUEST_OLC_INFO_GROUP, OP_EOS_TRANSFER_COMPLETE,
    OP_GET_DEVICE_INFO, OP_GET_OBJECT_HANDLES, OP_GET_OBJECT_INFO,
    OP_GET_PARTIAL_OBJECT, OP_GET_STORAGE_IDS, OP_OPEN_SESSION,
    PREAMBLE_STORAGE_ID,
};
use camera_core::usb::{UsbTransport, CANON_VENDOR_ID};
use camera_core::CameraError;

/// EOS AfCancel (0x9160), sent by libgphoto2 in teardown (usbmon
/// capture A tid 58; control3 debug log). No constant for it exists
/// in ptp.rs because it is not part of the capture path; the value
/// is measured, not guessed.
const OP_EOS_AF_CANCEL: u16 = 0x9160;

/// PTP session ID, same as Camera::open uses.
const SESSION_ID: u32 = 1;

/// Wait between the half-press and the full-press, no commands
/// sent. The capture path's inter-release idle is ~1 s.
const INTER_RELEASE_WAIT: Duration = Duration::from_millis(1000);
/// Hold after the full-press before ReleaseOff: the variable under
/// test. No commands are sent during the hold — just a sleep — so
/// the camera has time to finish the exposure and start writing.
const FULL_PRESS_HOLD: Duration = Duration::from_millis(3000);

/// Poll cadence after the release, matching the replay test's 50 ms
/// GetEvent polling (libgphoto2 polls GetEvent every ~50 ms in
/// usbmon capture A).
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Poll budget: 300 rounds x 50 ms = 15 s, same total as
/// capture_to's 30 x 500 ms.
const POLL_ROUNDS: usize = 300;

/// Outcome of a successful long-hold capture: the downloaded JPEG
/// and the two timings that decide the hypothesis.
struct LongHoldOutcome {
    path: PathBuf,
    width: u32,
    height: u32,
    bytes: u64,
    half_press_ms: u128,
    full_press_ms: u128,
}

/// One EOS_GetEvent poll, returning the event payload when the
/// camera reports pending events. None when the queue is empty or
/// the poll fails; a poll error is non-fatal here, it only means
/// this poll saw nothing.
fn get_event_payload(transport: &UsbTransport) -> Option<Vec<u8>> {
    match transport.command(OP_EOS_GET_EVENT, &[]) {
        Ok((_response, data)) => data.map(|container| container.payload),
        Err(_) => None,
    }
}

/// List the object handles on the camera (all storages, all formats).
fn object_handles(transport: &UsbTransport) -> Result<Vec<u32>, CameraError> {
    let data = transport.command_with_data(OP_GET_OBJECT_HANDLES, &[0xFFFF_FFFF, 0, 0])?;
    parse_object_handles(&data)
}

/// Set the EOS capture-target property (0xD11C) via
/// EOS_SetDevicePropValueEx (0x9110). Values measured: 4 while
/// capturing, 2 (card) otherwise.
fn set_capture_target(transport: &UsbTransport, value: u32) -> Result<(), CameraError> {
    let payload = encode_eos_set_device_prop_value_ex(EOS_PROP_CAPTURE_TARGET, value);
    transport.command_with_data_out(OP_EOS_SET_DEVICE_PROP_VALUE_EX, &[], &payload)
}

/// Standard capture-path setup, then half-press, ~1 s wait,
/// full-press, a 3 s hold with NO command sent, then ReleaseOff
/// (2), GetEvent, ReleaseOff (1), GetEvent, then the poll loop.
/// Returns the downloaded JPEG and the half-press / full-press
/// answer times. Does NOT send CloseSession; the caller does that,
/// so the session is closed even on failure.
fn run_long_hold(transport: &UsbTransport) -> Result<LongHoldOutcome, CameraError> {
    // Session open.
    transport.command_no_data(OP_OPEN_SESSION, &[SESSION_ID])?;
    let info_data = transport.command_with_data(OP_GET_DEVICE_INFO, &[])?;
    let info = parse_device_info(&info_data)?;
    eprintln!("[long-hold] model: {}", info.model);
    // Baseline at the start (capture_to fix round 8): the baseline
    // is taken before the setup so the poll can diff against it.
    let handles_before = object_handles(transport)?;
    eprintln!("[long-hold] handles before: {}", handles_before.len());
    // Setup, same as capture_to / replay.rs, back-to-back, no sleeps.
    transport.command_no_data(OP_EOS_SET_REMOTE_MODE, &[1])?;
    let _ = transport.command_with_data(OP_GET_STORAGE_IDS, &[])?;
    let _ = transport.command_with_data(OP_GET_STORAGE_IDS, &[])?;
    let _ = transport.command_with_data(
        OP_EOS_GET_OBJECT_INFO_EX,
        &[PREAMBLE_STORAGE_ID, 0xFFFF_FFFF, 0x100000],
    )?;
    let _ = transport.command_with_data(
        OP_EOS_GET_OBJECT_INFO_EX,
        &[PREAMBLE_STORAGE_ID, 0xFFFF_FFFF, 0x100000],
    )?;
    transport.command_no_data(OP_EOS_SET_REMOTE_MODE, &[1])?;
    transport.command_no_data(OP_EOS_SET_EVENT_MODE, &[1])?;
    transport.command_no_data(OP_EOS_SET_REQUEST_OLC_INFO_GROUP, &[0x1fff])?;
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    for prop in [0xd115, 0xd1d0, 0xd1d1, 0xd1af] {
        transport.command_no_data(OP_EOS_REQUEST_DEVICE_PROP_VALUE, &[prop])?;
    }
    let _ = transport.command_with_data(OP_EOS_GET_DEVICE_INFO_EX, &[])?;
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    set_capture_target(transport, 4)?;
    transport.command_no_data(OP_EOS_PCHDD_CAPACITY, &[0x0fff_ffff, 0x1000, 0x1])?;
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    let _ = transport.command_with_data(OP_GET_DEVICE_INFO, &[])?;
    let _ = transport.command_with_data(OP_EOS_GET_STORAGE_IDS, &[])?;
    let _ = transport.command_with_data(OP_EOS_GET_STORAGE_INFO, &[PREAMBLE_STORAGE_ID])?;
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    // Half-press, timed. The answer time is recorded: libgphoto2's
    // half-press takes ~1.0-1.4 s, ours 6-494 ms.
    eprintln!("[long-hold] release on (1, 0)");
    let half_press_start = Instant::now();
    transport.command_no_data(OP_EOS_REMOTE_RELEASE_ON, &[1, 0])?;
    let half_press_ms = half_press_start.elapsed().as_millis();
    eprintln!("[long-hold] half-press answered in {} ms", half_press_ms);
    // Inter-release wait: ~1 s, no commands sent.
    eprintln!("[long-hold] inter-release wait ~1 s, no polling");
    std::thread::sleep(INTER_RELEASE_WAIT);
    // Full-press: once, no retry. If the camera answers Device
    // Busy, that is the result.
    eprintln!("[long-hold] release on (2, 0)");
    let full_press_start = Instant::now();
    let full_press = transport.command_no_data(OP_EOS_REMOTE_RELEASE_ON, &[2, 0]);
    let full_press_ms = full_press_start.elapsed().as_millis();
    if let Err(err) = full_press {
        eprintln!(
            "[long-hold] full-press answered in {} ms with error: {:?}",
            full_press_ms, err
        );
        // The half-press is still held; release it best effort.
        let _ = transport.command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[2]);
        let _ = transport.command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[1]);
        return Err(err);
    }
    eprintln!("[long-hold] full-press answered in {} ms", full_press_ms);
    // THE HOLD: 3 s with NO command sent — no GetEvent, no
    // ReleaseOff, just a sleep — so the camera has time to finish
    // the exposure and start writing before it is released.
    eprintln!("[long-hold] holding full-press 3 s, no commands");
    std::thread::sleep(FULL_PRESS_HOLD);
    // Release-off: ReleaseOff(2), GetEvent, ReleaseOff(1), GetEvent.
    eprintln!("[long-hold] release off (2)");
    transport.command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[2])?;
    let _ = get_event_payload(transport);
    eprintln!("[long-hold] release off (1)");
    transport.command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[1])?;
    let _ = get_event_payload(transport);
    // Poll loop: GetEvent + GetObjectHandles every 50 ms, up to
    // 15 s, until a new handle appears.
    let mut new_handles = Vec::new();
    for round in 0..POLL_ROUNDS {
        let _ = get_event_payload(transport);
        let handles_after = object_handles(transport)?;
        new_handles = handles_after
            .into_iter()
            .filter(|h| !handles_before.contains(h))
            .collect();
        eprintln!("[long-hold] poll {}: new handles: {}", round, new_handles.len());
        if !new_handles.is_empty() {
            break;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    if new_handles.is_empty() {
        return Err(CameraError::Protocol(
            "long-hold produced no new object on the camera".to_string(),
        ));
    }
    eprintln!("[long-hold] new handles: {new_handles:?}");
    // Download: GetObjectInfo, pick the JPEG, 1 MiB
    // GetPartialObject chunks, TransferComplete. Same validation
    // as capture_to / replay.rs.
    let mut infos = Vec::new();
    for candidate in &new_handles {
        let info_data = transport.command_with_data(OP_GET_OBJECT_INFO, &[*candidate])?;
        infos.push((*candidate, parse_object_info(&info_data)?));
    }
    let (handle, info) = infos
        .iter()
        .find(|(_, info)| info.object_format == OBJECT_FORMAT_JPEG)
        .or(infos.first())
        .map(|(handle, info)| (*handle, info.clone()))
        .ok_or_else(|| {
            CameraError::Protocol("long-hold produced no new object on the camera".to_string())
        })?;
    let total = info.compressed_size;
    if total == 0 || total > 64 * 1024 * 1024 {
        return Err(CameraError::Protocol(format!(
            "long-hold object reports implausible size {total}"
        )));
    }
    let mut data = Vec::with_capacity(total as usize);
    for (offset, len) in partial_chunk_plan(total) {
        let chunk = transport.command_with_data(OP_GET_PARTIAL_OBJECT, &[handle, offset, len])?;
        data.extend_from_slice(&chunk);
    }
    transport.command_no_data(OP_EOS_TRANSFER_COMPLETE, &[handle])?;
    let (width, height) = validate_jpeg_download(&data, info.compressed_size)?;
    let path = Path::new("/tmp/camera-rust-long-hold.jpg");
    std::fs::write(path, &data).map_err(|err| {
        CameraError::Protocol(format!(
            "failed to write long-hold capture to {}: {err}",
            path.display()
        ))
    })?;
    // Teardown on success (same as replay.rs / libgphoto2): get
    // events, AfCancel, capture target back to 2, remote/event
    // modes reset.
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    transport.command_no_data(OP_EOS_AF_CANCEL, &[])?;
    set_capture_target(transport, 2)?;
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    transport.command_no_data(OP_EOS_SET_REMOTE_MODE, &[0])?;
    transport.command_no_data(OP_EOS_SET_REMOTE_MODE, &[1])?;
    transport.command_no_data(OP_EOS_SET_EVENT_MODE, &[0])?;
    transport.command_no_data(OP_EOS_SET_REMOTE_MODE, &[1])?;
    Ok(LongHoldOutcome {
        path: path.to_path_buf(),
        width,
        height,
        bytes: data.len() as u64,
        half_press_ms,
        full_press_ms,
    })
}

#[test]
#[ignore]
fn long_hold_after_full_press_fires_shutter() {
    // Fails loudly if no camera is attached or the camera cannot
    // be opened: a missing camera is a failure, not a skip (the
    // capture test's skip path hid real failures in runs 15/16).
    let pids = UsbTransport::product_ids_for_vendor(CANON_VENDOR_ID)
        .expect("list Canon devices on USB");
    assert_eq!(
        pids.len(),
        1,
        "expected exactly one Canon device, found product IDs: {pids:?}"
    );
    let transport = UsbTransport::open(CANON_VENDOR_ID, pids[0]).expect("open the camera");
    let outcome = run_long_hold(&transport);
    // Close the session best effort, mirroring libgphoto2's teardown,
    // even when the test failed.
    let _ = transport.command_no_data(OP_CLOSE_SESSION, &[SESSION_ID]);
    let outcome = outcome.expect("long-hold capture failed");
    eprintln!(
        "[long-hold] downloaded {} bytes, {}x{}, half-press {} ms, full-press {} ms, file {}",
        outcome.bytes,
        outcome.width,
        outcome.height,
        outcome.half_press_ms,
        outcome.full_press_ms,
        outcome.path.display()
    );
    assert_eq!(outcome.width, 5184);
    assert_eq!(outcome.height, 3456);
}
