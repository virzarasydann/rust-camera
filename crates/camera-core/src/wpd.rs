//! Native Windows Portable Devices (WPD) MTP pass-through transport.
//!
//! Lets Windows users connect a Canon EOS camera plug-and-play using
//! Microsoft's built-in WPD driver with zero Zadig driver replacement.
//! Sends the exact same Canon EOS PTP opcodes used by `usb.rs` via
//! `IPortableDevice::SendCommand` (`WPD_COMMAND_MTP_EXT_*`).
//!
//! Pure parsing, selection, chunk sizing, and HRESULT classification
//! helpers live outside `#[cfg(windows)]` so they compile and run unit
//! tests on every platform.

use crate::error::CameraError;
use crate::ptp::RC_OK;
use crate::usb::CANON_VENDOR_ID;

/// Default WPD transfer buffer size when the driver does not advertise an
/// optimal buffer size (256 KiB).
const DEFAULT_WPD_BUFFER_SIZE: usize = 256 * 1024;
const MIN_WPD_BUFFER_SIZE: usize = 64 * 1024;
const MAX_WPD_BUFFER_SIZE: usize = 1024 * 1024;

/// Parse a USB `(vendor_id, product_id)` pair from a Windows WPD PnP device ID
/// such as `\\?\usb#vid_04a9&pid_32d9#5&1234#...` (case-insensitive).
pub fn parse_vid_pid_from_pnp_id(pnp_id: &str) -> Option<(u16, u16)> {
    let lower = pnp_id.to_ascii_lowercase();
    let vid = parse_hex_tag(&lower, "vid_")?;
    let pid = parse_hex_tag(&lower, "pid_")?;
    Some((vid, pid))
}

fn parse_hex_tag(haystack: &str, tag: &str) -> Option<u16> {
    let idx = haystack.find(tag)?;
    let rest = &haystack[idx + tag.len()..];
    if rest.len() < 4 {
        return None;
    }
    let hex = &rest[..4];
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(hex, 16).ok()
}

/// Choose the single matching Canon WPD device from `(pnp_id, manufacturer)` pairs.
///
/// Matches devices whose PnP ID carries Canon `VID 0x04a9` (or whose WPD
/// manufacturer string contains `"canon"` when the PnP ID lacks `vid_`).
/// When `target_pid` is `Some(pid)`, requires that exact USB product ID.
pub fn select_canon_wpd_device(
    devices: &[(String, String)],
    target_pid: Option<u16>,
) -> Result<String, CameraError> {
    let mut matched: Vec<(String, u16)> = Vec::new();
    for (pnp_id, manufacturer) in devices {
        if let Some((vid, pid)) = parse_vid_pid_from_pnp_id(pnp_id) {
            if vid != CANON_VENDOR_ID {
                continue;
            }
            if let Some(wanted) = target_pid {
                if pid != wanted {
                    continue;
                }
            }
            matched.push((pnp_id.clone(), pid));
        } else if target_pid.is_none() && manufacturer.to_ascii_lowercase().contains("canon") {
            matched.push((pnp_id.clone(), 0));
        }
    }

    match matched.len() {
        0 => Err(CameraError::NotFound),
        1 => Ok(matched.remove(0).0),
        _ => Err(CameraError::MultipleDevices(
            matched.into_iter().map(|(_, pid)| pid).collect(),
        )),
    }
}

/// Choose a bounded WPD data-read chunk size given the driver's advertised
/// optimal buffer size and optional remaining byte count.
pub fn wpd_read_chunk_size(optimal: u32, remaining: Option<u64>) -> usize {
    let base = if optimal == 0 {
        DEFAULT_WPD_BUFFER_SIZE
    } else {
        (optimal as usize).clamp(MIN_WPD_BUFFER_SIZE, MAX_WPD_BUFFER_SIZE)
    };
    match remaining {
        Some(rem) if rem > 0 => (rem.min(base as u64)) as usize,
        _ => base,
    }
}

/// Normalize `WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE`.
///
/// Missing properties and PTP's unknown-length sentinels (`0xFFFF_FFFF` or
/// `u64::MAX`) map to `None` so the reader streams chunks until `bytes_read == 0`
/// or a short read. `Some(0)` means the device explicitly reported a zero-byte
/// data phase.
pub fn parse_wpd_total_size(raw: Option<u64>) -> Option<u64> {
    match raw {
        None => None,
        Some(0xFFFF_FFFF) | Some(u64::MAX) => None,
        Some(size) => Some(size),
    }
}

