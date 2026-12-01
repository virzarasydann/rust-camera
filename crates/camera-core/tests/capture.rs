//! Task 3 tests: capture a still and download the 18MP JPEG.
//!
//! The brief's test is `capture_returns_18mp_file` verbatim. It needs
//! a real Canon EOS 3000D attached, dial in a photo mode, Wi-Fi off.
//! It is #[ignore]d in the default suite: on a machine with no camera
//! it would fail spuriously, and on the hardware machine it is the
//! test that proves capture works. Run it explicitly on the laptop
//! with the camera connected:
//! `cargo test -p camera-core --test capture -- --ignored`
//! The hardware test fails loudly if no camera is attached or the
//! camera cannot be opened: it used to skip (pass vacuously) on
//! open failure, which hid real failures (runs 15/16 of the 3x
//! repeat reported PASS with no photo on the card). It is
//! #[ignore]d, so it only runs when invoked explicitly on the
//! hardware machine.
//!
//! The other tests in this file are deterministic and need no camera:
//! they cover the ObjectHandles / ObjectInfo / JPEG-dimension parsing
//! that `capture_to` relies on to find the new object and to report
//! its size.

use std::path::Path;

use camera_core::ptp::{
    encode_eos_set_device_prop_value_ex, parse_eos_transfer_requests, parse_jpeg_dimensions,
    parse_object_handles, parse_object_info, partial_chunk_plan, validate_jpeg_download,
    EosTransferRequest, EVENT_EOS_REQUEST_OBJECT_TRANSFER, OBJECT_FORMAT_JPEG, OP_EOS_AF_CANCEL,
    OP_EOS_CANCEL_TRANSFER,
};
use camera_core::Camera;

#[test]
#[ignore]
fn capture_returns_18mp_file() {
    // Fix round 8: this test used to SKIP (pass vacuously) when
    // Camera::open() failed, which hid real failures — runs 15/16
    // of the 3x repeat reported PASS while the card showed no new
    // photo. The test is #[ignore]d, so it only runs when invoked
    // explicitly on the hardware machine; when it runs, a missing
    // or unopenable camera is a failure, not a skip.
    let camera = Camera::open()
        .expect("hardware capture test needs a camera attached and openable");
    let result = camera
        .capture_to(Path::new("/tmp/camera-rust-test.jpg"))
        .unwrap();
    assert_eq!(result.width, 5184);
    assert_eq!(result.height, 3456);
}

#[test]
fn object_handles_round_trip() {
    let mut data = Vec::new();
    data.extend_from_slice(&2u32.to_le_bytes());
    data.extend_from_slice(&0x0000_0042u32.to_le_bytes());
    data.extend_from_slice(&0x0000_0043u32.to_le_bytes());
    assert_eq!(parse_object_handles(&data).unwrap(), vec![0x42, 0x43]);
}

#[test]
fn object_handles_rejects_truncated_data() {
    assert!(parse_object_handles(&[0x02, 0x00]).is_err());
}

#[test]
fn object_info_reports_image_size() {
    // ObjectInfo dataset, PTP spec order: storage, format,
    // protection, compressed size, thumb format, thumb size,
    // thumb width, thumb height, image width, image height, ...
    let mut data = Vec::new();
    data.extend_from_slice(&1u32.to_le_bytes()); // storage ID
    data.extend_from_slice(&0x3801u16.to_le_bytes()); // JPEG format
    data.extend_from_slice(&0u16.to_le_bytes()); // protection
    data.extend_from_slice(&1_000_000u32.to_le_bytes()); // size
    data.extend_from_slice(&0x3801u16.to_le_bytes()); // thumb format
    data.extend_from_slice(&10_000u32.to_le_bytes()); // thumb size
    data.extend_from_slice(&160u32.to_le_bytes()); // thumb width
    data.extend_from_slice(&120u32.to_le_bytes()); // thumb height
    data.extend_from_slice(&5184u32.to_le_bytes()); // image width
    data.extend_from_slice(&3456u32.to_le_bytes()); // image height
    data.extend_from_slice(&24u32.to_le_bytes()); // bit depth
    data.extend_from_slice(&0u32.to_le_bytes()); // parent
    data.extend_from_slice(&0u16.to_le_bytes()); // association type
    data.extend_from_slice(&0u32.to_le_bytes()); // association desc
    data.extend_from_slice(&0u32.to_le_bytes()); // sequence number
    // filename, capture date, modification date, keywords: empty strings
    for _ in 0..4 {
        data.push(0u8);
    }
    let info = parse_object_info(&data).unwrap();
    assert_eq!(info.image_width, 5184);
    assert_eq!(info.image_height, 3456);
    assert_eq!(info.object_format, 0x3801);
}

