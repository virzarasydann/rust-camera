# Prithalize Desktop App & Local Web Bridge (Step 2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build a pure-Rust `eframe`/`egui` cross-platform desktop app (`prithalize-cam-desktop`) and browser-ready shared local HTTP bridge (`127.0.0.1:4001`) so a Market Day laptop with a Canon EOS 3000D streams Live View and captures 18MP photos directly into `https://prithalize.my.id` while using minimal memory.

**Architecture:** Extract a `CameraBackend` trait in `camera-core`, move camera ownership into a single dedicated worker thread (`CameraCoordinator`) in `camera-server` that publishes latest Live View frames over a `tokio::sync::watch` channel (O(1) RAM) and pauses/resumes Live View seamlessly on capture, add CORS + Private Network Access + `/captures/:filename` + `/capture.jpg` + embeddable `ServerHandle` to `camera-server`, and build `crates/camera-desktop` (`eframe`/`egui` + background JPEG decoder) embedding that server in-process.

**Tech Stack:** Rust 2021 (`rustc 1.99`), `rusb 0.9` (`vendored` on Windows/macOS), `axum 0.7`, `tokio 1`, `eframe 0.31`, `image 0.25` (`jpeg` feature only).

**Spec:** [docs/superpowers/specs/2026-12-01-desktop-bridge-design.md](../specs/2026-12-01-desktop-bridge-design.md)

## Global Constraints

- Pure Rust workspace only (`camera-core`, `camera-cli`, `camera-server`, `camera-desktop`); no `libgphoto2`, no EDSDK, no Electron/WebView runtime.
- HTTP bridge binds `127.0.0.1:4001` only (never `0.0.0.0`).
- Allowed browser origins by default: `https://prithalize.my.id`, `https://www.prithalize.my.id`, `http://localhost:*`, `http://127.0.0.1:*`, extensible via `CAMERA_ALLOWED_ORIGINS`.
- `antislop` active: `during` — Prithalize brand palette (`#F5F6F8`, `#2F523E`, `#CD692C`, `#111A15` + working Dark mode), dials `ENERGY 2 / RHYTHM 2 / MOTION 1`, no em dashes in UI text, no fabricated numbers, every control works, honest empty/loading/error states, Delivery Gate verified before completion.
- Write strictly inside `/home/virza/Project/camera-rust`; never write or modify anything in `/home/virza/Project/web-photobooth`.
- Note: `/home/virza/Project/camera-rust` is not a git repository, so commit steps are omitted.

## Review Focus

- Path traversal on `GET /captures/:filename` (`../Cargo.toml`, `a/b.jpg`, `a\b.jpg`, non-`.jpg`, empty): must return `400 Bad Request` and never read outside `captures/` (tested in Task 3).
- Untrusted `Origin` on CORS / Chrome Private Network preflight (`https://evil.example` vs `https://prithalize.my.id` vs `http://localhost:5173`): untrusted origins must NOT receive `Access-Control-Allow-Origin`, while allowed origins receive echoed origin + `Access-Control-Allow-Private-Network: true` (tested in Task 3).
- `POST /capture` while `/live` is streaming vs concurrent `POST /capture`: capture-while-live must pause Live View, wait `mirror_settle`, succeed `200`, and resume Live View without dropping `/live`; a second overlapping capture must fail immediately with `409 Conflict` (tested in Task 2 & Task 3).
- Capture directory pruning (`captures/` cap = 50 newest `capture-*.jpg`): must delete only oldest capture files beyond 50 and ignore non-capture files (tested in Task 2).
- Port `4001` already in use when clicking Start Bridge, plus clean Stop/Exit teardown: must display an actionable inline error instead of panicking, and Stop/Exit must shut down the server and drop the camera handle cleanly (tested in Task 3 & Task 4).

---

## File Structure