/// Classify a failed WPD `SendCommand` result (`WPD_PROPERTY_COMMON_HRESULT`
/// error), preserving any non-OK PTP response code (`0xA102` Live View not
/// ready, `0x2019` Device Busy, etc.) that `WpdMtp.dll` attaches alongside a
/// generic `E_FAIL` or `ERROR_GEN_FAILURE` HRESULT.
pub fn classify_wpd_command_failure(
    hr: i32,
    response_code: Option<u32>,
    context: &str,
) -> CameraError {
    if let Some(raw_rc) = response_code {
        let rc = (raw_rc & 0xFFFF) as u16;
        if rc != 0 && rc != RC_OK {
            return CameraError::Ptp(rc);
        }
    }
    classify_wpd_hresult(hr, context)
}

/// Classify a failed Windows WPD `HRESULT` into `CameraError` so disconnect
/// errors trigger automatic coordinator reconnect and driver-busy errors
/// surface actionable guidance.
pub fn classify_wpd_hresult(hr: i32, context: &str) -> CameraError {
    let code = hr as u32;
    match code {
        // ERROR_DEVICE_NOT_CONNECTED, ERROR_GEN_FAILURE, ERROR_NOT_READY,
        // ERROR_NOT_FOUND, ERROR_FILE_NOT_FOUND, E_WPD_DEVICE_NOT_OPEN,
        // E_WPD_DEVICE_IS_HUNG
        0x8007_048F
        | 0x8007_001F
        | 0x8007_0015
        | 0x8007_0490
        | 0x8007_0002
        | 0x802A_0002
        | 0x802A_0006 => CameraError::Usb(format!("No such device (WPD {context}: 0x{code:08X})")),
        // ERROR_SEM_TIMEOUT, ERROR_TIMEOUT
        0x8007_0079 | 0x8007_05B4 => {
            CameraError::Usb(format!("Operation timed out (WPD {context}: 0x{code:08X})"))
        }
        // E_ACCESSDENIED, ERROR_BUSY, ERROR_SHARING_VIOLATION
        0x8007_0005 | 0x8007_00AA | 0x8007_0020 => CameraError::Claimed(format!(
            "WPD {context} (0x{code:08X}); close Canon EOS Utility, Windows Photos, or other camera apps"
        )),
        _ => CameraError::Protocol(format!("WPD {context} failed (HRESULT 0x{code:08X})")),
    }
}

#[cfg(windows)]
mod win_impl {
    use std::cell::RefCell;
    use std::ptr;

    use windows::core::{HSTRING, PROPVARIANT, PWSTR, w};
    use windows::Win32::Devices::PortableDevices::{
        IPortableDevice, IPortableDeviceManager, IPortableDevicePropVariantCollection,
        IPortableDeviceValues, PortableDeviceFTM, PortableDeviceManager,
        PortableDevicePropVariantCollection, PortableDeviceValues,
        WPD_CLIENT_DESIRED_ACCESS, WPD_CLIENT_MAJOR_VERSION, WPD_CLIENT_MINOR_VERSION,
        WPD_CLIENT_NAME, WPD_CLIENT_REVISION, WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE,
        WPD_COMMAND_MTP_EXT_END_DATA_TRANSFER,
        WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITHOUT_DATA_PHASE,
        WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_READ,
        WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_WRITE,
        WPD_COMMAND_MTP_EXT_READ_DATA, WPD_COMMAND_MTP_EXT_WRITE_DATA,
        WPD_PROPERTY_COMMON_COMMAND_CATEGORY, WPD_PROPERTY_COMMON_COMMAND_ID,
        WPD_PROPERTY_COMMON_HRESULT, WPD_PROPERTY_MTP_EXT_OPERATION_CODE,
        WPD_PROPERTY_MTP_EXT_OPERATION_PARAMS, WPD_PROPERTY_MTP_EXT_OPTIMAL_TRANSFER_BUFFER_SIZE,
        WPD_PROPERTY_MTP_EXT_RESPONSE_CODE, WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT,
        WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_READ,
        WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_READ,
        WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_WRITE,
        WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_WRITTEN,
        WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE,
    };
    use windows::Win32::Foundation::{
        GENERIC_READ, GENERIC_WRITE, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
    };
    use windows::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

