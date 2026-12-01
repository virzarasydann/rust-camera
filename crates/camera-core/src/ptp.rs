//! PTP (ISO 15740) containers and the GetDeviceInfo dataset.
//!
//! Opcode values are from the Task 0 research doc
//! (`docs/RESEARCH-PTP-3000D.md`): standard opcodes from libgphoto2
//! `ptp.h` / Wireshark, Canon EOS vendor opcodes from the EOS range
//! 0x9101-0x91FF. The capture opcodes are the measured 2026-11-30
//! sequence from a real 3000D debug log, not the pre-hardware guess.
//!
//! A PTP container on USB bulk is a 12-byte little-endian header
//! (length, type, code, transaction ID) followed by parameters or
//! payload. Type 1 = command, 2 = data, 3 = response.

use crate::error::CameraError;

/// PTP operation codes used by this crate.
pub const OP_GET_DEVICE_INFO: u16 = 0x1001;
pub const OP_OPEN_SESSION: u16 = 0x1002;
pub const OP_CLOSE_SESSION: u16 = 0x1003;
pub const OP_GET_STORAGE_IDS: u16 = 0x1004;
pub const OP_GET_OBJECT_HANDLES: u16 = 0x1007;
pub const OP_GET_OBJECT_INFO: u16 = 0x1008;
pub const OP_GET_PARTIAL_OBJECT: u16 = 0x101B;

/// Pre-release preamble opcodes, measured 2026-11-30 (fix round
/// 2): libgphoto2 sends these before the shutter release and the
/// rework originally skipped them, after which the full-press
/// hung (hardware run 5, 42 s USB timeout). GetStorageIDs and
/// EOS_GetObjectInfoEx come twice each, in the measured order;
/// see `capture_to` in camera.rs.
pub const OP_EOS_GET_STORAGE_IDS: u16 = 0x9101;
pub const OP_EOS_GET_STORAGE_INFO: u16 = 0x9102;
pub const OP_EOS_GET_OBJECT_INFO_EX: u16 = 0x9109;

/// Storage ID of the SD card on this body (store_00020001), as
/// used in the measured preamble calls.
pub const PREAMBLE_STORAGE_ID: u32 = 0x20001;

/// Measured 2026-11-30 (Task 0 Q5): libgphoto2 does NOT download
/// with standard GetObject 0x1009 or EOS_GetObject 0x9104 on this
/// body. It downloads with GetPartialObject 0x101b in 1 MB chunks,
/// then EOS_TransferComplete 0x9117. DeviceInfo still lists 0x9104
/// as EOS_GetObject, but the download path does not use it, so no
/// constant for 0x1009 or 0x9104 is kept here.

/// PTP event codes. Standard PTP codes (0x4002, 0x400D) and
/// Canon EOS RequestObjectTransfer (0xC186), measured in
/// gphoto2-control3-debug.log and gphoto2-capture-debug.log on
/// the 3000D when CaptureDestination (0xD11C) = 4 (Host/SDRAM).
pub const EVENT_OBJECT_ADDED: u16 = 0x4002;
pub const EVENT_CAPTURE_COMPLETE: u16 = 0x400D;
pub const EVENT_EOS_REQUEST_OBJECT_TRANSFER: u32 = 0xC186;

/// Canon EOS vendor opcodes (defined here for later tasks; not used yet).
#[allow(dead_code)]
pub const OP_EOS_SET_REMOTE_MODE: u16 = 0x9114;
#[allow(dead_code)]
pub const OP_EOS_SET_EVENT_MODE: u16 = 0x9115;
#[allow(dead_code)]
pub const OP_EOS_GET_EVENT: u16 = 0x9116;