- `Cargo.toml` — add `crates/camera-desktop` member.
- `crates/camera-core/Cargo.toml` — target-gated `rusb` `vendored` feature for Windows/macOS.
- `crates/camera-core/src/camera.rs`, `crates/camera-core/src/lib.rs` — `CameraBackend` trait implemented by `Camera`.
- `crates/camera-server/src/coordinator.rs` — dedicated camera worker thread (`CameraCoordinator`), `LiveSubscription`, `CoordinatorStatus`, `StoredCapture`, `prune_captures`.
- `crates/camera-server/src/routes.rs` — CORS + Private Network middleware, `is_allowed_origin`, `validate_capture_filename`, routes (`/status`, `/live`, `/preview.jpg`, `/capture`, `/capture.jpg`, `/captures/:filename`).
- `crates/camera-server/src/lib.rs` — `ServerHandle`, `start_embedded`, `run` with graceful Ctrl-C shutdown.
- `crates/camera-desktop/Cargo.toml`, `src/main.rs`, `src/theme.rs`, `src/decoder.rs`, `src/app.rs` — pure-Rust `eframe`/`egui` operator app (`prithalize-cam-desktop`).
- `.github/workflows/release.yml` — Linux, Windows, macOS downloadable build workflow.
- `docs/PRITHALIZE-WEB-INTEGRATION.md`, `README.md` — browser integration guide and updated desktop build/download notes.

---

### Task 1: Add `CameraBackend` trait and cross-platform `rusb` config in `camera-core`

**Files:**
- Modify: `crates/camera-core/Cargo.toml`
- Modify: `crates/camera-core/src/camera.rs`
- Modify: `crates/camera-core/src/lib.rs`
- Test: unit tests in `crates/camera-core/src/camera.rs`

**Interfaces:**
- Consumes: existing `Camera`, `CaptureResult`, `CameraError` in `camera-core`
- Produces:
  - `pub trait CameraBackend: Send` with methods:
    - `fn model(&self) -> &str;`
    - `fn ping(&self) -> Result<(), CameraError>;`
    - `fn start_live_view(&self) -> Result<(), CameraError>;`
    - `fn stop_live_view(&self);`
    - `fn live_view_frame(&self) -> Result<Vec<u8>, CameraError>;`
    - `fn capture_to(&self, path: &Path) -> Result<CaptureResult, CameraError>;`
  - `impl CameraBackend for Camera`
  - Re-exported `camera_core::CameraBackend` and `camera_core::CaptureResult`

- [ ] **Step 1: Write failing trait-object test in `crates/camera-core/src/camera.rs`**

```rust
#[test]
fn camera_backend_trait_is_object_safe_and_implemented_for_camera() {
    fn assert_backend<T: CameraBackend + Send>() {}
    assert_backend::<Camera>();
    let _boxed: Option<Box<dyn CameraBackend>> = None;
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p camera-core --lib camera::tests`
Expected: FAIL (`CameraBackend` not found).

- [ ] **Step 3: Implement `CameraBackend`, re-exports, and target-gated `rusb` vendored config**

