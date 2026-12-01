# camera-rust Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build a cross-platform Rust camera control for Canon EOS 3000D, CLI plus HTTP host, so the web photobooth can capture a clean 18MP photo and stream a smooth Live View preview on Linux, macOS, and Windows.

**Architecture:** Pure Rust core speaking PTP over USB via `rusb`, no libgphoto2 and no EDSDK DLL. A thin CLI wraps the core, an Axum HTTP server exposes the same core to NestJS, and NestJS calls the host, never the camera directly.

**Tech Stack:** Rust 2021 edition, `rusb`, `axum`, `tokio`, `clap`, `serde`, `tracing`. Target triplets: `x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc`.

**Spec:** Conversation 2026-11-29, Canon EOS 3000D photobooth thread. Camera: Canon EOS 3000D (Rebel T100), 18MP, USB Mini-B, HDMI preview already works via capture card. DigicamControl webserver: port 5513, MJPEG at `http://127.0.0.1:5514/live`. gphoto2 reference commands in Task 0.

## Global Constraints

- Target camera is Canon EOS 3000D only for v1. No Nikon, Sony, or other Canon models in v1.
- Dial must be in a photo mode (P / Av / Tv / M / Auto) for still capture. Still shooting is invalid in Movie mode.
- Pure Rust core, no C library dependency in the core crate. `rusb` is allowed; `gphoto2-rs` / libgphoto2 is not allowed in v1.
- HTTP host port is 4001. It must not clash with digiCamControl 5513 / 5514.
- NestJS never calls `gphoto2`, `CameraControlCmd.exe`, or EDSDK directly. It calls the Rust host over HTTP only.
- Single binary per OS. No installer in v1. Desktop Tauri is v2, out of scope.
- Antislop active: during (session override). Any web UI in this project follows antislop during, no em dash in agent-written UI text, no fabricated statistics, every button works.
- Commits are small, one task at a time, message `feat(camera-rust): <task>`.

## Review Focus

- Camera not connected or claimed by another driver: host must return a clear 503 with the exact reason, not a hang or a panic.
- Live View requested before the camera is in Live View photo mode: host must return a clear 409, not a black MJPEG stream.
- Capture while a previous capture is still downloading: second capture must queue or return 409, never corrupt the first file.
- Windows USB driver claiming: on Windows the Canon driver claims the device first, so `rusb` open fails unless WinUSB is installed via Zadig. The CLI must detect this and print the exact Zadig step.
- MJPEG client disconnects mid-stream: server must stop the Live View feed for that client, not leak the USB session.

---
## File Structure

```
/home/virza/Project/camera-rust/
  Cargo.toml                 # workspace, members: camera-core, camera-cli, camera-server
  README.md                  # install per OS, Zadig / udev notes, HTTP API
  .gitignore                 # target/, *.jpg, captures/
  docs/superpowers/plans/2026-11-29-camera-rust.md  # this plan
  docs/RESEARCH-PTP-3000D.md # Task 0 findings: opcodes, VID/PID, Live View behaviour
  crates/camera-core/
    Cargo.toml
    src/lib.rs               # pub API: Camera, CaptureResult
    src/error.rs             # CameraError, no panics on USB errors
    src/ptp.rs               # PTP container encode/decode, opcodes
    src/usb.rs               # rusb open, claim, bulk transfer
    src/camera.rs            # OpenSession, GetDeviceInfo, InitiateCapture, GetObject
    src/liveview.rs          # Live View frame loop, JPEG frames
  crates/camera-cli/
    Cargo.toml
    src/main.rs              # clap: list, capture, preview, serve
  crates/camera-server/
    Cargo.toml
    src/main.rs              # axum serve on 4001
    src/routes.rs            # GET /status, POST /capture, GET /live, GET /preview.jpg
  crates/camera-core/tests/
    ptp_encode.rs            # PTP container round-trip, no camera needed
```

### Task 0: Research PTP on EOS 3000D

**Files:**
- Create: `docs/RESEARCH-PTP-3000D.md`
- Test: manual, on the user's Linux laptop, camera connected via USB Mini-B

**Interfaces:**
- Consumes: gphoto2 CLI on Linux, digiCamControl on Windows (reference only)
- Produces: VID/PID, PTP opcodes for capture / download / Live View, Live View frame size and rate, `docs/RESEARCH-PTP-3000D.md`

- [ ] **Step 1: Run auto-detect on Linux**