/// Canon EOS opcodes of the measured capture sequence
/// (2026-11-30, real 3000D debug log).
pub const OP_EOS_SET_REQUEST_OLC_INFO_GROUP: u16 = 0x913D;
pub const OP_EOS_REQUEST_DEVICE_PROP_VALUE: u16 = 0x9127;
pub const OP_EOS_GET_DEVICE_INFO_EX: u16 = 0x9108;
pub const OP_EOS_SET_DEVICE_PROP_VALUE_EX: u16 = 0x9110;
pub const OP_EOS_PCHDD_CAPACITY: u16 = 0x911A;
pub const OP_EOS_REMOTE_RELEASE_ON: u16 = 0x9128;
pub const OP_EOS_REMOTE_RELEASE_OFF: u16 = 0x9129;
pub const OP_EOS_TRANSFER_COMPLETE: u16 = 0x9117;
pub const OP_EOS_CANCEL_TRANSFER: u16 = 0x9118;
pub const OP_EOS_AF_CANCEL: u16 = 0x9160;

/// EOS capture-target property code, measured 2026-11-30: set to 4
/// before the shutter release, back to 2 (card) afterwards.
pub const EOS_PROP_CAPTURE_TARGET: u32 = 0xD11C;

/// PTP object format code for JPEG (used to pick the JPEG handle
/// when RAW+JPEG mode produces a CR2 as well).
pub const OBJECT_FORMAT_JPEG: u16 = 0x3801;
pub const OP_EOS_INITIATE_VIEWFINDER: u16 = 0x9151;
pub const OP_EOS_TERMINATE_VIEWFINDER: u16 = 0x9152;
pub const OP_EOS_GET_VIEWFINDER_DATA: u16 = 0x9153;

/// Standard PTP SetDevicePropValue (0x1016). Used to set the EOS
/// viewfinder output property 0xD1B0 before InitiateViewfinder.
pub const OP_SET_DEVICE_PROP_VALUE: u16 = 0x1016;

/// PTP response code OK.
pub const RC_OK: u16 = 0x2001;

/// Canon NotReady response code. GetViewFinderData may answer with
/// this while live view is warming up. TO-VERIFY on the 3000D
/// (Task 0 Q6): the vcam emulator rejects the first 14 calls with
/// this code; the real camera's warm-up count is unknown. The
/// live-view code retries on it, never fails on it.
pub const RC_CANON_NOT_READY: u16 = 0xA102;

/// Container types.
pub const CONTAINER_COMMAND: u16 = 1;
pub const CONTAINER_DATA: u16 = 2;
pub const CONTAINER_RESPONSE: u16 = 3;

/// One parsed PTP container.
#[derive(Debug, PartialEq, Eq)]
pub struct Container {
    /// Container type: 1 command, 2 data, 3 response.
    pub container_type: u16,
    /// Opcode (command/data) or response code (response).
    pub code: u16,
    /// Transaction ID, echoed by the camera.
    pub transaction_id: u32,
    /// Bytes after the 12-byte header: parameters or payload.
    pub payload: Vec<u8>,
}

/// Encode a command container with the given parameters.
pub fn encode_command(code: u16, transaction_id: u32, params: &[u32]) -> Vec<u8> {
    let len = 12 + 4 * params.len();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&(len as u32).to_le_bytes());
    out.extend_from_slice(&CONTAINER_COMMAND.to_le_bytes());
    out.extend_from_slice(&code.to_le_bytes());
    out.extend_from_slice(&transaction_id.to_le_bytes());
    for param in params {
        out.extend_from_slice(&param.to_le_bytes());
    }
    out
}

