//! Desktop studio UI (`eframe::App`), runtime bridge controller, and pure state helpers.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_core::release_macos_camera_daemons;
use camera_server::coordinator::{
    default_camera_factory, CameraConnection, CameraCoordinator, CameraFactory, CameraMode,
    CoordinatorStatus, StoredCapture,
};
use camera_server::{start_embedded_listener, ServerHandle};
use eframe::egui;

use crate::decoder::{decode_thumbnail_bytes, DecodedFrame, PreviewDecoder};
use crate::settings::{
    default_captures_dir, default_config_path, load_settings_from, open_folder_in_file_manager,
    save_settings_to, validate_captures_folder_input, AppSettings, API_ENDPOINTS,
};
use crate::theme::{apply_theme, Palette, ThemeMode};

pub const DEFAULT_BRIDGE_PORT: u16 = 4001;
pub const DEFAULT_BRIDGE_URL: &str = "http://127.0.0.1:4001";
pub const WEBSITE_URL: &str = "https://prithalize.my.id";
pub const DEFAULT_MIRROR_SETTLE: Duration = Duration::from_millis(200);

const COPIED_FEEDBACK_DURATION: Duration = Duration::from_secs(2);
const STACK_BREAKPOINT_WIDTH: f32 = 760.0;
const RAIL_MIN_WIDTH: f32 = 270.0;
const RAIL_MAX_WIDTH: f32 = 340.0;
const RAIL_WIDTH_RATIO: f32 = 0.32;
const BUTTON_PAIR_SIDE_BY_SIDE_MIN_WIDTH: f32 = 340.0;
const BUTTON_PAIR_GAP: f32 = 8.0;
const THUMB_MAX_WIDTH: u32 = 240;
const THUMB_MAX_HEIGHT: u32 = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorState {
    Stopped,
    Searching,
    Idle,
    Live,
    Capturing,
    Paused,
    Claimed,
    Error,
}

impl OperatorState {
    fn status_label(self) -> &'static str {
        match self {
            OperatorState::Stopped => "Stopped",
            OperatorState::Searching => "Searching",
            OperatorState::Idle => "Idle",
            OperatorState::Live => "Live",
            OperatorState::Capturing => "Capturing",
            OperatorState::Paused => "Paused",
            OperatorState::Claimed => "Driver conflict",
            OperatorState::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewfinderCopy {
    pub headline: String,
    pub detail: String,
}

fn sanitize_no_em_dash(text: &str) -> String {
    text.replace('\u{2014}', "-")
}

/// Derive the operator-facing studio state from bridge, preview, and coordinator status.
pub fn operator_state(
    bridge_running: bool,
    preview_paused: bool,
    capturing_local: bool,
    status: Option<&CoordinatorStatus>,
) -> OperatorState {
    if !bridge_running {
        return OperatorState::Stopped;
    }
    if capturing_local {
        return OperatorState::Capturing;
    }
    let Some(status) = status else {
        return OperatorState::Searching;
    };
    if status.mode == Some(CameraMode::Capturing) {
        return OperatorState::Capturing;
    }
    match status.camera {
        CameraConnection::Claimed => OperatorState::Claimed,
        CameraConnection::NotConnected => {
            if status.error.is_some() {
                OperatorState::Error
            } else {
                OperatorState::Searching
            }
        }
        CameraConnection::Connected => {
            if preview_paused {
                OperatorState::Paused
            } else if status.error.is_some() && status.mode != Some(CameraMode::Live) {
                OperatorState::Error
            } else {
                match status.mode {
                    Some(CameraMode::Live) => OperatorState::Live,
                    Some(CameraMode::Capturing) => OperatorState::Capturing,
                    Some(CameraMode::Idle) | None => OperatorState::Idle,
                }
            }
        }
    }
}

/// Produce non-empty, actionable viewfinder messages free of em dashes for every operator state.
pub fn viewfinder_message(
    state: OperatorState,
    model: Option<&str>,
    error: Option<&str>,
) -> ViewfinderCopy {
    let clean_model = model
        .map(sanitize_no_em_dash)
        .filter(|m| !m.trim().is_empty());
    let clean_err = error
        .map(sanitize_no_em_dash)
        .filter(|e| !e.trim().is_empty());

    match state {
        OperatorState::Stopped => ViewfinderCopy {
            headline: "Bridge stopped".to_string(),
            detail: format!(
                "Click Start Bridge to connect the Canon EOS 3000D and open 127.0.0.1:{DEFAULT_BRIDGE_PORT}."
            ),
        },
        OperatorState::Searching => ViewfinderCopy {
            headline: "Searching for Canon camera".to_string(),
            detail: "Connect your Canon EOS 3000D via USB Mini-B and switch it on.".to_string(),
        },
        OperatorState::Idle => ViewfinderCopy {
            headline: clean_model
                .map(|m| format!("Ready: {m}"))
                .unwrap_or_else(|| "Camera ready".to_string()),
            detail: "Starting Live View stream from the camera.".to_string(),
        },
        OperatorState::Live => ViewfinderCopy {
            headline: "Live View streaming".to_string(),
            detail: clean_model
                .map(|m| format!("{m} active. Waiting for the next preview frame."))
                .unwrap_or_else(|| "Waiting for the next preview frame.".to_string()),
        },
        OperatorState::Paused => ViewfinderCopy {
            headline: "Preview paused".to_string(),
            detail: format!(
                "HTTP bridge stays active on 127.0.0.1:{DEFAULT_BRIDGE_PORT}. Click Resume Preview to stream Live View here."
            ),
        },
        OperatorState::Capturing => ViewfinderCopy {
            headline: "Capturing 18MP photo".to_string(),
            detail: "Pausing Live View for mirror settle and full-resolution transfer.".to_string(),
        },
        OperatorState::Claimed => {
            let base = clean_err.unwrap_or_else(|| {
                "Another program or driver holds the camera.".to_string()
            });
            ViewfinderCopy {
                headline: "Camera busy or claimed".to_string(),
                detail: viewfinder_claimed_detail(base, cfg!(target_os = "macos")),
            }
        }
        OperatorState::Error => ViewfinderCopy {
            headline: "Camera error".to_string(),
            detail: clean_err.unwrap_or_else(|| {
                "Check the USB Mini-B cable and camera power, then retry.".to_string()
            }),
        },
    }
}

fn viewfinder_claimed_detail(base: String, is_macos: bool) -> String {
    if is_macos {
        if base.contains("ptpcamerad") || base.contains("Release macOS Camera") {
            base
        } else {
            format!(
                "{base} Close Photos, Image Capture, or Canon EOS Utility, then click Release macOS Camera to reclaim USB access."
            )
        }
    } else if base.contains("EOS Utility") || base.contains("Zadig") {
        base
    } else {
        format!(
            "{base} Close Canon EOS Utility, Windows Photos, or other camera apps and retry. Windows uses native WPD plug-and-play (no Zadig required unless using WinUSB fallback)."
        )
    }
}

fn should_show_macos_release_button(
    is_macos: bool,
    bridge_running: bool,
    state: OperatorState,
) -> bool {
    is_macos
        && bridge_running
        && matches!(state, OperatorState::Claimed | OperatorState::Error)
}

/// Format raw byte counts cleanly into B, KB, or MB strings for capture feedback.
pub fn format_bytes_human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{:.2} MB", bytes as f64 / MB)
    }
}

