//! Timed replay of the libgphoto2 capture session (usbmon capture A).
//!
//! After nine fix rounds exhausted every verified PTP/USB difference,
//! the one unexplained anomaly is the half-press answer time:
//! libgphoto2's half-press takes ~1.0-1.4 s (the camera does the
//! half-press work), ours takes 200-442 ms and varies run to run,
//! and the shutter has fired exactly once in 19 hardware runs (run 9,
//! IMG_4304, never reproduced). The command streams are
//! byte-identical, so the difference must be in timing or sequence.
//! This test replays libgphoto2's full session exactly, with the
//! measured gaps, instead of guessing one more difference.
//!
//! Source: `/home/virza/usbmon-gphoto2.txt` (capture A, worked) and
//! `/home/virza/gphoto2-control3-debug.log` (a second gphoto2 capture
//! that worked), extracted in
//! `.superpowers/sdd/2026-11-29-camera-rust/timed-replay.md`.
//! The two gphoto2 sessions agree on the order and on the response
//! latencies (SetEventMode ~39 ms, 0x9110 ~11 ms, 0x911a ~30 ms,
//! half-press ~1.0-1.4 s, full-press ~19-25 ms). Two corrections to
//! the earlier transcription, both confirmed by usbmon:
//! (1) the ~1 s "idle" after the half-press is the half-press
//! RESPONSE latency, not a sleep — libgphoto2 sends the first
//! inter-release GetEvent 0.16 ms after the half-press response;
//! (2) the "25 ms + GetEvent" before ReleaseOff(2) is the
//! full-press response latency, and the GetEvent sits AFTER
//! ReleaseOff(2), not before it. This replay sends the commands
//! back-to-back with no sleeps in setup and release, exactly as A
//! does, and polls GetEvent every 50 ms after the release-off.
//!
//! The replay uses the existing transport (`UsbTransport`) directly,
//! so the bytes on the wire come from the same `command` /
//! `command_with_data` / `command_with_data_out` code the production
//! `capture_to` uses. It does NOT call `capture_to` and does NOT
//! change it: the production capture path is untouched at HEAD
//! f975207. The replay is a separate test file and a separate
//! code path.
//!
//! Needs a real Canon EOS 3000D attached, dial in a photo mode,
//! Wi-Fi off. It is #[ignore]d in the default suite. Run it
//! explicitly on the laptop with the camera connected:
//! `cargo test -p camera-core --test replay -- --ignored --nocapture`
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

/// Poll cadence after the release-off, matching libgphoto2's ~50 ms
/// GetEvent polling in usbmon capture A (gaps 50-200 ms there).
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Poll budget: 300 rounds x 50 ms = 15 s, same total as
/// capture_to's 30 x 500 ms.
const POLL_ROUNDS: usize = 300;

