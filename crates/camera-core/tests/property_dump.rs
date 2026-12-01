//! Pre-session property dump comparison (Task 3 rework, last observation).
//!
//! After 22 hardware runs the shutter has fired exactly once (run 9,
//! IMG_4304, never reproduced). Every verified PTP/USB difference is
//! eliminated: command streams byte-identical (usbmon), timed replay
//! of libgphoto2's exact session failed, the post-gphoto2 observation
//! ruled out the "receptive state" hypothesis (half-press 6 ms), and
//! 0x910F is accepted but does not fire the shutter. The only
//! unexplained anomaly is the half-press answer time (ours 6-494 ms
//! varying, libgphoto2 steady 991-1393 ms). The last untested idea:
//! the camera's property state before the capture session differs
//! between a gphoto2 session and ours.
//!
//! This test dumps the property state as OUR code sees it, right
//! after OpenSession and BEFORE any capture setup, so it is a pure
//! read: it does NOT run the capture setup and does NOT capture.
//! It enumerates the supported properties from GetDeviceInfo, then
//! reads each one twice: GetDevicePropDesc (0x1014, which carries
//! the data type and the current value) and GetDevicePropValue
//! (0x1015, the direct read). A property whose two reads disagree
//! is itself a finding. The dump is written to
//! `/home/virza/property-dump-ours.txt` and printed.
//!
//! Compare against the gphoto2 side:
//! `/home/virza/property-dump-gphoto2-debug.log` (a
//! `gphoto2 --debug --list-config` session; its `_get_config` lines
//! give every property name, PTP code, and value as gphoto2 sees
//! them, after gphoto2's session setup). One expected difference:
//! gphoto2's setup sets 0xD11C (capture target) to 4, so gphoto2
//! reads 4 while this pre-setup dump reads 2 (card). Any other
//! difference is a real finding. Metering-dependent properties
//! (0xD102 shutter speed, 0xD101 aperture in P mode) vary with the
//! light and are expected noise, not a state difference.
//!
//! Needs a real Canon EOS 3000D attached, dial in a photo mode,
//! Wi-Fi off. It is #[ignore]d in the default suite. Run it
//! explicitly on the laptop with the camera connected:
//! `cargo test -p camera-core --test property_dump -- --ignored --nocapture`
//! It fails loudly if no camera is attached or the camera cannot
//! be opened.

use camera_core::ptp::{OP_CLOSE_SESSION, OP_GET_DEVICE_INFO, OP_OPEN_SESSION};
use camera_core::usb::{UsbTransport, CANON_VENDOR_ID};
use camera_core::CameraError;

/// GetDevicePropDesc (0x1014). No constant for it exists in ptp.rs
/// because the capture path never reads a property descriptor.
const OP_GET_DEVICE_PROP_DESC: u16 = 0x1014;
/// GetDevicePropValue (0x1015). Same note as above.
const OP_GET_DEVICE_PROP_VALUE: u16 = 0x1015;

/// PTP session ID, same as Camera::open uses.
const SESSION_ID: u32 = 1;

/// Where the dump is written on the laptop.
const DUMP_PATH: &str = "/home/virza/property-dump-ours.txt";

/// PTP data types (PTP spec): the fixed size of each numeric type,
/// or None for the variable-length string type.
fn datatype_size(datatype: u16) -> Option<usize> {
    match datatype {
        0x0001 | 0x0005 => Some(1), // INT8 / UINT8
        0x0002 | 0x0006 => Some(2), // INT16 / UINT16
        0x0003 | 0x0007 => Some(4), // INT32 / UINT32
        0x0004 | 0x0008 => Some(8), // INT64 / UINT64
        0xFFFF => None,             // string
        _ => None,
    }
}