/// Build the cross-platform browser launch command (`xdg-open`, `open`, or `cmd /C start`).
pub fn open_external_url_command(url: &str) -> (&'static str, Vec<String>) {
    #[cfg(target_os = "macos")]
    {
        ("open", vec![url.to_string()])
    }
    #[cfg(target_os = "windows")]
    {
        (
            "cmd",
            vec![
                "/C".to_string(),
                "start".to_string(),
                "".to_string(),
                url.to_string(),
            ],
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        ("xdg-open", vec![url.to_string()])
    }
}

/// Spawn the system browser to open `url`, surfacing launch errors cleanly.
pub fn open_external_url(url: &str) -> Result<(), String> {
    let (program, args) = open_external_url_command(url);
    std::process::Command::new(program)
        .args(&args)
        .spawn()
        .map(|_| ())
        .map_err(|err| sanitize_no_em_dash(&format!("Could not open browser ({program}): {err}")))
}

/// Owns the running camera coordinator, embedded HTTP bridge, and desktop preview decoder.
pub struct BridgeRuntime {
    coordinator: Arc<CameraCoordinator>,
    server: Option<ServerHandle>,
    decoder: Option<PreviewDecoder>,
    preview_paused: bool,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

impl BridgeRuntime {
    pub fn start(
        addr: SocketAddr,
        factory: CameraFactory,
        captures_dir: PathBuf,
        save_to_disk: bool,
        instant_shutter: bool,
        mirror_settle: Duration,
        repaint: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let listener = std::net::TcpListener::bind(addr)
            .map_err(|err| sanitize_no_em_dash(&format!("cannot bind {addr}: {err}")))?;
        let coordinator = Arc::new(CameraCoordinator::start(
            factory,
            captures_dir,
            mirror_settle,
        ));
        coordinator.set_save_to_disk(save_to_disk);
        coordinator.set_instant_shutter(instant_shutter);
        let server = match start_embedded_listener(listener, Arc::clone(&coordinator)) {
            Ok(handle) => handle,
            Err(err) => {
                coordinator.shutdown();
                return Err(sanitize_no_em_dash(&err));
            }
        };
        let decoder = PreviewDecoder::start(coordinator.subscribe_live(), Arc::clone(&repaint));
        Ok(Self {
            coordinator,
            server: Some(server),
            decoder: Some(decoder),
            preview_paused: false,
            repaint,
        })
    }

    pub fn addr(&self) -> Option<SocketAddr> {
        self.server.as_ref().map(ServerHandle::addr)
    }

    pub fn bridge_url(&self) -> String {
        self.addr()
            .map(|addr| format!("http://{addr}"))
            .unwrap_or_else(|| DEFAULT_BRIDGE_URL.to_string())
    }

    pub fn status(&self) -> CoordinatorStatus {
        self.coordinator.status_snapshot()
    }

    pub fn is_preview_paused(&self) -> bool {
        self.preview_paused
    }

    pub fn set_preview_paused(&mut self, paused: bool) {
        if self.preview_paused == paused {
            return;
        }
        self.preview_paused = paused;
        if paused {
            if let Some(decoder) = self.decoder.take() {
                decoder.stop();
            }
        } else if self.decoder.is_none() {
            self.decoder = Some(PreviewDecoder::start(
                self.coordinator.subscribe_live(),
                Arc::clone(&self.repaint),
            ));
        }
    }

    pub fn take_latest_frame(&self) -> Option<DecodedFrame> {
        self.decoder.as_ref().and_then(PreviewDecoder::take_latest)
    }

    pub fn coordinator(&self) -> Arc<CameraCoordinator> {
        Arc::clone(&self.coordinator)
    }

    pub fn set_captures_dir(&self, dir: PathBuf) {
        self.coordinator.set_captures_dir(dir);
    }

    pub fn set_save_to_disk(&self, enabled: bool) {
        self.coordinator.set_save_to_disk(enabled);
    }

    pub fn set_instant_shutter(&self, enabled: bool) {
        self.coordinator.set_instant_shutter(enabled);
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Some(decoder) = self.decoder.take() {
            decoder.stop();
        }
        if let Some(server) = self.server.take() {
            server.shutdown();
        }
        self.coordinator.shutdown();
    }
}

impl Drop for BridgeRuntime {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

struct LastCaptureInfo {
    filename: String,
    path: Option<PathBuf>,
    width: u32,
    height: u32,
    bytes: u64,
}

impl From<&StoredCapture> for LastCaptureInfo {
    fn from(stored: &StoredCapture) -> Self {
        Self {
            filename: stored.filename.clone(),
            path: stored.path.clone(),
            width: stored.width,
            height: stored.height,
            bytes: stored.bytes,
        }
    }
}

struct CompletedCapture {
    info: LastCaptureInfo,
    thumbnail: Option<DecodedFrame>,
}

struct CaptureCompletion {
    generation: u64,
    result: Result<CompletedCapture, String>,
}

struct MacosReleaseCompletion {
    generation: u64,
    signaled: bool,
}

#[derive(Clone, Copy)]
enum ButtonKind {
    PrimaryCta,
    AccentStopCta,
    Secondary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveModal {
    None,
    Settings,
    Endpoints,
}

#[derive(Clone, Copy)]
enum HeaderIcon {
    SettingsGear,
    EndpointsInfo,
}

/// Main `eframe` application state for Prithalize Cam.
pub struct DesktopApp {
    theme: ThemeMode,
    runtime: Option<BridgeRuntime>,
    bridge_error: Option<String>,
    capture_in_flight: bool,
    capture_generation: u64,
    capture_rx: Option<Receiver<CaptureCompletion>>,
    macos_release_in_flight: bool,
    macos_release_generation: u64,
    macos_release_rx: Option<Receiver<MacosReleaseCompletion>>,
    macos_release_feedback: Option<String>,
    last_capture: Option<LastCaptureInfo>,
    capture_thumb_texture: Option<egui::TextureHandle>,
    capture_error: Option<String>,
    live_texture: Option<egui::TextureHandle>,
    live_dimensions: Option<(u32, u32)>,
    last_frame_seq: u64,
    copied_until: Option<Instant>,
    copied_endpoint: Option<(usize, Instant)>,
    launcher_error: Option<String>,
    captures_dir: PathBuf,
    save_to_disk: bool,
    instant_shutter: bool,
    settings_path: Option<PathBuf>,
    folder_input: String,
    settings_feedback: Option<Result<String, String>>,
    folder_picker_in_flight: bool,
    folder_picker_rx: Option<Receiver<Option<PathBuf>>>,
    active_modal: ActiveModal,
}

impl DesktopApp {
    #[cfg(test)]
    fn new_stopped(theme: ThemeMode, captures_dir: PathBuf) -> Self {
        Self::new_with_config(theme, captures_dir, true, false, None)
    }

    fn new_with_config(
        theme: ThemeMode,
        captures_dir: PathBuf,
        save_to_disk: bool,
        instant_shutter: bool,
        settings_path: Option<PathBuf>,
    ) -> Self {
        let folder_input = captures_dir.display().to_string();
        Self {
            theme,
            runtime: None,
            bridge_error: None,
            capture_in_flight: false,
            capture_generation: 0,
            capture_rx: None,
            macos_release_in_flight: false,
            macos_release_generation: 0,
            macos_release_rx: None,
            macos_release_feedback: None,
            last_capture: None,
            capture_thumb_texture: None,
            capture_error: None,
            live_texture: None,
            live_dimensions: None,
            last_frame_seq: 0,
            copied_until: None,
            copied_endpoint: None,
            launcher_error: None,
            captures_dir,
            save_to_disk,
            instant_shutter,
            settings_path,
            folder_input,
            settings_feedback: None,
            folder_picker_in_flight: false,
            folder_picker_rx: None,
            active_modal: ActiveModal::None,
        }
    }

    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let theme = ThemeMode::Light;
        apply_theme(&cc.egui_ctx, theme);
        let config_path = default_config_path();
        let saved = config_path
            .as_deref()
            .map(load_settings_from)
            .unwrap_or_default();
        let captures_dir = saved.captures_dir.unwrap_or_else(default_captures_dir);
        Self::new_with_config(
            theme,
            captures_dir,
            saved.save_to_disk,
            saved.instant_shutter,
            config_path,
        )
    }

    fn persist_settings(&self) -> Result<(), String> {
        if let Some(cfg_path) = self.settings_path.as_deref() {
            let settings = AppSettings {
                captures_dir: Some(self.captures_dir.clone()),
                save_to_disk: self.save_to_disk,
                instant_shutter: self.instant_shutter,
            };
            save_settings_to(cfg_path, &settings)?;
        }
        Ok(())
    }

    fn apply_captures_folder(&mut self, raw: &str) -> Result<(), String> {
        let resolved = validate_captures_folder_input(raw)?;
        self.captures_dir = resolved.clone();
        self.folder_input = resolved.display().to_string();
        if let Some(runtime) = self.runtime.as_ref() {
            runtime.set_captures_dir(resolved.clone());
        }
        self.persist_settings()?;
        self.settings_feedback = Some(Ok(format!(
            "Saved. New photos will be stored in {}.",
            resolved.display()
        )));
        Ok(())
    }

    fn apply_save_to_disk(&mut self, save_to_disk: bool) -> Result<(), String> {
        self.save_to_disk = save_to_disk;
        if let Some(runtime) = self.runtime.as_ref() {
            runtime.set_save_to_disk(save_to_disk);
        }
        self.persist_settings()?;
        self.settings_feedback = Some(Ok(if save_to_disk {
            format!(
                "Saved. New photos will be stored in {}.",
                self.captures_dir.display()
            )
        } else {
            "Saved. Photos will stream from RAM only without saving to any folder.".to_string()
        }));
        Ok(())
    }

    fn apply_instant_shutter(&mut self, instant_shutter: bool) -> Result<(), String> {
        self.instant_shutter = instant_shutter;
        if let Some(runtime) = self.runtime.as_ref() {
            runtime.set_instant_shutter(instant_shutter);
        }
        self.persist_settings()?;
        self.settings_feedback = Some(Ok(if instant_shutter {
            "Saved. Instant shutter enabled: captures skip AF lock wait (best for MF).".to_string()
        } else {
            "Saved. Standard autofocus shutter enabled.".to_string()
        }));
        Ok(())
    }

    fn start_folder_picker(&mut self, ctx: &egui::Context) {
        if self.folder_picker_in_flight {
            return;
        }
        let initial_dir = if self.captures_dir.is_dir() {
            Some(self.captures_dir.clone())
        } else {
            std::env::current_dir().ok()
        };
        let (tx, rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        self.folder_picker_in_flight = true;
        self.folder_picker_rx = Some(rx);
        self.settings_feedback = None;

        if let Err(err) = std::thread::Builder::new()
            .name("desktop-folder-picker".to_string())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new().set_title("Select Saved Photo Folder");
                if let Some(dir) = initial_dir {
                    dialog = dialog.set_directory(dir);
                }
                let picked = dialog.pick_folder();
                let _ = tx.send(picked);
                ctx_clone.request_repaint();
            })
        {
            self.folder_picker_in_flight = false;
            self.folder_picker_rx = None;
            self.settings_feedback = Some(Err(sanitize_no_em_dash(&format!(
                "Could not open folder picker: {err}"
            ))));
        }
    }

    fn poll_folder_picker(&mut self) {
        let mut received = None;
        let mut disconnected = false;
        if let Some(rx) = self.folder_picker_rx.as_ref() {
            match rx.try_recv() {
                Ok(picked) => received = Some(picked),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => disconnected = true,
            }
        }
        if let Some(picked) = received {
            self.folder_picker_in_flight = false;
            self.folder_picker_rx = None;
            if let Some(dir) = picked {
                let text = dir.display().to_string();
                if let Err(err) = self.apply_captures_folder(&text) {
                    self.settings_feedback = Some(Err(sanitize_no_em_dash(&err)));
                }
            }
        } else if disconnected {
            self.folder_picker_in_flight = false;
            self.folder_picker_rx = None;
        }
    }

    fn start_bridge(&mut self, ctx: &egui::Context) {
        if self.runtime.is_some() {
            return;
        }
        self.bridge_error = None;
        self.capture_error = None;
        self.capture_in_flight = false;
        self.capture_rx = None;
        self.capture_generation = self.capture_generation.wrapping_add(1);
        self.macos_release_in_flight = false;
        self.macos_release_rx = None;
        self.macos_release_feedback = None;
        self.macos_release_generation = self.macos_release_generation.wrapping_add(1);
        let addr = SocketAddr::from(([127, 0, 0, 1], DEFAULT_BRIDGE_PORT));
        let ctx_clone = ctx.clone();
        let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            ctx_clone.request_repaint();
        });
        match BridgeRuntime::start(
            addr,
            default_camera_factory(),
            self.captures_dir.clone(),
            self.save_to_disk,
            self.instant_shutter,
            DEFAULT_MIRROR_SETTLE,
            repaint,
        ) {
            Ok(runtime) => {
                self.runtime = Some(runtime);
            }
            Err(err) => {
                self.bridge_error = Some(err);
            }
        }
    }

    fn stop_bridge(&mut self) {
        self.capture_generation = self.capture_generation.wrapping_add(1);
        self.capture_in_flight = false;
        self.capture_rx = None;
        self.capture_error = None;
        self.macos_release_generation = self.macos_release_generation.wrapping_add(1);
        self.macos_release_in_flight = false;
        self.macos_release_rx = None;
        self.macos_release_feedback = None;
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown();
        }
        self.live_texture = None;
        self.live_dimensions = None;
        self.last_frame_seq = 0;
    }

    fn trigger_test_capture(&mut self, ctx: &egui::Context) {
        let ctx_clone = ctx.clone();
        self.start_capture_with_repaint(Arc::new(move || {
            ctx_clone.request_repaint();
        }));
    }

    fn start_capture_with_repaint(&mut self, repaint: Arc<dyn Fn() + Send + Sync>) {
        let Some(runtime) = self.runtime.as_ref() else {
            return;
        };
        if self.capture_in_flight {
            return;
        }
        self.capture_generation = self.capture_generation.wrapping_add(1);
        let generation = self.capture_generation;
        let coordinator = runtime.coordinator();
        let (tx, rx) = mpsc::channel();
        self.capture_in_flight = true;
        self.capture_rx = Some(rx);
        self.capture_error = None;

        if let Err(err) = std::thread::Builder::new()
            .name("desktop-capture".to_string())
            .spawn(move || {
                let result = match coordinator.capture_blocking() {
                    Ok(stored) => {
                        let thumbnail = decode_thumbnail_bytes(
                            0,
                            &stored.jpeg,
                            THUMB_MAX_WIDTH,
                            THUMB_MAX_HEIGHT,
                        )
                        .ok();
                        let info = LastCaptureInfo::from(&stored);
                        Ok(CompletedCapture { info, thumbnail })
                    }
                    Err(err) => Err(sanitize_no_em_dash(&err.to_string())),
                };
                let _ = tx.send(CaptureCompletion { generation, result });
                repaint();
            })
        {
            self.capture_in_flight = false;
            self.capture_rx = None;
            self.capture_error = Some(sanitize_no_em_dash(&format!(
                "Could not start capture thread: {err}"
            )));
        }
    }

    fn poll_capture_channel(&mut self) -> Option<DecodedFrame> {
        let mut finished = None;
        let mut disconnected = false;
        if let Some(rx) = self.capture_rx.as_ref() {
            match rx.try_recv() {
                Ok(res) => finished = Some(res),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => disconnected = true,
            }
        }

        if let Some(completion) = finished {
            return self.apply_capture_completion(completion);
        }

        if disconnected {
            self.capture_rx = None;
            self.capture_in_flight = false;
            if self.runtime.is_some() {
                self.capture_error = Some("Capture worker exited unexpectedly.".to_string());
            }
        }

        None
    }

    fn apply_capture_completion(&mut self, completion: CaptureCompletion) -> Option<DecodedFrame> {
        if self.runtime.is_none() || completion.generation != self.capture_generation {
            if self.runtime.is_none() {
                self.capture_in_flight = false;
                self.capture_rx = None;
            }
            return None;
        }

        self.capture_in_flight = false;
        self.capture_rx = None;
        match completion.result {
            Ok(done) => {
                self.capture_error = None;
                self.last_capture = Some(done.info);
                done.thumbnail
            }
            Err(err) => {
                self.capture_error = Some(err);
                None
            }
        }
    }

    fn trigger_macos_release(&mut self, ctx: &egui::Context) {
        let ctx_clone = ctx.clone();
        self.start_macos_release_with_repaint(Arc::new(move || {
            ctx_clone.request_repaint();
        }));
    }

    fn start_macos_release_with_repaint(&mut self, repaint: Arc<dyn Fn() + Send + Sync>) {
        let Some(runtime) = self.runtime.as_ref() else {
            return;
        };
        if self.macos_release_in_flight {
            return;
        }
        self.macos_release_generation = self.macos_release_generation.wrapping_add(1);
        let generation = self.macos_release_generation;
        let coordinator = runtime.coordinator();
        let (tx, rx) = mpsc::channel();
        self.macos_release_in_flight = true;
        self.macos_release_rx = Some(rx);
        self.macos_release_feedback = None;

        if let Err(err) = std::thread::Builder::new()
            .name("desktop-macos-release".to_string())
            .spawn(move || {
                let signaled = release_macos_camera_daemons();
                let _ = coordinator.probe_status_blocking();
                let _ = tx.send(MacosReleaseCompletion {
                    generation,
                    signaled,
                });
                repaint();
            })
        {
            self.macos_release_in_flight = false;
            self.macos_release_rx = None;
            self.macos_release_feedback = Some(sanitize_no_em_dash(&format!(
                "Could not release macOS camera daemons: {err}"
            )));
        }
    }

    fn poll_macos_release(&mut self) {
        let mut finished = None;
        let mut disconnected = false;
        if let Some(rx) = self.macos_release_rx.as_ref() {
            match rx.try_recv() {
                Ok(res) => finished = Some(res),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => disconnected = true,
            }
        }
        if let Some(completion) = finished {
            self.apply_macos_release_completion(completion);
        } else if disconnected {
            self.macos_release_rx = None;
            self.macos_release_in_flight = false;
        }
    }

    fn apply_macos_release_completion(&mut self, completion: MacosReleaseCompletion) {
        if self.runtime.is_none() || completion.generation != self.macos_release_generation {
            if self.runtime.is_none() {
                self.macos_release_in_flight = false;
                self.macos_release_rx = None;
            }
            return;
        }
        self.macos_release_in_flight = false;
        self.macos_release_rx = None;
        self.macos_release_feedback = Some(if completion.signaled {
            "Released macOS camera daemons. Retrying USB connection...".to_string()
        } else {
            "No macOS camera daemon found. Close Photos or Canon EOS Utility, then retry."
                .to_string()
        });
    }

    fn poll_background_updates(&mut self, ctx: &egui::Context) {
        if let Some(until) = self.copied_until {
            if Instant::now() >= until {
                self.copied_until = None;
            }
        }
        if let Some((_, until)) = self.copied_endpoint {
            if Instant::now() >= until {
                self.copied_endpoint = None;
            }
        }

        self.poll_folder_picker();
        self.poll_macos_release();

        if let Some(runtime) = self.runtime.as_ref() {
            if runtime.status().camera == CameraConnection::Connected {
                self.macos_release_feedback = None;
            }
            if runtime.is_preview_paused() {
                self.live_texture = None;
                self.live_dimensions = None;
            } else if let Some(frame) = runtime.take_latest_frame() {
                if frame.seq != self.last_frame_seq {
                    self.last_frame_seq = frame.seq;
                    self.live_dimensions = Some((frame.width, frame.height));
                    upsert_rgba_texture(ctx, &mut self.live_texture, "live-viewfinder", &frame);
                }
            }
        }

        if let Some(thumb) = self.poll_capture_channel() {
            upsert_rgba_texture(
                ctx,
                &mut self.capture_thumb_texture,
                "last-capture-thumb",
                &thumb,
            );
        }

        if self.runtime.is_some()
            || self.capture_in_flight
            || self.macos_release_in_flight
            || self.folder_picker_in_flight
            || self.copied_until.is_some()
            || self.copied_endpoint.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    fn render_viewfinder(
        &self,
        ui: &mut egui::Ui,
        palette: &Palette,
        state: OperatorState,
        copy: &ViewfinderCopy,
        size: egui::Vec2,
    ) {
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);

        painter.rect_filled(rect, egui::CornerRadius::same(8), palette.viewfinder);
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(8),
            egui::Stroke::new(1.0_f32, palette.border),
            egui::StrokeKind::Inside,
        );

        let show_live_image = state == OperatorState::Live && self.live_texture.is_some();
        if show_live_image {
            if let (Some(tex), Some((w, h))) = (self.live_texture.as_ref(), self.live_dimensions) {
                let inner = rect.shrink(18.0);
                if inner.width() > 4.0 && inner.height() > 4.0 && w > 0 && h > 0 {
                    let aspect = w as f32 / h as f32;
                    let avail_aspect = inner.width() / inner.height();
                    let target_size = if avail_aspect > aspect {
                        egui::vec2(inner.height() * aspect, inner.height())
                    } else {
                        egui::vec2(inner.width(), inner.width() / aspect)
                    };
                    let image_rect = egui::Rect::from_center_size(inner.center(), target_size);
                    painter.image(
                        tex.id(),
                        image_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
            }
        }

        let mark_color = if show_live_image || state == OperatorState::Capturing {
            palette.graphical_accent
        } else {
            palette.viewfinder_muted
        };
        paint_corner_marks(&painter, rect.shrink(12.0), mark_color);

        if show_live_image {
            if let Some((w, h)) = self.live_dimensions {
                let dims_pos = egui::pos2(rect.right() - 18.0, rect.bottom() - 16.0);
                painter.text(
                    dims_pos,
                    egui::Align2::RIGHT_BOTTOM,
                    format!("{w} x {h}"),
                    egui::FontId::monospace(11.0),
                    palette.viewfinder_muted,
                );
            }
            return;
        }

        let text_max_width = (rect.width() - 56.0).max(160.0);
        let center_ui_rect = egui::Rect::from_center_size(
            rect.center(),
            egui::vec2(text_max_width, (rect.height() - 48.0).max(80.0)),
        );
        let mut child_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(center_ui_rect)
                .layout(egui::Layout::top_down(egui::Align::Center)),
        );
        child_ui.add_space((center_ui_rect.height() * 0.34).max(8.0));
        child_ui.label(
            egui::RichText::new(&copy.headline)
                .size(17.0)
                .strong()
                .color(palette.viewfinder_ink),
        );
        child_ui.add_space(6.0);
        child_ui.label(
            egui::RichText::new(&copy.detail)
                .size(13.0)
                .color(palette.viewfinder_muted),
        );
    }

    fn render_control_rail(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        palette: &Palette,
        state: OperatorState,
        status: Option<&CoordinatorStatus>,
        rail_width: f32,
    ) {
        ui.vertical(|ui| {
            ui.set_width(ui.available_width().min(rail_width));
            self.render_control_rail_contents(ui, ctx, palette, state, status);
        });
    }

    fn render_control_rail_contents(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        palette: &Palette,
        state: OperatorState,
        status: Option<&CoordinatorStatus>,
    ) {

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("Prithalize Cam")
                        .size(18.0)
                        .strong()
                        .color(palette.ink),
                );
                ui.label(
                    egui::RichText::new("Canon USB Studio Bridge")
                        .size(11.5)
                        .color(palette.muted),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let next_theme = self.theme.toggle();
                let theme_btn = styled_button(
                    ui,
                    palette,
                    ButtonKind::Secondary,
                    true,
                    next_theme.short_label(),
                    Some(egui::vec2(52.0, 30.0)),
                )
                .on_hover_text(format!("Switch to {}", next_theme.label()));
                if theme_btn.clicked() {
                    self.theme = next_theme;
                    apply_theme(ctx, self.theme);
                }

                if icon_button(
                    ui,
                    palette,
                    HeaderIcon::SettingsGear,
                    self.active_modal == ActiveModal::Settings,
                    "Settings: choose saved photo folder",
                )
                .clicked()
                {
                    if self.active_modal == ActiveModal::Settings {
                        self.active_modal = ActiveModal::None;
                    } else {
                        self.folder_input = self.captures_dir.display().to_string();
                        self.settings_feedback = None;
                        self.active_modal = ActiveModal::Settings;
                    }
                }

                if icon_button(
                    ui,
                    palette,
                    HeaderIcon::EndpointsInfo,
                    self.active_modal == ActiveModal::Endpoints,
                    "Bridge API endpoints and descriptions",
                )
                .clicked()
                {
                    self.active_modal = if self.active_modal == ActiveModal::Endpoints {
                        ActiveModal::None
                    } else {
                        ActiveModal::Endpoints
                    };
                }
            });
        });

        ui.add_space(10.0);

        let bridge_running = self.runtime.is_some();
        let (cta_label, cta_kind) = if bridge_running {
            ("Stop Bridge", ButtonKind::AccentStopCta)
        } else {
            ("Start Bridge", ButtonKind::PrimaryCta)
        };
        if styled_button(
            ui,
            palette,
            cta_kind,
            true,
            cta_label,
            Some(egui::vec2(ui.available_width(), 40.0)),
        )
        .clicked()
        {
            if bridge_running {
                self.stop_bridge();
            } else {
                self.start_bridge(ctx);
            }
        }

        if let Some(err) = self.bridge_error.as_deref() {
            ui.add_space(8.0);
            render_error_box(ui, palette, err);
        }

        ui.add_space(12.0);

        panel_card(ui, palette, |ui| {
            ui.label(
                egui::RichText::new("Camera")
                    .size(13.5)
                    .strong()
                    .color(palette.ink),
            );
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                let dot_color = match state {
                    OperatorState::Live | OperatorState::Capturing => palette.graphical_accent,
                    OperatorState::Idle | OperatorState::Paused => palette.primary,
                    OperatorState::Stopped
                    | OperatorState::Searching
                    | OperatorState::Claimed
                    | OperatorState::Error => palette.muted,
                };
                let (dot_rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 4.5, dot_color);
                ui.label(
                    egui::RichText::new(state.status_label())
                        .size(14.0)
                        .strong()
                        .color(palette.ink),
                );
            });

            let model_text = status
                .and_then(|s| s.model.as_deref())
                .map(sanitize_no_em_dash)
                .unwrap_or_else(|| "Not connected".to_string());
            ui.label(
                egui::RichText::new(format!("Model: {model_text}"))
                    .size(12.5)
                    .color(palette.muted),
            );

            let status_err = status.and_then(|s| s.error.as_deref());
            if state == OperatorState::Claimed || status_err.is_some() {
                ui.add_space(8.0);
                let msg = if state == OperatorState::Claimed {
                    viewfinder_message(OperatorState::Claimed, None, status_err).detail
                } else {
                    status_err.map(sanitize_no_em_dash).unwrap_or_default()
                };
                if !msg.is_empty() {
                    render_error_box(ui, palette, &msg);
                }
            }

            if should_show_macos_release_button(cfg!(target_os = "macos"), bridge_running, state) {
                ui.add_space(8.0);
                let release_label = if self.macos_release_in_flight {
                    "Releasing macOS Camera..."
                } else {
                    "Release macOS Camera"
                };
                if styled_button(
                    ui,
                    palette,
                    ButtonKind::Secondary,
                    !self.macos_release_in_flight,
                    release_label,
                    Some(egui::vec2(ui.available_width(), 34.0)),
                )
                .clicked()
                {
                    self.trigger_macos_release(ctx);
                }
            }

            if let Some(feedback) = self.macos_release_feedback.as_deref() {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(feedback)
                        .size(11.5)
                        .color(palette.muted),
                );
            }
        });

        ui.add_space(12.0);

        panel_card(ui, palette, |ui| {
            ui.label(
                egui::RichText::new("Preview & Capture")
                    .size(13.5)
                    .strong()
                    .color(palette.ink),
            );
            ui.add_space(8.0);

            let paused = self
                .runtime
                .as_ref()
                .is_some_and(BridgeRuntime::is_preview_paused);
            let pause_label = if paused {
                "Resume Preview"
            } else {
                "Pause Preview"
            };
            let capture_label = if self.capture_in_flight {
                "Capturing..."
            } else {
                "Test 18MP Capture"
            };

            let (toggle_pause, start_capture) = responsive_button_pair(
                ui,
                palette,
                pause_label,
                bridge_running,
                capture_label,
                bridge_running && !self.capture_in_flight,
                0.44,
            );

            if toggle_pause {
                if let Some(runtime) = self.runtime.as_mut() {
                    runtime.set_preview_paused(!paused);
                }
            }
            if start_capture {
                self.trigger_test_capture(ctx);
            }

            if let Some(err) = self.capture_error.as_deref() {
                ui.add_space(8.0);
                render_error_box(ui, palette, err);
            }

            ui.add_space(6.0);
            let shutter_suffix = if self.instant_shutter {
                " | Instant shutter"
            } else {
                ""
            };
            if self.save_to_disk {
                let active_folder = self.captures_dir.display().to_string();
                let summary = format!("Save folder: {active_folder}{shutter_suffix}");
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&summary)
                            .size(11.0)
                            .monospace()
                            .color(palette.muted),
                    )
                    .truncate(),
                )
                .on_hover_text(&summary);
            } else {
                let summary = format!("Storage: RAM only{shutter_suffix}");
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&summary)
                            .size(11.0)
                            .monospace()
                            .color(palette.muted),
                    )
                    .truncate(),
                )
                .on_hover_text(
                    "Photos stream directly from RAM to web-photobooth without writing files to disk.",
                );
            }

            if let Some(cap) = self.last_capture.as_ref() {
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(palette.canvas)
                    .stroke(egui::Stroke::new(1.0_f32, palette.border))
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if let Some(tex) = self.capture_thumb_texture.as_ref() {
                                ui.add(
                                    egui::Image::from_texture(tex)
                                        .max_size(egui::vec2(64.0, 48.0))
                                        .corner_radius(egui::CornerRadius::same(4)),
                                );
                            }
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new(&cap.filename)
                                        .size(12.5)
                                        .strong()
                                        .color(palette.ink),
                                );
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} x {} | {}",
                                        cap.width,
                                        cap.height,
                                        format_bytes_human(cap.bytes)
                                    ))
                                    .size(11.5)
                                    .color(palette.muted),
                                );
                                let folder = cap
                                    .path
                                    .as_deref()
                                    .and_then(|p| p.parent())
                                    .map(|p| p.display().to_string())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| {
                                        if cap.path.is_some() {
                                            "captures".to_string()
                                        } else {
                                            "RAM only (not saved)".to_string()
                                        }
                                    });
                                ui.label(
                                    egui::RichText::new(folder)
                                        .size(11.0)
                                        .monospace()
                                        .color(palette.muted),
                                );
                            });
                        });
                    });
            }
        });

        ui.add_space(12.0);

        panel_card(ui, palette, |ui| {
            ui.label(
                egui::RichText::new("Website Bridge")
                    .size(13.5)
                    .strong()
                    .color(palette.ink),
            );
            ui.add_space(6.0);

            let url = self
                .runtime
                .as_ref()
                .map(BridgeRuntime::bridge_url)
                .unwrap_or_else(|| DEFAULT_BRIDGE_URL.to_string());

            egui::Frame::new()
                .fill(palette.canvas)
                .stroke(egui::Stroke::new(1.0_f32, palette.border))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        egui::RichText::new(&url)
                            .size(12.5)
                            .monospace()
                            .color(palette.ink),
                    );
                });

            ui.add_space(8.0);

            let copied = self
                .copied_until
                .is_some_and(|until| Instant::now() < until);
            let copy_label = if copied { "Copied" } else { "Copy URL" };
            let (copy_clicked, open_clicked) = responsive_button_pair(
                ui,
                palette,
                copy_label,
                true,
                "Open prithalize.my.id",
                true,
                0.36,
            );

            if copy_clicked {
                ctx.copy_text(url.clone());
                self.copied_until = Some(Instant::now() + COPIED_FEEDBACK_DURATION);
            }
            if open_clicked {
                match open_external_url(WEBSITE_URL) {
                    Ok(()) => self.launcher_error = None,
                    Err(err) => self.launcher_error = Some(err),
                }
            }

            if let Some(err) = self.launcher_error.as_deref() {
                ui.add_space(8.0);
                render_error_box(ui, palette, err);
            }
        });
    }
}