Run: `gphoto2 --auto-detect`
Expected: Canon EOS 3000D listed with its USB port. Record VID/PID in `docs/RESEARCH-PTP-3000D.md`.

- [ ] **Step 2: Run capture and preview via gphoto2**

Run: `gphoto2 --capture-image-and-download --filename /tmp/test-3000d.jpg` and `gphoto2 --capture-preview --filename /tmp/preview-3000d.jpg`
Expected: both files exist, capture is 18MP JPEG, preview is a JPEG frame. Record sizes.

- [ ] **Step 3: Record the PTP opcodes used**

Run a USB capture (Wireshark + usbmon, or `gphoto2 --debug`) for one capture and one Live View frame.
Expected: opcode list in `docs/RESEARCH-PTP-3000D.md`, at minimum InitiateCapture, GetObject, and the Canon Live View opcode.

- [ ] **Step 4: Commit**

```bash
git add docs/RESEARCH-PTP-3000D.md
git commit -m "docs(camera-rust): record PTP research for EOS 3000D"
```

### Task 1: Workspace scaffold

**Files:**
- Create: `Cargo.toml`, `README.md`, `.gitignore`, `crates/camera-core/Cargo.toml`, `crates/camera-core/src/lib.rs`, `crates/camera-cli/Cargo.toml`, `crates/camera-cli/src/main.rs`, `crates/camera-server/Cargo.toml`, `crates/camera-server/src/main.rs`
- Test: `cargo build --workspace`

**Interfaces:**
- Consumes: none
- Produces: workspace that builds empty, `camera-core` lib with `pub fn version() -> &'static str`

- [ ] **Step 1: Write the failing build check**

Run: `cargo build --workspace`
Expected: FAIL, no Cargo.toml yet.

- [ ] **Step 2: Create workspace and empty crates**

Create the files above. `lib.rs` exposes only `pub fn version() -> &'static str { "0.1.0" }`. CLI prints version. Server binds 4001 and returns 404 for unknown routes.

- [ ] **Step 3: Run build to verify it passes**

Run: `cargo build --workspace`
Expected: PASS, no warnings for unused code beyond the stub.

- [ ] **Step 4: Commit**

```bash
git add Cargo.toml README.md .gitignore crates/
git commit -m "feat(camera-rust): scaffold workspace with core, cli, server"
```

### Task 2: USB open and session

**Files:**
- Create: `crates/camera-core/src/error.rs`, `crates/camera-core/src/usb.rs`, `crates/camera-core/src/ptp.rs`
- Modify: `crates/camera-core/src/lib.rs`
- Test: `crates/camera-core/tests/usb_open.rs`