- In `crates/camera-core/src/camera.rs`: define `pub trait CameraBackend: Send` with the 6 methods above and `impl CameraBackend for Camera` delegating to `Camera`'s inherent methods.
- In `crates/camera-core/src/lib.rs`: add `pub use camera::{Camera, CameraBackend, CaptureResult};`.
- In `crates/camera-core/Cargo.toml`: keep `rusb = "0.9"` under `[target.'cfg(not(any(target_os = "windows", target_os = "macos")))'.dependencies]` and add `rusb = { version = "0.9", features = ["vendored"] }` under `[target.'cfg(any(target_os = "windows", target_os = "macos"))'.dependencies]`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p camera-core`
Expected: PASS (0 errors, 0 warnings).

---

### Task 2: Build shared `CameraCoordinator` worker thread in `camera-server`

**Files:**
- Create: `crates/camera-server/src/coordinator.rs`
- Modify: `crates/camera-server/src/lib.rs` (add `pub mod coordinator;`)
- Test: unit tests in `crates/camera-server/src/coordinator.rs` using a deterministic fake `CameraBackend`

**Interfaces:**
- Consumes: `camera_core::{Camera, CameraBackend, CameraError, CaptureResult}` from Task 1
- Produces:
  - `pub type CameraFactory = Arc<dyn Fn() -> Result<Box<dyn CameraBackend>, CameraError> + Send + Sync>;`
  - `pub fn default_camera_factory() -> CameraFactory`
  - `#[derive(Debug, Clone, PartialEq, Eq, Serialize)] #[serde(rename_all = "snake_case")] pub enum CameraConnection { Connected, NotConnected, Claimed }`
  - `#[derive(Debug, Clone, PartialEq, Eq, Serialize)] #[serde(rename_all = "snake_case")] pub enum CameraMode { Idle, Live, Capturing }`
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct CoordinatorStatus { pub camera: CameraConnection, pub model: Option<String>, pub mode: Option<CameraMode>, pub error: Option<String> }`
  - `#[derive(Debug, Clone)] pub struct LiveFrame { pub seq: u64, pub jpeg: Arc<Vec<u8>> }`
  - `pub struct LiveSubscription` (`pub fn receiver(&mut self) -> &mut watch::Receiver<Option<LiveFrame>>` for async HTTP streaming, `pub fn recv_blocking(&mut self, timeout: Duration) -> Option<LiveFrame>` for sync desktop decoding without needing `tokio` in `camera-desktop`, decrements subscriber count on `Drop`)
  - `#[derive(Debug, Clone)] pub struct StoredCapture { pub id: String, pub filename: String, pub path: PathBuf, pub width: u32, pub height: u32, pub bytes: u64 }`
  - `#[derive(Debug)] pub enum CaptureError { Busy, Camera(CameraError) }`
  - `pub struct CameraCoordinator` with:
    - `pub fn start(factory: CameraFactory, captures_dir: PathBuf, mirror_settle: Duration) -> Self`
    - `pub fn captures_dir(&self) -> &Path`
    - `pub fn status_snapshot(&self) -> CoordinatorStatus`
    - `pub fn status_receiver(&self) -> watch::Receiver<CoordinatorStatus>`
    - `pub async fn probe_status(&self) -> CoordinatorStatus`
    - `pub fn subscribe_live(&self) -> LiveSubscription`
    - `pub async fn preview_frame(&self) -> Result<Arc<Vec<u8>>, CaptureError>`
    - `pub async fn capture(&self) -> Result<StoredCapture, CaptureError>`
    - `pub fn capture_blocking(&self) -> Result<StoredCapture, CaptureError>` (synchronous counterpart for `camera-desktop` via `oneshot::Receiver::blocking_recv()`)
    - `pub fn shutdown(&self)` (idempotent; joins worker thread so `Camera::drop` completes cleanly)
  - `pub(crate) fn prune_captures(dir: &Path, keep_max: usize)`

- [ ] **Step 1: Write failing unit tests in `crates/camera-server/src/coordinator.rs`**