impl DesktopApp {
    pub(crate) fn render_ui(&mut self, ctx: &egui::Context) {
        self.poll_background_updates(ctx);

        let palette = Palette::for_mode(self.theme);
        let status = self.runtime.as_ref().map(BridgeRuntime::status);
        let preview_paused = self
            .runtime
            .as_ref()
            .is_some_and(BridgeRuntime::is_preview_paused);
        let state = operator_state(
            self.runtime.is_some(),
            preview_paused,
            self.capture_in_flight,
            status.as_ref(),
        );
        let model = status.as_ref().and_then(|s| s.model.as_deref());
        let status_error = status.as_ref().and_then(|s| s.error.as_deref());
        let copy = viewfinder_message(state, model, status_error);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette.canvas)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                let avail = ui.available_size();
                if avail.x >= STACK_BREAKPOINT_WIDTH {
                    let gap = 16.0;
                    let rail_width =
                        (avail.x * RAIL_WIDTH_RATIO).clamp(RAIL_MIN_WIDTH, RAIL_MAX_WIDTH);
                    let vf_width = (avail.x - rail_width - gap).max(320.0);
                    let vf_height = avail.y.max(260.0);

                    ui.horizontal_top(|ui| {
                        self.render_viewfinder(
                            ui,
                            &palette,
                            state,
                            &copy,
                            egui::vec2(vf_width, vf_height),
                        );
                        ui.add_space(gap);
                        ui.allocate_ui_with_layout(
                            egui::vec2(rail_width, vf_height),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("control-rail-scroll")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        self.render_control_rail(
                                            ui,
                                            ctx,
                                            &palette,
                                            state,
                                            status.as_ref(),
                                            rail_width,
                                        );
                                    });
                            },
                        );
                    });
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("stacked-studio-scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let vf_width = ui.available_width().max(260.0);
                            let vf_height = (vf_width * 9.0 / 16.0).clamp(220.0, 340.0);
                            self.render_viewfinder(
                                ui,
                                &palette,
                                state,
                                &copy,
                                egui::vec2(vf_width, vf_height),
                            );
                            ui.add_space(14.0);
                            let rail_w = ui.available_width().max(260.0);
                            self.render_control_rail(
                                ui,
                                ctx,
                                &palette,
                                state,
                                status.as_ref(),
                                rail_w,
                            );
                        });
                }
            });

        self.render_active_modal(ctx, &palette);
    }

    fn render_active_modal(&mut self, ctx: &egui::Context, palette: &Palette) {
        if self.active_modal == ActiveModal::None {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.active_modal = ActiveModal::None;
            return;
        }

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("modal-backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter()
                    .rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_black_alpha(115));
            });

        let modal_w = (screen.width() - 40.0).clamp(320.0, 620.0);
        let modal_max_h = (screen.height() - 32.0).max(260.0);
        let mut close_requested = false;

        egui::Window::new(match self.active_modal {
            ActiveModal::Settings => "Settings",
            ActiveModal::Endpoints => "Bridge API Endpoints",
            ActiveModal::None => "",
        })
        .id(egui::Id::new("studio-active-modal"))
        .order(egui::Order::Foreground)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .min_width(modal_w)
        .max_width(modal_w)
        .default_height(modal_max_h)
        .max_height(modal_max_h)
        .frame(
            egui::Frame::new()
                .fill(palette.panel)
                .stroke(egui::Stroke::new(1.0_f32, palette.border))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(14)),
        )
        .show(ctx, |ui| match self.active_modal {
            ActiveModal::Settings => {
                close_requested = self.render_settings_modal_body(ui, ctx, palette);
            }
            ActiveModal::Endpoints => {
                close_requested = self.render_endpoints_modal_body(ui, ctx, palette, modal_max_h);
            }
            ActiveModal::None => {}
        });

        if close_requested {
            self.active_modal = ActiveModal::None;
        }
    }

    fn render_settings_modal_body(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        palette: &Palette,
    ) -> bool {
        let mut close = false;
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Settings")
                    .size(17.5)
                    .strong()
                    .color(palette.ink),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if styled_button(
                    ui,
                    palette,
                    ButtonKind::Secondary,
                    true,
                    "Close",
                    Some(egui::vec2(64.0, 28.0)),
                )
                .clicked()
                {
                    close = true;
                }
            });
        });

        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(
                "Choose how captured 18MP photos are handled. Changes apply immediately, even while the bridge is running.",
            )
            .size(12.5)
            .color(palette.muted),
        );

        ui.add_space(12.0);
        egui::Frame::new()
            .fill(palette.canvas)
            .stroke(egui::Stroke::new(1.0_f32, palette.border))
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let mut ram_only = !self.save_to_disk;
                let cb = ui.checkbox(
                    &mut ram_only,
                    egui::RichText::new("Do not save photos to folder (RAM only for web)")
                        .size(13.0)
                        .strong()
                        .color(palette.ink),
                );
                if cb.changed() {
                    if let Err(err) = self.apply_save_to_disk(!ram_only) {
                        self.settings_feedback = Some(Err(sanitize_no_em_dash(&err)));
                    }
                }
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(
                        "Recommended for web-photobooth: skips writing files to disk to keep this device responsive.",
                    )
                    .size(11.5)
                    .color(palette.muted),
                );

                ui.add_space(8.0);
                let mut instant = self.instant_shutter;
                let instant_cb = ui.checkbox(
                    &mut instant,
                    egui::RichText::new("Instant shutter (skip AF for MF / fixed booth)")
                        .size(13.0)
                        .strong()
                        .color(palette.ink),
                );
                if instant_cb.changed() {
                    if let Err(err) = self.apply_instant_shutter(instant) {
                        self.settings_feedback = Some(Err(sanitize_no_em_dash(&err)));
                    }
                }
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(
                        "Fires immediately without the 4 s autofocus fallback wait. Recommended when lens is on MF.",
                    )
                    .size(11.5)
                    .color(palette.muted),
                );
            });

        ui.add_space(12.0);
        ui.label(
            egui::RichText::new("Saved Photo Folder")
                .size(13.0)
                .strong()
                .color(if self.save_to_disk {
                    palette.ink
                } else {
                    palette.muted
                }),
        );
        ui.add_space(6.0);

        ui.add_enabled_ui(self.save_to_disk, |ui| {
            ui.horizontal(|ui| {
                let browse_w = 96.0_f32;
                let gap = 8.0_f32;
                let input_w = (ui.available_width() - browse_w - gap).max(160.0);
                let edit = egui::TextEdit::singleline(&mut self.folder_input)
                    .desired_width(input_w)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("Enter or browse for a folder path");
                ui.scope(|ui| {
                    ui.visuals_mut().extreme_bg_color = palette.canvas;
                    ui.visuals_mut().override_text_color = Some(palette.ink);
                    ui.visuals_mut().widgets.inactive.bg_stroke =
                        egui::Stroke::new(1.0_f32, palette.border);
                    ui.visuals_mut().widgets.hovered.bg_stroke =
                        egui::Stroke::new(1.0_f32, palette.focus_stroke);
                    ui.visuals_mut().selection.stroke =
                        egui::Stroke::new(1.5_f32, palette.focus_stroke);
                    ui.add(edit);
                });

                let browse_label = if self.folder_picker_in_flight {
                    "Picking..."
                } else {
                    "Browse..."
                };
                if styled_button(
                    ui,
                    palette,
                    ButtonKind::Secondary,
                    self.save_to_disk && !self.folder_picker_in_flight,
                    browse_label,
                    Some(egui::vec2(browse_w, 30.0)),
                )
                .clicked()
                {
                    self.start_folder_picker(ctx);
                }
            });
        });

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if styled_button(
                ui,
                palette,
                ButtonKind::PrimaryCta,
                self.save_to_disk,
                "Save Folder",
                Some(egui::vec2(116.0, 34.0)),
            )
            .clicked()
            {
                let input = self.folder_input.clone();
                if let Err(err) = self.apply_captures_folder(&input) {
                    self.settings_feedback = Some(Err(sanitize_no_em_dash(&err)));
                }
            }

            if styled_button(
                ui,
                palette,
                ButtonKind::Secondary,
                true,
                "Open Folder",
                Some(egui::vec2(104.0, 34.0)),
            )
            .clicked()
            {
                if let Err(err) = open_folder_in_file_manager(&self.captures_dir) {
                    self.settings_feedback = Some(Err(sanitize_no_em_dash(&err)));
                }
            }

            if styled_button(
                ui,
                palette,
                ButtonKind::Secondary,
                self.save_to_disk,
                "Reset Default",
                Some(egui::vec2(112.0, 34.0)),
            )
            .clicked()
            {
                let default_dir = default_captures_dir().display().to_string();
                if let Err(err) = self.apply_captures_folder(&default_dir) {
                    self.settings_feedback = Some(Err(sanitize_no_em_dash(&err)));
                }
            }
        });

        if let Some(feedback) = self.settings_feedback.as_ref() {
            ui.add_space(10.0);
            match feedback {
                Ok(msg) => {
                    egui::Frame::new()
                        .fill(palette.canvas)
                        .stroke(egui::Stroke::new(1.0_f32, palette.primary))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                egui::RichText::new(msg)
                                    .size(12.0)
                                    .color(palette.ink),
                            );
                        });
                }
                Err(err) => render_error_box(ui, palette, err),
            }
        }

        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(
                "Up to 50 newest capture-*.jpg files are kept automatically in the active folder.",
            )
            .size(11.5)
            .color(palette.muted),
        );

        close
    }

    fn render_endpoints_modal_body(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        palette: &Palette,
        modal_max_h: f32,
    ) -> bool {
        let mut close = false;
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Bridge API Endpoints")
                    .size(17.5)
                    .strong()
                    .color(palette.ink),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if styled_button(
                    ui,
                    palette,
                    ButtonKind::Secondary,
                    true,
                    "Close",
                    Some(egui::vec2(64.0, 28.0)),
                )
                .clicked()
                {
                    close = true;
                }
            });
        });

        let base_url = self
            .runtime
            .as_ref()
            .map(BridgeRuntime::bridge_url)
            .unwrap_or_else(|| DEFAULT_BRIDGE_URL.to_string());

        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(format!(
                "Base URL: {base_url} (local loopback only, ready for prithalize.my.id on this laptop)."
            ))
            .size(12.5)
            .color(palette.muted),
        );

        ui.add_space(6.0);
        let list_h = (modal_max_h - 88.0).max(160.0);
        egui::ScrollArea::vertical()
            .id_salt("endpoints-modal-scroll")
            .max_height(list_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (idx, ep) in API_ENDPOINTS.iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(5.0);
                    }
                    egui::Frame::new()
                        .fill(palette.canvas)
                        .stroke(egui::Stroke::new(1.0_f32, palette.border))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(9, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (badge_bg, badge_ink) = if ep.method == "POST" {
                                    (palette.accent, palette.accent_ink)
                                } else {
                                    (palette.primary, palette.primary_ink)
                                };
                                egui::Frame::new()
                                    .fill(badge_bg)
                                    .corner_radius(egui::CornerRadius::same(4))
                                    .inner_margin(egui::Margin::symmetric(6, 2))
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new(ep.method)
                                                .size(10.5)
                                                .strong()
                                                .monospace()
                                                .color(badge_ink),
                                        );
                                    });
                                ui.label(
                                    egui::RichText::new(ep.path)
                                        .size(12.5)
                                        .strong()
                                        .monospace()
                                        .color(palette.ink),
                                );
                                ui.label(
                                    egui::RichText::new(format!("({})", ep.response_type))
                                        .size(11.0)
                                        .color(palette.muted),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let is_copied = self
                                            .copied_endpoint
                                            .is_some_and(|(i, until)| i == idx && Instant::now() < until);
                                        let label = if is_copied { "Copied" } else { "Copy" };
                                        if styled_button(
                                            ui,
                                            palette,
                                            ButtonKind::Secondary,
                                            true,
                                            label,
                                            Some(egui::vec2(54.0, 22.0)),
                                        )
                                        .clicked()
                                        {
                                            ctx.copy_text(format!("{base_url}{}", ep.path));
                                            self.copied_endpoint =
                                                Some((idx, Instant::now() + COPIED_FEEDBACK_DURATION));
                                        }
                                    },
                                );
                            });
                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new(ep.description)
                                    .size(11.5)
                                    .color(palette.ink),
                            );
                        });
                }
            });

        close
    }
}