    use crate::error::CameraError;
    use crate::ptp::{Container, CONTAINER_DATA, CONTAINER_RESPONSE, RC_OK};
    use crate::wpd::{
        classify_wpd_command_failure, classify_wpd_hresult, parse_wpd_total_size,
        select_canon_wpd_device, wpd_read_chunk_size,
    };

    struct ThreadComGuard {
        uninit_on_drop: bool,
    }

    impl Drop for ThreadComGuard {
        fn drop(&mut self) {
            if self.uninit_on_drop {
                unsafe { CoUninitialize() };
            }
        }
    }

    thread_local! {
        static THREAD_COM: RefCell<Option<ThreadComGuard>> = const { RefCell::new(None) };
    }

    fn ensure_com_initialized() -> Result<(), CameraError> {
        THREAD_COM.with(|slot| {
            if slot.borrow().is_some() {
                return Ok(());
            }
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                *slot.borrow_mut() = Some(ThreadComGuard {
                    uninit_on_drop: true,
                });
                Ok(())
            } else if hr == RPC_E_CHANGED_MODE {
                *slot.borrow_mut() = Some(ThreadComGuard {
                    uninit_on_drop: false,
                });
                Ok(())
            } else {
                Err(classify_wpd_hresult(hr.0, "CoInitializeEx"))
            }
        })
    }

    struct CoTaskMemPwstr(PWSTR);

    impl CoTaskMemPwstr {
        fn to_string_lossy(&self) -> String {
            if self.0.is_null() {
                return String::new();
            }
            unsafe { self.0.to_string().unwrap_or_default() }
        }
    }

    impl Drop for CoTaskMemPwstr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0.0.cast())) };
            }
        }
    }

    struct CoTaskMemBuffer {
        ptr: *mut u8,
        len: usize,
    }

    impl CoTaskMemBuffer {
        fn as_slice(&self) -> &[u8] {
            if self.ptr.is_null() || self.len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
            }
        }
    }

    impl Drop for CoTaskMemBuffer {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                unsafe { CoTaskMemFree(Some(self.ptr.cast())) };
            }
        }
    }

    /// Native Windows WPD transport bound to a Canon camera via `PortableDeviceFTM`.
    pub struct WpdTransport {
        device: IPortableDevice,
    }

    // SAFETY: `WpdTransport` always instantiates `IPortableDevice` via
    // `PortableDeviceFTM` (Free-Threaded Marshaler) and is owned exclusively by
    // a single `Camera` instance (`!Sync`).
    unsafe impl Send for WpdTransport {}

    impl WpdTransport {
        /// Enumerate WPD devices and open the matching Canon camera.
        pub fn open_canon(target_pid: Option<u16>) -> Result<Self, CameraError> {
            ensure_com_initialized()?;
            let manager: IPortableDeviceManager =
                unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|err| classify_wpd_hresult(err.code().0, "CoCreateInstance(Manager)"))?;

            let mut count: u32 = 0;
            unsafe { manager.GetDevices(ptr::null_mut(), &mut count) }
                .map_err(|err| classify_wpd_hresult(err.code().0, "GetDevices(count)"))?;

            if count == 0 {
                return Err(CameraError::NotFound);
            }

            let mut raw_ids = vec![PWSTR::null(); count as usize];
            unsafe { manager.GetDevices(raw_ids.as_mut_ptr(), &mut count) }
                .map_err(|err| classify_wpd_hresult(err.code().0, "GetDevices(list)"))?;

            let owned_ids: Vec<CoTaskMemPwstr> = raw_ids
                .into_iter()
                .take(count as usize)
                .map(CoTaskMemPwstr)
                .collect();

            let mut devices = Vec::with_capacity(owned_ids.len());
            for id in &owned_ids {
                let pnp_id = id.to_string_lossy();
                if pnp_id.is_empty() {
                    continue;
                }
                let manufacturer = query_manufacturer(&manager, &pnp_id);
                devices.push((pnp_id, manufacturer));
            }

            let selected_id = select_canon_wpd_device(&devices, target_pid)?;

            let client_info = new_values("client_info")?;
            unsafe {
                client_info
                    .SetStringValue(&WPD_CLIENT_NAME, w!("Prithalize Cam"))
                    .map_err(|err| classify_wpd_hresult(err.code().0, "WPD_CLIENT_NAME"))?;
                client_info
                    .SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)
                    .map_err(|err| classify_wpd_hresult(err.code().0, "WPD_CLIENT_MAJOR_VERSION"))?;
                client_info
                    .SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)
                    .map_err(|err| classify_wpd_hresult(err.code().0, "WPD_CLIENT_MINOR_VERSION"))?;
                client_info
                    .SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)
                    .map_err(|err| classify_wpd_hresult(err.code().0, "WPD_CLIENT_REVISION"))?;
                client_info
                    .SetUnsignedIntegerValue(
                        &WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE,
                        SECURITY_IMPERSONATION.0,
                    )
                    .map_err(|err| {
                        classify_wpd_hresult(err.code().0, "WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE")
                    })?;
                client_info
                    .SetUnsignedIntegerValue(
                        &WPD_CLIENT_DESIRED_ACCESS,
                        GENERIC_READ.0 | GENERIC_WRITE.0,
                    )
                    .map_err(|err| {
                        classify_wpd_hresult(err.code().0, "WPD_CLIENT_DESIRED_ACCESS")
                    })?;
            }

            let device: IPortableDevice =
                unsafe { CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|err| {
                        classify_wpd_hresult(err.code().0, "CoCreateInstance(PortableDeviceFTM)")
                    })?;

            let pnp_hstr = HSTRING::from(&selected_id);
            unsafe { device.Open(&pnp_hstr, &client_info) }
                .map_err(|err| classify_wpd_hresult(err.code().0, "IPortableDevice::Open"))?;

            Ok(Self { device })
        }

        /// Send a PTP command expecting no data phase and check for `RC_OK`.
        pub fn command_no_data(&self, opcode: u16, params: &[u32]) -> Result<(), CameraError> {
            ensure_com_initialized()?;
            let req = new_command_params(
                &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITHOUT_DATA_PHASE,
                "no_data",
            )?;
            let op_params = build_operation_params(params)?;
            unsafe {
                req.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPERATION_CODE, opcode as u32)
                    .map_err(|err| classify_wpd_hresult(err.code().0, "SetOperationCode"))?;
                req.SetIPortableDevicePropVariantCollectionValue(
                    &WPD_PROPERTY_MTP_EXT_OPERATION_PARAMS,
                    &op_params,
                )
                .map_err(|err| classify_wpd_hresult(err.code().0, "SetOperationParams"))?;
            }
            let res = self.send_command(&req, "ExecuteWithoutData")?;
            let rc = read_response_code(&res, "ExecuteWithoutData")?;
            if rc != RC_OK {
                return Err(CameraError::Ptp(rc));
            }
            Ok(())
        }

        /// Send a PTP command with a device-to-host data phase and return its payload.
        pub fn command_with_data(
            &self,
            opcode: u16,
            params: &[u32],
        ) -> Result<Vec<u8>, CameraError> {
            ensure_com_initialized()?;
            let req = new_command_params(
                &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_READ,
                "with_data_read",
            )?;
            let op_params = build_operation_params(params)?;
            unsafe {
                req.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPERATION_CODE, opcode as u32)
                    .map_err(|err| classify_wpd_hresult(err.code().0, "SetOperationCode"))?;
                req.SetIPortableDevicePropVariantCollectionValue(
                    &WPD_PROPERTY_MTP_EXT_OPERATION_PARAMS,
                    &op_params,
                )
                .map_err(|err| classify_wpd_hresult(err.code().0, "SetOperationParams"))?;
            }

            let init_res = self.send_command(&req, "ExecuteWithDataToRead")?;

            let context = match unsafe {
                init_res.GetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT)
            } {
                Ok(pw) => CoTaskMemPwstr(pw).to_string_lossy(),
                Err(_) => {
                    // Some cameras/drivers return a PTP error (e.g. 0xA102 NotReady
                    // or 0x2019 DeviceBusy) directly without starting a data phase.
                    let rc = read_response_code(&init_res, "ExecuteWithDataToRead(no-context)")?;
                    if rc != RC_OK {
                        return Err(CameraError::Ptp(rc));
                    }
                    return Ok(Vec::new());
                }
            };

            let mut guard = WpdTransferGuard {
                transport: self,
                context: Some(context.clone()),
            };

            let raw_total = unsafe {
                init_res
                    .GetUnsignedLargeIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE)
                    .ok()
                    .or_else(|| {
                        init_res
                            .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE)
                            .ok()
                            .map(u64::from)
                    })
            };
            let optimal_buf = unsafe {
                init_res
                    .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPTIMAL_TRANSFER_BUFFER_SIZE)
                    .unwrap_or(0)
            };

            let known_total = parse_wpd_total_size(raw_total);

            let mut out = match known_total {
                Some(sz) if sz > 0 && sz <= 64 * 1024 * 1024 => Vec::with_capacity(sz as usize),
                _ => Vec::new(),
            };

            if known_total != Some(0) {
                let ctx_hstr = HSTRING::from(&context);
                let mut scratch: Vec<u8> = Vec::new();
                loop {
                    let remaining = known_total.map(|tot| tot.saturating_sub(out.len() as u64));
                    if remaining == Some(0) {
                        break;
                    }
                    let to_read = wpd_read_chunk_size(optimal_buf, remaining);
                    if scratch.len() != to_read {
                        scratch.resize(to_read, 0);
                    }

                    let read_req = new_command_params(&WPD_COMMAND_MTP_EXT_READ_DATA, "read_data")?;
                    unsafe {
                        read_req
                            .SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, &ctx_hstr)
                            .map_err(|err| classify_wpd_hresult(err.code().0, "ReadContext"))?;
                        read_req
                            .SetUnsignedIntegerValue(
                                &WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_READ,
                                to_read as u32,
                            )
                            .map_err(|err| classify_wpd_hresult(err.code().0, "ReadNumBytes"))?;
                        read_req
                            .SetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, &scratch)
                            .map_err(|err| classify_wpd_hresult(err.code().0, "ReadBuffer"))?;
                    }

                    let read_res = self.send_command(&read_req, "ReadData")?;
                    let bytes_read = unsafe {
                        read_res
                            .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_READ)
                            .map_err(|err| classify_wpd_hresult(err.code().0, "ReadBytesCount"))?
                    } as usize;

                    if bytes_read == 0 {
                        break;
                    }

                    let mut raw_ptr: *mut u8 = ptr::null_mut();
                    let mut raw_len: u32 = 0;
                    unsafe {
                        read_res
                            .GetBufferValue(
                                &WPD_PROPERTY_MTP_EXT_TRANSFER_DATA,
                                &mut raw_ptr,
                                &mut raw_len,
                            )
                            .map_err(|err| classify_wpd_hresult(err.code().0, "GetReadBuffer"))?;
                    }
                    let buf_guard = CoTaskMemBuffer {
                        ptr: raw_ptr,
                        len: raw_len as usize,
                    };
                    let take = bytes_read.min(buf_guard.len);
                    out.extend_from_slice(&buf_guard.as_slice()[..take]);

                    if known_total.is_none() && bytes_read < to_read {
                        break;
                    }
                }
            }

            guard.disarm();
            let rc = self.end_transfer(&context)?;
            if rc != RC_OK {
                return Err(CameraError::Ptp(rc));
            }
            Ok(out)
        }

        /// Send a PTP command with an optional device-to-host data phase
        /// (used for `EOS_GetEvent`).
        pub fn command(
            &self,
            opcode: u16,
            params: &[u32],
        ) -> Result<(Container, Option<Container>), CameraError> {
            let payload = self.command_with_data(opcode, params)?;
            let response = Container {
                container_type: CONTAINER_RESPONSE,
                code: RC_OK,
                transaction_id: 0,
                payload: Vec::new(),
            };
            let data = if payload.is_empty() {
                None
            } else {
                Some(Container {
                    container_type: CONTAINER_DATA,
                    code: opcode,
                    transaction_id: 0,
                    payload,
                })
            };
            Ok((response, data))
        }

        /// Send a PTP command with a host-to-device data phase (used for
        /// `EOS_SetDevicePropValueEx` 0x9110).
        pub fn command_with_data_out(
            &self,
            opcode: u16,
            params: &[u32],
            data: &[u8],
        ) -> Result<(), CameraError> {
            ensure_com_initialized()?;
            let req = new_command_params(
                &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_WRITE,
                "with_data_write",
            )?;
            let op_params = build_operation_params(params)?;
            unsafe {
                req.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPERATION_CODE, opcode as u32)
                    .map_err(|err| classify_wpd_hresult(err.code().0, "SetOperationCode"))?;
                req.SetIPortableDevicePropVariantCollectionValue(
                    &WPD_PROPERTY_MTP_EXT_OPERATION_PARAMS,
                    &op_params,
                )
                .map_err(|err| classify_wpd_hresult(err.code().0, "SetOperationParams"))?;
                req.SetUnsignedLargeIntegerValue(
                    &WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE,
                    data.len() as u64,
                )
                .map_err(|err| classify_wpd_hresult(err.code().0, "SetTotalWriteSize"))?;
            }

            let init_res = self.send_command(&req, "ExecuteWithDataToWrite")?;
            let context = match unsafe {
                init_res.GetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT)
            } {
                Ok(pw) => CoTaskMemPwstr(pw).to_string_lossy(),
                Err(err) => {
                    if let Ok(rc) =
                        read_response_code(&init_res, "ExecuteWithDataToWrite(no-context)")
                    {
                        if rc != RC_OK {
                            return Err(CameraError::Ptp(rc));
                        }
                    }
                    return Err(classify_wpd_hresult(err.code().0, "WriteTransferContext"));
                }
            };
            let mut guard = WpdTransferGuard {
                transport: self,
                context: Some(context.clone()),
            };

            let optimal_buf = unsafe {
                init_res
                    .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPTIMAL_TRANSFER_BUFFER_SIZE)
                    .unwrap_or(0)
            };

            let ctx_hstr = HSTRING::from(&context);
            let mut offset = 0usize;
            while offset < data.len() {
                let remaining = (data.len() - offset) as u64;
                let chunk_len = wpd_read_chunk_size(optimal_buf, Some(remaining));
                let slice = &data[offset..offset + chunk_len];

                let write_req = new_command_params(&WPD_COMMAND_MTP_EXT_WRITE_DATA, "write_data")?;
                unsafe {
                    write_req
                        .SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, &ctx_hstr)
                        .map_err(|err| classify_wpd_hresult(err.code().0, "WriteContext"))?;
                    write_req
                        .SetUnsignedIntegerValue(
                            &WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_WRITE,
                            slice.len() as u32,
                        )
                        .map_err(|err| classify_wpd_hresult(err.code().0, "WriteNumBytes"))?;
                    write_req
                        .SetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, slice)
                        .map_err(|err| classify_wpd_hresult(err.code().0, "WriteBuffer"))?;
                }

                let write_res = self.send_command(&write_req, "WriteData")?;
                let written = unsafe {
                    write_res
                        .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_WRITTEN)
                        .map_err(|err| classify_wpd_hresult(err.code().0, "WrittenBytesCount"))?
                } as usize;
                if written == 0 {
                    return Err(CameraError::Protocol(
                        "WPD WriteData wrote 0 bytes".to_string(),
                    ));
                }
                offset = offset.saturating_add(written).min(data.len());
            }

            guard.disarm();
            let rc = self.end_transfer(&context)?;
            if rc != RC_OK {
                return Err(CameraError::Ptp(rc));
            }
            Ok(())
        }

        fn send_command(
            &self,
            params: &IPortableDeviceValues,
            context: &str,
        ) -> Result<IPortableDeviceValues, CameraError> {
            let results = unsafe { self.device.SendCommand(0, params) }
                .map_err(|err| classify_wpd_hresult(err.code().0, context))?;
            if let Ok(hr) = unsafe { results.GetErrorValue(&WPD_PROPERTY_COMMON_HRESULT) } {
                if hr.is_err() {
                    let response_code = unsafe {
                        results
                            .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_RESPONSE_CODE)
                            .ok()
                    };
                    return Err(classify_wpd_command_failure(hr.0, response_code, context));
                }
            }
            Ok(results)
        }

        fn end_transfer(&self, context: &str) -> Result<u16, CameraError> {
            let req = new_command_params(&WPD_COMMAND_MTP_EXT_END_DATA_TRANSFER, "end_transfer")?;
            let ctx_hstr = HSTRING::from(context);
            unsafe {
                req.SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, &ctx_hstr)
                    .map_err(|err| classify_wpd_hresult(err.code().0, "EndTransferContext"))?;
            }
            let res = self.send_command(&req, "EndDataTransfer")?;
            read_response_code(&res, "EndDataTransfer")
        }
    }

    impl Drop for WpdTransport {
        fn drop(&mut self) {
            let _ = unsafe { self.device.Close() };
        }
    }

    struct WpdTransferGuard<'a> {
        transport: &'a WpdTransport,
        context: Option<String>,
    }

    impl WpdTransferGuard<'_> {
        fn disarm(&mut self) {
            self.context = None;
        }
    }

    impl Drop for WpdTransferGuard<'_> {
        fn drop(&mut self) {
            if let Some(ctx) = self.context.take() {
                let _ = self.transport.end_transfer(&ctx);
            }
        }
    }

    fn new_values(context: &str) -> Result<IPortableDeviceValues, CameraError> {
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
            .map_err(|err| classify_wpd_hresult(err.code().0, context))
    }

    fn new_command_params(
        command: &PROPERTYKEY,
        context: &str,
    ) -> Result<IPortableDeviceValues, CameraError> {
        let values = new_values(context)?;
        unsafe {
            values
                .SetGuidValue(&WPD_PROPERTY_COMMON_COMMAND_CATEGORY, &command.fmtid)
                .map_err(|err| classify_wpd_hresult(err.code().0, "SetCommandCategory"))?;
            values
                .SetUnsignedIntegerValue(&WPD_PROPERTY_COMMON_COMMAND_ID, command.pid)
                .map_err(|err| classify_wpd_hresult(err.code().0, "SetCommandId"))?;
        }
        Ok(values)
    }

    fn build_operation_params(
        params: &[u32],
    ) -> Result<IPortableDevicePropVariantCollection, CameraError> {
        let coll: IPortableDevicePropVariantCollection = unsafe {
            CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
        }
        .map_err(|err| classify_wpd_hresult(err.code().0, "CoCreateInstance(PropVariantColl)"))?;
        for &p in params {
            let pv = PROPVARIANT::from(p);
            unsafe { coll.Add(&pv) }
                .map_err(|err| classify_wpd_hresult(err.code().0, "AddOperationParam"))?;
        }
        Ok(coll)
    }

    fn read_response_code(
        results: &IPortableDeviceValues,
        context: &str,
    ) -> Result<u16, CameraError> {
        let code = unsafe {
            results
                .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_RESPONSE_CODE)
                .map_err(|err| classify_wpd_hresult(err.code().0, context))?
        };
        Ok((code & 0xFFFF) as u16)
    }

    fn query_manufacturer(manager: &IPortableDeviceManager, pnp_id: &str) -> String {
        let hstr = HSTRING::from(pnp_id);
        let mut len: u32 = 0;
        if unsafe { manager.GetDeviceManufacturer(&hstr, PWSTR::null(), &mut len) }.is_err()
            || len == 0
        {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize];
        if unsafe { manager.GetDeviceManufacturer(&hstr, PWSTR::from_raw(buf.as_mut_ptr()), &mut len) }
            .is_err()
        {
            return String::new();
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..nul])
    }
}