/// One property value, decoded from its raw bytes by data type.
fn decode_value(datatype: u16, raw: &[u8]) -> String {
    match datatype {
        0x0001 => format!("u8 {}", raw.first().copied().unwrap_or(0)),
        0x0005 => format!("i8 {}", raw.first().copied().unwrap_or(0) as i8),
        0x0002 => {
            let v = raw
                .get(0..2)
                .map(|b| u16::from_le_bytes(b.try_into().unwrap()))
                .unwrap_or(0);
            format!("u16 {v} (0x{v:04x})")
        }
        0x0006 => {
            let v = raw
                .get(0..2)
                .map(|b| i16::from_le_bytes(b.try_into().unwrap()))
                .unwrap_or(0);
            format!("i16 {v}")
        }
        0x0003 => {
            let v = raw
                .get(0..4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                .unwrap_or(0);
            format!("u32 {v} (0x{v:08x})")
        }
        0x0007 => {
            let v = raw
                .get(0..4)
                .map(|b| i32::from_le_bytes(b.try_into().unwrap()))
                .unwrap_or(0);
            format!("i32 {v}")
        }
        0x0004 => {
            let v = raw
                .get(0..8)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                .unwrap_or(0);
            format!("u64 {v} (0x{v:016x})")
        }
        0x0008 => {
            let v = raw
                .get(0..8)
                .map(|b| i64::from_le_bytes(b.try_into().unwrap()))
                .unwrap_or(0);
            format!("i64 {v}")
        }
        0xFFFF => match parse_ptp_string(raw) {
            Ok(s) => format!("string {s:?}"),
            Err(e) => format!("string parse error: {e}"),
        },
        other => format!("datatype 0x{other:04x}, raw {}", hex(raw)),
    }
}

/// Render bytes as lowercase hex, no separators.
fn hex(raw: &[u8]) -> String {
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parse a PTP string: one byte giving the character count
/// including the terminating null, followed by that many UTF-16LE
/// code units. Returns the string without the terminator.
fn parse_ptp_string(data: &[u8]) -> Result<String, CameraError> {
    if data.is_empty() {
        return Err(CameraError::Protocol("empty string data".to_string()));
    }
    let count = data[0] as usize;
    if count == 0 {
        return Ok(String::new());
    }
    if data.len() < 1 + count * 2 {
        return Err(CameraError::Protocol(format!(
            "string truncated: count {count}, {} bytes",
            data.len()
        )));
    }
    let units: Vec<u16> = data[1..1 + count * 2]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes(c.try_into().unwrap()))
        .take_while(|&u| u != 0)
        .collect();
    Ok(String::from_utf16_lossy(&units))
}

/// Minimal reader over a GetDeviceInfo dataset, enough to extract
/// the DevicePropertiesSupported array. The layout is the PTP spec
/// order, same as `parse_device_info` in ptp.rs walks it.
struct Dataset<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Dataset<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Dataset { buf, pos: 0 }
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

    fn ptp_string(&mut self) -> Result<String, CameraError> {
        let count = *self.take(1)?.first().unwrap() as usize;
        if count == 0 {
            return Ok(String::new());
        }
        let raw = self.take(count * 2)?;
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes(c.try_into().unwrap()))
            .take_while(|&u| u != 0)
            .collect();
        Ok(String::from_utf16_lossy(&units))
    }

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

    /// Walk the GetDeviceInfo dataset and return the
    /// DevicePropertiesSupported array (the third u16 array).
    fn device_properties_supported(&mut self) -> Result<Vec<u16>, CameraError> {
        let _standard_version = self.u16()?;
        let _vendor_extension_id = self.u32()?;
        let _vendor_extension_version = self.u16()?;
        let _vendor_extension_desc = self.ptp_string()?;
        let _functional_mode = self.u16()?;
        let _operations_supported = self.u16_array()?;
        let _events_supported = self.u16_array()?;
        self.u16_array()
    }
}

/// Parse a GetDevicePropDesc dataset far enough to read the data
/// type and the current value. Layout: u16 property code, u16 data
/// type, u8 get/set, factory default value (per data type), current
/// value (per data type), u8 form flag, form data (not parsed).
/// Returns (data type, get/set, current value as a decoded string,
/// raw current-value bytes).
fn parse_prop_desc(data: &[u8]) -> Result<(u16, u8, String, Vec<u8>), CameraError> {
    let mut r = Dataset::new(data);
    let _code = r.u16()?;
    let datatype = r.u16()?;
    let get_set = r.take(1)?[0];
    // Skip the factory default value (encoded per data type).
    skip_value(&mut r, datatype)?;
    // Read the current value (encoded per data type).
    let (value, raw) = read_value(&mut r, datatype)?;
    Ok((datatype, get_set, value, raw))
}

/// Skip one value encoded per `datatype` in the dataset reader.
fn skip_value(r: &mut Dataset, datatype: u16) -> Result<(), CameraError> {
    match datatype_size(datatype) {
        Some(n) => {
            r.take(n)?;
            Ok(())
        }
        None => {
            // String: read and discard.
            r.ptp_string()?;
            Ok(())
        }
    }
}

/// Read one value encoded per `datatype` from the dataset reader.
/// Returns the decoded string and the raw bytes.
fn read_value(r: &mut Dataset, datatype: u16) -> Result<(String, Vec<u8>), CameraError> {
    match datatype_size(datatype) {
        Some(n) => {
            let raw = r.take(n)?.to_vec();
            Ok((decode_value(datatype, &raw), raw))
        }
        None => {
            // String: the raw bytes are the count byte plus the
            // UTF-16LE units; re-derive them from the reader.
            let start = r.pos;
            let s = r.ptp_string()?;
            let raw = r.buf[start..r.pos].to_vec();
            Ok((format!("string {s:?}"), raw))
        }
    }
}