/// Encode a data container carrying `payload` from the host to the
/// camera (the data phase of a command such as SetDevicePropValue,
/// where the value travels host to camera instead of the usual
/// camera to host direction).
pub fn encode_data_container(code: u16, transaction_id: u32, payload: &[u8]) -> Vec<u8> {
    let len = 12 + payload.len();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&(len as u32).to_le_bytes());
    out.extend_from_slice(&CONTAINER_DATA.to_le_bytes());
    out.extend_from_slice(&code.to_le_bytes());
    out.extend_from_slice(&transaction_id.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Parse one container from the start of `buf`.
/// Returns the container and the number of bytes consumed.
pub fn parse_container(buf: &[u8]) -> Result<(Container, usize), CameraError> {
    if buf.len() < 12 {
        return Err(CameraError::Protocol(format!(
            "container too short: {} bytes",
            buf.len()
        )));
    }
    let len = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as usize;
    if len < 12 {
        return Err(CameraError::Protocol(format!(
            "container length too small: {len}"
        )));
    }
    if buf.len() < len {
        return Err(CameraError::Protocol(format!(
            "truncated container: need {len} bytes, have {}",
            buf.len()
        )));
    }
    Ok((
        Container {
            container_type: u16::from_le_bytes(buf[4..6].try_into().unwrap()),
            code: u16::from_le_bytes(buf[6..8].try_into().unwrap()),
            transaction_id: u32::from_le_bytes(buf[8..12].try_into().unwrap()),
            payload: buf[12..len].to_vec(),
        },
        len,
    ))
}

/// Device information returned by GetDeviceInfo (opcode 0x1001).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub manufacturer: String,
    pub model: String,
    pub device_version: String,
    pub serial_number: String,
    pub vendor_extension_id: u32,
    pub operations_supported: Vec<u16>,
}

/// Parse the GetDeviceInfo dataset (payload of the data container).
pub fn parse_device_info(data: &[u8]) -> Result<DeviceInfo, CameraError> {
    let mut r = Reader::new(data);
    let _standard_version = r.u16()?;
    let vendor_extension_id = r.u32()?;
    let _vendor_extension_version = r.u16()?;
    let _vendor_extension_desc = r.ptp_string()?;
    let _functional_mode = r.u16()?;
    let operations_supported = r.u16_array()?;
    let _events_supported = r.u16_array()?;
    let _device_properties_supported = r.u16_array()?;
    let _capture_formats = r.u16_array()?;
    let _image_formats = r.u16_array()?;
    let manufacturer = r.ptp_string()?;
    let model = r.ptp_string()?;
    let device_version = r.ptp_string()?;
    let serial_number = r.ptp_string()?;
    Ok(DeviceInfo {
        manufacturer,
        model,
        device_version,
        serial_number,
        vendor_extension_id,
        operations_supported,
    })
}

/// Parse a GetObjectHandles dataset: u32 count followed by that
/// many u32 object handles. The count is untrusted, so it is checked
/// against the bytes that actually remain, like `u16_array`.
pub fn parse_object_handles(data: &[u8]) -> Result<Vec<u32>, CameraError> {
    let mut r = Reader::new(data);
    let count = r.u32()? as usize;
    let remaining = data.len().saturating_sub(r.pos);
    if count > remaining / 4 {
        return Err(CameraError::Protocol(format!(
            "object handle count {count} exceeds remaining {remaining} bytes"
        )));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.u32()?);
    }
    Ok(out)
}

/// Metadata returned by GetObjectInfo (opcode 0x1008) for one object.
/// Only the fields `capture_to` needs are kept: format, the
/// compressed size (checked against the downloaded bytes), and the
/// image pixel size. The filename is kept for debugging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub object_format: u16,
    pub compressed_size: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub filename: String,
}

/// Parse a GetObjectInfo dataset (payload of the data container).
/// Field order is the PTP spec order: storage ID, format, protection,
/// compressed size, thumb format, thumb size, thumb width, thumb
/// height, image width, image height, bit depth, parent, association
/// type, association desc, sequence number, filename, capture date,
/// modification date, keywords.
pub fn parse_object_info(data: &[u8]) -> Result<ObjectInfo, CameraError> {
    let mut r = Reader::new(data);
    let _storage_id = r.u32()?;
    let object_format = r.u16()?;
    let _protection = r.u16()?;
    let compressed_size = r.u32()?;
    let _thumb_format = r.u16()?;
    let _thumb_size = r.u32()?;
    let _thumb_width = r.u32()?;
    let _thumb_height = r.u32()?;
    let image_width = r.u32()?;
    let image_height = r.u32()?;
    let _bit_depth = r.u32()?;
    let _parent = r.u32()?;
    let _association_type = r.u16()?;
    let _association_desc = r.u32()?;
    let _sequence = r.u32()?;
    let filename = r.ptp_string()?;
    let _capture_date = r.ptp_string()?;
    let _modification_date = r.ptp_string()?;
    let _keywords = r.ptp_string()?;
    Ok(ObjectInfo {
        object_format,
        compressed_size,
        image_width,
        image_height,
        filename,
    })
}

