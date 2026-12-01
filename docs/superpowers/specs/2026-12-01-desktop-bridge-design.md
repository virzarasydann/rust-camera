# Design: Prithalize Cross-Platform Camera Desktop App & Local Web Bridge (Step 2)

Date: 2026-12-01
Scope: Step 2 of 2 (follows Step 1's verified Canon EOS 3000D `0xC186` capture fix and `/live` resilience fixes)

## Intent & Why

The user runs a university/Market Day web photobooth (`https://prithalize.my.id`, hosted on their home Linux laptop with a Vue frontend and NestJS backend). At Market Day, they bring a Windows laptop with a Canon EOS 3000D attached via USB Mini-B and open `https://prithalize.my.id` in Chrome/Edge.

They want:
1. A **lightweight, cross-platform native desktop app** (downloadable for Linux and Windows, macOS optional) built in pure Rust so memory stays low (~25-45 MB RAM, no Electron or heavy browser webview).
2. A **simple operator UI**: Start/Stop button, detected camera device name + status, live camera preview, and a way to test capture before customers arrive.
3. **Loose coupling** (unlike `digiCamControl` or `gphoto2`) via a clean local HTTP bridge on `http://127.0.0.1:4001` that `https://prithalize.my.id` can talk to directly from the browser on the Market Day laptop, while remote online visitors without the app continue using their normal webcam.

No SSH tunnels, VPNs, or port forwarding are required: the browser running on the Market Day laptop reaches both `http://127.0.0.1:4001` (local Canon bridge) and `https://prithalize.my.id` (online NestJS gallery upload).

## Goals, Non-Goals, Anti-Goals

### Goals
- **Decoupled core boundary (`camera-core`):** Define a `CameraBackend` trait (`model`, `ping`, `start_live_view`, `stop_live_view`, `live_view_frame`, `capture_to`) implemented by `Camera`, so `camera-server` and `camera-desktop` never depend on Canon PTP opcodes directly and can be fully tested with deterministic fake backends.
- **Single shared camera coordinator (`camera-server`):**
  - Runs one dedicated blocking camera worker thread (matching `rusb`'s synchronous model, zero lock contention).
  - Publishes the latest Live View JPEG via `tokio::sync::watch<Option<Arc<Vec<u8>>>>` (O(1) memory: strictly one frame in flight) shared simultaneously by the desktop preview window and any `/live` HTTP clients.
  - Starts Live View automatically when subscriber count `> 0` and stops Live View when subscriber count drops to `0`.
  - Automatically polls for USB camera attachment every ~1.5 s while started and disconnected, so plugging in the camera after clicking Start works without restarting.
  - Handles `POST /capture` / `POST /capture.jpg` seamlessly **while `/live` is active**: pauses Live View, sends `stop_live_view()`, waits a configurable mirror-drop settle window (default `600 ms`, based on Step 1's hardware measurement of 3000D mirror drop), captures the 18MP JPEG, and resumes Live View automatically without disconnecting active `/live` MJPEG streams.
- **Browser-ready local HTTP bridge (`http://127.0.0.1:4001`):**
  - CORS headers + `OPTIONS` preflight allowing `https://prithalize.my.id`, `http://localhost:*`, `http://127.0.0.1:*` (extensible via `CAMERA_ALLOWED_ORIGINS`), plus `Access-Control-Allow-Private-Network: true` for Chrome/Edge HTTPS-to-loopback requests.
  - Existing routes preserved and enhanced:
    - `GET /status` -> `{ camera, model, mode, bridge_url, error }` (instant read when streaming; active probe when idle).
    - `GET /live` -> shared MJPEG (`multipart/x-mixed-replace; boundary=frame`) from the coordinator.
    - `GET /preview.jpg` -> one JPEG frame (`image/jpeg`), reusing latest frame if live or fetching one frame if idle.
    - `POST /capture` -> captures 18MP JPEG to `captures/capture-<millis>.jpg`, returns `{ id, filename, path, url, width, height, bytes }` where `url` is `http://127.0.0.1:4001/captures/<filename>` (preserving `path`, `width`, `height`, `bytes` for backward compatibility).
    - `GET /captures/:filename` -> serves the captured JPEG (`image/jpeg`), rejecting path traversal (`..`, `/`, `\`) with `400` and missing files with `404`.
    - `POST /capture.jpg` -> same capture flow, returning raw `image/jpeg` bytes directly with `X-Image-Width`, `X-Image-Height`, and `X-Capture-Filename` headers.
  - Local capture retention: keep the most recent `50` files in `captures/` (prune oldest on new capture) so a busy Market Day laptop never fills its disk with temporary captures.
- **Native Rust desktop app (`crates/camera-desktop`, binary `prithalize-cam-desktop`):**
  - Built with `eframe` + `egui` + `image` (JPEG decoding only, default features disabled to keep binary & compile small).
  - Embeds the same `CameraCoordinator` + Axum router in-process on `127.0.0.1:4001` when started, and shuts both down cleanly (releasing the USB camera via `Camera::drop`) when stopped or closed.
  - Operator controls:
    - **Start Bridge / Stop Bridge** primary action button.
    - Real **device name** (`Canon EOS 3000D` or honest empty/error status) + real state (`Stopped`, `Searching`, `Idle`, `Live`, `Capturing`, `Driver conflict`, `Error`) + actionable Windows Zadig hint when claimed.
    - **Live Preview** viewport (preserves aspect ratio without stretching, matte `#111A15` surround, honest empty/connecting/paused/error states) + **Pause Preview / Resume Preview** toggle (keeps HTTP bridge running while saving desktop decode CPU when desired).
    - **Test 18MP Capture** button + last capture readout (real filename, pixel dimensions, byte size, and inline thumbnail preview of the captured shot; empty before first capture).
    - **Bridge URL** (`http://127.0.0.1:4001`) + **Copy URL** button + **Open prithalize.my.id** button (opens OS default browser).
    - Working **Light / Dark theme toggle** (Prithalize brand palette).
- **Cross-platform packaging:**
  - Enable `rusb`'s `vendored` feature on Windows and macOS targets in `crates/camera-core/Cargo.toml` so downloaded binaries bundle `libusb` statically with zero external DLL/Homebrew requirements.
  - Add `.github/workflows/release.yml` to build downloadable binaries/archives for `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, and `aarch64-apple-darwin` (optional/best-effort in matrix).
- **Website integration handoff doc (inside `camera-rust` only):**
  - Write `docs/PRITHALIZE-WEB-INTEGRATION.md` documenting the exact browser-side flow for `prithalize.my.id`: probe `http://127.0.0.1:4001/status` -> let operator switch between Webcam and Canon DSLR -> render `/live` -> call `POST /capture.jpg` (or `POST /capture` + `GET /captures/:filename`) -> apply filters/template -> upload to `POST /galleries/upload`.

### Non-Goals
- **Zero edits in `/home/virza/Project/web-photobooth`** (strictly read-only).
- No non-Canon camera drivers in v1 (the `CameraBackend` trait prepares for them, but only Canon EOS 3000D ships in v1).
- No OS installer wizards (`.msi`/`.dmg`) or paid code-signing certificates in v1; single downloadable binary/zip per OS.
- No video recording, camera settings sliders (ISO/shutter/aperture), or printer integration.

### Anti-Goals
- High memory usage (>100 MB idle or unbounded frame queues).
- Returning `409 Conflict` or killing `/live` when a photobooth capture fires.
- Binding to `0.0.0.0` (exposing the camera on public Market Day Wi-Fi).
- Leaving the USB session locked after clicking Stop or closing the desktop app.
- Any fabricated stats, dead buttons, em dashes in UI copy, or AI-slop decorative clutter (`antislop` during mode).

## Constraints

- Pure Rust workspace (`camera-core`, `camera-cli`, `camera-server`, new `camera-desktop`); no `libgphoto2`, no EDSDK DLL, no Electron/WebView runtime.
- Local HTTP bridge binds `127.0.0.1:4001` only (never clashes with `digiCamControl` 5513/5514 or NestJS 3000).
- Compiles on the user's Linux laptop today with existing libraries (`rustc 1.99.1`, `libX11`, `libwayland-client`, `libGL` already present; no `libwebkit2gtk-4.1-dev` needed).
- `antislop` active: `during` (from `README.md` and original plan).
- Strictly zero writes outside `/home/virza/Project/camera-rust`.

## Approaches Considered

1. **Pure-Rust native desktop app (`eframe` / `egui`) (Picked):**
   - Single native binary (~8-12 MB), lowest RAM (~25-45 MB), builds immediately on this Linux laptop with zero extra `apt` packages, cross-builds cleanly for Windows/Linux/macOS via GitHub Actions.
   - *Tradeoff:* Native `egui` widget styling rather than full HTML/CSS.
2. **Tauri v2 (Rust backend + OS WebView):**
   - Allows full HTML/CSS styling, ~70-130 MB RAM.
   - *Tradeoff:* Missing `libwebkit2gtk-4.1-dev` / `libgtk-3-dev` headers on this Linux machine and adds Node/Tauri bundler overhead.
3. **Single Rust binary + built-in local webpage (`http://127.0.0.1:4001/`):**
   - ~15-25 MB RAM and zero GUI dependencies.
   - *Tradeoff:* Opens in a browser tab rather than a standalone native desktop window.

**Selected:** Approach 1 (`eframe` / `egui`), chosen by the user for minimal memory and immediate pure-Rust cross-platform builds.

## Architecture & Component Contracts

### 1. `camera-core`: `CameraBackend` trait & mirror-settle hook
- Add `pub trait CameraBackend: Send` in `crates/camera-core/src/camera.rs` (re-exported from `camera_core::CameraBackend`):
  - `fn model(&self) -> &str;`
  - `fn ping(&self) -> Result<(), CameraError>;`
  - `fn start_live_view(&self) -> Result<(), CameraError>;`
  - `fn stop_live_view(&self);`
  - `fn live_view_frame(&self) -> Result<Vec<u8>, CameraError>;`
  - `fn capture_to(&self, path: &Path) -> Result<CaptureResult, CameraError>;`
- Implement `CameraBackend` for `Camera` (delegating to existing methods).
- No changes to existing `Camera` public methods or `CaptureResult`.

### 2. `camera-server`: Shared `CameraCoordinator` + Browser-Ready HTTP Router
- **`CameraFactory`**: `type CameraFactory = Arc<dyn Fn() -> Result<Box<dyn CameraBackend>, CameraError> + Send + Sync>;` (production factory calls `Camera::open().map(|c| Box::new(c) as Box<dyn CameraBackend>)`; tests inject a deterministic fake backend!).
- **`CameraCoordinator`** (`crates/camera-server/src/coordinator.rs`):
  - Owns a single background OS thread running the blocking camera loop.
  - Exposes:
    - `start(factory: CameraFactory, captures_dir: PathBuf, mirror_settle: Duration) -> CameraCoordinator`
    - `status_snapshot(&self) -> CoordinatorStatus` (cheap `watch::Receiver` read)
    - `probe_status(&self) -> impl Future<Output = CoordinatorStatus>` (if streaming, returns snapshot immediately without interrupting `/live`; if idle/disconnected, sends a `Probe` command to verify USB connectivity)
    - `subscribe_live(&self) -> LiveSubscription` (RAII guard that increments `live_subscribers` on creation and decrements on drop, exposing `watch::Receiver<Option<LiveFrame>>` where `LiveFrame { seq: u64, jpeg: Arc<Vec<u8>> }`)
    - `preview_frame(&self) -> impl Future<Output = Result<Arc<Vec<u8>>, CameraError>>` (reuses latest live frame if recent/streaming, otherwise sends a `SinglePreview` command)
    - `capture(&self) -> impl Future<Output = Result<StoredCapture, CameraError>>` (serialized: second concurrent capture returns `409 Conflict`; if Live View is active, worker calls `stop_live_view()`, sleeps `mirror_settle` (`600 ms`), runs `capture_to()`, prunes `captures/` to at most 50 newest `.jpg` files, returns `StoredCapture { id, filename, path, width, height, bytes }`, and automatically resumes Live View on the next loop iteration if `live_subscribers > 0`)
    - `shutdown(&self)` (sends `Shutdown` command and joins worker thread so `Camera::drop` finishes cleanly before returning!)
  - Worker loop resilience:
    - Reuses Step 1's `/live` recovery semantics: on USB disconnect or `Protocol` desync, drops the camera handle, updates status to `not_connected` / error, and retries opening every `250 ms` (up to 6 times while streaming, or every `1500 ms` while idle/disconnected).
    - Never hangs on capture: capture requests are serialized by an `AtomicBool` (`capturing`) at the coordinator boundary so a second overlapping capture returns `409` immediately instead of queuing behind a 2 s shot.
- **HTTP Bridge (`crates/camera-server/src/routes.rs` & `lib.rs`):**
  - `router(coordinator: Arc<CameraCoordinator>) -> Router` + CORS middleware layer:
    - Allowed origins: `https://prithalize.my.id`, `https://www.prithalize.my.id`, any `http://localhost:<port>` or `http://127.0.0.1:<port>` (plus any comma-separated origins in `CAMERA_ALLOWED_ORIGINS`).
    - Echoes matching `Origin` in `Access-Control-Allow-Origin`, `Vary: Origin`, `Access-Control-Allow-Methods: GET, POST, OPTIONS`, `Access-Control-Allow-Headers: Content-Type`, and `Access-Control-Allow-Private-Network: true` when `Access-Control-Request-Private-Network: true` is present (and on responses generally for Chromium PNA).
    - Handles `OPTIONS` preflight with `204 No Content`.
  - Routes:
    - `GET /status` -> `200 OK` `{ camera, model, mode, bridge_url, error }`
    - `GET /live` -> `200 OK` `multipart/x-mixed-replace; boundary=frame` (subscribes via `coordinator.subscribe_live()`, waits on `watch::Receiver::changed()` so each frame is sent once, drops `LiveSubscription` automatically on client disconnect). Returns `503` if no camera is connected when initially requested.
    - `GET /preview.jpg` -> `200 OK` `image/jpeg` (or `503` / `409` / `500`).
    - `POST /capture` -> `200 OK` `{ id, filename, path, url, width, height, bytes }` (where `url` is `http://127.0.0.1:4001/captures/<filename>`). Returns `503` when no camera, `409` only if another capture is already in progress (NOT when `/live` is streaming!).
    - `POST /capture.jpg` -> `200 OK` `image/jpeg` body with `X-Image-Width`, `X-Image-Height`, `X-Capture-Filename` headers.
    - `GET /captures/:filename` -> `200 OK` `image/jpeg` (strict filename validation: ASCII alphanumeric + `-` + `_` + `.jpg` only, no path separators; `400` on invalid name, `404` if missing).
  - Embeddable server handle (`ServerHandle` in `camera-server/src/lib.rs`):
    - `pub fn start_embedded(addr: SocketAddr, coordinator: Arc<CameraCoordinator>) -> Result<ServerHandle, String>` so `camera-desktop` can start and gracefully shut down the Axum HTTP server on Start/Stop without spawning child processes!
    - `camera-server` binary (`main.rs`) and `photobooth-cam serve` continue calling `camera_server::run()`, now backed by the same `CameraCoordinator` + graceful `Ctrl-C` shutdown.

### 3. `camera-desktop`: Native `eframe` / `egui` Desktop App
- **Design Read (`antislop` Part 3):**
  - *Reading this as: Camera bridge desktop utility for Market Day photobooth operators, in Prithalize's warm studio-craft visual language, dial `ENERGY 2 / RHYTHM 2 / MOTION 1`.*
- **Visual Direction & Palette (derived from `prithalize.my.id`, `R-01`, `R-21`, `R-29`):**
  - **Light mode (default):** Canvas `#F5F6F8`, Panel `#FFFFFF`, Border `#DCE7E8`, Ink `#1C2B22`, Muted `#486153`, Primary `#2F523E` (hover `#233E2F`), Accent `#CD692C` (Stop action & live state emphasis), Viewfinder `#111A15`.
  - **Dark mode (working toggle):** Canvas `#111714`, Panel `#19221D`, Border `#293730`, Ink `#EEF3F0`, Muted `#A6B8AE`, Primary `#3E7054` (hover `#315B43`), Accent `#E07B3C`, Viewfinder `#0B0F0D`.
  - **Typography (`R-06`):** Clean proportional system sans for UI labels/controls (readability at kiosk distance); monospace strictly for the technical URL (`http://127.0.0.1:4001`) and filename/resolution readouts.
  - **Identity motif:** Clean studio viewfinder corner marks in the preview frame (echoing `LiveCamera.vue`'s viewfinder frame), matte panels, restrained `8px` panel / `10px` primary CTA / `6px` secondary button radii (never uniform pills everywhere, `R-11`).
- **Layout (min `680x480`, default `960x600`, responsive split):**
  - **Left focal area (~68% width):** Live Viewfinder panel (`#111A15` matte canvas):
    - Displays live frames decoded on a small background decoder thread (latest-frame-only `watch` channel -> decoded `ColorImage` uploaded to a single reused `egui::TextureHandle` so memory stays flat and UI stays 60 fps).
    - Preserves native frame aspect ratio (`3:2` for 3000D) cleanly inside the frame.
    - Explicit, honest states (`R-27`):
      - *Stopped:* "Bridge is stopped. Click Start Bridge to detect your Canon camera and enable live preview."
      - *Searching / No camera:* "No Canon camera detected on USB. Connect via USB Mini-B, set dial to a photo mode (P/Av/Tv/M), and turn camera Wi-Fi off."
      - *Claimed (Windows Zadig):* Displays the exact `CameraError::Claimed` message including the Zadig WinUSB instruction.
      - *Paused:* "Desktop preview paused. Bridge remains active at http://127.0.0.1:4001 for prithalize.my.id."
      - *Capturing:* "Capturing 18MP photo..." (holds last frame dimmed slightly with status overlay).
  - **Right control rail (~32% width, min `270px`):**
    1. **Top header:** `Prithalize Cam` wordmark (plain typography, no invented logo asset per `R-23`) + Light/Dark theme toggle button.
    2. **Primary action:** Full-width **Start Bridge** button (switches to **Stop Bridge** when running).
    3. **Camera section:** Detected device name (`Canon EOS 3000D` or `Not connected`), single state dot (solid color, no glow/pulse) + real mode (`Stopped`, `Searching`, `Idle`, `Live`, `Capturing`, `Driver conflict`, `Error`), plus inline error box when an error exists.
    4. **Preview & Test Capture section:** **Pause Preview / Resume Preview** button (enabled when bridge is running) + **Test 18MP Capture** button (runs `coordinator.capture()`, displays real filename, dimensions, and MB size when done; shows error if it fails).
    5. **Website Bridge section:** `http://127.0.0.1:4001` readout, working **Copy URL** button (clipboard + brief "Copied" label), and **Open prithalize.my.id** button (launches `https://prithalize.my.id` via OS opener).
- **Window close behavior:** `eframe::App::on_exit` cleanly shuts down the embedded HTTP server and `CameraCoordinator`, releasing the USB device before exit.

### 4. Packaging & Website Integration Handoff
- `crates/camera-core/Cargo.toml`: use `rusb = "0.9"` on Linux (system libusb) and `rusb = { version = "0.9", features = ["vendored"] }` on Windows and macOS (`[target.'cfg(any(target_os = "windows", target_os = "macos"))'.dependencies]`).
- `.github/workflows/release.yml`: builds `prithalize-cam-desktop` and `photobooth-cam` on `ubuntu-latest`, `windows-latest`, and `macos-latest` on tag push or manual `workflow_dispatch`, uploading downloadable artifacts (`.tar.gz` for Linux, `.zip` with `.exe` for Windows, `.tar.gz` for macOS).
- `docs/PRITHALIZE-WEB-INTEGRATION.md`: exact frontend integration contract and Vue snippet showing how `prithalize.my.id` probes `http://127.0.0.1:4001/status`, switches between Webcam and Canon DSLR, renders `/live`, triggers `POST /capture.jpg`, and uploads to `POST /galleries/upload`.

## Left to the Builder

- Exact crate dependency minor versions (`eframe`/`egui` 0.30/0.31, `image` 0.25 with `jpeg` feature only, `open` or std platform opener for launching `https://prithalize.my.id`).
- Exact internal channel capacities (kept bounded: `mpsc::channel(16)` for commands, `watch` for latest frame & status).
- Fine-tuning `mirror_settle` delay (`600 ms` default, verified on the real 3000D once built).
- Capture storage directory resolution in `camera-desktop` (e.g., `./captures` or OS local data/temp captures folder, displayed clearly in the UI).