Add `pub mod coordinator;` to `crates/camera-server/src/lib.rs`, create `crates/camera-server/src/coordinator.rs` with stub signatures and tests covering:
1. `live_stream_shares_single_backend_and_pauses_resumes_on_capture`: fake backend records call log (`live_view_frame`, `stop_live_view`, `capture_to`, `live_view_frame`), asserts two simultaneous `LiveSubscription`s both receive frames, `capture()` pauses Live View (calling `stop_live_view()`), waits `mirror_settle`, writes a valid JPEG, and resumes publishing new frames with higher `seq` to existing subscribers.
2. `concurrent_capture_returns_busy_without_touching_backend`: fake backend blocks inside `capture_to` via barrier/channel; second `capture()` immediately returns `Err(CaptureError::Busy)`.
3. `hot_plug_connects_automatically_after_initial_not_found`: fake factory returns `NotFound` twice then `Ok(FakeCamera)`; coordinator transitions `NotConnected` -> `Connected` and serves frames.
4. `live_recovery_reopens_camera_after_disconnect_or_protocol_error`: fake backend returns `CameraError::Protocol("desync")` once, then new opened instance succeeds; subscriber receives frames across recovery.
5. `prune_captures_keeps_newest_50_and_ignores_unrelated_files`: creates 55 `capture-0001.jpg`..`capture-0055.jpg` plus `keep-me.txt` in a temp dir, runs `prune_captures(&dir, 50)`, verifies 50 newest `capture-*.jpg` remain, oldest 5 deleted, `keep-me.txt` untouched.
6. `shutdown_drops_camera_cleanly`: fake backend sets an `Arc<AtomicBool>` on `Drop`; calling `coordinator.shutdown()` guarantees dropped flag is `true` on return.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p camera-server --lib coordinator::tests`
Expected: FAIL (`todo!()` / unimplemented).

- [ ] **Step 3: Implement `CameraCoordinator` and `prune_captures` in `crates/camera-server/src/coordinator.rs`**

Implementation notes:
- Worker thread owns `camera: Option<Box<dyn CameraBackend>>`, `live_active: bool`, `frame_seq: u64`, `last_probe: Instant`.
- Move Step 1's pure `retry_after_reconnect`, `should_reset_session_in_live`, and `live_frame_with_recovery` helpers (plus their existing unit tests) from `routes.rs` into `coordinator.rs`.
- Publish each new `LiveFrame` both to `watch::Sender<Option<LiveFrame>>` (async `/live` streams) and to a lightweight `Arc<(Mutex<Option<LiveFrame>>, Condvar)>` hub so `LiveSubscription::recv_blocking` wakes immediately on every frame and on `shutdown()`.
- While `live_subscribers.load(SeqCst) > 0`:
  - Process any pending commands via `cmd_rx.try_recv()` first (so `Capture` / `Shutdown` preempts Live View immediately!).
  - Ensure camera open (with bounded backoff `250 ms` up to `6` retries on disconnect/`Protocol` desync, updating status and logging errors to stderr).
  - Fetch one frame via `camera.live_view_frame()`, increment `frame_seq`, publish `Some(LiveFrame { seq, jpeg: Arc::new(frame) })` to `frame_tx` + condvar hub, set status `Live`.
- When `live_subscribers == 0`:
  - If `live_active`: call `camera.stop_live_view()`, set `live_active = false`, update status `Idle`.
  - Wait on `cmd_rx.recv_timeout(Duration::from_millis(100))`; if `camera.is_none()` and `last_probe.elapsed() >= Duration::from_millis(1500)`, silently attempt `factory()` to detect hot-plugged cameras and update `status_tx`.
- On `Cmd::Capture { reply }`:
  - Set `mode = Capturing` in `status_tx`.
  - If `live_active`: call `camera.stop_live_view()`, set `live_active = false`, sleep `mirror_settle`.
  - Ensure camera open (retrying once on disconnect error like before), create `captures_dir`, generate `capture-<millis>-<seq>.jpg`, call `camera.capture_to(&path)`, run `prune_captures(&captures_dir, 50)`, reply with `StoredCapture`.
  - Update status back to `Idle` (or `Live` on next tick if subscribers remain) and release `capturing` flag via RAII guard.
- On `Cmd::Shutdown`: drop `camera`, update status `NotConnected`, notify condvar waiters, break loop.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p camera-server --lib coordinator::tests`
Expected: PASS (all 6 coordinator tests pass, 0 warnings).

---

### Task 3: Upgrade `camera-server` HTTP bridge (CORS/PNA, `/captures/:filename`, `/capture.jpg`, `ServerHandle`)

**Files:**
- Modify: `crates/camera-server/src/routes.rs`
- Modify: `crates/camera-server/src/lib.rs`
- Test: unit & HTTP integration tests in `crates/camera-server/src/routes.rs`

