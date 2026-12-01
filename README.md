# camera-rust

Pure-Rust desktop app, CLI, and local HTTP bridge for controlling the Canon EOS 3000D over USB PTP, built for the `prithalize.my.id` web photobooth.

No `libgphoto2`, no Canon EDSDK DLL, and no Electron or browser WebView runtime are required.

## Workspace Crates and Binaries

- `crates/camera-core`: pure-Rust USB (`rusb`) and Canon PTP protocol layer (`Camera`, `CameraBackend`, Live View JPEG streaming, and 18MP `5184x3456` JPEG capture on Canon EOS 3000D, USB `04a9:32d9`).
- `crates/camera-server`: single-worker `CameraCoordinator` and Axum HTTP bridge bound to `http://127.0.0.1:4001` (binary: `camera-server`).
- `crates/camera-cli`: command-line tool (`photobooth-cam`) for listing the camera, taking single previews/captures, and starting the HTTP host.
- `crates/camera-desktop`: `eframe`/`egui` native desktop studio app (`prithalize-cam-desktop`) embedding `camera-server` in-process.

## Download Prebuilt Releases

Tagged releases (`v*`) build cross-platform archives via GitHub Actions:

- **Linux (`x86_64`):** `prithalize-cam-x86_64-unknown-linux-gnu.tar.gz` (`prithalize-cam-desktop` and `photobooth-cam`)
- **Windows (`x86_64`):** `prithalize-cam-x86_64-pc-windows-msvc.zip` (`prithalize-cam-desktop.exe` and `photobooth-cam.exe`, with `libusb` statically vendored)
- **macOS (`aarch64`, best-effort):** `prithalize-cam-aarch64-apple-darwin.tar.gz` (`prithalize-cam-desktop` and `photobooth-cam`, with `libusb` statically vendored)

Download the archive for your OS from the repository's GitHub Releases page, extract it, and run `prithalize-cam-desktop`.

## Windows Driver Setup (Zadig WinUSB)

On Windows, the Canon EOS 3000D (`04a9:32d9`) defaults to the built-in Windows WPD/MTP driver, which prevents direct USB access (`Driver conflict` / claimed device error).

1. Connect the Canon EOS 3000D via USB Mini-B and switch it on.
2. Close Canon EOS Utility or any other camera software.
3. Turn camera Wi-Fi off and set the mode dial to a photo mode (`P`, `Av`, `Tv`, or `M`, not Movie mode).
4. Open [Zadig](https://zadig.akeo.ie/), enable **Options -> List All Devices**, select `Canon Digital Camera` (`04a9:32d9`), choose **WinUSB** as the target driver, and click **Replace Driver**.

On Linux, install `udev` permissions for USB `04a9:32d9` if needed, or ensure no desktop automounter (`gvfs-gphoto2-volume-monitor`) claims the camera when plugged in.

## Running the Desktop App and CLI

### Desktop Studio (`prithalize-cam-desktop`)

Launch `prithalize-cam-desktop` (or `cargo run -p camera-desktop`):

- **Start Bridge / Stop Bridge:** binds `http://127.0.0.1:4001`, starts the USB camera coordinator, and releases the camera cleanly on Stop or window close.
- **Live Preview & Pause Preview / Resume Preview:** displays the Canon Live View stream inside the desktop window; pausing preview saves local JPEG decode work while keeping `/live` and `/capture` active for the browser.
- **Test 18MP Capture:** triggers a full-resolution `5184x3456` JPEG capture, saves it under `captures/` (retaining the newest 50 files), and shows the filename, dimensions, size, and thumbnail.
- **Copy URL & Open prithalize.my.id:** copies `http://127.0.0.1:4001` or opens `https://prithalize.my.id` in your default browser.
- **Light / Dark theme toggle:** switches between Light and Dark studio themes.

### CLI (`photobooth-cam`)

```bash
# Print detected Canon camera details
photobooth-cam list

# Capture a single 18MP JPEG
photobooth-cam capture --output photo.jpg

# Fetch one Live View JPEG frame
photobooth-cam preview --output preview.jpg

# Run the headless HTTP bridge on http://127.0.0.1:4001
photobooth-cam serve
```

## Building from Source

### Linux (Ubuntu / Debian)

Install system libraries for `rusb` and `eframe`/`egui`:

```bash
sudo apt-get update
sudo apt-get install -y \
  libusb-1.0-0-dev \
  libx11-dev \
  libxcb-render0-dev \
  libxcb-shape0-dev \
  libxcb-xfixes0-dev \
  libxkbcommon-dev \
  libgl1-mesa-dev \
  pkg-config
```

Build and test:

```bash
cargo test --workspace
cargo build --release -p camera-desktop -p camera-cli
```

### Windows and macOS

`crates/camera-core/Cargo.toml` enables `rusb`'s `vendored` feature automatically on Windows and macOS targets, so no external `libusb` installation is required:

```bash
cargo test --workspace
cargo build --release -p camera-desktop -p camera-cli
```

Compiled binaries are placed in `target/release/`.

## Local HTTP Bridge Summary (`http://127.0.0.1:4001`)

- `GET /status`: returns `{ camera, model, mode, bridge_url, error }`.
- `GET /live`: streams `multipart/x-mixed-replace; boundary=frame` MJPEG frames (stays open across capture pause/resume).
- `GET /preview.jpg`: returns a single Live View `image/jpeg` frame.
- `POST /capture`: pauses Live View, waits 600 ms for mirror settle, captures an 18MP JPEG to `captures/` (keeping the newest 50 files), resumes Live View, and returns `{ id, filename, path, url, width, height, bytes }`.
- `POST /capture.jpg`: runs the same capture and returns the JPEG body directly with `X-Image-Width`, `X-Image-Height`, and `X-Capture-Filename` response headers.
- `GET /captures/:filename`: serves a retained JPEG from `captures/` (rejects path traversal and symlinks with `400`).

By default, CORS and Chrome Private Network Access (`Access-Control-Allow-Private-Network: true`) allow `https://prithalize.my.id`, `https://www.prithalize.my.id`, `http://localhost:*`, and `http://127.0.0.1:*`. Add extra origins with `CAMERA_ALLOWED_ORIGINS` (comma-separated).

## Documentation

- [Browser Integration Guide for `prithalize.my.id`](docs/PRITHALIZE-WEB-INTEGRATION.md)
- [Step 2 Design Spec](docs/superpowers/specs/2026-12-01-desktop-bridge-design.md)
- [Step 1 Implementation Plan](docs/superpowers/plans/2026-11-29-camera-rust.md)

Antislop active: during (session override).