/// Read one property by GetDevicePropValue (0x1015) and decode its
/// raw bytes. The data type is not known from the value alone, so
/// the raw hex is the ground truth; the numeric reading is a
/// best effort by payload length.
fn read_prop_value(transport: &UsbTransport, code: u16) -> Result<String, CameraError> {
    let data = transport.command_with_data(OP_GET_DEVICE_PROP_VALUE, &[code as u32])?;
    let numeric = match data.len() {
        1 => format!("u8 {}", data[0]),
        2 => {
            let v = u16::from_le_bytes(data[0..2].try_into().unwrap());
            format!("u16 {v} (0x{v:04x})")
        }
        4 => {
            let v = u32::from_le_bytes(data[0..4].try_into().unwrap());
            format!("u32 {v} (0x{v:08x})")
        }
        8 => {
            let v = u64::from_le_bytes(data[0..8].try_into().unwrap());
            format!("u64 {v} (0x{v:016x})")
        }
        _ => match parse_ptp_string(&data) {
            Ok(s) if !s.is_empty() => format!("string {s:?}"),
            _ => "undecoded".to_string(),
        },
    };
    Ok(format!("raw {} ({} bytes), {}", hex(&data), data.len(), numeric))
}

#[test]
#[ignore]
fn dump_pre_session_properties() {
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

    let mut out = String::new();
    let result = (|| -> Result<(), CameraError> {
        // Session open only. No capture setup, no capture: this
        // dump is a pure read of the pre-session property state.
        transport.command_no_data(OP_OPEN_SESSION, &[SESSION_ID])?;
        let info_data = transport.command_with_data(OP_GET_DEVICE_INFO, &[])?;
        let mut ds = Dataset::new(&info_data);
        let mut props = ds.device_properties_supported()?;
        props.sort_unstable();
        props.dedup();
        out.push_str(&format!(
            "device properties supported: {} codes\n",
            props.len()
        ));
        eprintln!("[propdump] {} properties supported", props.len());
        for code in &props {
            // Descriptor first: data type + current value.
            let desc_line = match transport
                .command_with_data(OP_GET_DEVICE_PROP_DESC, &[(*code) as u32])
            {
                Ok(data) => match parse_prop_desc(&data) {
                    Ok((datatype, get_set, value, raw)) => format!(
                        "0x{code:04x} desc datatype 0x{datatype:04x} getset {get_set} current {value} raw {}",
                        hex(&raw)
                    ),
                    Err(e) => format!("0x{code:04x} desc parse error: {e:?}"),
                },
                Err(e) => format!("0x{code:04x} desc error: {e:?}"),
            };
            // Direct value read.
            let value_line = match read_prop_value(&transport, *code) {
                Ok(v) => format!("0x{code:04x} value {v}"),
                Err(e) => format!("0x{code:04x} value error: {e:?}"),
            };
            out.push_str(&desc_line);
            out.push('\n');
            out.push_str(&value_line);
            out.push('\n');
            eprintln!("[propdump] {desc_line}");
            eprintln!("[propdump] {value_line}");
        }
        Ok(())
    })();
    // Close the session best effort, even on failure.
    let _ = transport.command_no_data(OP_CLOSE_SESSION, &[SESSION_ID]);
    result.expect("property dump failed");
    std::fs::write(DUMP_PATH, &out).expect("write property dump file");
    eprintln!("[propdump] wrote {}", DUMP_PATH);
}

#[test]
fn prop_desc_parser_round_trip() {
    // Descriptor for a u32 property, code 0xD11C, datatype 0x0003,
    // get/set 1, default 2, current 4, form flag 0 (none).
    let mut data = Vec::new();
    data.extend_from_slice(&0xD11Cu16.to_le_bytes());
    data.extend_from_slice(&0x0003u16.to_le_bytes());
    data.push(1);
    data.extend_from_slice(&2u32.to_le_bytes());
    data.extend_from_slice(&4u32.to_le_bytes());
    data.push(0);
    let (datatype, get_set, value, raw) = parse_prop_desc(&data).unwrap();
    assert_eq!(datatype, 0x0003);
    assert_eq!(get_set, 1);
    assert_eq!(value, "u32 4 (0x00000004)");
    assert_eq!(raw, 4u32.to_le_bytes());
}

#[test]
fn dataset_properties_supported_round_trip() {
    // Minimal GetDeviceInfo dataset with properties [0x5001, 0xD102].
    fn ptp_string_bytes(s: &str) -> Vec<u8> {
        let mut out = vec![(s.chars().count() + 1) as u8];
        for unit in s.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
    let mut data = Vec::new();
    data.extend_from_slice(&0x0100u16.to_le_bytes());
    data.extend_from_slice(&6u32.to_le_bytes());
    data.extend_from_slice(&0x0100u16.to_le_bytes());
    data.extend_from_slice(&ptp_string_bytes("Canon"));
    data.extend_from_slice(&0u16.to_le_bytes());
    let arrays: &[&[u16]] = &[&[0x1001u16], &[], &[0x5001, 0xD102], &[], &[]];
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
    let mut ds = Dataset::new(&data);
    assert_eq!(
        ds.device_properties_supported().unwrap(),
        vec![0x5001, 0xD102]
    );
}