**Interfaces:**
- Consumes: `CameraCoordinator`, `CameraFactory`, `CameraConnection`, `CameraMode`, `CaptureError`, `StoredCapture` from Task 2
- Produces:
  - `pub fn router(coordinator: Arc<CameraCoordinator>) -> Router` (uses `http://127.0.0.1:4001` as default `bridge_url`) and `pub fn router_with_bridge_url(coordinator: Arc<CameraCoordinator>, bridge_url: String) -> Router`
  - `pub fn is_allowed_origin(origin: &str, extra_allowed: &[String]) -> bool`
  - `pub fn validate_capture_filename(name: &str) -> Result<&str, &'static str>`
  - `pub struct ServerHandle` (`pub fn addr(&self) -> SocketAddr`, `pub fn coordinator(&self) -> Arc<CameraCoordinator>`, `pub fn shutdown(self)`)
  - `pub fn start_embedded(addr: SocketAddr, coordinator: Arc<CameraCoordinator>) -> Result<ServerHandle, String>`
  - Existing `pub fn run() -> Result<(), String>` preserved for `camera-server` binary and `photobooth-cam serve`

- [ ] **Step 1: Write failing unit & HTTP tests in `crates/camera-server/src/routes.rs`**

Add tests (driving `router` over `127.0.0.1:0` with `tokio::net::TcpStream`, matching existing `routes.rs` tests with zero new dev-dependencies) pinning:
1. `allowed_origins_accept_prithalize_localhost_and_reject_untrusted`: checks `https://prithalize.my.id`, `https://www.prithalize.my.id`, `http://localhost:5173`, `http://127.0.0.1:4001`, extra configured origin -> `true`; `https://evil.example`, `https://prithalize.my.id.evil.com`, `http://prithalize.my.id` -> `false`.
2. `validate_capture_filename_rejects_traversal_and_non_jpg`: accepts `capture-1733000000-1.jpg`; rejects `../Cargo.toml`, `sub/file.jpg`, `a\b.jpg`, `.hidden.jpg`, `file.png`, `""`.
3. `options_preflight_sets_cors_and_private_network_headers`: sends `OPTIONS /capture` with `Origin: https://prithalize.my.id` and `Access-Control-Request-Private-Network: true` -> asserts `204`, `Access-Control-Allow-Origin: https://prithalize.my.id`, `Access-Control-Allow-Private-Network: true`, `Vary: Origin`. Also sends `OPTIONS /capture` with `Origin: https://evil.example` -> asserts NO `Access-Control-Allow-Origin` header.
4. `capture_json_and_get_captures_serve_jpeg_while_live_active`: spins up `router` with a fake `CameraCoordinator` + active `subscribe_live()`, sends `POST /capture` -> asserts `200`, JSON contains `id`, `filename`, `path`, `url` starting with `http://127.0.0.1:4001/captures/`, `width == 5184`, `height == 3456`; then `GET /captures/<filename>` -> asserts `200` `image/jpeg` starting with `0xFF 0xD8`; `GET /captures/capture-missing.jpg` -> `404`; `GET /captures/..%2Fsecret.jpg` or invalid name -> `400`.
5. `post_capture_jpg_returns_raw_jpeg_with_dimension_headers`: sends `POST /capture.jpg` -> asserts `200`, `Content-Type: image/jpeg`, `X-Image-Width: 5184`, `X-Image-Height: 3456`, `X-Capture-Filename`, body starts with `0xFF 0xD8`.
6. `concurrent_capture_returns_409_and_disconnected_live_returns_503`: verifies overlapping `POST /capture` returns `409 Conflict`, and `GET /live` + `GET /preview.jpg` return `503 Service Unavailable` when no camera is connected.
7. `start_embedded_binds_and_shuts_down_cleanly_and_reports_port_in_use`: starts `ServerHandle` on `127.0.0.1:0`, checks `GET /status`, tries binding the same occupied address -> asserts `Err(...)`, then calls `handle.shutdown()` cleanly.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p camera-server`
Expected: FAIL to compile (`is_allowed_origin`, `validate_capture_filename`, `start_embedded` not found).

- [ ] **Step 3: Implement refactored `routes.rs` and `ServerHandle` in `lib.rs`**

- Rewrite `routes.rs` on top of `Arc<CameraCoordinator>` (removing old `Mutex<Option<Camera>>` `AppState`, keeping `camera_error_status` mapping: `Busy` -> `409`, disconnect/`Claimed`/`MultipleDevices` -> `503`, other -> `500`).
- Add Axum middleware (`axum::middleware::from_fn`) handling `OPTIONS` (`204`) and adding CORS + `Access-Control-Allow-Private-Network: true` + `Access-Control-Expose-Headers: X-Image-Width, X-Image-Height, X-Capture-Filename` for allowed origins.
- Update routes:
  - `GET /status` -> `{ camera, model, mode, bridge_url, error }`.
  - `GET /live` -> probes/checks connection first (`503` if disconnected), subscribes via `coordinator.subscribe_live()`, streams `multipart/x-mixed-replace; boundary=frame` from `watch::Receiver::changed()`.
  - `GET /preview.jpg` -> calls `coordinator.preview_frame()`, returning `200 image/jpeg` (or `409` / `503` / `500`).
  - `POST /capture` -> calls `coordinator.capture()`, returns `{ id, filename, path, url, width, height, bytes }`.
  - `POST /capture.jpg` -> calls `coordinator.capture()`, reads file bytes, returns `200 image/jpeg` with `X-Image-Width`, `X-Image-Height`, `X-Capture-Filename`.
  - `GET /captures/:filename` -> validates via `validate_capture_filename` (`400` invalid), reads from `coordinator.captures_dir().join(filename)` (`404` missing, `200 image/jpeg` present).
- In `lib.rs`: implement `ServerHandle` running an internal multi-thread Tokio runtime (so `camera-desktop` can start/stop it from synchronous `egui` callbacks cleanly), with `start_embedded(addr, coordinator)` binding synchronously before returning `Ok(ServerHandle)` so port-in-use errors return immediately to the UI. Keep `pub fn run()` launching `CameraCoordinator` + `127.0.0.1:4001` with graceful `tokio::signal::ctrl_c()` shutdown.

- [ ] **Step 4: Run workspace tests to verify pass**

Run: `cargo test --workspace`
Expected: PASS (0 errors, 0 warnings across `camera-core`, `camera-cli`, `camera-server`).

---

### Task 4: Build pure-Rust `eframe`/`egui` desktop app (`crates/camera-desktop`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/camera-desktop"` to workspace members)
- Create: `crates/camera-desktop/Cargo.toml`
- Create: `crates/camera-desktop/src/theme.rs`
- Create: `crates/camera-desktop/src/decoder.rs`
- Create: `crates/camera-desktop/src/app.rs`
- Create: `crates/camera-desktop/src/main.rs`
- Test: unit tests in `crates/camera-desktop/src/theme.rs`, `decoder.rs`, `app.rs`