/// Chunk size libgphoto2 uses for GetPartialObject downloads on
/// this body: 1 MiB, measured 2026-11-30.
pub const PARTIAL_CHUNK_SIZE: u32 = 0x100000;

/// Split a download of `total_size` bytes into GetPartialObject
/// (offset, length) calls of at most PARTIAL_CHUNK_SIZE. The last
/// chunk is the remainder; a total that is an exact multiple ends
/// on a full chunk, never an empty one. Zero total gives no chunks.
pub fn partial_chunk_plan(total_size: u32) -> Vec<(u32, u32)> {
    let mut plan = Vec::new();
    let mut offset = 0u32;
    while offset < total_size {
        let len = (total_size - offset).min(PARTIAL_CHUNK_SIZE);
        plan.push((offset, len));
        offset += len;
    }
    plan
}

/// Encode the data payload of EOS_SetDevicePropValueEx (0x9110):
/// u32 payload length (12), u32 property code, u32 value.
/// Measured 2026-11-30: property 0xD11C is set to 4 before the
/// shutter release and back to 2 afterwards. Per the debug log
/// line "camera_canon_eos_update_capture_target(2): Card value
/// is 2", value 2 means the card; the Canon name of property
/// 0xD11C is not asserted here.
pub fn encode_eos_set_device_prop_value_ex(
    property: u32,
    value: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.extend_from_slice(&12u32.to_le_bytes());
    out.extend_from_slice(&property.to_le_bytes());
    out.extend_from_slice(&value.to_le_bytes());
    out
}

/// One Canon EOS `0xC186` (`RequestObjectTransfer`) entry parsed from
/// an `EOS_GetEvent` (`0x9116`) payload when `EOS_CaptureDestination`
/// (`0xD11C`) includes Host/SDRAM (`4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EosTransferRequest {
    pub handle: u32,
    pub object_format: u16,
    pub compressed_size: u32,
}

/// Parse all Canon EOS `0xC186` (`RequestObjectTransfer`) records
/// from an `EOS_GetEvent` (`0x9116`) data payload.
///
/// The payload is a sequence of length-prefixed little-endian records
/// (`[record_size: u32, event_type: u32, ...]`), terminated by an
/// 8-byte sentinel (`record_size = 8, event_type = 0`). Malformed or
/// truncated records stop iteration cleanly without panicking.
pub fn parse_eos_transfer_requests(payload: &[u8]) -> Vec<EosTransferRequest> {
    let mut requests = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= payload.len() {
        let record_size =
            u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap()) as usize;
        let event_type = u32::from_le_bytes(payload[offset + 4..offset + 8].try_into().unwrap());
        if record_size < 8 || record_size > payload.len() - offset || event_type == 0 {
            break;
        }
        if event_type == EVENT_EOS_REQUEST_OBJECT_TRANSFER && record_size >= 24 {
            let handle =
                u32::from_le_bytes(payload[offset + 8..offset + 12].try_into().unwrap());
            let object_format =
                u16::from_le_bytes(payload[offset + 12..offset + 14].try_into().unwrap());
            let compressed_size =
                u32::from_le_bytes(payload[offset + 20..offset + 24].try_into().unwrap());
            requests.push(EosTransferRequest {
                handle,
                object_format,
                compressed_size,
            });
        }
        offset += record_size;
    }
    requests
}