/// Outcome of a successful replay: the downloaded JPEG and the two
/// timings that decide the hypothesis.
struct ReplayOutcome {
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

/// Replay libgphoto2's capture session (usbmon capture A) exactly:
/// the same commands in the same order, back-to-back where A is
/// back-to-back (every setup and release gap in A is under 1 ms),
/// with no GetObjectHandles snapshot before the release and no
/// sleeps in the release. Returns the downloaded JPEG and the
/// half-press / full-press answer times. Does NOT send CloseSession;
/// the caller does that, so the session is closed even on failure.
fn run_replay(transport: &UsbTransport) -> Result<ReplayOutcome, CameraError> {
    // Session open (A tids 0-1).
    transport.command_no_data(OP_OPEN_SESSION, &[SESSION_ID])?;
    let info_data = transport.command_with_data(OP_GET_DEVICE_INFO, &[])?;
    let info = parse_device_info(&info_data)?;
    eprintln!("[replay] model: {}", info.model);
    // Setup (A tids 2-27), back-to-back, no sleeps. No
    // GetObjectHandles snapshot anywhere before the release: A
    // never sends one, and the baseline is taken after the
    // release-off instead.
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
    // Half-press (A tid 28). No sleep before it (A gap 0.106 ms).
    // The answer time is the measurement that decides the
    // hypothesis: libgphoto2's half-press takes ~1.0-1.4 s.
    eprintln!("[replay] release on (1, 0)");
    let half_press_start = Instant::now();
    transport.command_no_data(OP_EOS_REMOTE_RELEASE_ON, &[1, 0])?;
    let half_press_ms = half_press_start.elapsed().as_millis();
    eprintln!("[replay] half-press answered in {} ms", half_press_ms);
    // Inter-release (A tids 29-30): 2x GetEvent back-to-back, then
    // the full-press immediately. NO 1000 ms idle: the ~1 s in the
    // debug log is the half-press RESPONSE latency, not a sleep.
    let _ = get_event_payload(transport);
    let _ = get_event_payload(transport);
    // Full-press (A tid 31): once, no retry. If the camera answers
    // Device Busy, that is the result: matching A's timing did not
    // make the camera ready.
    eprintln!("[replay] release on (2, 0)");
    let full_press_start = Instant::now();
    let full_press = transport.command_no_data(OP_EOS_REMOTE_RELEASE_ON, &[2, 0]);
    let full_press_ms = full_press_start.elapsed().as_millis();
    if let Err(err) = full_press {
        eprintln!(
            "[replay] full-press answered in {} ms with error: {:?}",
            full_press_ms, err
        );
        // The half-press is still held; release it best effort.
        let _ = transport.command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[2]);
        let _ = transport.command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[1]);
        return Err(err);
    }
    eprintln!("[replay] full-press answered in {} ms", full_press_ms);
    // Release-off (A tids 32-34): ReleaseOff(2) immediately, then
    // GetEvent, then ReleaseOff(1) immediately. NO 25 ms / 5 ms
    // sleeps, and the GetEvent goes AFTER ReleaseOff(2) — the
    // fix-round-4 transcription had it before, which both gphoto2
    // sessions contradict.
    eprintln!("[replay] release off (2)");
    transport.command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[2])?;
    let _ = get_event_payload(transport);
    eprintln!("[replay] release off (1)");
    transport.command_no_data(OP_EOS_REMOTE_RELEASE_OFF, &[1])?;
    let _ = get_event_payload(transport);
    // Baseline AFTER the release-off (A sends no GetObjectHandles
    // before the release). Taken ~10 ms after the full-press; the
    // file appears ~700 ms later in A.
    let handles_before = object_handles(transport)?;
    eprintln!(
        "[replay] handles before (post release-off): {}",
        handles_before.len()
    );
    // Poll loop (A tids 35-45): GetEvent + GetObjectHandles every
    // 50 ms, up to 15 s, until a new handle appears. A polls
    // GetEvent only and reads the handle from the event; the
    // ObjectAdded event payload format is unverified, so the
    // handle is detected here with GetObjectHandles instead. It
    // runs only AFTER the release-off, so it cannot disturb the
    // shutter.
    let mut new_handles = Vec::new();
    for round in 0..POLL_ROUNDS {
        let _ = get_event_payload(transport);
        let handles_after = object_handles(transport)?;
        new_handles = handles_after
            .into_iter()
            .filter(|h| !handles_before.contains(h))
            .collect();
        eprintln!("[replay] poll {}: new handles: {}", round, new_handles.len());
        if !new_handles.is_empty() {
            break;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    if new_handles.is_empty() {
        return Err(CameraError::Protocol(
            "replay produced no new object on the camera".to_string(),
        ));
    }
    eprintln!("[replay] new handles: {new_handles:?}");
    // Download (A tids 46-52): GetObjectInfo, pick the JPEG,
    // 1 MiB GetPartialObject chunks, TransferComplete. Same
    // validation as capture_to.
    let mut infos = Vec::new();
    for candidate in &new_handles {
        let info_data =
            transport.command_with_data(OP_GET_OBJECT_INFO, &[*candidate])?;
        infos.push((*candidate, parse_object_info(&info_data)?));
    }
    let (handle, info) = infos
        .iter()
        .find(|(_, info)| info.object_format == OBJECT_FORMAT_JPEG)
        .or(infos.first())
        .map(|(handle, info)| (*handle, info.clone()))
        .ok_or_else(|| {
            CameraError::Protocol(
                "replay produced no new object on the camera".to_string(),
            )
        })?;
    let total = info.compressed_size;
    if total == 0 || total > 64 * 1024 * 1024 {
        return Err(CameraError::Protocol(format!(
            "replay object reports implausible size {total}"
        )));
    }
    let mut data = Vec::with_capacity(total as usize);
    for (offset, len) in partial_chunk_plan(total) {
        let chunk =
            transport.command_with_data(OP_GET_PARTIAL_OBJECT, &[handle, offset, len])?;
        data.extend_from_slice(&chunk);
    }
    transport.command_no_data(OP_EOS_TRANSFER_COMPLETE, &[handle])?;
    let (width, height) = validate_jpeg_download(&data, info.compressed_size)?;
    let path = Path::new("/tmp/camera-rust-replay.jpg");
    std::fs::write(path, &data).map_err(|err| {
        CameraError::Protocol(format!(
            "failed to write replay capture to {}: {err}",
            path.display()
        ))
    })?;
    // Teardown on success (A tids 53-65), back-to-back: GetEvents,
    // AfCancel, capture target back to 2, remote/event modes reset.
    // The 50 ms gap in A before tid 56 and the slow 0x9110 response
    // are camera-side timings, not sleeps to reproduce.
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
    Ok(ReplayOutcome {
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
fn replay_libgphoto2_session() {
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
    let transport = UsbTransport::open(CANON_VENDOR_ID, pids[0])
        .expect("open the camera");
    let outcome = run_replay(&transport);
    // Close the session best effort, mirroring libgphoto2's teardown
    // (A tid 66), even when the replay failed.
    let _ = transport.command_no_data(OP_CLOSE_SESSION, &[SESSION_ID]);
    let outcome = outcome.expect("replay capture failed");
    eprintln!(
        "[replay] downloaded {} bytes, {}x{}, half-press {} ms, full-press {} ms, file {}",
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