**Interfaces:**
- Consumes: `camera_server::{start_embedded, ServerHandle}`, `camera_server::coordinator::{CameraCoordinator, CameraConnection, CameraMode, CoordinatorStatus, LiveSubscription, StoredCapture, default_camera_factory}` from Tasks 2-3
- Produces:
  - Binary `prithalize-cam-desktop` (`crates/camera-desktop/src/main.rs`)
  - `theme::ThemeMode` (`Light` / `Dark`), `theme::Palette`, `theme::apply_theme(&egui::Context, ThemeMode)`
  - `decoder::PreviewDecoder` (`start(sub: LiveSubscription, repaint: Arc<dyn Fn() + Send + Sync>)`, `take_latest(&self) -> Option<DecodedFrame>`, `stop(self)`)
  - `app::DesktopApp` (`eframe::App`) with testable state transitions (`BridgeRuntime`, `open_external_url_command`, `format_bytes_human`, `viewfinder_message`)

- [ ] **Step 1: Scaffold `crates/camera-desktop` and write failing unit tests**

- Add `"crates/camera-desktop"` to root `Cargo.toml`.
- Create `crates/camera-desktop/Cargo.toml` with binary `[[bin]] name = "prithalize-cam-desktop"`, dependencies: `camera-core`, `camera-server`, `eframe = "0.31"`, `image = { version = "0.25", default-features = false, features = ["jpeg"] }`.
- Write failing unit tests in:
  - `theme.rs`: `light_and_dark_palettes_meet_wcag_aa_contrast` (computes real WCAG 2.1 relative luminance contrast ratio for text-on-canvas, text-on-panel, white-on-primary, white-on-accent in BOTH `Light` and `Dark` modes, asserting `>= 4.5`!).
  - `decoder.rs`: `decode_jpeg_bytes_returns_rgba_dimensions_and_rejects_corrupt` (decodes a minimal valid JPEG and rejects garbage bytes without panicking).
  - `app.rs`: `viewfinder_message_covers_all_operator_states_without_em_dashes` (checks Stopped, Searching/NotConnected, Claimed with Zadig hint, Paused, Capturing, Error messages are non-empty, actionable, and contain no `—` character), `format_bytes_human_formats_kb_and_mb`, and `bridge_start_stop_lifecycle_with_fake_camera` (starts on `127.0.0.1:0`, verifies running state, stops cleanly and drops camera!).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p camera-desktop`
Expected: FAIL (`todo!()` / unimplemented).

- [ ] **Step 3: Implement `theme.rs`, `decoder.rs`, `app.rs`, and `main.rs`**

- **`theme.rs`:** Prithalize Light (`#F5F6F8` canvas, `#FFFFFF` panel, `#DCE7E8` border, `#1C2B22` ink, `#486153` muted, `#2F523E` primary with `#FFFFFF` ink, `#A84E1B` stop/accent button fill with `#FFFFFF` ink [`5.58:1`], `#CD692C` graphical accent for live dot / corner marks, `#111A15` viewfinder) and Dark (`#111714` canvas, `#19221D` panel, `#293730` border, `#EEF3F0` ink, `#A6B8AE` muted, `#3E7054` primary with `#FFFFFF` ink, `#E07B3C` stop/accent button fill with `#111714` ink [`6.2:1`], `#0B0F0D` viewfinder) so EVERY text-on-surface pair passes WCAG AA `>= 4.5:1`. Configure `egui::Visuals` with `8px` panel rounding, `10px` primary button, `6px` secondary buttons, clear keyboard focus stroke (`R-32`).
- **`decoder.rs`:** Background thread pulling from `LiveSubscription::recv_blocking(...)`, decoding JPEG bytes via `image::load_from_memory_with_format(..., ImageFormat::Jpeg)`, storing latest `DecodedFrame { seq, width, height, rgba }` behind a mutex (overwriting older frames -> strictly O(1) memory!), and triggering `repaint()`. Stops cleanly when dropped.
- **`app.rs`:** Asymmetric 2-column studio layout (`68%` viewfinder left, `32%` min `270px` control rail right; responsive vertical stack on narrow windows):
  - Right rail:
    1. `Prithalize Cam` wordmark + working **Light / Dark** toggle button.
    2. Full-width **Start Bridge** / **Stop Bridge** primary button (starts `CameraCoordinator` + `start_embedded(127.0.0.1:4001)` + `PreviewDecoder`; surfaces port-in-use error inline without panicking; Stop shuts down decoder, HTTP server, and camera cleanly).
    3. **Camera** panel: detected model (`Canon EOS 3000D` or `Not connected`), real status dot (only colored when `Live` or `Capturing`, no glow/pulse) + state label (`Stopped`, `Searching`, `Idle`, `Live`, `Capturing`, `Driver conflict`, `Error`), plus actionable error box when an error is present (including Windows Zadig WinUSB hint).
    4. **Preview & Capture** controls: **Pause Preview / Resume Preview** toggle (drops/recreates `PreviewDecoder` while keeping HTTP bridge running) + **Test 18MP Capture** button (calls `coordinator.capture_blocking()` on a background `std::thread`, disables while capturing, displays real filename, `WxH`, byte size, folder path, and inline thumbnail on completion, or error text on failure).
    5. **Website Bridge** panel: monospace `http://127.0.0.1:4001`, **Copy URL** button (sets clipboard via `ctx.copy_text(...)` with 2 s "Copied" label), and **Open prithalize.my.id** button (opens `https://prithalize.my.id` via `xdg-open` / `cmd /C start` / `open`, showing error if launcher fails).
  - Left viewfinder: `#111A15` matte canvas with subtle corner framing marks, aspect-preserving `egui::TextureHandle` (single reused texture handle), and explicit empty/stopped/searching/paused/capturing/error messages.
  - `on_exit`: shuts down decoder, HTTP server, and coordinator so USB is always released cleanly.