#[test]
fn jpeg_dimensions_from_sof0() {
    // Minimal JPEG: SOI, APP0, SOF0 with height 3456, width 5184.
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    jpeg.extend_from_slice(b"JFIF\0");
    jpeg.extend_from_slice(&[0u8; 9]);
    jpeg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    jpeg.extend_from_slice(&3456u16.to_be_bytes());
    jpeg.extend_from_slice(&5184u16.to_be_bytes());
    jpeg.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
    assert_eq!(parse_jpeg_dimensions(&jpeg).unwrap(), (5184, 3456));
}

#[test]
fn jpeg_dimensions_rejects_non_jpeg() {
    assert!(parse_jpeg_dimensions(b"not a jpeg").is_err());
}

fn minimal_jpeg() -> Vec<u8> {
    // Minimal JPEG: SOI, APP0, SOF0 with height 3456, width 5184.
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    jpeg.extend_from_slice(b"JFIF\0");
    jpeg.extend_from_slice(&[0u8; 9]);
    jpeg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    jpeg.extend_from_slice(&3456u16.to_be_bytes());
    jpeg.extend_from_slice(&5184u16.to_be_bytes());
    jpeg.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
    jpeg
}

#[test]
fn download_validation_accepts_valid_jpeg() {
    let jpeg = minimal_jpeg();
    assert_eq!(
        validate_jpeg_download(&jpeg, jpeg.len() as u32).unwrap(),
        (5184, 3456)
    );
}

#[test]
fn download_validation_accepts_unknown_size() {
    // expected_size 0 means the camera reported no size, so only
    // the JPEG checks apply.
    let jpeg = minimal_jpeg();
    assert_eq!(validate_jpeg_download(&jpeg, 0).unwrap(), (5184, 3456));
}

#[test]
fn download_validation_rejects_empty() {
    assert!(validate_jpeg_download(&[], 0).is_err());
}

#[test]
fn download_validation_rejects_non_jpeg() {
    let data = b"not a jpeg";
    assert!(validate_jpeg_download(data, data.len() as u32).is_err());
}

#[test]
fn download_validation_rejects_truncated_jpeg() {
    // SOI only, no SOF marker: a download cut short after the
    // first bytes must fail, not be reported as a success.
    let data = vec![0xFF, 0xD8];
    assert!(validate_jpeg_download(&data, data.len() as u32).is_err());
}

#[test]
fn download_validation_rejects_size_mismatch() {
    // Valid JPEG bytes, but fewer than GetObjectInfo reported.
    let jpeg = minimal_jpeg();
    assert!(validate_jpeg_download(&jpeg, jpeg.len() as u32 + 10).is_err());
}

#[test]
fn partial_chunk_plan_matches_measured_download() {
    // The measured 3000D JPEG download (2026-11-30 debug log):
    // handle 0x3004dfc2, 3,099,666 bytes, chunks at 0x0, 0x100000,
    // 0x200000, last chunk 0xf4c12.
    assert_eq!(
        partial_chunk_plan(3_099_666),
        vec![(0x0, 0x100000), (0x100000, 0x100000), (0x200000, 0xf4c12)]
    );
}

#[test]
fn partial_chunk_plan_exact_multiple() {
    assert_eq!(
        partial_chunk_plan(0x200000),
        vec![(0x0, 0x100000), (0x100000, 0x100000)]
    );
}

#[test]
fn partial_chunk_plan_one_byte_over() {
    assert_eq!(
        partial_chunk_plan(0x100001),
        vec![(0x0, 0x100000), (0x100000, 0x1)]
    );
}

#[test]
fn partial_chunk_plan_empty() {
    assert!(partial_chunk_plan(0).is_empty());
}