**Interfaces:**
- Consumes: VID/PID from Task 0, `rusb`
- Produces: `Camera::open() -> Result<Camera, CameraError>`, `Camera::device_info() -> Result<DeviceInfo, CameraError>`

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn open_returns_error_when_no_camera() {
    let result = Camera::open();
    assert!(result.is_err());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p camera-core --test usb_open`
Expected: FAIL, `Camera` not defined.

- [ ] **Step 3: Implement `Camera::open()` and `device_info()` in `crates/camera-core/src/camera.rs`**

Open the device by VID/PID, claim interface, send PTP `OpenSession`, then `GetDeviceInfo`. Return `CameraError::NotFound` when no device, `CameraError::Claimed` when another driver holds it, with a Windows Zadig hint in the error message.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p camera-core`
Expected: PASS on a machine with no camera, and `device_info()` returns the 3000D model name on the user's Linux laptop with the camera connected.

- [ ] **Step 5: Commit**

```bash
git add crates/camera-core/
git commit -m "feat(camera-rust): open USB device and PTP session"
```

### Task 3: Capture and download

**Files:**
- Modify: `crates/camera-core/src/camera.rs`, `crates/camera-core/src/ptp.rs`
- Test: `crates/camera-core/tests/capture.rs`

**Interfaces:**
- Consumes: `Camera` from Task 2
- Produces: `Camera::capture_to(path: &Path) -> Result<CaptureResult, CameraError>`, `CaptureResult { path, width, height, bytes }`

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn capture_returns_18mp_file() {
    let camera = Camera::open().unwrap();
    let result = camera.capture_to(Path::new("/tmp/camera-rust-test.jpg")).unwrap();
    assert_eq!(result.width, 5184);
    assert_eq!(result.height, 3456);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p camera-core --test capture`
Expected: FAIL, `capture_to` not defined. Skip on machines with no camera, document the skip in the test.

- [ ] **Step 3: Implement `capture_to()`**

Send PTP InitiateCapture, wait for the object-added event, then GetObject to download the JPEG to `path`. Do not keep the file only on the camera card.

> **Hardware correction 2026-11-30 (measured on a real 3000D, supersedes
> the paragraph above):** the shutter is `EOS_RemoteReleaseOn 0x9128
> (0x1, 0x0)` then `(0x2, 0x0)`, followed by `EOS_RemoteReleaseOff
> 0x9129 (0x2)` then `(0x1)`, NOT InitiateCapture 0x100E. Download is
> `GetPartialObject 0x101b` in 1 MB chunks, then `EOS_TransferComplete
> 0x9117 (handle)`, NOT GetObject 0x1009. Setup before release:
> `SetRemoteMode 0x9114 (0x1)`, `SetEventMode 0x9115 (0x1)`,
> `EOS_SetRequestOLCInfoGroup 0x913d (0x1fff)`,
> `EOS_RequestDevicePropValue 0x9127` for 0xd115, 0xd1d0, 0xd1d1, 0xd1af,
> `EOS_GetDeviceInfoEx 0x9108`, `SetDevicePropValueEx 0x9110`,
> `EOS_PCHDDCapacity 0x911a (0xfffffff, 0x1000, 0x1)`. Poll
> `EOS_GetEvent 0x9116` for the new object, diff GetObjectHandles
> before/after as before. Keep the download validation from fix round 1
> (SOI check, size check). Full sequence in docs/RESEARCH-PTP-3000D.md.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p camera-core --test capture` on the Linux laptop with the 3000D in a photo mode.
Expected: PASS, file exists, 5184x3456.

- [ ] **Step 5: Commit**

```bash
git add crates/camera-core/
git commit -m "feat(camera-rust): capture still and download 18MP JPEG"
```

### Task 4: Live View MJPEG frames

**Files:**
- Create: `crates/camera-core/src/liveview.rs`
- Modify: `crates/camera-core/src/camera.rs`
- Test: `crates/camera-core/tests/liveview.rs`

**Interfaces:**
- Consumes: `Camera` from Task 2, Live View opcode from Task 0
- Produces: `Camera::live_view_frame() -> Result<Vec<u8>, CameraError>`, each frame a JPEG

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn live_view_frame_is_jpeg() {
    let camera = Camera::open().unwrap();
    let frame = camera.live_view_frame().unwrap();
    assert_eq!(&frame[0..2], &[0xFF, 0xD8]);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p camera-core --test liveview`
Expected: FAIL, `live_view_frame` not defined.

- [ ] **Step 3: Implement `live_view_frame()`**

Start Live View in photo mode, request one frame, return its JPEG bytes. Do not use CLI polling. The server in Task 6 calls this in a loop.

> **Hardware correction 2026-11-30 (measured on a real 3000D, supersedes
> any 0x9151 InitiateViewfinder assumption):** gphoto2 sends NO
> InitiateViewfinder 0x9151. Sequence is `SetDevicePropValueEx 0x9110`
> (init) then loop `EOS_GetEvent 0x9116` -> `GetViewFinderData 0x9153
> (0x200000, 0x0, 0x0)`, retrying on NotReady 0xA102 (4 retries measured,
> 5th attempt succeeded). Frame is a JPEG in a multi-part header, first
> part len 225346 type 1, measured size 1056x704. Keep the 20-attempt
> retry budget and the SOF-derived size (no assumed default). The 0xD1B0
> property step was not observed in either debug log; it stays
> emulator-derived, unconfirmed. Full sequence in
> docs/RESEARCH-PTP-3000D.md.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p camera-core --test liveview` on the Linux laptop.
Expected: PASS, frame is JPEG, at least 5 frames per second when called in a loop.

- [ ] **Step 5: Commit**

```bash
git add crates/camera-core/
git commit -m "feat(camera-rust): Live View JPEG frames"
```

### Task 5: CLI

**Files:**
- Modify: `crates/camera-cli/src/main.rs`
- Test: manual CLI run, no camera needed for `--help`

**Interfaces:**
- Consumes: `Camera` from Tasks 2-4
- Produces: `photobooth-cam list`, `capture --output <path>`, `preview --output <path>`, `serve`

- [ ] **Step 1: Write the failing check**

Run: `cargo run -p camera-cli -- capture --help`
Expected: FAIL, subcommand not defined.

- [ ] **Step 2: Implement clap subcommands in `crates/camera-cli/src/main.rs`**

`list` prints device info, `capture --output` calls `capture_to`, `preview --output` calls `live_view_frame` once, `serve` starts the server from Task 6.

- [ ] **Step 3: Run to verify it passes**

Run: `cargo run -p camera-cli -- --help` and `cargo run -p camera-cli -- capture --output /tmp/cli-test.jpg` on the Linux laptop.
Expected: PASS, help lists all four subcommands, capture file exists.

- [ ] **Step 4: Commit**

```bash
git add crates/camera-cli/
git commit -m "feat(camera-rust): CLI list, capture, preview, serve"
```

### Task 6: HTTP host on port 4001

**Files:**
- Create: `crates/camera-server/src/routes.rs`
- Modify: `crates/camera-server/src/main.rs`
- Test: `cargo test -p camera-server`, plus curl checks

**Interfaces:**
- Consumes: `Camera` from Tasks 2-4
- Produces: `GET /status`, `POST /capture`, `GET /live`, `GET /preview.jpg`

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn status_returns_json_without_camera() {
    let response = get_status();
    assert_eq!(response["camera"], "not_connected");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p camera-server`
Expected: FAIL, routes not defined.

- [ ] **Step 3: Implement routes in `crates/camera-server/src/routes.rs`**

`GET /status` returns `{camera, model, mode}`. `POST /capture` calls `capture_to` and returns `{path, width, height}`. `GET /live` streams MJPEG `multipart/x-mixed-replace` from `live_view_frame` in a loop. `GET /preview.jpg` returns one frame. Second capture while busy returns 409.

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test -p camera-server`, then `cargo run -p camera-server` and `curl http://127.0.0.1:4001/status`, `curl -X POST http://127.0.0.1:4001/capture`.
Expected: PASS, status is JSON, capture returns a file path.

- [ ] **Step 5: Commit**

```bash
git add crates/camera-server/
git commit -m "feat(camera-rust): HTTP host on 4001 with capture and MJPEG live"
```

### Task 7: NestJS integration

**Files:**
- Modify: web-photobooth backend, `CameraDriver` interface (exact path in that repo, recorded at implementation time)
- Test: NestJS `POST /capture` end-to-end on the Linux laptop

**Interfaces:**
- Consumes: Rust host from Task 6 at `http://127.0.0.1:4001`
- Produces: NestJS `CameraDriver::capture()` that fetches the Rust host, no direct `gphoto2` or digiCamControl call in NestJS

- [ ] **Step 1: Write the failing test**

NestJS test: `POST /capture` returns a Gallery entry with a file from the Rust host.
Expected: FAIL, driver still calls the old path or is not defined.

- [ ] **Step 2: Implement the driver**

Replace the driver body with `fetch('http://127.0.0.1:4001/capture', {method: 'POST'})`, save the returned file to Gallery via Prisma, as before.

- [ ] **Step 3: Run to verify it passes**

Run the NestJS test on the Linux laptop with the 3000D connected and the Rust host running.
Expected: PASS, Gallery entry created, photo is 18MP and has no AF box.

- [ ] **Step 4: Commit**

```bash
git add <nest-backend-camera-files>
git commit -m "feat(photobooth): use Rust camera host for capture"
```

### Task 8: Cross-platform test

**Files:**
- Modify: `README.md`
- Test: manual, on all three OSes, camera connected

**Interfaces:**
- Consumes: release binaries from `cargo build --release`
- Produces: README install notes per OS, verified on Linux, macOS, and Windows

- [ ] **Step 1: Build release binaries**

Run: `cargo build --release` on Linux, `cargo build --release` on macOS, cross-compile or build on Windows.
Expected: three binaries, same CLI surface.

- [ ] **Step 2: Test capture and live on each OS**

Run `photobooth-cam capture --output test.jpg` and open `http://127.0.0.1:4001/live` on each OS.
Expected: capture works on all three, live is smooth on all three. Record Windows Zadig and Linux udev steps that were actually needed in `README.md`.

- [ ] **Step 3: Commit**

```bash
git add README.md
git commit -m "docs(camera-rust): cross-platform install and test notes"
```

## Out of scope for v1

- Tauri desktop app. v2 only, after Tasks 0-8 pass on all three OSes.
- Nikon, Sony, or other Canon models.
- Video recording. Still capture and Live View only.
- Printer integration.