- **`main.rs`:** Configures `eframe::NativeOptions` (`960x600` initial size, `680x480` min size, title `"Prithalize Cam"`) and launches `DesktopApp`.

- [ ] **Step 4: Run tests and build desktop binary**

Run: `cargo test --workspace && cargo build -p camera-desktop`
Expected: PASS (all unit tests pass including WCAG AA contrast & fake-camera lifecycle tests, binary `target/debug/prithalize-cam-desktop` builds with 0 warnings).

---

### Task 5: Cross-platform release workflow, `prithalize.my.id` integration guide, and full verification

**Files:**
- Create: `.github/workflows/release.yml`
- Create: `docs/PRITHALIZE-WEB-INTEGRATION.md`
- Modify: `README.md`

**Interfaces:**
- Consumes: built binaries `prithalize-cam-desktop` and `photobooth-cam` and HTTP contract from Tasks 3-4
- Produces:
  - `.github/workflows/release.yml` (matrix: `ubuntu-latest`, `windows-latest`, `macos-latest` with `continue-on-error: true` optional flag on macOS if desired, or clean 3-OS release matrix packaging `.tar.gz` / `.zip` archives on `v*` tags and `workflow_dispatch`)
  - `docs/PRITHALIZE-WEB-INTEGRATION.md` (exact copy-pasteable browser-side JS/Vue helper for `prithalize.my.id`: probe `http://127.0.0.1:4001/status` -> Canon vs Webcam toggle -> `<img src="http://127.0.0.1:4001/live">` -> `POST /capture.jpg` -> canvas/filter -> `POST /galleries/upload`, plus Chrome Private Network Access notes)
  - Updated `README.md` covering desktop app usage, Linux/Windows/macOS build & download instructions, Windows Zadig WinUSB setup, and HTTP bridge endpoints.

