# Design: Fix Canon EOS 3000D Capture Save (`0xC186` Event Transfer)

Date: 2026-12-01
Scope: Step 1 of 2 (fix `camera-core` still capture before designing Step 2's desktop app & `prithalize.my.id` local bridge)

## Intent & Why

On the real Canon EOS 3000D, `Camera::capture_to()` fires the shutter (mechanical click heard), but fails with `"capture produced no new object on the camera"` and saves nothing to disk or SD card.

Verified root cause (from `/home/virza/usbmon-ours.txt` line 240, `/home/virza/usbmon-gphoto2.txt` line 256, and `/home/virza/gphoto2-control3-debug.log` lines 2656-2694):
- `capture_to()` sets `EOS_CaptureDestination` (`0xD11C`) to `4` (Host/SDRAM only), so the camera keeps the captured image in RAM and never writes it to the SD card.
- The camera announces the RAM image inside `EOS_GetEvent` (`0x9116`) via Canon vendor event `0xC186` (`RequestObjectTransfer`, 48-byte record carrying handle, format `0x3801`, and byte size).
- `capture_to()` currently discards `EOS_GetEvent` payloads and polls `GetObjectHandles` (`0x1007`), which only lists SD card objects, then closes the session on timeout—discarding the photo from SDRAM.

## Goals, Non-Goals, Anti-Goals

- **Goals:**
  - Parse Canon EOS TLV event records from `EOS_GetEvent` (`0x9116`) and extract `0xC186` (`RequestObjectTransfer`) entries (`handle`, `object_format`, `compressed_size`).
  - Download the captured JPEG (`0x3801`) directly from SDRAM with `GetPartialObject` (`0x101B`, 1 MiB chunks) + `EOS_TransferComplete` (`0x9117`), validate SOI/SOF/size, and write to `path`.
  - Match `libgphoto2`'s verified capture release sequence (`usbmon-gphoto2.txt`): remove `GetObjectHandles`/`GetObjectInfo` and artificial sleeps around half-press/release-off, and check post-`ReleaseOff` `GetEvent` polls too.
  - Handle RAW+JPEG mode safely by cancelling unwanted non-JPEG `0xC186` objects (`EOS_CancelTransfer` `0x9118`) so SDRAM buffers do not stall.
  - Always restore camera state (`EOS_AfCancel` `0x9160` + `0xD11C = 2`) even when capture fails mid-way.
  - Read large PTP containers in `UsbTransport::read_container` using a 1024-byte header read followed by exact-remaining reads up to 512 KiB (matching `libgphoto2`), preventing both tiny-read slowdown and over-reading into the next container.
- **Non-Goals:**
  - Desktop UI app and `prithalize.my.id` browser/CORS integration (deferred to Step 2 after hardware verification of Step 1).
  - Any changes in `/home/virza/Project/web-photobooth` (strictly read-only).
  - Other camera models or video recording.
- **Anti-Goals:**
  - Leaving the camera wedged in `capture_target = 4` after an error.
  - Guessing undocumented opcodes instead of using values observed in the 3000D logs.

## Constraints

- Pure Rust + `rusb` only (`camera-core`); no `libgphoto2`, no EDSDK.
- Keep existing public API (`Camera::capture_to(&self, path: &Path) -> Result<CaptureResult, CameraError>`) unchanged so `camera-cli` and `camera-server` work without API churn.
- Write strictly inside `/home/virza/Project/camera-rust`.

## Approaches Considered

1. **PC-only SDRAM transfer (`0xD11C = 4`) via `0xC186` event parsing (Picked):**
   - Matches `gphoto2`'s proven capture sequence on this 3000D byte-for-byte.
   - Fastest shot-to-shot speed and never fills the SD card during Market Day; tradeoff is no backup copy on the SD card.
2. **PC transfer + SD card backup (`0xD11C = 6`) via `0xC186` event parsing:**
   - Same download flow, plus the camera also writes a copy to the SD card; traded off for slower writes and SD space usage.
3. **SD-card-only (`0xD11C = 2`) + `GetObjectHandles` diffing (Dropped):**
   - Gets slower as the SD card fills up and deviates from the verified `gphoto2` flow.

**Selected:** Approach 1 (`0xD11C = 4`), chosen by the user for fast Market Day operation without filling the SD card.

## Concrete Design Details

- **`crates/camera-core/src/ptp.rs`:**
  - Add constants: `EVENT_EOS_REQUEST_OBJECT_TRANSFER: u32 = 0xC186`, `OP_EOS_CANCEL_TRANSFER: u16 = 0x9118`, `OP_EOS_AF_CANCEL: u16 = 0x9160` (all observed in `gphoto2-control3-debug.log` DeviceInfo & capture log).
  - Add `EosTransferRequest { handle: u32, object_format: u16, compressed_size: u32 }` and `parse_eos_transfer_requests(payload: &[u8]) -> Vec<EosTransferRequest>` walking `[record_size: u32 LE, event_type: u32 LE, ...]` records until terminator (`record_size == 8 && event_type == 0`) or bounds end. For `event_type == 0xC186` and `record_size >= 24`, read `handle` (`+8..12`), `object_format` (`+12..14`), and `compressed_size` (`+20..24`).
- **`crates/camera-core/src/usb.rs`:**
  - In `read_container()`, issue an initial `read_bulk` of 1024 bytes; once 12 bytes are read and `declared_len` is parsed, loop `read_bulk` requesting `min(declared_len - buf.len(), 524_288)` bytes until `buf.len() == declared_len`.
- **`crates/camera-core/src/camera.rs`:**
  - Remove pre-release/post-release `GetObjectHandles` and `GetObjectInfo` from `capture_to()`.
  - Keep the measured setup sequence up through `EOS_GetStorageInfo` + 2× `GetEvent`.
  - Use a best-effort cleanup guard once `set_capture_target(4)` succeeds so `EOS_AfCancel (0x9160)` and `set_capture_target(2)` always run on both success and error.
  - Shutter release matching `usbmon-gphoto2.txt`: `RemoteReleaseOn(1, 0)` -> 2× `GetEvent` -> `RemoteReleaseOn(2, 0)` (retrying `0x2019` Device Busy up to 3 times with 200 ms + 2× `GetEvent`) -> `RemoteReleaseOff(2)` -> `GetEvent` -> `RemoteReleaseOff(1)` -> `GetEvent`.
  - Collect `0xC186` transfer requests starting from the post-`ReleaseOff` `GetEvent` calls and continuing with 50 ms `EOS_GetEvent` polls (up to 300 polls = 15 s):
    - On JPEG (`0x3801`): download via `GetPartialObject (0x101B)` in 1 MiB chunks -> `EOS_TransferComplete (0x9117, handle)` -> `validate_jpeg_download` -> write to `path`.
    - On non-JPEG (e.g. CR2 `0xB103` in RAW+JPEG mode): send best-effort `EOS_CancelTransfer (0x9118, handle)` and continue waiting for the JPEG. After JPEG download, poll once more to cancel any trailing CR2 `0xC186`.
- **Verification:**
  - Unit tests in `camera-core` using the real measured `0xC186` payloads from `gphoto2-control3-debug.log` and `gphoto2-capture-debug.log`, plus malformed/truncated/multi-event cases.
  - `cargo test --workspace` passes with no camera attached.
  - Hardware test (`cargo test -p camera-core --test capture -- --ignored --nocapture`) passes on the real Canon EOS 3000D, writing a valid `5184x3456` JPEG to `/tmp/camera-rust-test.jpg`.

## Left to the Builder

- Cleaning up temporary `eprintln!` trace statements in `camera.rs` once hardware capture succeeds.
- Keeping `replay.rs` / `long_hold.rs` / `remote_release.rs` untouched (or noting them as historical diagnosis tests) while focusing production fixes in `ptp.rs`, `usb.rs`, and `camera.rs`.