/// Validate downloaded JPEG bytes before they are reported as a
/// successful capture. A truncated or corrupt download must fail
/// here, never reach the photobooth as a 5184x3456 photo. Checks,
/// in order: non-empty data starting with the JPEG SOI marker
/// (0xFFD8, enforced by `parse_jpeg_dimensions`), a parseable SOF
/// marker giving width/height, and, when `expected_size` is
/// non-zero (the compressed size from GetObjectInfo), an exact
/// byte-length match. `expected_size` of 0 means the camera did
/// not report a size, so only the JPEG checks apply.
pub fn validate_jpeg_download(
    data: &[u8],
    expected_size: u32,
) -> Result<(u32, u32), CameraError> {
    if data.is_empty() {
        return Err(CameraError::Protocol(
            "downloaded object is empty".to_string(),
        ));
    }
    if expected_size > 0 && data.len() as u64 != expected_size as u64 {
        return Err(CameraError::Protocol(format!(
            "downloaded size {} does not match GetObjectInfo size {expected_size}",
            data.len()
        )));
    }
    parse_jpeg_dimensions(data)
}

/// Read the pixel size of a JPEG from its first Start Of Frame
/// marker (SOF0/SOF2 and the other SOF markers except DHT/DAC/JPG).
/// Returns (width, height). The SOF segment holds precision, then
/// height and width as big-endian u16 values.
pub fn parse_jpeg_dimensions(data: &[u8]) -> Result<(u32, u32), CameraError> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err(CameraError::Protocol(
            "data does not start with a JPEG SOI marker".to_string(),
        ));
    }
    let mut offset = 2usize;
    while offset + 4 <= data.len() {
        if data[offset] != 0xFF {
            return Err(CameraError::Protocol(format!(
                "expected JPEG marker at offset {offset}"
            )));
        }
        let code = data[offset + 1];
        // Standalone markers carry no length field.
        if code == 0x01 || (0xD0..=0xD9).contains(&code) {
            offset += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[offset + 2], data[offset + 3]]) as usize;
        if len < 2 || offset + 2 + len > data.len() {
            return Err(CameraError::Protocol(
                "truncated JPEG segment".to_string(),
            ));
        }
        // SOF markers, excluding 0xC4 (DHT), 0xC8 (JPG), 0xCC (DAC).
        if matches!(
            code,
            0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD
                | 0xCE | 0xCF
        ) {
            let segment = &data[offset + 4..offset + 2 + len];
            if segment.len() < 5 {
                return Err(CameraError::Protocol(
                    "JPEG SOF segment too short".to_string(),
                ));
            }
            let height = u16::from_be_bytes([segment[1], segment[2]]) as u32;
            let width = u16::from_be_bytes([segment[3], segment[4]]) as u32;
            return Ok((width, height));
        }
        offset += 2 + len;
    }
    Err(CameraError::Protocol(
        "no JPEG SOF marker found".to_string(),
    ))
}