impl eframe::App for DesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.render_ui(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_bridge();
    }
}

fn upsert_rgba_texture(
    ctx: &egui::Context,
    slot: &mut Option<egui::TextureHandle>,
    name: &str,
    frame: &DecodedFrame,
) {
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [frame.width as usize, frame.height as usize],
        &frame.rgba,
    );
    if let Some(tex) = slot.as_mut() {
        tex.set(image, egui::TextureOptions::LINEAR);
    } else {
        *slot = Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR));
    }
}

fn button_pair_side_by_side_widths(avail_w: f32, left_ratio: f32) -> Option<(f32, f32)> {
    if avail_w < BUTTON_PAIR_SIDE_BY_SIDE_MIN_WIDTH {
        return None;
    }
    let left_w = (avail_w * left_ratio).clamp(92.0_f32, 168.0_f32);
    let right_w = (avail_w - left_w - BUTTON_PAIR_GAP).max(120.0_f32);
    if left_w + BUTTON_PAIR_GAP + right_w > avail_w + 0.5_f32 {
        return None;
    }
    Some((left_w, right_w))
}

fn responsive_button_pair(
    ui: &mut egui::Ui,
    palette: &Palette,
    left_label: &str,
    left_enabled: bool,
    right_label: &str,
    right_enabled: bool,
    left_ratio: f32,
) -> (bool, bool) {
    let avail_w = ui.available_width();
    let mut left_clicked = false;
    let mut right_clicked = false;

    if let Some((left_w, right_w)) = button_pair_side_by_side_widths(avail_w, left_ratio) {
        ui.horizontal(|ui| {
            if styled_button(
                ui,
                palette,
                ButtonKind::Secondary,
                left_enabled,
                left_label,
                Some(egui::vec2(left_w, 32.0)),
            )
            .clicked()
            {
                left_clicked = true;
            }
            if styled_button(
                ui,
                palette,
                ButtonKind::Secondary,
                right_enabled,
                right_label,
                Some(egui::vec2(right_w, 32.0)),
            )
            .clicked()
            {
                right_clicked = true;
            }
        });
    } else {
        if styled_button(
            ui,
            palette,
            ButtonKind::Secondary,
            left_enabled,
            left_label,
            Some(egui::vec2(avail_w, 32.0)),
        )
        .clicked()
        {
            left_clicked = true;
        }
        ui.add_space(6.0);
        if styled_button(
            ui,
            palette,
            ButtonKind::Secondary,
            right_enabled,
            right_label,
            Some(egui::vec2(avail_w, 32.0)),
        )
        .clicked()
        {
            right_clicked = true;
        }
    }

    (left_clicked, right_clicked)
}