#[cfg(windows)]
pub use win_impl::WpdTransport;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_vid_pid_from_windows_pnp_strings() {
        assert_eq!(
            parse_vid_pid_from_pnp_id(
                r"\\?\usb#vid_04a9&pid_32d9#5&1a2b3c4d&0&2#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"
            ),
            Some((0x04A9, 0x32D9))
        );
        assert_eq!(
            parse_vid_pid_from_pnp_id(r"\\?\USB#VID_04A9&PID_32D9&MI_00#6&abc#"),
            Some((0x04A9, 0x32D9))
        );
        assert_eq!(parse_vid_pid_from_pnp_id(r"\\?\wpdbusenumroot#umb#"), None);
        assert_eq!(parse_vid_pid_from_pnp_id("vid_04a9&pid_xyz1"), None);
    }

    #[test]
    fn select_canon_wpd_device_handles_none_single_multiple_and_target_pid() {
        let phone = (
            r"\\?\usb#vid_18d1&pid_4ee1#abc".to_string(),
            "Google".to_string(),
        );
        let canon_3000d = (
            r"\\?\usb#vid_04a9&pid_32d9#def".to_string(),
            "Canon Inc.".to_string(),
        );
        let canon_other = (
            r"\\?\usb#vid_04a9&pid_3270#ghi".to_string(),
            "Canon Inc.".to_string(),
        );

        assert!(matches!(
            select_canon_wpd_device(&[phone.clone()], None),
            Err(CameraError::NotFound)
        ));
        assert_eq!(
            select_canon_wpd_device(&[phone.clone(), canon_3000d.clone()], None).unwrap(),
            canon_3000d.0
        );
        assert!(matches!(
            select_canon_wpd_device(&[canon_3000d.clone(), canon_other.clone()], None),
            Err(CameraError::MultipleDevices(pids)) if pids == vec![0x32D9, 0x3270]
        ));
        assert_eq!(
            select_canon_wpd_device(&[canon_3000d.clone(), canon_other], Some(0x32D9)).unwrap(),
            canon_3000d.0
        );
        assert!(matches!(
            select_canon_wpd_device(&[canon_3000d], Some(0x9999)),
            Err(CameraError::NotFound)
        ));
    }

    #[test]
    fn wpd_read_chunk_size_clamps_and_respects_remaining() {
        assert_eq!(wpd_read_chunk_size(0, None), DEFAULT_WPD_BUFFER_SIZE);
        assert_eq!(wpd_read_chunk_size(1024, None), MIN_WPD_BUFFER_SIZE);
        assert_eq!(wpd_read_chunk_size(8 * 1024 * 1024, None), MAX_WPD_BUFFER_SIZE);
        assert_eq!(wpd_read_chunk_size(512 * 1024, Some(4096)), 4096);
        assert_eq!(wpd_read_chunk_size(512 * 1024, Some(2 * 1024 * 1024)), 512 * 1024);
    }

    #[test]
    fn classify_wpd_hresult_maps_disconnects_timeouts_and_claimed() {
        let disconnect = classify_wpd_hresult(0x8007_048F_u32 as i32, "ReadData");
        assert!(disconnect.is_disconnect());

        let hung = classify_wpd_hresult(0x802A_0006_u32 as i32, "SendCommand");
        assert!(hung.is_disconnect());

        let timeout = classify_wpd_hresult(0x8007_0079_u32 as i32, "ReadData");
        assert!(timeout.is_disconnect());

        let busy = classify_wpd_hresult(0x8007_00AA_u32 as i32, "Open");
        assert!(matches!(busy, CameraError::Claimed(_)));
        assert!(!busy.is_disconnect());

        let other = classify_wpd_hresult(0x8000_4005_u32 as i32, "SendCommand");
        assert!(matches!(other, CameraError::Protocol(_)));
        assert!(!other.is_disconnect());
    }

    #[test]
    fn parse_wpd_total_size_distinguishes_unknown_missing_and_zero() {
        assert_eq!(parse_wpd_total_size(None), None);
        assert_eq!(parse_wpd_total_size(Some(0xFFFF_FFFF)), None);
        assert_eq!(parse_wpd_total_size(Some(u64::MAX)), None);
        assert_eq!(parse_wpd_total_size(Some(0)), Some(0));
        assert_eq!(parse_wpd_total_size(Some(5_400_000)), Some(5_400_000));
    }

    #[test]
    fn classify_wpd_command_failure_preserves_ptp_codes_over_generic_hresult() {
        // Live View Not Ready (0xA102) accompanied by ERROR_GEN_FAILURE must stay Ptp(0xA102),
        // not a disconnect error.
        let not_ready = classify_wpd_command_failure(
            0x8007_001F_u32 as i32,
            Some(0xA102),
            "ExecuteWithDataToRead",
        );
        assert!(matches!(not_ready, CameraError::Ptp(0xA102)));
        assert!(!not_ready.is_disconnect());

        // Device Busy (0x2019) accompanied by E_FAIL stays Ptp(0x2019).
        let busy = classify_wpd_command_failure(
            0x8000_4005_u32 as i32,
            Some(0x2019),
            "ExecuteWithoutData",
        );
        assert!(matches!(busy, CameraError::Ptp(0x2019)));

        // Missing or RC_OK response code falls back to HRESULT classification.
        let disconnected = classify_wpd_command_failure(
            0x8007_048F_u32 as i32,
            None,
            "ReadData",
        );
        assert!(disconnected.is_disconnect());

        let ok_rc_but_err_hr = classify_wpd_command_failure(
            0x8007_0079_u32 as i32,
            Some(RC_OK as u32),
            "ReadData",
        );
        assert!(ok_rc_but_err_hr.is_disconnect());
    }
}