#[test]
fn set_device_prop_value_ex_payload_matches_measured_bytes() {
    // Measured in the 2026-11-30 capture debug log: before release,
    // EOS_SetDevicePropValueEx sends a 12-byte payload: u32 length
    // 12, u32 property 0xD11C, u32 value 4. After capture the same
    // property is set back to 2.
    assert_eq!(
        encode_eos_set_device_prop_value_ex(0xD11C, 4),
        vec![0x0c, 0x00, 0x00, 0x00, 0x1c, 0xd1, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00]
    );
    assert_eq!(
        encode_eos_set_device_prop_value_ex(0xD11C, 2),
        vec![0x0c, 0x00, 0x00, 0x00, 0x1c, 0xd1, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00]
    );
}

#[test]
fn eos_constants_match_measured_3000d_logs() {
    assert_eq!(EVENT_EOS_REQUEST_OBJECT_TRANSFER, 0xC186);
    assert_eq!(OP_EOS_CANCEL_TRANSFER, 0x9118);
    assert_eq!(OP_EOS_AF_CANCEL, 0x9160);
}

#[test]
fn parse_eos_transfer_requests_extracts_measured_control3_jpeg() {
    // Exact 72-byte EOS_GetEvent payload from gphoto2-control3-debug.log
    // lines 2657-2662 (84-byte container minus 12-byte PTP header):
    // 16-byte 0xC189 AvailableShots + 48-byte 0xC186 RequestObjectTransfer + 8-byte sentinel.
    let payload: [u8; 72] = [
        0x10, 0x00, 0x00, 0x00, 0x89, 0xc1, 0x00, 0x00,
        0x1b, 0xd1, 0x00, 0x00, 0xa5, 0x12, 0x02, 0x00,
        0x30, 0x00, 0x00, 0x00, 0x86, 0xc1, 0x00, 0x00,
        0xa2, 0xe1, 0x04, 0x30, 0x01, 0x38, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x7d, 0xf8, 0x50, 0x00,
        0xa0, 0xe1, 0x04, 0x30, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    assert_eq!(
        parse_eos_transfer_requests(&payload),
        vec![EosTransferRequest {
            handle: 0x3004_e1a2,
            object_format: OBJECT_FORMAT_JPEG,
            compressed_size: 5_306_493,
        }]
    );
}

#[test]
fn parse_eos_transfer_requests_extracts_cr2_and_jpeg_in_same_payload() {
    // 48-byte CR2 (0xB103, 21,685,257 B) + 48-byte JPEG (0x3801, 3,099,666 B) + 8-byte sentinel.
    let mut payload = Vec::new();
    let cr2: [u8; 48] = [
        0x30, 0x00, 0x00, 0x00, 0x86, 0xc1, 0x00, 0x00,
        0xc1, 0xdf, 0x04, 0x30, 0x03, 0xb1, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x09, 0xe4, 0x4a, 0x01,
        0xc0, 0xdf, 0x04, 0x30, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00,
    ];
    let jpg: [u8; 48] = [
        0x30, 0x00, 0x00, 0x00, 0x86, 0xc1, 0x00, 0x00,
        0xc2, 0xdf, 0x04, 0x30, 0x01, 0x38, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x12, 0x4c, 0x2f, 0x00,
        0xc0, 0xdf, 0x04, 0x30, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    ];
    payload.extend_from_slice(&cr2);
    payload.extend_from_slice(&jpg);
    payload.extend_from_slice(&[0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    assert_eq!(
        parse_eos_transfer_requests(&payload),
        vec![
            EosTransferRequest {
                handle: 0x3004_dfc1,
                object_format: 0xB103,
                compressed_size: 21_685_257,
            },
            EosTransferRequest {
                handle: 0x3004_dfc2,
                object_format: OBJECT_FORMAT_JPEG,
                compressed_size: 3_099_666,
            },
        ]
    );
}

#[test]
fn parse_eos_transfer_requests_handles_empty_sentinel_and_malformed_records() {
    assert!(parse_eos_transfer_requests(&[]).is_empty());
    assert!(parse_eos_transfer_requests(&[8, 0, 0, 0, 0, 0, 0, 0]).is_empty());
    // Zero-size record must stop without looping forever.
    assert!(parse_eos_transfer_requests(&[0, 0, 0, 0, 0x86, 0xc1, 0, 0]).is_empty());
    // Truncated 0xC186 record (declares 48 bytes, only 16 present) must stop safely.
    assert!(parse_eos_transfer_requests(&[
        0x30, 0x00, 0x00, 0x00, 0x86, 0xc1, 0x00, 0x00,
        0xa2, 0xe1, 0x04, 0x30, 0x01, 0x38, 0x00, 0x00,
    ])
    .is_empty());
}