fn panel_card(ui: &mut egui::Ui, palette: &Palette, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(palette.panel)
        .stroke(egui::Stroke::new(1.0_f32, palette.border))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

fn render_error_box(ui: &mut egui::Ui, palette: &Palette, message: &str) {
    egui::Frame::new()
        .fill(palette.error_bg)
        .stroke(egui::Stroke::new(1.0_f32, palette.error_border))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(sanitize_no_em_dash(message))
                    .size(12.0)
                    .color(palette.error_ink),
            );
        });
}

fn styled_button(
    ui: &mut egui::Ui,
    palette: &Palette,
    kind: ButtonKind,
    enabled: bool,
    label: &str,
    min_size: Option<egui::Vec2>,
) -> egui::Response {
    let (bg, bg_hover, ink, border, focus_stroke_color, radius) = match kind {
        ButtonKind::PrimaryCta => (
            palette.primary,
            palette.primary_hover,
            palette.primary_ink,
            palette.primary,
            palette.cta_focus_stroke,
            10,
        ),
        ButtonKind::AccentStopCta => (
            palette.accent,
            palette.accent_hover,
            palette.accent_ink,
            palette.accent,
            palette.focus_stroke,
            10,
        ),
        ButtonKind::Secondary => (
            palette.secondary_bg,
            palette.secondary_hover,
            palette.ink,
            palette.border,
            palette.focus_stroke,
            6,
        ),
    };

    let response = ui
        .scope(|ui| {
            let corner_radius = egui::CornerRadius::same(radius);
            ui.visuals_mut().selection.stroke = egui::Stroke::new(2.0_f32, focus_stroke_color);

            let widgets = &mut ui.visuals_mut().widgets;

            widgets.noninteractive.bg_fill = palette.secondary_bg;
            widgets.noninteractive.weak_bg_fill = palette.secondary_bg;
            widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, palette.border);
            widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, palette.muted);
            widgets.noninteractive.corner_radius = corner_radius;

            widgets.inactive.bg_fill = bg;
            widgets.inactive.weak_bg_fill = bg;
            widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, border);
            widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, ink);
            widgets.inactive.corner_radius = corner_radius;

            widgets.hovered.bg_fill = bg_hover;
            widgets.hovered.weak_bg_fill = bg_hover;
            widgets.hovered.bg_stroke = egui::Stroke::new(1.5_f32, focus_stroke_color);
            widgets.hovered.fg_stroke = egui::Stroke::new(1.5_f32, ink);
            widgets.hovered.corner_radius = corner_radius;

            widgets.active.bg_fill = bg_hover;
            widgets.active.weak_bg_fill = bg_hover;
            widgets.active.bg_stroke = egui::Stroke::new(2.0_f32, focus_stroke_color);
            widgets.active.fg_stroke = egui::Stroke::new(1.5_f32, ink);
            widgets.active.corner_radius = corner_radius;

            let text = egui::RichText::new(label).size(match kind {
                ButtonKind::PrimaryCta | ButtonKind::AccentStopCta => 14.0,
                ButtonKind::Secondary => 12.5,
            });
            let text = match kind {
                ButtonKind::PrimaryCta | ButtonKind::AccentStopCta => text.strong(),
                ButtonKind::Secondary => text,
            };

            let mut button = egui::Button::new(text).corner_radius(corner_radius);
            if let Some(size) = min_size {
                button = button.min_size(size);
            }
            ui.add_enabled(enabled, button)
        })
        .inner;

    if enabled && response.has_focus() {
        ui.painter().rect_stroke(
            response.rect.expand(2.0),
            egui::CornerRadius::same(radius.saturating_add(2)),
            egui::Stroke::new(2.0_f32, focus_stroke_color),
            egui::StrokeKind::Outside,
        );
    }

    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