/// Little-endian reader over a dataset, with bounds checks.
struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CameraError> {
        if self.pos + n > self.buf.len() {
            return Err(CameraError::Protocol(format!(
                "dataset truncated at offset {}",
                self.pos
            )));
        }
        let out = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    fn u16(&mut self) -> Result<u16, CameraError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, CameraError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    /// A PTP string: one byte giving the character count including the
    /// terminating null, followed by that many UTF-16LE code units.
    fn ptp_string(&mut self) -> Result<String, CameraError> {
        let count = *self.take(1)?.first().unwrap() as usize;
        if count == 0 {
            return Ok(String::new());
        }
        let raw = self.take(count * 2)?;
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes(c.try_into().unwrap()))
            .collect();
        let units: Vec<u16> = units
            .iter()
            .take_while(|&&u| u != 0)
            .copied()
            .collect();
        Ok(String::from_utf16_lossy(&units))
    }

    /// A PTP u16 array: u32 count followed by that many u16 values.
    /// The count comes from the camera's dataset, so it is untrusted:
    /// never pre-allocate from it before checking it against the
    /// bytes that actually remain, or a corrupt dataset advertising
    /// a huge count would attempt a huge allocation.
    fn u16_array(&mut self) -> Result<Vec<u16>, CameraError> {
        let count = self.u32()? as usize;
        let remaining = self.buf.len() - self.pos;
        if count > remaining / 2 {
            return Err(CameraError::Protocol(format!(
                "u16 array count {count} exceeds remaining {remaining} bytes"
            )));
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.u16()?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ptp_string_bytes(s: &str) -> Vec<u8> {
        let mut out = vec![(s.chars().count() + 1) as u8];
        for unit in s.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn command_round_trip() {
        let encoded = encode_command(0x1002, 7, &[1]);
        let (parsed, used) = parse_container(&encoded).unwrap();
        assert_eq!(used, encoded.len());
        assert_eq!(parsed.container_type, CONTAINER_COMMAND);
        assert_eq!(parsed.code, 0x1002);
        assert_eq!(parsed.transaction_id, 7);
        assert_eq!(parsed.payload, 1u32.to_le_bytes());
    }

    #[test]
    fn parse_container_rejects_short_input() {
        assert!(parse_container(&[1, 2, 3]).is_err());
    }

    #[test]
    fn device_info_round_trip() {
        let mut data = Vec::new();
        data.extend_from_slice(&0x0100u16.to_le_bytes()); // standard version
        data.extend_from_slice(&6u32.to_le_bytes()); // vendor extension id
        data.extend_from_slice(&0x0100u16.to_le_bytes()); // extension version
        data.extend_from_slice(&ptp_string_bytes("Canon"));
        data.extend_from_slice(&0u16.to_le_bytes()); // functional mode
        let arrays: &[&[u16]] = &[&[0x1001u16, 0x1002], &[], &[], &[], &[]];
        for array in arrays {
            data.extend_from_slice(&(array.len() as u32).to_le_bytes());
            for v in *array {
                data.extend_from_slice(&v.to_le_bytes());
            }
        }
        data.extend_from_slice(&ptp_string_bytes("Canon"));
        data.extend_from_slice(&ptp_string_bytes("Canon EOS 3000D"));
        data.extend_from_slice(&ptp_string_bytes("1.0.0"));
        data.extend_from_slice(&ptp_string_bytes("123456"));
        let info = parse_device_info(&data).unwrap();
        assert_eq!(info.manufacturer, "Canon");
        assert_eq!(info.model, "Canon EOS 3000D");
        assert_eq!(info.vendor_extension_id, 6);
        assert_eq!(info.operations_supported, vec![0x1001, 0x1002]);
    }

    #[test]
    fn device_info_rejects_truncated_data() {
        assert!(parse_device_info(&[0x00, 0x01]).is_err());
    }

    #[test]
    fn u16_array_rejects_huge_count() {
        // A dataset advertising far more u16 values than it contains
        // must fail with Protocol, not attempt a huge allocation.
        let mut data = Vec::new();
        data.extend_from_slice(&0x0100u16.to_le_bytes());
        data.extend_from_slice(&6u32.to_le_bytes());
        data.extend_from_slice(&0x0100u16.to_le_bytes());
        data.extend_from_slice(&ptp_string_bytes("Canon"));
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_device_info(&data).is_err());
    }

    #[test]
    fn preamble_opcode_values_match_measured_log() {
        // Fix round 2: the pre-release preamble opcodes, with the
        // exact values from the 2026-11-30 gphoto2 debug log.
        assert_eq!(OP_GET_STORAGE_IDS, 0x1004);
        assert_eq!(OP_EOS_GET_OBJECT_INFO_EX, 0x9109);
        assert_eq!(OP_EOS_GET_STORAGE_IDS, 0x9101);
        assert_eq!(OP_EOS_GET_STORAGE_INFO, 0x9102);
        assert_eq!(PREAMBLE_STORAGE_ID, 0x20001);
    }
}