- [ ] **Step 1: Write `.github/workflows/release.yml`, `docs/PRITHALIZE-WEB-INTEGRATION.md`, and update `README.md`**

- `.github/workflows/release.yml`: builds `--release -p camera-desktop -p camera-cli` on `ubuntu-latest` (installs `libusb-1.0-0-dev libx11-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libgl1-mesa-dev pkg-config`), `windows-latest` (uses vendored `rusb`), and `macos-latest` (uses vendored `rusb`), uploads artifacts and attaches them to GitHub Releases on `v*` tags.
- `docs/PRITHALIZE-WEB-INTEGRATION.md`: documents every endpoint, CORS/PNA behavior, Webcam vs Canon selector logic for `LiveCamera.vue` (strictly as documentation inside `camera-rust`; zero writes to `web-photobooth`!), and Market Day checklist (Linux home server + Windows laptop with Zadig + Canon 3000D).
- `README.md`: concise operator & build guide without em dashes or fabricated claims.

- [ ] **Step 2: Run full workspace tests, release check, and live desktop smoke test**

Run:
1. `cargo test --workspace && cargo build --workspace`
2. Verify `prithalize-cam-desktop` launches cleanly (and check no errors / verify interactive controls & `antislop` Delivery Gate items).
3. Verify `/home/virza/Project/web-photobooth` has zero modifications (`git -C /home/virza/Project/web-photobooth status --short`).

Expected: All workspace tests pass with 0 warnings, `prithalize-cam-desktop` compiles and runs cleanly, `web-photobooth` is untouched, and `antislop` Delivery Gate passes every item.