fn icon_button(
    ui: &mut egui::Ui,
    palette: &Palette,
    icon: HeaderIcon,
    active: bool,
    tooltip: &str,
) -> egui::Response {
    let size = egui::vec2(30.0, 30.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let radius = egui::CornerRadius::same(6);

    let (fill, border, icon_color) = if active {
        (
            if response.hovered() {
                palette.primary_hover
            } else {
                palette.primary
            },
            palette.primary,
            palette.primary_ink,
        )
    } else if response.hovered() || response.is_pointer_button_down_on() {
        (palette.secondary_hover, palette.focus_stroke, palette.ink)
    } else {
        (palette.secondary_bg, palette.border, palette.ink)
    };

    let painter = ui.painter();
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(if response.hovered() { 1.5_f32 } else { 1.0_f32 }, border),
        egui::StrokeKind::Inside,
    );

    if response.has_focus() {
        let focus_color = if active {
            palette.cta_focus_stroke
        } else {
            palette.focus_stroke
        };
        painter.rect_stroke(
            rect.expand(2.0),
            egui::CornerRadius::same(8),
            egui::Stroke::new(2.0_f32, focus_color),
            egui::StrokeKind::Outside,
        );
    }

    match icon {
        HeaderIcon::SettingsGear => paint_gear_icon(painter, rect.center(), icon_color),
        HeaderIcon::EndpointsInfo => paint_info_icon(painter, rect.center(), icon_color),
    }

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
}

fn paint_gear_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.6_f32, color);
    painter.circle_stroke(center, 4.2, stroke);
    painter.circle_filled(center, 1.3, color);
    let teeth = 8;
    for i in 0..teeth {
        let angle = (i as f32) * std::f32::consts::TAU / (teeth as f32);
        let dir = egui::vec2(angle.cos(), angle.sin());
        let p0 = center + dir * 4.8;
        let p1 = center + dir * 7.2;
        painter.line_segment([p0, p1], stroke);
    }
}

fn paint_info_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.5_f32, color);
    painter.circle_stroke(center, 7.2, stroke);
    painter.circle_filled(center + egui::vec2(0.0, -3.5), 1.1, color);
    painter.line_segment(
        [
            center + egui::vec2(0.0, -0.8),
            center + egui::vec2(0.0, 4.0),
        ],
        egui::Stroke::new(1.7_f32, color),
    );
}

fn paint_corner_marks(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let len = 14.0;
    let stroke = egui::Stroke::new(1.5_f32, color);

    let tl = rect.left_top();
    painter.line_segment([tl, tl + egui::vec2(len, 0.0)], stroke);
    painter.line_segment([tl, tl + egui::vec2(0.0, len)], stroke);

    let tr = rect.right_top();
    painter.line_segment([tr, tr + egui::vec2(-len, 0.0)], stroke);
    painter.line_segment([tr, tr + egui::vec2(0.0, len)], stroke);

    let bl = rect.left_bottom();
    painter.line_segment([bl, bl + egui::vec2(len, 0.0)], stroke);
    painter.line_segment([bl, bl + egui::vec2(0.0, -len)], stroke);

    let br = rect.right_bottom();
    painter.line_segment([br, br + egui::vec2(-len, 0.0)], stroke);
    painter.line_segment([br, br + egui::vec2(0.0, -len)], stroke);
}

#[cfg(test)]
mod tests {
    use super::*;
    use camera_core::{CameraBackend, CameraError, CapturedImage};
    use std::fs;
    use std::io::Cursor;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::thread;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "prithalize-cam-desktop-test-{prefix}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct FakeCamera {
        model: String,
        jpeg: Vec<u8>,
        dropped: Arc<AtomicBool>,
    }

    impl CameraBackend for FakeCamera {
        fn model(&self) -> &str {
            &self.model
        }

        fn ping(&self) -> Result<(), CameraError> {
            Ok(())
        }

        fn start_live_view(&self) -> Result<(), CameraError> {
            Ok(())
        }

        fn stop_live_view(&self) {}

        fn live_view_frame(&self) -> Result<Vec<u8>, CameraError> {
            Ok(self.jpeg.clone())
        }

        fn capture_bytes(&self) -> Result<CapturedImage, CameraError> {
            Ok(CapturedImage {
                data: self.jpeg.clone(),
                width: 4,
                height: 3,
            })
        }
    }

    impl Drop for FakeCamera {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    fn sample_jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_fn(4, 3, |x, y| {
            image::Rgb([(x * 60) as u8, (y * 80) as u8, 128])
        });
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Jpeg)
            .expect("encode sample JPEG");
        bytes
    }

    #[test]
    fn viewfinder_message_covers_all_operator_states_without_em_dashes() {
        let states = [
            (OperatorState::Stopped, None, None, "Start Bridge"),
            (OperatorState::Searching, None, None, "USB"),
            (
                OperatorState::Idle,
                Some("Canon EOS 3000D"),
                None,
                "Canon EOS 3000D",
            ),
            (
                OperatorState::Live,
                Some("Canon EOS 3000D"),
                None,
                "Live View",
            ),
            (
                OperatorState::Paused,
                Some("Canon EOS 3000D"),
                None,
                "Resume Preview",
            ),
            (
                OperatorState::Capturing,
                Some("Canon EOS 3000D"),
                None,
                "18MP",
            ),
            (
                OperatorState::Claimed,
                None,
                Some("claimed by EOS Utility"),
                "EOS Utility",
            ),
            (
                OperatorState::Error,
                None,
                Some("PTP busy 0x2019 — retry"),
                "PTP busy",
            ),
        ];

        for (state, model, err, expected_fragment) in states {
            let copy = viewfinder_message(state, model, err);
            assert!(
                !copy.headline.is_empty(),
                "headline empty for state {state:?}"
            );
            assert!(!copy.detail.is_empty(), "detail empty for state {state:?}");
            assert!(
                !copy.headline.contains('\u{2014}'),
                "em dash in headline for {state:?}: {}",
                copy.headline
            );
            assert!(
                !copy.detail.contains('\u{2014}'),
                "em dash in detail for {state:?}: {}",
                copy.detail
            );
            let combined = format!("{} {}", copy.headline, copy.detail);
            assert!(
                combined.contains(expected_fragment),
                "state {state:?} copy missing '{expected_fragment}': {combined}"
            );
        }

        let claimed = viewfinder_message(OperatorState::Claimed, None, None);
        if cfg!(target_os = "macos") {
            assert!(claimed.detail.contains("Release macOS Camera"));
            assert!(claimed.detail.contains("EOS Utility"));
        } else {
            assert!(claimed.detail.contains("WPD"));
            assert!(claimed.detail.contains("EOS Utility"));
        }

        let macos_detail = viewfinder_claimed_detail("Access denied".to_string(), true);
        assert!(macos_detail.contains("Release macOS Camera"));
        assert!(macos_detail.contains("Photos"));
        assert!(!macos_detail.contains('\u{2014}'));

        let non_macos_detail = viewfinder_claimed_detail("Access denied".to_string(), false);
        assert!(non_macos_detail.contains("WPD"));
        assert!(!non_macos_detail.contains('\u{2014}'));
    }

    #[test]
    fn macos_release_button_visibility_and_completion_guards() {
        for state in [
            OperatorState::Stopped,
            OperatorState::Searching,
            OperatorState::Idle,
            OperatorState::Live,
            OperatorState::Capturing,
            OperatorState::Paused,
            OperatorState::Claimed,
            OperatorState::Error,
        ] {
            assert!(!should_show_macos_release_button(false, true, state));
            assert!(!should_show_macos_release_button(true, false, state));
            let expected_on_macos = matches!(state, OperatorState::Claimed | OperatorState::Error);
            assert_eq!(
                should_show_macos_release_button(true, true, state),
                expected_on_macos
            );
        }

        let dir = TempDir::new("macos-release-guard");
        let jpeg = sample_jpeg();
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_clone = Arc::clone(&dropped);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeCamera {
                model: "Canon EOS 3000D".to_string(),
                jpeg: jpeg.clone(),
                dropped: Arc::clone(&dropped_clone),
            }))
        });
        let runtime = BridgeRuntime::start(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            factory,
            dir.path.clone(),
            true,
            false,
            Duration::from_millis(0),
            Arc::new(|| {}),
        )
        .expect("bridge starts");

        let mut app = DesktopApp::new_stopped(ThemeMode::Light, dir.path.clone());
        app.runtime = Some(runtime);
        app.macos_release_generation = 2;
        app.macos_release_in_flight = true;

        app.apply_macos_release_completion(MacosReleaseCompletion {
            generation: 1,
            signaled: true,
        });
        assert!(app.macos_release_in_flight);
        assert!(app.macos_release_feedback.is_none());

        app.apply_macos_release_completion(MacosReleaseCompletion {
            generation: 2,
            signaled: true,
        });
        assert!(!app.macos_release_in_flight);
        let fb = app.macos_release_feedback.as_deref().unwrap();
        assert!(fb.contains("Released macOS camera daemons"));
        assert!(!fb.contains('\u{2014}'));

        app.stop_bridge();
        assert!(app.macos_release_feedback.is_none());
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn operator_state_maps_coordinator_statuses() {
        assert_eq!(
            operator_state(false, false, false, None),
            OperatorState::Stopped
        );
        assert_eq!(
            operator_state(true, false, true, None),
            OperatorState::Capturing
        );

        let searching = CoordinatorStatus {
            camera: CameraConnection::NotConnected,
            model: None,
            mode: None,
            error: None,
        };
        assert_eq!(
            operator_state(true, false, false, Some(&searching)),
            OperatorState::Searching
        );

        let claimed = CoordinatorStatus {
            camera: CameraConnection::Claimed,
            model: None,
            mode: None,
            error: Some("claimed".to_string()),
        };
        assert_eq!(
            operator_state(true, false, false, Some(&claimed)),
            OperatorState::Claimed
        );

        let live = CoordinatorStatus {
            camera: CameraConnection::Connected,
            model: Some("Canon EOS 3000D".to_string()),
            mode: Some(CameraMode::Live),
            error: None,
        };
        assert_eq!(
            operator_state(true, false, false, Some(&live)),
            OperatorState::Live
        );
        assert_eq!(
            operator_state(true, true, false, Some(&live)),
            OperatorState::Paused
        );
    }

    #[test]
    fn format_bytes_human_formats_kb_and_mb() {
        assert_eq!(format_bytes_human(512), "512 B");
        assert_eq!(format_bytes_human(1536), "1.5 KB");
        assert_eq!(format_bytes_human(5 * 1024 * 1024), "5.00 MB");
    }

    #[test]
    fn open_external_url_command_targets_current_platform() {
        let (program, args) = open_external_url_command(WEBSITE_URL);
        if cfg!(target_os = "macos") {
            assert_eq!(program, "open");
            assert_eq!(args, vec![WEBSITE_URL.to_string()]);
        } else if cfg!(target_os = "windows") {
            assert_eq!(program, "cmd");
            assert_eq!(
                args,
                vec![
                    "/C".to_string(),
                    "start".to_string(),
                    "".to_string(),
                    WEBSITE_URL.to_string()
                ]
            );
        } else {
            assert_eq!(program, "xdg-open");
            assert_eq!(args, vec![WEBSITE_URL.to_string()]);
        }
    }

    #[test]
    fn bridge_start_stop_lifecycle_with_fake_camera() {
        let dir = TempDir::new("lifecycle");
        let jpeg = sample_jpeg();
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_clone = Arc::clone(&dropped);
        let jpeg_clone = jpeg.clone();
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeCamera {
                model: "Canon EOS 3000D".to_string(),
                jpeg: jpeg_clone.clone(),
                dropped: Arc::clone(&dropped_clone),
            }))
        });

        let mut runtime = BridgeRuntime::start(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            factory,
            dir.path.clone(),
            true,
            false,
            Duration::from_millis(5),
            Arc::new(|| {}),
        )
        .expect("bridge runtime starts on ephemeral localhost port");

        assert!(runtime.addr().is_some());
        assert!(runtime.bridge_url().starts_with("http://127.0.0.1:"));

        let mut connected = false;
        for _ in 0..40 {
            if runtime.status().camera == CameraConnection::Connected {
                connected = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(connected, "coordinator did not reach Connected state");

        let mut decoded = None;
        for _ in 0..40 {
            if let Some(frame) = runtime.take_latest_frame() {
                decoded = Some(frame);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let decoded = decoded.expect("preview decoder must produce a decoded RGBA frame");
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 3);
        assert_eq!(decoded.rgba.len(), 4 * 3 * 4);

        runtime.set_preview_paused(true);
        assert!(runtime.is_preview_paused());
        runtime.set_preview_paused(false);
        assert!(!runtime.is_preview_paused());

        let captured = runtime
            .coordinator()
            .capture_blocking()
            .expect("capture_blocking succeeds through running coordinator");
        assert_eq!(captured.width, 4);
        assert_eq!(captured.height, 3);
        assert!(captured.path.as_ref().expect("saved path").exists());

        runtime.shutdown();
        assert!(
            dropped.load(Ordering::SeqCst),
            "stopping bridge must drop fake camera handle cleanly"
        );

        let occupied = TcpListener::bind("127.0.0.1:0").expect("bind occupied port");
        let occupied_addr = occupied.local_addr().expect("read occupied addr");
        let open_calls = Arc::new(AtomicUsize::new(0));
        let dropped_on_fail = Arc::new(AtomicBool::new(false));
        let open_calls_clone = Arc::clone(&open_calls);
        let dropped_fail_clone = Arc::clone(&dropped_on_fail);
        let fail_factory: CameraFactory = Arc::new(move || {
            open_calls_clone.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeCamera {
                model: "Canon EOS 3000D".to_string(),
                jpeg: jpeg.clone(),
                dropped: Arc::clone(&dropped_fail_clone),
            }))
        });

        let err = match BridgeRuntime::start(
            occupied_addr,
            fail_factory,
            dir.path.clone(),
            true,
            false,
            Duration::from_millis(5),
            Arc::new(|| {}),
        ) {
            Ok(_) => panic!("port-in-use bind must return Err"),
            Err(err) => err,
        };
        assert!(!err.is_empty());
        assert!(!err.contains('\u{2014}'));
        assert_eq!(
            open_calls.load(Ordering::SeqCst),
            0,
            "port-in-use bind failure must not probe or open the camera"
        );
        assert!(!dropped_on_fail.load(Ordering::SeqCst));
    }

    #[test]
    fn responsive_button_pair_stacks_at_default_rail_and_goes_side_by_side_when_wide() {
        assert!(button_pair_side_by_side_widths(273.0_f32, 0.44_f32).is_none());
        assert!(button_pair_side_by_side_widths(273.0_f32, 0.36_f32).is_none());
        assert!(button_pair_side_by_side_widths(316.0_f32, 0.44_f32).is_none());

        for &(avail_w, ratio) in &[
            (360.0_f32, 0.44_f32),
            (360.0_f32, 0.36_f32),
            (624.0_f32, 0.44_f32),
            (624.0_f32, 0.36_f32),
        ] {
            let (left_w, right_w) = button_pair_side_by_side_widths(avail_w, ratio)
                .expect("wide layout should render secondary button pair side-by-side");
            assert!(left_w >= 92.0_f32);
            assert!(right_w >= 120.0_f32);
            assert!(
                left_w + BUTTON_PAIR_GAP + right_w <= avail_w + 0.01_f32,
                "button pair ({left_w} + {BUTTON_PAIR_GAP} + {right_w}) exceeds avail_w {avail_w}"
            );
        }
    }

    struct DelayedCaptureCamera {
        model: String,
        jpeg: Vec<u8>,
        capture_started: Arc<AtomicBool>,
        delay: Duration,
    }

    impl CameraBackend for DelayedCaptureCamera {
        fn model(&self) -> &str {
            &self.model
        }

        fn ping(&self) -> Result<(), CameraError> {
            Ok(())
        }

        fn start_live_view(&self) -> Result<(), CameraError> {
            Ok(())
        }

        fn stop_live_view(&self) {}

        fn live_view_frame(&self) -> Result<Vec<u8>, CameraError> {
            Ok(self.jpeg.clone())
        }

        fn capture_bytes(&self) -> Result<CapturedImage, CameraError> {
            self.capture_started.store(true, Ordering::SeqCst);
            thread::sleep(self.delay);
            Err(CameraError::Ptp(0x2019))
        }
    }

    #[test]
    fn stop_bridge_clears_in_flight_capture_and_ignores_stale_results() {
        let dir = TempDir::new("stop-in-flight");
        let jpeg = sample_jpeg();
        let capture_started = Arc::new(AtomicBool::new(false));
        let started_clone = Arc::clone(&capture_started);
        let jpeg_clone = jpeg.clone();
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(DelayedCaptureCamera {
                model: "Canon EOS 3000D".to_string(),
                jpeg: jpeg_clone.clone(),
                capture_started: Arc::clone(&started_clone),
                delay: Duration::from_millis(40),
            }))
        });

        let runtime = BridgeRuntime::start(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            factory,
            dir.path.clone(),
            true,
            false,
            Duration::from_millis(5),
            Arc::new(|| {}),
        )
        .expect("bridge starts for in-flight capture test");

        let mut connected = false;
        for _ in 0..40 {
            if runtime.status().camera == CameraConnection::Connected {
                connected = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(connected, "coordinator did not reach Connected state");

        let mut app = DesktopApp::new_stopped(ThemeMode::Light, dir.path.clone());
        app.runtime = Some(runtime);
        app.start_capture_with_repaint(Arc::new(|| {}));
        let gen1 = app.capture_generation;
        assert!(app.capture_in_flight);
        assert!(app.capture_rx.is_some());

        for _ in 0..40 {
            if capture_started.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(capture_started.load(Ordering::SeqCst));

        app.stop_bridge();
        assert!(app.runtime.is_none());
        assert!(!app.capture_in_flight);
        assert!(app.capture_rx.is_none());
        assert!(app.capture_error.is_none());
        assert!(app.capture_generation > gen1);

        thread::sleep(Duration::from_millis(50));
        assert!(app.poll_capture_channel().is_none());
        assert!(app.capture_error.is_none());
        assert!(app.last_capture.is_none());

        let stale_err = app.apply_capture_completion(CaptureCompletion {
            generation: gen1,
            result: Err("spurious late error".to_string()),
        });
        assert!(stale_err.is_none());
        assert!(app.capture_error.is_none());

        let dropped2 = Arc::new(AtomicBool::new(false));
        let dropped2_clone = Arc::clone(&dropped2);
        let factory2: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeCamera {
                model: "Canon EOS 3000D".to_string(),
                jpeg: jpeg.clone(),
                dropped: Arc::clone(&dropped2_clone),
            }))
        });
        let runtime2 = BridgeRuntime::start(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            factory2,
            dir.path.clone(),
            true,
            false,
            Duration::from_millis(5),
            Arc::new(|| {}),
        )
        .expect("restarted bridge starts cleanly");
        app.runtime = Some(runtime2);
        app.capture_generation = app.capture_generation.wrapping_add(1);
        app.capture_in_flight = true;

        let stale_during_new_session = app.apply_capture_completion(CaptureCompletion {
            generation: gen1,
            result: Err("late error from prior bridge session".to_string()),
        });
        assert!(stale_during_new_session.is_none());
        assert!(app.capture_error.is_none());
        assert!(app.capture_in_flight);

        let stale_ok = app.apply_capture_completion(CaptureCompletion {
            generation: gen1,
            result: Ok(CompletedCapture {
                info: LastCaptureInfo {
                    filename: "capture-stale.jpg".to_string(),
                    path: Some(dir.path.join("capture-stale.jpg")),
                    width: 4,
                    height: 3,
                    bytes: 128,
                },
                thumbnail: None,
            }),
        });
        assert!(stale_ok.is_none());
        assert!(app.last_capture.is_none());

        app.stop_bridge();
        assert!(!app.capture_in_flight);
        assert!(dropped2.load(Ordering::SeqCst));
    }

    fn collect_text_rects(shape: &egui::epaint::Shape, out: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::epaint::Shape::Text(text_shape) => {
                out.push((
                    text_shape.galley.job.text.clone(),
                    text_shape.visual_bounding_rect(),
                ));
            }
            egui::epaint::Shape::Vec(shapes) => {
                for s in shapes {
                    collect_text_rects(s, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn default_window_layout_places_start_bridge_and_all_sections_inside_viewport() {
        let dir = TempDir::new("layout-check");
        let mut app = DesktopApp::new_stopped(ThemeMode::Light, dir.path.clone());
        let ctx = egui::Context::default();
        apply_theme(&ctx, ThemeMode::Light);

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 600.0));
        let mut raw_input = egui::RawInput::default();
        raw_input.screen_rect = Some(screen);

        // Run two frames so egui layout settles (first frame sizes ScrollArea).
        let _ = ctx.run(raw_input.clone(), |ctx| app.render_ui(ctx));
        let output = ctx.run(raw_input, |ctx| app.render_ui(ctx));

        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect_text_rects(&clipped.shape, &mut texts);
        }

        let find = |needle: &str| -> egui::Rect {
            texts
                .iter()
                .find(|(txt, _)| txt == needle)
                .map(|(_, rect)| *rect)
                .unwrap_or_else(|| {
                    panic!(
                        "missing text {needle:?}; saw: {:?}",
                        texts.iter().map(|(t, r)| (t.as_str(), *r)).collect::<Vec<_>>()
                    )
                })
        };

        let header = find("Prithalize Cam");
        let start_btn = find("Start Bridge");
        let camera_hdr = find("Camera");
        let preview_hdr = find("Preview & Capture");
        let bridge_hdr = find("Website Bridge");
        let copy_btn = find("Copy URL");
        let open_btn = find("Open prithalize.my.id");

        for (name, rect) in [
            ("Prithalize Cam", header),
            ("Start Bridge", start_btn),
            ("Camera", camera_hdr),
            ("Preview & Capture", preview_hdr),
            ("Website Bridge", bridge_hdr),
            ("Copy URL", copy_btn),
            ("Open prithalize.my.id", open_btn),
        ] {
            assert!(
                rect.min.x >= 0.0 && rect.max.x <= screen.max.x,
                "{name} horizontally out of 960px viewport: {rect:?}"
            );
            assert!(
                rect.min.y >= 0.0 && rect.max.y <= screen.max.y,
                "{name} vertically out of 600px viewport: {rect:?}"
            );
        }

        assert!(
            header.max.y < start_btn.min.y,
            "Start Bridge must sit below header: header={header:?} start={start_btn:?}"
        );
        assert!(
            start_btn.max.y < camera_hdr.min.y,
            "Camera section must sit below Start Bridge: start={start_btn:?} camera={camera_hdr:?}"
        );
        assert!(
            camera_hdr.max.y < preview_hdr.min.y,
            "Preview & Capture must sit below Camera: camera={camera_hdr:?} preview={preview_hdr:?}"
        );
        assert!(
            preview_hdr.max.y < bridge_hdr.min.y,
            "Website Bridge must sit below Preview & Capture: preview={preview_hdr:?} bridge={bridge_hdr:?}"
        );
    }

    #[test]
    fn settings_apply_folder_updates_running_bridge_and_persists() {
        let dir_initial = TempDir::new("settings-initial");
        let dir_custom = TempDir::new("settings-custom");
        let cfg_dir = TempDir::new("settings-cfg");
        let cfg_path = cfg_dir.path.join("settings.json");

        let jpeg = sample_jpeg();
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_clone = Arc::clone(&dropped);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeCamera {
                model: "Canon EOS 3000D".to_string(),
                jpeg: jpeg.clone(),
                dropped: Arc::clone(&dropped_clone),
            }))
        });

        let runtime = BridgeRuntime::start(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            factory,
            dir_initial.path.clone(),
            true,
            false,
            Duration::from_millis(0),
            Arc::new(|| {}),
        )
        .expect("bridge starts");

        let mut app = DesktopApp::new_with_config(
            ThemeMode::Light,
            dir_initial.path.clone(),
            true,
            false,
            Some(cfg_path.clone()),
        );
        app.runtime = Some(runtime);

        assert!(app.apply_captures_folder("   ").is_err());

        let custom_str = dir_custom.path.display().to_string();
        app.apply_captures_folder(&custom_str)
            .expect("custom folder applies cleanly");
        assert_eq!(app.captures_dir, dir_custom.path);
        assert_eq!(
            app.runtime.as_ref().unwrap().coordinator().captures_dir(),
            dir_custom.path
        );
        let loaded = load_settings_from(&cfg_path);
        assert_eq!(loaded.captures_dir, Some(dir_custom.path.clone()));
        assert!(loaded.save_to_disk);
        assert!(!loaded.instant_shutter);

        app.apply_save_to_disk(false)
            .expect("disabling save_to_disk persists and updates live bridge");
        assert!(!app.save_to_disk);
        assert!(!app.runtime.as_ref().unwrap().coordinator().save_to_disk());

        app.apply_instant_shutter(true)
            .expect("enabling instant_shutter persists and updates live bridge");
        assert!(app.instant_shutter);
        assert!(app.runtime.as_ref().unwrap().coordinator().instant_shutter());
        let loaded_ram = load_settings_from(&cfg_path);
        assert!(!loaded_ram.save_to_disk);
        assert!(loaded_ram.instant_shutter);
        assert_eq!(loaded_ram.captures_dir, Some(dir_custom.path.clone()));

        let ram_shot = app
            .runtime
            .as_ref()
            .unwrap()
            .coordinator()
            .capture_blocking()
            .expect("ram-only capture succeeds");
        assert!(ram_shot.path.is_none());
        assert_eq!(fs::read_dir(&dir_custom.path).unwrap().count(), 0);

        app.stop_bridge();
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn settings_and_endpoints_modals_render_in_viewport_and_close_on_escape() {
        let dir = TempDir::new("modals-layout");
        let mut app = DesktopApp::new_stopped(ThemeMode::Dark, dir.path.clone());
        let ctx = egui::Context::default();
        apply_theme(&ctx, ThemeMode::Dark);

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 600.0));
        let mut raw_input = egui::RawInput::default();
        raw_input.screen_rect = Some(screen);

        // 1. Settings modal
        app.active_modal = ActiveModal::Settings;
        let _ = ctx.run(raw_input.clone(), |ctx| app.render_ui(ctx));
        let out_settings = ctx.run(raw_input.clone(), |ctx| app.render_ui(ctx));
        let mut settings_texts = Vec::new();
        for clipped in &out_settings.shapes {
            collect_text_rects(&clipped.shape, &mut settings_texts);
        }
        for required in [
            "Settings",
            "Do not save photos to folder (RAM only for web)",
            "Instant shutter (skip AF for MF / fixed booth)",
            "Saved Photo Folder",
            "Browse...",
            "Save Folder",
            "Open Folder",
            "Reset Default",
            "Close",
        ] {
            let rect = settings_texts
                .iter()
                .find(|(t, _)| t == required)
                .map(|(_, r)| *r)
                .unwrap_or_else(|| panic!("missing Settings label {required:?}"));
            assert!(
                rect.min.x >= 0.0 && rect.max.x <= screen.max.x && rect.min.y >= 0.0 && rect.max.y <= screen.max.y,
                "Settings label {required:?} out of bounds: {rect:?}"
            );
        }
        for (txt, _) in &settings_texts {
            assert!(!txt.contains('\u{2014}'), "em dash in Settings UI: {txt:?}");
        }

        // Escape closes Settings modal
        let mut esc_input = raw_input.clone();
        esc_input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let _ = ctx.run(esc_input.clone(), |ctx| app.render_ui(ctx));
        assert_eq!(app.active_modal, ActiveModal::None);

        // 2. Bridge API Endpoints modal
        app.active_modal = ActiveModal::Endpoints;
        let _ = ctx.run(raw_input.clone(), |ctx| app.render_ui(ctx));
        let out_ep = ctx.run(raw_input.clone(), |ctx| app.render_ui(ctx));
        let mut ep_texts = Vec::new();
        for clipped in &out_ep.shapes {
            collect_text_rects(&clipped.shape, &mut ep_texts);
        }
        for required in [
            "Bridge API Endpoints",
            "/status",
            "/live",
            "/preview.jpg",
            "/capture",
            "/capture.jpg",
            "/captures/:filename",
            "Close",
        ] {
            let rect = ep_texts
                .iter()
                .find(|(t, _)| t == required)
                .map(|(_, r)| *r)
                .unwrap_or_else(|| panic!("missing Endpoints label {required:?}"));
            assert!(
                rect.min.x >= 0.0 && rect.max.x <= screen.max.x && rect.min.y >= 0.0 && rect.max.y <= screen.max.y,
                "Endpoints label {required:?} out of bounds: {rect:?}"
            );
        }
        for (txt, _) in &ep_texts {
            assert!(!txt.contains('\u{2014}'), "em dash in Endpoints UI: {txt:?}");
        }

        // Escape closes Endpoints modal
        let _ = ctx.run(esc_input, |ctx| app.render_ui(ctx));
        assert_eq!(app.active_modal, ActiveModal::None);
    }
}
