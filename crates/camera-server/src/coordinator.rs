//! Single-worker camera coordinator and Live View frame hub.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use camera_core::{Camera, CameraBackend, CameraError, CapturedImage};
use serde::Serialize;
use tokio::sync::{oneshot, watch};

const MAX_RETAINED_CAPTURES: usize = 50;
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(100);
const HOT_PLUG_PROBE_INTERVAL: Duration = Duration::from_millis(1500);
const LIVE_RECONNECT_ATTEMPTS: usize = 6;
const LIVE_RECONNECT_BACKOFF: Duration = Duration::from_millis(250);
const SHUTDOWN_SLEEP_SLICE: Duration = Duration::from_millis(25);
const CMD_CHANNEL_CAPACITY: usize = 16;

/// Factory function used by [`CameraCoordinator`] to open a camera backend.
pub type CameraFactory =
    Arc<dyn Fn() -> Result<Box<dyn CameraBackend>, CameraError> + Send + Sync>;

/// Production camera factory opening the USB-attached Canon camera via `Camera::open()`.
pub fn default_camera_factory() -> CameraFactory {
    Arc::new(|| Camera::open().map(|camera| Box::new(camera) as Box<dyn CameraBackend>))
}

/// High-level USB connection state reported by [`CoordinatorStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraConnection {
    Connected,
    NotConnected,
    Claimed,
}

/// Coordinator activity mode when a camera is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraMode {
    Idle,
    Live,
    Capturing,
}

/// Snapshot of the coordinator's current camera state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorStatus {
    pub camera: CameraConnection,
    pub model: Option<String>,
    pub mode: Option<CameraMode>,
    pub error: Option<String>,
}

/// Latest Live View JPEG frame published by the coordinator worker.
#[derive(Debug, Clone)]
pub struct LiveFrame {
    pub seq: u64,
    pub jpeg: Arc<Vec<u8>>,
}

struct FrameHubState {
    latest: Option<LiveFrame>,
    closed: bool,
}

struct FrameHub {
    state: Mutex<FrameHubState>,
    cv: Condvar,
}

impl FrameHub {
    fn new() -> Self {
        Self {
            state: Mutex::new(FrameHubState {
                latest: None,
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn publish(&self, frame: LiveFrame) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.latest = Some(frame);
        self.cv.notify_all();
    }

    fn latest(&self) -> Option<LiveFrame> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest
            .clone()
    }

    fn clear(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.latest = None;
    }

    fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        self.cv.notify_all();
    }
}

/// Subscription handle keeping Live View active while held.
pub struct LiveSubscription {
    receiver: watch::Receiver<Option<LiveFrame>>,
    hub: Arc<FrameHub>,
    last_seq: u64,
    live_subscribers: Arc<AtomicUsize>,
    cmd_tx: Arc<Mutex<mpsc::SyncSender<Cmd>>>,
    wake_pending: Arc<AtomicBool>,
}

impl LiveSubscription {
    /// Async `watch` receiver for HTTP `/live` streaming.
    pub fn receiver(&mut self) -> &mut watch::Receiver<Option<LiveFrame>> {
        &mut self.receiver
    }

    /// Blocking wait for the next newer [`LiveFrame`] (tracking `seq`), returning
    /// `None` on timeout or coordinator shutdown.
    pub fn recv_blocking(&mut self, timeout: Duration) -> Option<LiveFrame> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.hub.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if guard.closed {
                return None;
            }
            if let Some(frame) = &guard.latest {
                if frame.seq > self.last_seq {
                    self.last_seq = frame.seq;
                    return Some(frame.clone());
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (next_guard, wait_res) = self
                .hub
                .cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if wait_res.timed_out() {
                if guard.closed {
                    return None;
                }
                if let Some(frame) = &guard.latest {
                    if frame.seq > self.last_seq {
                        self.last_seq = frame.seq;
                        return Some(frame.clone());
                    }
                }
                return None;
            }
        }
    }
}

impl Drop for LiveSubscription {
    fn drop(&mut self) {
        if self.live_subscribers.fetch_sub(1, Ordering::SeqCst) == 1 {
            request_wake(&self.cmd_tx, &self.wake_pending);
        }
    }
}

/// Metadata and JPEG payload for a captured still photo (optionally written to disk).
#[derive(Debug, Clone)]
pub struct StoredCapture {
    pub id: String,
    pub filename: String,
    pub path: Option<PathBuf>,
    pub jpeg: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

/// Errors returned by capture and preview operations.
#[derive(Debug)]
pub enum CaptureError {
    Busy,
    Camera(CameraError),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Busy => write!(f, "a capture is already in progress"),
            CaptureError::Camera(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for CaptureError {}

impl From<CameraError> for CaptureError {
    fn from(err: CameraError) -> Self {
        CaptureError::Camera(err)
    }
}

/// RAII token keeping `capturing` true for the entire lifetime of a queued or active capture.
struct CaptureToken(Arc<AtomicBool>);

impl Drop for CaptureToken {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

enum Cmd {
    Probe {
        reply: oneshot::Sender<CoordinatorStatus>,
    },
    SinglePreview {
        reply: oneshot::Sender<Result<Arc<Vec<u8>>, CaptureError>>,
    },
    Capture {
        reply: oneshot::Sender<Result<StoredCapture, CaptureError>>,
        _token: CaptureToken,
    },
    Wake,
    Shutdown,
}

fn clone_sender(cmd_tx: &Mutex<mpsc::SyncSender<Cmd>>) -> mpsc::SyncSender<Cmd> {
    cmd_tx.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn request_wake(cmd_tx: &Mutex<mpsc::SyncSender<Cmd>>, wake_pending: &AtomicBool) {
    if !wake_pending.swap(true, Ordering::SeqCst) {
        let sender = clone_sender(cmd_tx);
        if sender.try_send(Cmd::Wake).is_err() {
            wake_pending.store(false, Ordering::SeqCst);
        }
    }
}

/// Owns a single background camera worker thread shared by the HTTP bridge and desktop UI.
pub struct CameraCoordinator {
    captures_dir: Arc<RwLock<PathBuf>>,
    save_to_disk: Arc<AtomicBool>,
    instant_shutter: Arc<AtomicBool>,
    capturing: Arc<AtomicBool>,
    live_subscribers: Arc<AtomicUsize>,
    shutdown_requested: Arc<AtomicBool>,
    status_rx: watch::Receiver<CoordinatorStatus>,
    frame_rx: watch::Receiver<Option<LiveFrame>>,
    frame_hub: Arc<FrameHub>,
    cmd_tx: Arc<Mutex<mpsc::SyncSender<Cmd>>>,
    wake_pending: Arc<AtomicBool>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl CameraCoordinator {
    /// Start the coordinator worker thread using `factory`, writing stills into `captures_dir`
    /// and sleeping `mirror_settle` after stopping Live View before firing the shutter.
    pub fn start(
        factory: CameraFactory,
        captures_dir: PathBuf,
        mirror_settle: Duration,
    ) -> Self {
        let initial_status = CoordinatorStatus {
            camera: CameraConnection::NotConnected,
            model: None,
            mode: None,
            error: None,
        };
        let (status_tx, status_rx) = watch::channel(initial_status);
        let (frame_tx, frame_rx) = watch::channel(None);
        let frame_hub = Arc::new(FrameHub::new());
        let capturing = Arc::new(AtomicBool::new(false));
        let live_subscribers = Arc::new(AtomicUsize::new(0));
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let wake_pending = Arc::new(AtomicBool::new(false));
        let captures_dir = Arc::new(RwLock::new(captures_dir));
        let save_to_disk = Arc::new(AtomicBool::new(true));
        let instant_shutter = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::sync_channel(CMD_CHANNEL_CAPACITY);

        let worker_state = WorkerState {
            factory,
            captures_dir: Arc::clone(&captures_dir),
            save_to_disk: Arc::clone(&save_to_disk),
            instant_shutter: Arc::clone(&instant_shutter),
            mirror_settle,
            live_subscribers: Arc::clone(&live_subscribers),
            shutdown_requested: Arc::clone(&shutdown_requested),
            wake_pending: Arc::clone(&wake_pending),
            status_tx,
            frame_tx,
            frame_hub: Arc::clone(&frame_hub),
            camera: None,
            live_active: false,
            frame_seq: 0,
            capture_seq: 0,
            last_probe: Instant::now(),
            disconnected_kind: CameraConnection::NotConnected,
            last_error: None,
        };

        let handle = std::thread::Builder::new()
            .name("camera-coordinator".to_string())
            .spawn(move || run_worker(worker_state, cmd_rx))
            .expect("failed to spawn camera-coordinator worker thread");

        Self {
            captures_dir,
            save_to_disk,
            instant_shutter,
            capturing,
            live_subscribers,
            shutdown_requested,
            status_rx,
            frame_rx,
            frame_hub,
            cmd_tx: Arc::new(Mutex::new(cmd_tx)),
            wake_pending,
            worker: Mutex::new(Some(handle)),
        }
    }

    /// Directory where captured JPEGs are stored.
    pub fn captures_dir(&self) -> PathBuf {
        self.captures_dir
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Update the directory where future captures are written and served from.
    /// Safe to call while the bridge and Live View are running.
    pub fn set_captures_dir(&self, dir: PathBuf) {
        let mut guard = self
            .captures_dir
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = dir;
    }

    /// Whether captured photos are written to `captures_dir` (`false` = RAM-only).
    pub fn save_to_disk(&self) -> bool {
        self.save_to_disk.load(Ordering::SeqCst)
    }

    /// Toggle whether future captures are written to `captures_dir` or kept in memory only.
    /// Safe to call while the bridge and Live View are running.
    pub fn set_save_to_disk(&self, enabled: bool) {
        self.save_to_disk.store(enabled, Ordering::SeqCst);
    }

    /// Whether captures skip AF lock and fire immediately with non-AF release (`param2 = 1`).
    pub fn instant_shutter(&self) -> bool {
        self.instant_shutter.load(Ordering::SeqCst)
    }

    /// Toggle instant non-AF shutter release for future captures.
    /// Safe to call while the bridge and Live View are running.
    pub fn set_instant_shutter(&self, enabled: bool) {
        self.instant_shutter.store(enabled, Ordering::SeqCst);
    }

    /// Cheap lock-free read of the latest published [`CoordinatorStatus`].
    pub fn status_snapshot(&self) -> CoordinatorStatus {
        self.status_rx.borrow().clone()
    }

    /// Subscribe to status updates.
    pub fn status_receiver(&self) -> watch::Receiver<CoordinatorStatus> {
        self.status_rx.clone()
    }

    /// Return current snapshot immediately if streaming; otherwise actively probe the camera.
    pub async fn probe_status(&self) -> CoordinatorStatus {
        if self.live_subscribers.load(Ordering::SeqCst) > 0
            || self.capturing.load(Ordering::SeqCst)
            || self.shutdown_requested.load(Ordering::SeqCst)
        {
            return self.status_snapshot();
        }
        let (tx, rx) = oneshot::channel();
        if self.send_async(Cmd::Probe { reply: tx }).await.is_err() {
            return self.status_snapshot();
        }
        rx.await.unwrap_or_else(|_| self.status_snapshot())
    }

    /// Blocking probe for non-Tokio callers (wakes live reconnect or probes idle immediately).
    pub fn probe_status_blocking(&self) -> CoordinatorStatus {
        if self.capturing.load(Ordering::SeqCst)
            || self.shutdown_requested.load(Ordering::SeqCst)
        {
            return self.status_snapshot();
        }
        if self.live_subscribers.load(Ordering::SeqCst) > 0 {
            request_wake(&self.cmd_tx, &self.wake_pending);
            return self.status_snapshot();
        }
        let (tx, rx) = oneshot::channel();
        let sender = clone_sender(&self.cmd_tx);
        if sender.send(Cmd::Probe { reply: tx }).is_err() {
            return self.status_snapshot();
        }
        rx.blocking_recv().unwrap_or_else(|_| self.status_snapshot())
    }

    /// Subscribe to the shared Live View stream.
    pub fn subscribe_live(&self) -> LiveSubscription {
        if self.live_subscribers.fetch_add(1, Ordering::SeqCst) == 0 {
            self.frame_hub.clear();
        }
        request_wake(&self.cmd_tx, &self.wake_pending);
        LiveSubscription {
            receiver: self.frame_rx.clone(),
            hub: Arc::clone(&self.frame_hub),
            last_seq: 0,
            live_subscribers: Arc::clone(&self.live_subscribers),
            cmd_tx: Arc::clone(&self.cmd_tx),
            wake_pending: Arc::clone(&self.wake_pending),
        }
    }

    /// Return the latest Live View frame if streaming, or fetch a single frame when idle.
    pub async fn preview_frame(&self) -> Result<Arc<Vec<u8>>, CaptureError> {
        if self.capturing.load(Ordering::SeqCst) {
            return Err(CaptureError::Busy);
        }
        if self.live_subscribers.load(Ordering::SeqCst) > 0
            && self.status_snapshot().camera == CameraConnection::Connected
        {
            if let Some(frame) = self.frame_hub.latest() {
                return Ok(frame.jpeg);
            }
        }
        if self.shutdown_requested.load(Ordering::SeqCst) {
            return Err(CaptureError::Camera(CameraError::NotFound));
        }
        let (tx, rx) = oneshot::channel();
        if self
            .send_async(Cmd::SinglePreview { reply: tx })
            .await
            .is_err()
        {
            return Err(CaptureError::Camera(CameraError::NotFound));
        }
        rx.await
            .unwrap_or_else(|_| Err(CaptureError::Camera(CameraError::NotFound)))
    }

    /// Trigger a single capture asynchronously, pausing and resuming Live View if active.
    pub async fn capture(&self) -> Result<StoredCapture, CaptureError> {
        let (rx, cmd) = self.prepare_capture()?;
        if self.send_async(cmd).await.is_err() {
            return Err(CaptureError::Camera(CameraError::NotFound));
        }
        rx.await
            .unwrap_or_else(|_| Err(CaptureError::Camera(CameraError::NotFound)))
    }

    /// Blocking counterpart of [`Self::capture`] for non-Tokio callers such as `camera-desktop`.
    pub fn capture_blocking(&self) -> Result<StoredCapture, CaptureError> {
        let (rx, cmd) = self.prepare_capture()?;
        let sender = clone_sender(&self.cmd_tx);
        if sender.send(cmd).is_err() {
            return Err(CaptureError::Camera(CameraError::NotFound));
        }
        rx.blocking_recv()
            .unwrap_or_else(|_| Err(CaptureError::Camera(CameraError::NotFound)))
    }

    /// Stop the worker thread and drop the underlying camera handle cleanly (idempotent).
    pub fn shutdown(&self) {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        let Some(handle) = guard.take() else {
            return;
        };
        self.shutdown_requested.store(true, Ordering::SeqCst);
        self.frame_hub.close();
        let sender = clone_sender(&self.cmd_tx);
        let _ = sender.try_send(Cmd::Shutdown);
        let _ = handle.join();
    }

    fn prepare_capture(
        &self,
    ) -> Result<(oneshot::Receiver<Result<StoredCapture, CaptureError>>, Cmd), CaptureError> {
        if self
            .capturing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(CaptureError::Busy);
        }
        let token = CaptureToken(Arc::clone(&self.capturing));
        if self.shutdown_requested.load(Ordering::SeqCst) {
            return Err(CaptureError::Camera(CameraError::NotFound));
        }
        let (tx, rx) = oneshot::channel();
        Ok((
            rx,
            Cmd::Capture {
                reply: tx,
                _token: token,
            },
        ))
    }

    async fn send_async(&self, cmd: Cmd) -> Result<(), mpsc::SendError<Cmd>> {
        let sender = clone_sender(&self.cmd_tx);
        match sender.try_send(cmd) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(cmd)) => Err(mpsc::SendError(cmd)),
            Err(mpsc::TrySendError::Full(cmd)) => {
                match tokio::task::spawn_blocking(move || sender.send(cmd)).await {
                    Ok(res) => res,
                    Err(_) => Err(mpsc::SendError(Cmd::Wake)),
                }
            }
        }
    }
}

impl Drop for CameraCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct WorkerState {
    factory: CameraFactory,
    captures_dir: Arc<RwLock<PathBuf>>,
    save_to_disk: Arc<AtomicBool>,
    instant_shutter: Arc<AtomicBool>,
    mirror_settle: Duration,
    live_subscribers: Arc<AtomicUsize>,
    shutdown_requested: Arc<AtomicBool>,
    wake_pending: Arc<AtomicBool>,
    status_tx: watch::Sender<CoordinatorStatus>,
    frame_tx: watch::Sender<Option<LiveFrame>>,
    frame_hub: Arc<FrameHub>,
    camera: Option<Box<dyn CameraBackend>>,
    live_active: bool,
    frame_seq: u64,
    capture_seq: u64,
    last_probe: Instant,
    disconnected_kind: CameraConnection,
    last_error: Option<String>,
}

impl WorkerState {
    fn current_status(&self, mode: CameraMode) -> CoordinatorStatus {
        match self.camera.as_ref() {
            Some(camera) => CoordinatorStatus {
                camera: CameraConnection::Connected,
                model: Some(camera.model().to_string()),
                mode: Some(mode),
                error: self.last_error.clone(),
            },
            None => CoordinatorStatus {
                camera: self.disconnected_kind,
                model: None,
                mode: None,
                error: self.last_error.clone(),
            },
        }
    }

    fn publish_status(&self, status: CoordinatorStatus) {
        if *self.status_tx.borrow() != status {
            let _ = self.status_tx.send(status);
        }
    }

    fn record_error(&mut self, err: &CameraError) {
        self.disconnected_kind = if matches!(err, CameraError::Claimed(_)) {
            CameraConnection::Claimed
        } else {
            CameraConnection::NotConnected
        };
        self.last_error = match err {
            CameraError::NotFound => None,
            other => Some(other.to_string()),
        };
    }

    fn clear_live_frames(&self) {
        self.frame_hub.clear();
        self.frame_tx.send_replace(None);
    }

    fn drop_camera(&mut self) {
        self.live_active = false;
        self.camera = None;
        self.clear_live_frames();
    }

    fn ensure_camera(&mut self) -> Result<(), CameraError> {
        if self.camera.is_some() {
            return Ok(());
        }
        self.last_probe = Instant::now();
        match (self.factory)() {
            Ok(camera) => {
                self.camera = Some(camera);
                self.live_active = false;
                self.disconnected_kind = CameraConnection::NotConnected;
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                self.record_error(&err);
                Err(err)
            }
        }
    }

    fn reopen_camera(&mut self) -> Result<(), CameraError> {
        self.drop_camera();
        self.ensure_camera()
    }

    fn publish_live_frame(&mut self, jpeg: Vec<u8>) {
        self.frame_seq += 1;
        let frame = LiveFrame {
            seq: self.frame_seq,
            jpeg: Arc::new(jpeg),
        };
        self.frame_hub.publish(frame.clone());
        let _ = self.frame_tx.send(Some(frame));
    }

    fn handle_cmd(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Probe { reply } => {
                let status = self.handle_probe();
                let _ = reply.send(status);
                true
            }
            Cmd::SinglePreview { reply } => {
                let res = self.handle_single_preview();
                let _ = reply.send(res);
                true
            }
            Cmd::Capture { reply, _token } => {
                let res = self.handle_capture();
                drop(_token);
                let _ = reply.send(res);
                true
            }
            Cmd::Wake => true,
            Cmd::Shutdown => false,
        }
    }

    fn handle_probe(&mut self) -> CoordinatorStatus {
        if self.live_subscribers.load(Ordering::SeqCst) > 0 {
            return self.current_status(CameraMode::Live);
        }
        if self.live_active {
            if let Some(cam) = self.camera.as_ref() {
                cam.stop_live_view();
            }
            self.live_active = false;
            self.clear_live_frames();
        }
        let res = retry_after_reconnect_ctx(
            self,
            |w| {
                w.ensure_camera()?;
                let cam = w.camera.as_ref().ok_or(CameraError::NotFound)?;
                cam.ping()
            },
            |w| w.reopen_camera(),
        );
        match res {
            Ok(()) => {
                self.disconnected_kind = CameraConnection::NotConnected;
                self.last_error = None;
            }
            Err(err) => {
                if err.is_disconnect() || matches!(err, CameraError::Claimed(_)) {
                    self.drop_camera();
                }
                self.record_error(&err);
            }
        }
        let status = self.current_status(CameraMode::Idle);
        self.publish_status(status.clone());
        status
    }

    fn handle_single_preview(&mut self) -> Result<Arc<Vec<u8>>, CaptureError> {
        let streaming = self.live_subscribers.load(Ordering::SeqCst) > 0;
        if streaming && self.camera.is_some() {
            if let Some(frame) = self.frame_hub.latest() {
                return Ok(frame.jpeg);
            }
        }
        let res = retry_after_reconnect_ctx(
            self,
            |w| {
                w.ensure_camera()?;
                let cam = w.camera.as_ref().ok_or(CameraError::NotFound)?;
                cam.live_view_frame()
            },
            |w| w.reopen_camera(),
        );
        match res {
            Ok(bytes) => {
                self.disconnected_kind = CameraConnection::NotConnected;
                self.last_error = None;
                let has_subscribers = self.live_subscribers.load(Ordering::SeqCst) > 0;
                if has_subscribers {
                    self.live_active = true;
                    self.publish_live_frame(bytes.clone());
                    let status = self.current_status(CameraMode::Live);
                    self.publish_status(status);
                } else {
                    if let Some(cam) = self.camera.as_ref() {
                        cam.stop_live_view();
                    }
                    self.live_active = false;
                    self.clear_live_frames();
                    let status = self.current_status(CameraMode::Idle);
                    self.publish_status(status);
                }
                Ok(Arc::new(bytes))
            }
            Err(err) => {
                if err.is_disconnect() || matches!(err, CameraError::Claimed(_)) {
                    self.drop_camera();
                }
                self.record_error(&err);
                let status = self.current_status(CameraMode::Idle);
                self.publish_status(status);
                Err(CaptureError::Camera(err))
            }
        }
    }

    fn current_captures_dir(&self) -> PathBuf {
        self.captures_dir
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn handle_capture(&mut self) -> Result<StoredCapture, CaptureError> {
        let save_to_disk = self.save_to_disk.load(Ordering::SeqCst);
        let captures_dir = if save_to_disk {
            let dir = self.current_captures_dir();
            if let Err(err) = fs::create_dir_all(&dir) {
                return Err(CaptureError::Camera(CameraError::Protocol(format!(
                    "failed to create captures directory {}: {err}",
                    dir.display()
                ))));
            }
            Some(dir)
        } else {
            None
        };
        if self.camera.is_some() {
            let status = self.current_status(CameraMode::Capturing);
            self.publish_status(status);
        }
        if self.live_active {
            if let Some(cam) = self.camera.as_ref() {
                cam.stop_live_view();
            }
            self.live_active = false;
            self.clear_live_frames();
            std::thread::sleep(self.mirror_settle);
        }

        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        self.capture_seq += 1;
        let filename = format!("capture-{millis}-{:04}.jpg", self.capture_seq);
        let id = filename.strip_suffix(".jpg").unwrap_or(&filename).to_string();

        let skip_af = self.instant_shutter.load(Ordering::SeqCst);
        let result = retry_after_reconnect_ctx(
            self,
            |w| {
                w.ensure_camera()?;
                let capturing_status = w.current_status(CameraMode::Capturing);
                w.publish_status(capturing_status);
                let cam = w.camera.as_ref().ok_or(CameraError::NotFound)?;
                cam.capture_bytes_with_options(skip_af)
            },
            |w| w.reopen_camera(),
        );

        match result {
            Ok(CapturedImage {
                data,
                width,
                height,
            }) => {
                let stored_path = if let Some(dir) = captures_dir {
                    let path = dir.join(&filename);
                    if let Err(err) = fs::write(&path, &data) {
                        let cam_err = CameraError::Protocol(format!(
                            "failed to write capture to {}: {err}",
                            path.display()
                        ));
                        self.record_error(&cam_err);
                        let status = self.current_status(CameraMode::Idle);
                        self.publish_status(status);
                        return Err(CaptureError::Camera(cam_err));
                    }
                    prune_captures(&dir, MAX_RETAINED_CAPTURES);
                    Some(path)
                } else {
                    None
                };

                let bytes = data.len() as u64;
                self.disconnected_kind = CameraConnection::NotConnected;
                self.last_error = None;
                let status = self.current_status(CameraMode::Idle);
                self.publish_status(status);
                Ok(StoredCapture {
                    id,
                    filename,
                    path: stored_path,
                    jpeg: Arc::new(data),
                    width,
                    height,
                    bytes,
                })
            }
            Err(err) => {
                if err.is_disconnect() || matches!(err, CameraError::Claimed(_)) {
                    self.drop_camera();
                }
                self.record_error(&err);
                let status = self.current_status(CameraMode::Idle);
                self.publish_status(status);
                Err(CaptureError::Camera(err))
            }
        }
    }

    fn tick_live(&mut self, cmd_rx: &mpsc::Receiver<Cmd>) -> bool {
        let frame = live_frame_with_recovery_ctx(
            self,
            |w| {
                w.ensure_camera()?;
                let cam = w.camera.as_ref().ok_or(CameraError::NotFound)?;
                cam.live_view_frame()
            },
            |w| {
                if w.shutdown_requested.load(Ordering::SeqCst) {
                    return Err(CameraError::NotFound);
                }
                eprintln!("camera-server: /live resetting camera session to recover");
                w.reopen_camera()
            },
            |w| {
                let mut remaining = LIVE_RECONNECT_BACKOFF;
                while !remaining.is_zero() {
                    if w.shutdown_requested.load(Ordering::SeqCst)
                        || w.live_subscribers.load(Ordering::SeqCst) == 0
                    {
                        break;
                    }
                    let slice = remaining.min(SHUTDOWN_SLEEP_SLICE);
                    std::thread::sleep(slice);
                    remaining = remaining.saturating_sub(slice);
                }
            },
            LIVE_RECONNECT_ATTEMPTS,
        );

        match frame {
            Ok(jpeg) => {
                self.live_active = true;
                self.disconnected_kind = CameraConnection::NotConnected;
                self.last_error = None;
                self.publish_live_frame(jpeg);
                let status = self.current_status(CameraMode::Live);
                self.publish_status(status);
                true
            }
            Err(err) => {
                eprintln!("camera-server: live stream error: {err}");
                self.live_active = false;
                if should_reset_session_in_live(&err) || matches!(err, CameraError::Claimed(_)) {
                    self.drop_camera();
                } else {
                    self.clear_live_frames();
                }
                self.record_error(&err);
                let status = self.current_status(CameraMode::Idle);
                self.publish_status(status);

                if self.shutdown_requested.load(Ordering::SeqCst) {
                    return false;
                }
                // Wait briefly before retrying so error states never busy-spin, while remaining responsive to commands.
                match cmd_rx.recv_timeout(LIVE_RECONNECT_BACKOFF) {
                    Ok(cmd) => {
                        if self.shutdown_requested.load(Ordering::SeqCst) {
                            return false;
                        }
                        self.wake_pending.store(false, Ordering::SeqCst);
                        self.handle_cmd(cmd)
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => true,
                    Err(mpsc::RecvTimeoutError::Disconnected) => false,
                }
            }
        }
    }
}

fn run_worker(mut state: WorkerState, cmd_rx: mpsc::Receiver<Cmd>) {
    let _ = state.ensure_camera();
    let initial = state.current_status(CameraMode::Idle);
    state.publish_status(initial);

    loop {
        if state.shutdown_requested.load(Ordering::SeqCst) {
            break;
        }

        let mut should_exit = false;
        while !state.shutdown_requested.load(Ordering::SeqCst) {
            let Ok(cmd) = cmd_rx.try_recv() else {
                break;
            };
            state.wake_pending.store(false, Ordering::SeqCst);
            if !state.handle_cmd(cmd) {
                should_exit = true;
                break;
            }
        }
        if should_exit || state.shutdown_requested.load(Ordering::SeqCst) {
            break;
        }

        if state.live_subscribers.load(Ordering::SeqCst) > 0 {
            if !state.tick_live(&cmd_rx) {
                break;
            }
            continue;
        }

        if state.live_active {
            if let Some(cam) = state.camera.as_ref() {
                cam.stop_live_view();
            }
            state.live_active = false;
            state.clear_live_frames();
            let status = state.current_status(CameraMode::Idle);
            state.publish_status(status);
        }

        match cmd_rx.recv_timeout(IDLE_POLL_INTERVAL) {
            Ok(cmd) => {
                if state.shutdown_requested.load(Ordering::SeqCst) {
                    break;
                }
                state.wake_pending.store(false, Ordering::SeqCst);
                if !state.handle_cmd(cmd) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if state.camera.is_none()
                    && state.last_probe.elapsed() >= HOT_PLUG_PROBE_INTERVAL
                {
                    let _ = state.ensure_camera();
                    let status = state.current_status(CameraMode::Idle);
                    state.publish_status(status);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    if state.live_active {
        if let Some(cam) = state.camera.as_ref() {
            cam.stop_live_view();
        }
        state.live_active = false;
    }
    state.drop_camera();
    state.disconnected_kind = CameraConnection::NotConnected;
    state.last_error = None;
    state.publish_status(CoordinatorStatus {
        camera: CameraConnection::NotConnected,
        model: None,
        mode: None,
        error: None,
    });
    state.frame_hub.close();
}

/// Keep at most `keep_max` newest `capture-*.jpg` files in `dir`, ignoring unrelated entries.
pub(crate) fn prune_captures(dir: &Path, keep_max: usize) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let Some(name_os) = path.file_name() else {
            continue;
        };
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !(name.starts_with("capture-") && name.ends_with(".jpg")) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(UNIX_EPOCH);
        entries.push((modified, name.to_string(), path));
    }
    if entries.len() <= keep_max {
        return;
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let remove_count = entries.len() - keep_max;
    for (_, _, path) in entries.into_iter().take(remove_count) {
        let _ = fs::remove_file(path);
    }
}

/// Run `op`; if it fails with a disconnect-type error, run `reconnect` once and retry `op` once.
fn retry_after_reconnect_ctx<C, T, F, R>(
    ctx: &mut C,
    mut op: F,
    mut reconnect: R,
) -> Result<T, CameraError>
where
    F: FnMut(&mut C) -> Result<T, CameraError>,
    R: FnMut(&mut C) -> Result<(), CameraError>,
{
    match op(ctx) {
        Ok(value) => Ok(value),
        Err(err) if err.is_disconnect() => match reconnect(ctx) {
            Ok(()) => op(ctx),
            Err(reconnect_err) => Err(reconnect_err),
        },
        Err(err) => Err(err),
    }
}

#[cfg(test)]
fn retry_after_reconnect<T, F, R>(mut op: F, mut reconnect: R) -> Result<T, CameraError>
where
    F: FnMut() -> Result<T, CameraError>,
    R: FnMut() -> Result<(), CameraError>,
{
    retry_after_reconnect_ctx(&mut (), |_| op(), |_| reconnect())
}

/// True when a Live View frame error warrants dropping and reopening the PTP session.
fn should_reset_session_in_live(err: &CameraError) -> bool {
    err.is_disconnect() || matches!(err, CameraError::Protocol(_))
}

/// Fetch one Live View frame with bounded session-reset retries for cable bumps or protocol desyncs.
fn live_frame_with_recovery_ctx<C, T, F, R, S>(
    ctx: &mut C,
    mut fetch: F,
    mut reconnect: R,
    mut sleep: S,
    max_reconnects: usize,
) -> Result<T, CameraError>
where
    F: FnMut(&mut C) -> Result<T, CameraError>,
    R: FnMut(&mut C) -> Result<(), CameraError>,
    S: FnMut(&mut C),
{
    let mut last_err = match fetch(ctx) {
        Ok(value) => return Ok(value),
        Err(err) if should_reset_session_in_live(&err) => err,
        Err(err) => return Err(err),
    };
    for attempt in 0..max_reconnects {
        match reconnect(ctx) {
            Ok(()) => match fetch(ctx) {
                Ok(value) => return Ok(value),
                Err(err) if should_reset_session_in_live(&err) => last_err = err,
                Err(err) => return Err(err),
            },
            Err(err) if should_reset_session_in_live(&err) => last_err = err,
            Err(err) => return Err(err),
        }
        if attempt + 1 < max_reconnects {
            sleep(ctx);
        }
    }
    Err(last_err)
}

#[cfg(test)]
fn live_frame_with_recovery<T, F, R, S>(
    mut fetch: F,
    mut reconnect: R,
    mut sleep: S,
    max_reconnects: usize,
) -> Result<T, CameraError>
where
    F: FnMut() -> Result<T, CameraError>,
    R: FnMut() -> Result<(), CameraError>,
    S: FnMut(),
{
    live_frame_with_recovery_ctx(&mut (), |_| fetch(), |_| reconnect(), |_| sleep(), max_reconnects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::Instant;
    use tokio::sync::Notify;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "camera-server-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn minimal_jpeg(tag: u8) -> Vec<u8> {
        vec![
            0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x03, tag, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x10,
            0x00, 0x10, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9,
        ]
    }

    struct FakeBackendConfig {
        model: String,
        log: Arc<Mutex<Vec<(&'static str, Instant)>>>,
        live_delay: Duration,
        live_fn: Box<dyn Fn(usize) -> Result<Vec<u8>, CameraError> + Send + Sync>,
        capture_gate: Option<(Arc<Notify>, Arc<(Mutex<bool>, Condvar)>)>,
        capture_calls: Arc<AtomicUsize>,
        ping_fn: Box<dyn Fn() -> Result<(), CameraError> + Send + Sync>,
        dropped: Option<Arc<AtomicBool>>,
    }

    impl Default for FakeBackendConfig {
        fn default() -> Self {
            Self {
                model: "Canon EOS 3000D (Fake)".to_string(),
                log: Arc::new(Mutex::new(Vec::new())),
                live_delay: Duration::from_millis(10),
                live_fn: Box::new(|n| Ok(minimal_jpeg((n & 0xFF) as u8))),
                capture_gate: None,
                capture_calls: Arc::new(AtomicUsize::new(0)),
                ping_fn: Box::new(|| Ok(())),
                dropped: None,
            }
        }
    }

    struct FakeBackend {
        cfg: FakeBackendConfig,
        live_calls: AtomicUsize,
    }

    impl FakeBackend {
        fn new(cfg: FakeBackendConfig) -> Self {
            Self {
                cfg,
                live_calls: AtomicUsize::new(0),
            }
        }
    }

    impl CameraBackend for FakeBackend {
        fn model(&self) -> &str {
            &self.cfg.model
        }

        fn ping(&self) -> Result<(), CameraError> {
            self.cfg
                .log
                .lock()
                .unwrap()
                .push(("ping", Instant::now()));
            (self.cfg.ping_fn)()
        }

        fn start_live_view(&self) -> Result<(), CameraError> {
            self.cfg
                .log
                .lock()
                .unwrap()
                .push(("start_live_view", Instant::now()));
            Ok(())
        }

        fn stop_live_view(&self) {
            self.cfg
                .log
                .lock()
                .unwrap()
                .push(("stop_live_view", Instant::now()));
        }

        fn live_view_frame(&self) -> Result<Vec<u8>, CameraError> {
            if !self.cfg.live_delay.is_zero() {
                std::thread::sleep(self.cfg.live_delay);
            }
            let n = self.live_calls.fetch_add(1, Ordering::SeqCst) + 1;
            self.cfg
                .log
                .lock()
                .unwrap()
                .push(("live_view_frame", Instant::now()));
            (self.cfg.live_fn)(n)
        }

        fn capture_bytes(&self) -> Result<CapturedImage, CameraError> {
            self.capture_bytes_with_options(false)
        }

        fn capture_bytes_with_options(&self, skip_af: bool) -> Result<CapturedImage, CameraError> {
            self.cfg.log.lock().unwrap().push((
                if skip_af {
                    "capture_instant"
                } else {
                    "capture_to"
                },
                Instant::now(),
            ));
            self.cfg.capture_calls.fetch_add(1, Ordering::SeqCst);
            if let Some((entered, gate)) = &self.cfg.capture_gate {
                entered.notify_one();
                let (lock, cv) = &**gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cv.wait(released).unwrap();
                }
            }
            let bytes = minimal_jpeg(0xCA);
            Ok(CapturedImage {
                data: bytes,
                width: 1600,
                height: 1200,
            })
        }
    }

    impl Drop for FakeBackend {
        fn drop(&mut self) {
            if let Some(dropped) = &self.cfg.dropped {
                dropped.store(true, Ordering::SeqCst);
            }
        }
    }

    async fn next_frame_after(
        rx: &mut watch::Receiver<Option<LiveFrame>>,
        min_seq: u64,
    ) -> LiveFrame {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let Some(frame) = rx.borrow_and_update().clone() {
                    if frame.seq > min_seq {
                        return frame;
                    }
                }
                rx.changed().await.expect("live channel closed");
            }
        })
        .await
        .expect("timed out waiting for live frame")
    }

    #[tokio::test]
    async fn live_stream_shares_single_backend_and_pauses_resumes_on_capture() {
        let dir = TempDir::new("live-capture");
        let log = Arc::new(Mutex::new(Vec::new()));
        let opened = Arc::new(AtomicUsize::new(0));
        let log_for_factory = Arc::clone(&log);
        let opened_for_factory = Arc::clone(&opened);
        let factory: CameraFactory = Arc::new(move || {
            opened_for_factory.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                log: Arc::clone(&log_for_factory),
                ..Default::default()
            })))
        });

        let mirror_settle = Duration::from_millis(60);
        let coord = CameraCoordinator::start(factory, dir.path.clone(), mirror_settle);

        let mut sub1 = coord.subscribe_live();
        let mut sub2 = coord.subscribe_live();
        let f1 = next_frame_after(sub1.receiver(), 0).await;
        let f2 = next_frame_after(sub2.receiver(), 0).await;
        assert_eq!(&f1.jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(&f2.jpeg[..2], &[0xFF, 0xD8]);

        let stored = coord.capture().await.expect("capture should succeed");
        let stored_path = stored.path.as_ref().expect("saved capture has path");
        assert!(stored_path.exists());
        assert!(stored.filename.starts_with("capture-"));
        assert!(stored.filename.ends_with(".jpg"));
        assert_eq!(stored.width, 1600);
        assert_eq!(stored.height, 1200);
        let disk = std::fs::read(stored_path).unwrap();
        assert_eq!(&disk[..2], &[0xFF, 0xD8]);
        assert_eq!(&disk[disk.len() - 2..], &[0xFF, 0xD9]);
        assert_eq!(stored.bytes, disk.len() as u64);
        assert_eq!(stored.jpeg.as_slice(), disk.as_slice());

        let after1 = next_frame_after(sub1.receiver(), f1.seq).await;
        let after2 = next_frame_after(sub2.receiver(), f2.seq).await;
        assert!(after1.seq > f1.seq);
        assert!(after2.seq > f2.seq);

        drop(sub1);
        drop(sub2);
        coord.shutdown();

        assert_eq!(opened.load(Ordering::SeqCst), 1);

        let events = log.lock().unwrap();
        let first_live = events
            .iter()
            .position(|(op, _)| *op == "live_view_frame")
            .expect("missing initial live_view_frame");
        let capture_idx = events
            .iter()
            .position(|(op, _)| *op == "capture_to")
            .expect("missing capture_to");
        let stop_idx = events[..capture_idx]
            .iter()
            .rposition(|(op, _)| *op == "stop_live_view")
            .expect("missing stop_live_view before capture_to");
        assert!(first_live < stop_idx);
        assert!(stop_idx < capture_idx);
        assert!(
            events[capture_idx + 1..]
                .iter()
                .any(|(op, _)| *op == "live_view_frame"),
            "missing resumed live_view_frame after capture_to"
        );

        let settle_elapsed = events[capture_idx].1.duration_since(events[stop_idx].1);
        assert!(
            settle_elapsed >= Duration::from_millis(55),
            "expected mirror_settle wait >= 55ms, got {:?}",
            settle_elapsed
        );
    }

    #[tokio::test]
    async fn concurrent_capture_returns_busy_without_touching_backend() {
        let dir = TempDir::new("busy-capture");
        let entered = Arc::new(Notify::new());
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let capture_calls = Arc::new(AtomicUsize::new(0));

        let entered_clone = Arc::clone(&entered);
        let gate_clone = Arc::clone(&gate);
        let calls_clone = Arc::clone(&capture_calls);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                capture_gate: Some((Arc::clone(&entered_clone), Arc::clone(&gate_clone))),
                capture_calls: Arc::clone(&calls_clone),
                ..Default::default()
            })))
        });

        let coord = Arc::new(CameraCoordinator::start(
            factory,
            dir.path.clone(),
            Duration::from_millis(10),
        ));

        let coord_first = Arc::clone(&coord);
        let first_task = tokio::spawn(async move { coord_first.capture().await });
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("first capture never reached backend");

        let second = coord.capture().await;
        assert!(
            matches!(second, Err(CaptureError::Busy)),
            "expected CaptureError::Busy, got {:?}",
            second
        );
        assert_eq!(capture_calls.load(Ordering::SeqCst), 1);

        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }

        let first_res = first_task.await.unwrap();
        assert!(first_res.is_ok(), "first capture failed: {:?}", first_res);
        coord.shutdown();
    }

    #[tokio::test]
    async fn hot_plug_connects_automatically_after_initial_not_found() {
        let dir = TempDir::new("hot-plug");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_factory = Arc::clone(&calls);
        let factory: CameraFactory = Arc::new(move || {
            let n = calls_for_factory.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= 2 {
                Err(CameraError::NotFound)
            } else {
                Ok(Box::new(FakeBackend::new(FakeBackendConfig::default())))
            }
        });

        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(10));
        assert_eq!(coord.status_snapshot().camera, CameraConnection::NotConnected);

        let mut status_rx = coord.status_receiver();
        let connected = tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                let snap = status_rx.borrow_and_update().clone();
                if snap.camera == CameraConnection::Connected {
                    return snap;
                }
                status_rx.changed().await.expect("status channel closed");
            }
        })
        .await
        .expect("timed out waiting for hot-plug connection");

        assert_eq!(connected.model.as_deref(), Some("Canon EOS 3000D (Fake)"));
        assert_eq!(connected.mode, Some(CameraMode::Idle));
        assert!(calls.load(Ordering::SeqCst) >= 3);

        let mut sub = coord.subscribe_live();
        let frame = next_frame_after(sub.receiver(), 0).await;
        assert_eq!(&frame.jpeg[..2], &[0xFF, 0xD8]);

        drop(sub);
        coord.shutdown();
    }

    #[tokio::test]
    async fn live_recovery_reopens_camera_after_disconnect_or_protocol_error() {
        let dir = TempDir::new("live-recovery");
        let opened = Arc::new(AtomicUsize::new(0));
        let opened_for_factory = Arc::clone(&opened);
        let factory: CameraFactory = Arc::new(move || {
            let instance = opened_for_factory.fetch_add(1, Ordering::SeqCst) + 1;
            let live_fn: Box<dyn Fn(usize) -> Result<Vec<u8>, CameraError> + Send + Sync> =
                match instance {
                    1 => Box::new(|call| {
                        if call == 1 {
                            Ok(minimal_jpeg(0x01))
                        } else {
                            Err(CameraError::Protocol("desync".to_string()))
                        }
                    }),
                    2 => Box::new(|call| {
                        if call == 1 {
                            Ok(minimal_jpeg(0x02))
                        } else {
                            Err(CameraError::Usb("No such device".to_string()))
                        }
                    }),
                    _ => Box::new(|_| Ok(minimal_jpeg(0x03))),
                };
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                live_fn,
                ..Default::default()
            })))
        });

        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(10));
        let mut sub = coord.subscribe_live();

        let mut saw_1 = false;
        let mut saw_2 = false;
        let mut saw_3 = false;
        let mut last_seq = 0;

        tokio::time::timeout(Duration::from_secs(6), async {
            while !(saw_1 && saw_2 && saw_3) {
                let frame = next_frame_after(sub.receiver(), last_seq).await;
                last_seq = frame.seq;
                match frame.jpeg.get(6).copied() {
                    Some(0x01) => saw_1 = true,
                    Some(0x02) if saw_1 => saw_2 = true,
                    Some(0x03) if saw_2 => saw_3 = true,
                    _ => {}
                }
            }
        })
        .await
        .expect("did not observe frames across recovery");

        assert!(opened.load(Ordering::SeqCst) >= 3);
        drop(sub);
        coord.shutdown();
    }

    #[test]
    fn prune_captures_keeps_newest_50_and_ignores_unrelated_files() {
        let dir = TempDir::new("prune");
        for i in 1..=55 {
            let p = dir.path.join(format!("capture-{i:04}.jpg"));
            std::fs::write(&p, b"jpeg").unwrap();
        }
        let keep_txt = dir.path.join("keep-me.txt");
        let other_jpg = dir.path.join("notes.jpg");
        std::fs::write(&keep_txt, b"keep").unwrap();
        std::fs::write(&other_jpg, b"other").unwrap();

        prune_captures(&dir.path, 50);

        assert!(keep_txt.exists());
        assert!(other_jpg.exists());
        for i in 1..=5 {
            assert!(
                !dir.path.join(format!("capture-{i:04}.jpg")).exists(),
                "expected capture-{i:04}.jpg to be pruned"
            );
        }
        for i in 6..=55 {
            assert!(
                dir.path.join(format!("capture-{i:04}.jpg")).exists(),
                "expected capture-{i:04}.jpg to be kept"
            );
        }
    }

    #[tokio::test]
    async fn shutdown_drops_camera_cleanly() {
        let dir = TempDir::new("shutdown-drop");
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_for_factory = Arc::clone(&dropped);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                dropped: Some(Arc::clone(&dropped_for_factory)),
                ..Default::default()
            })))
        });

        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(10));
        let status = coord.probe_status().await;
        assert_eq!(status.camera, CameraConnection::Connected);
        assert!(!dropped.load(Ordering::SeqCst));

        coord.shutdown();
        assert!(dropped.load(Ordering::SeqCst));
        coord.shutdown();
    }

    #[tokio::test]
    async fn live_subscription_recv_blocking_tracks_seq_times_out_and_wakes_on_shutdown() {
        let dir = TempDir::new("recv-blocking");
        let slow_factory: CameraFactory = Arc::new(|| Err(CameraError::NotFound));
        let slow_coord = CameraCoordinator::start(
            slow_factory,
            dir.path.clone(),
            Duration::from_millis(10),
        );
        let mut timeout_sub = slow_coord.subscribe_live();
        let (timeout_sub, timed_out) = tokio::task::spawn_blocking(move || {
            let res = timeout_sub.recv_blocking(Duration::from_millis(40));
            (timeout_sub, res)
        })
        .await
        .unwrap();
        assert!(timed_out.is_none());

        // Also verify an actively waiting recv_blocking wakes immediately on shutdown.
        let mut waiter_sub = timeout_sub;
        let waiter = std::thread::spawn(move || waiter_sub.recv_blocking(Duration::from_secs(5)));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let shutdown_start = Instant::now();
        slow_coord.shutdown();
        let woken = waiter.join().unwrap();
        assert!(woken.is_none());
        assert!(shutdown_start.elapsed() < Duration::from_millis(500));

        let factory: CameraFactory =
            Arc::new(|| Ok(Box::new(FakeBackend::new(FakeBackendConfig::default()))));
        let coord = Arc::new(CameraCoordinator::start(
            factory,
            dir.path.clone(),
            Duration::from_millis(10),
        ));

        let mut sub = coord.subscribe_live();
        let (mut sub, first, second) = tokio::task::spawn_blocking(move || {
            let first = sub.recv_blocking(Duration::from_secs(3));
            let second = sub.recv_blocking(Duration::from_secs(3));
            (sub, first, second)
        })
        .await
        .unwrap();

        let first = first.expect("expected first frame");
        let second = second.expect("expected second frame");
        assert!(second.seq > first.seq);

        coord.shutdown();
        let started = Instant::now();
        let after_shutdown = tokio::task::spawn_blocking(move || {
            sub.recv_blocking(Duration::from_secs(2))
        })
        .await
        .unwrap();
        assert!(after_shutdown.is_none());
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn probe_status_pings_when_idle_and_skips_when_live() {
        let dir = TempDir::new("probe-status");
        let log = Arc::new(Mutex::new(Vec::new()));
        let log_for_factory = Arc::clone(&log);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                log: Arc::clone(&log_for_factory),
                ..Default::default()
            })))
        });

        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(10));
        let idle = coord.probe_status().await;
        assert_eq!(idle.camera, CameraConnection::Connected);
        assert_eq!(idle.mode, Some(CameraMode::Idle));
        let pings_before_live = log
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| *op == "ping")
            .count();
        assert!(pings_before_live >= 1);

        let mut sub = coord.subscribe_live();
        let _ = next_frame_after(sub.receiver(), 0).await;

        let pings_at_live_start = log
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| *op == "ping")
            .count();
        let live_status = coord.probe_status().await;
        assert_eq!(live_status.camera, CameraConnection::Connected);
        assert_eq!(live_status.mode, Some(CameraMode::Live));
        let pings_after_live_probe = log
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| *op == "ping")
            .count();
        assert_eq!(pings_after_live_probe, pings_at_live_start);

        drop(sub);
        coord.shutdown();
    }

    #[tokio::test]
    async fn preview_frame_reuses_live_frame_when_streaming_and_stops_when_idle() {
        let dir = TempDir::new("preview-frame");
        let log = Arc::new(Mutex::new(Vec::new()));
        let log_for_factory = Arc::clone(&log);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                log: Arc::clone(&log_for_factory),
                ..Default::default()
            })))
        });

        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(10));
        let single = coord.preview_frame().await.expect("idle preview should work");
        assert_eq!(&single[..2], &[0xFF, 0xD8]);
        {
            let events = log.lock().unwrap();
            assert!(events.iter().any(|(op, _)| *op == "live_view_frame"));
            assert!(events.iter().any(|(op, _)| *op == "stop_live_view"));
        }

        let mut sub = coord.subscribe_live();
        let live_frame = next_frame_after(sub.receiver(), 0).await;
        let stops_before = log
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| *op == "stop_live_view")
            .count();
        let reused = coord.preview_frame().await.expect("live preview should reuse");
        assert_eq!(&reused[..2], &[0xFF, 0xD8]);
        assert!(reused.len() == live_frame.jpeg.len());
        let stops_after = log
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| *op == "stop_live_view")
            .count();
        assert_eq!(stops_after, stops_before);

        drop(sub);
        coord.shutdown();
    }

    #[test]
    fn capture_blocking_succeeds_without_caller_tokio_runtime() {
        let dir = TempDir::new("capture-blocking");
        let factory: CameraFactory =
            Arc::new(|| Ok(Box::new(FakeBackend::new(FakeBackendConfig::default()))));
        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(10));

        let stored = coord
            .capture_blocking()
            .expect("capture_blocking should succeed");
        assert!(stored.path.as_ref().expect("saved path").exists());
        assert_eq!(stored.width, 1600);
        assert_eq!(stored.height, 1200);
        coord.shutdown();
    }

    #[tokio::test]
    async fn capture_failing_dir_creation_does_not_strand_capturing_status_or_stop_live() {
        let dir = TempDir::new("capture-dir-fail");
        let blocker_file = dir.path.join("not-a-dir");
        std::fs::write(&blocker_file, b"blocker").unwrap();

        let log = Arc::new(Mutex::new(Vec::new()));
        let log_for_factory = Arc::clone(&log);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                log: Arc::clone(&log_for_factory),
                ..Default::default()
            })))
        });

        let coord = CameraCoordinator::start(factory, blocker_file, Duration::from_millis(50));

        // Part A: while Live View is active, failing create_dir_all must not stop live view or strand Capturing.
        let mut sub = coord.subscribe_live();
        let _ = next_frame_after(sub.receiver(), 0).await;
        let err_live = coord.capture().await.unwrap_err();
        assert!(matches!(err_live, CaptureError::Camera(CameraError::Protocol(_))));
        assert_ne!(coord.status_snapshot().mode, Some(CameraMode::Capturing));
        {
            let events = log.lock().unwrap();
            assert!(!events.iter().any(|(op, _)| *op == "stop_live_view"));
            assert!(!events.iter().any(|(op, _)| *op == "capture_to"));
        }

        // Part B: when Idle, failing create_dir_all must leave mode Idle (not stuck in Capturing).
        drop(sub);
        let idle = coord.probe_status().await;
        assert_eq!(idle.mode, Some(CameraMode::Idle));

        let err_idle = coord.capture().await.unwrap_err();
        assert!(matches!(err_idle, CaptureError::Camera(CameraError::Protocol(_))));
        assert_eq!(coord.status_snapshot().mode, Some(CameraMode::Idle));

        // Capture gate must also be released cleanly after error.
        let err_retry = coord.capture().await.unwrap_err();
        assert!(matches!(err_retry, CaptureError::Camera(CameraError::Protocol(_))));

        coord.shutdown();
    }

    #[tokio::test]
    async fn preview_frame_does_not_return_stale_frame_after_disconnect_while_subscribed() {
        let dir = TempDir::new("stale-preview-disconnect");
        let opened = Arc::new(AtomicUsize::new(0));
        let opened_for_factory = Arc::clone(&opened);
        let factory: CameraFactory = Arc::new(move || {
            let instance = opened_for_factory.fetch_add(1, Ordering::SeqCst) + 1;
            if instance > 1 {
                return Err(CameraError::NotFound);
            }
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                live_fn: Box::new(|call| {
                    if call == 1 {
                        Ok(minimal_jpeg(0x11))
                    } else {
                        Err(CameraError::NotFound)
                    }
                }),
                ..Default::default()
            })))
        });

        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(10));
        let mut sub = coord.subscribe_live();
        let first = next_frame_after(sub.receiver(), 0).await;
        assert_eq!(first.jpeg.get(6).copied(), Some(0x11));

        let mut status_rx = coord.status_receiver();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if status_rx.borrow_and_update().camera == CameraConnection::NotConnected {
                    break;
                }
                status_rx.changed().await.expect("status channel closed");
            }
        })
        .await
        .expect("timed out waiting for NotConnected after unplug");

        assert!(sub.receiver().borrow().is_none());
        let preview = coord.preview_frame().await;
        assert!(
            matches!(preview, Err(CaptureError::Camera(CameraError::NotFound))),
            "expected NotFound after disconnect, got {:?}",
            preview
        );

        drop(sub);
        coord.shutdown();
    }

    #[tokio::test]
    async fn new_live_subscription_after_stream_ended_does_not_receive_stale_frame() {
        let dir = TempDir::new("stale-sub-restart");
        let log = Arc::new(Mutex::new(Vec::new()));
        let delayed_once = Arc::new(AtomicBool::new(false));
        let log_for_factory = Arc::clone(&log);
        let delayed_for_factory = Arc::clone(&delayed_once);
        let factory: CameraFactory = Arc::new(move || {
            let log_inner = Arc::clone(&log_for_factory);
            let delayed_inner = Arc::clone(&delayed_for_factory);
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                log: Arc::clone(&log_for_factory),
                live_delay: Duration::from_millis(5),
                live_fn: Box::new(move |_| {
                    let stopped = log_inner
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(op, _)| *op == "stop_live_view");
                    if stopped {
                        if !delayed_inner.swap(true, Ordering::SeqCst) {
                            std::thread::sleep(Duration::from_millis(160));
                        }
                        Ok(minimal_jpeg(0xB2))
                    } else {
                        Ok(minimal_jpeg(0xA1))
                    }
                }),
                ..Default::default()
            })))
        });

        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(10));
        let mut sub1 = coord.subscribe_live();
        let (sub1, first_res) = tokio::task::spawn_blocking(move || {
            let frame = sub1.recv_blocking(Duration::from_secs(2));
            (sub1, frame)
        })
        .await
        .unwrap();
        let first = first_res.expect("expected first session frame");
        assert_eq!(first.jpeg.get(6).copied(), Some(0xA1));
        drop(sub1);

        let mut status_rx = coord.status_receiver();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let snap = status_rx.borrow_and_update().clone();
                if snap.camera == CameraConnection::Connected && snap.mode == Some(CameraMode::Idle)
                {
                    break;
                }
                status_rx.changed().await.expect("status channel closed");
            }
        })
        .await
        .expect("timed out waiting for live view to stop");

        let mut sub2 = coord.subscribe_live();
        let (mut sub2, early) = tokio::task::spawn_blocking(move || {
            let early = sub2.recv_blocking(Duration::from_millis(40));
            (sub2, early)
        })
        .await
        .unwrap();
        assert!(
            early.is_none(),
            "new subscription received stale frame from previous session: {:?}",
            early.map(|f| f.seq)
        );

        let (sub2, fresh) = tokio::task::spawn_blocking(move || {
            let fresh = sub2.recv_blocking(Duration::from_secs(2));
            (sub2, fresh)
        })
        .await
        .unwrap();
        let fresh = fresh.expect("expected fresh frame from new session");
        assert_eq!(fresh.jpeg.get(6).copied(), Some(0xB2));
        assert!(fresh.seq > first.seq);

        drop(sub2);
        coord.shutdown();
    }

    #[tokio::test]
    async fn subscribe_live_after_capture_with_dropped_subscriber_sees_no_stale_frame() {
        let dir = TempDir::new("capture-clears-live");
        let capture_entered = Arc::new(Notify::new());
        let capture_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let capture_calls = Arc::new(AtomicUsize::new(0));
        let post_capture_live_gate = Arc::new((Mutex::new(false), Condvar::new()));

        let entered_clone = Arc::clone(&capture_entered);
        let gate_clone = Arc::clone(&capture_gate);
        let calls_for_factory = Arc::clone(&capture_calls);
        let post_live_clone = Arc::clone(&post_capture_live_gate);
        let factory: CameraFactory = Arc::new(move || {
            let calls_for_live = Arc::clone(&calls_for_factory);
            let live_gate = Arc::clone(&post_live_clone);
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                live_delay: Duration::from_millis(5),
                capture_gate: Some((Arc::clone(&entered_clone), Arc::clone(&gate_clone))),
                capture_calls: Arc::clone(&calls_for_factory),
                live_fn: Box::new(move |_| {
                    if calls_for_live.load(Ordering::SeqCst) == 0 {
                        Ok(minimal_jpeg(0xA1))
                    } else {
                        let (lock, cv) = &*live_gate;
                        let mut released = lock.lock().unwrap();
                        while !*released {
                            released = cv.wait(released).unwrap();
                        }
                        Ok(minimal_jpeg(0xB2))
                    }
                }),
                ..Default::default()
            })))
        });

        let coord = Arc::new(CameraCoordinator::start(
            factory,
            dir.path.clone(),
            Duration::from_millis(10),
        ));

        let mut sub1 = coord.subscribe_live();
        let pre = next_frame_after(sub1.receiver(), 0).await;
        assert_eq!(pre.jpeg.get(6).copied(), Some(0xA1));

        let coord_cap = Arc::clone(&coord);
        let cap_task = tokio::spawn(async move { coord_cap.capture().await });
        tokio::time::timeout(Duration::from_secs(3), capture_entered.notified())
            .await
            .expect("capture never entered backend");

        // Drop the subscriber while capture is active so live_subscribers == 0 when capture ends.
        drop(sub1);

        {
            let (lock, cv) = &*capture_gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }

        let stored = cap_task.await.unwrap().expect("capture should succeed");
        assert!(stored.path.as_ref().expect("saved path").exists());

        let mut sub2 = coord.subscribe_live();
        assert!(
            sub2.receiver().borrow().is_none(),
            "stale pre-capture frame persisted in frame_tx after capture stopped live view"
        );
        let (mut sub2, early) = tokio::task::spawn_blocking(move || {
            let early = sub2.recv_blocking(Duration::from_millis(30));
            (sub2, early)
        })
        .await
        .unwrap();
        assert!(
            early.is_none(),
            "stale pre-capture frame persisted in frame_hub after capture stopped live view"
        );

        {
            let (lock, cv) = &*post_capture_live_gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }

        let fresh = next_frame_after(sub2.receiver(), 0).await;
        assert_eq!(fresh.jpeg.get(6).copied(), Some(0xB2));
        assert!(fresh.seq > pre.seq);

        drop(sub2);
        coord.shutdown();
    }

    #[tokio::test]
    async fn shutdown_skips_queued_commands_when_shutdown_requested() {
        let dir = TempDir::new("shutdown-skips-queued");
        let ping_entered = Arc::new(Notify::new());
        let ping_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let ping_calls = Arc::new(AtomicUsize::new(0));
        let capture_calls = Arc::new(AtomicUsize::new(0));

        let entered_clone = Arc::clone(&ping_entered);
        let gate_clone = Arc::clone(&ping_gate);
        let ping_calls_clone = Arc::clone(&ping_calls);
        let capture_calls_clone = Arc::clone(&capture_calls);
        let factory: CameraFactory = Arc::new(move || {
            let entered = Arc::clone(&entered_clone);
            let gate = Arc::clone(&gate_clone);
            let pings = Arc::clone(&ping_calls_clone);
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                capture_calls: Arc::clone(&capture_calls_clone),
                ping_fn: Box::new(move || {
                    if pings.fetch_add(1, Ordering::SeqCst) == 0 {
                        entered.notify_one();
                        let (lock, cv) = &*gate;
                        let mut released = lock.lock().unwrap();
                        while !*released {
                            released = cv.wait(released).unwrap();
                        }
                    }
                    Ok(())
                }),
                ..Default::default()
            })))
        });

        let coord = Arc::new(CameraCoordinator::start(
            factory,
            dir.path.clone(),
            Duration::from_millis(10),
        ));

        let coord_probe = Arc::clone(&coord);
        let probe_task = tokio::spawn(async move { coord_probe.probe_status().await });
        tokio::time::timeout(Duration::from_secs(3), ping_entered.notified())
            .await
            .expect("worker never entered blocking ping");

        let coord_capture = Arc::clone(&coord);
        let capture_task = tokio::spawn(async move { coord_capture.capture().await });
        tokio::time::sleep(Duration::from_millis(30)).await;

        let coord_shutdown = Arc::clone(&coord);
        let shutdown_handle = std::thread::spawn(move || coord_shutdown.shutdown());
        tokio::time::sleep(Duration::from_millis(30)).await;

        {
            let (lock, cv) = &*ping_gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }

        tokio::task::spawn_blocking(move || shutdown_handle.join().unwrap())
            .await
            .unwrap();

        let _ = tokio::time::timeout(Duration::from_secs(2), probe_task)
            .await
            .expect("probe_task hung after shutdown")
            .unwrap();
        let cap_res = tokio::time::timeout(Duration::from_secs(2), capture_task)
            .await
            .expect("capture_task hung after shutdown")
            .unwrap();

        assert_eq!(capture_calls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            cap_res,
            Err(CaptureError::Camera(CameraError::NotFound))
        ));
    }

    #[test]
    fn retry_succeeds_first_try_without_reconnect() {
        let op_calls = Cell::new(0);
        let reconnect_calls = Cell::new(0);
        let result = retry_after_reconnect(
            || {
                op_calls.set(op_calls.get() + 1);
                Ok::<_, CameraError>(42)
            },
            || {
                reconnect_calls.set(reconnect_calls.get() + 1);
                Ok(())
            },
        );
        assert_eq!(result.unwrap(), 42);
        assert_eq!(op_calls.get(), 1);
        assert_eq!(reconnect_calls.get(), 0);
    }

    #[test]
    fn retry_recovers_after_one_disconnect() {
        let op_calls = Cell::new(0);
        let reconnect_calls = Cell::new(0);
        let result = retry_after_reconnect(
            || {
                op_calls.set(op_calls.get() + 1);
                if op_calls.get() == 1 {
                    Err(CameraError::Usb("No such device".to_string()))
                } else {
                    Ok::<i32, _>(42)
                }
            },
            || {
                reconnect_calls.set(reconnect_calls.get() + 1);
                Ok(())
            },
        );
        assert_eq!(result.unwrap(), 42);
        assert_eq!(op_calls.get(), 2);
        assert_eq!(reconnect_calls.get(), 1);
    }

    #[test]
    fn retry_gives_up_after_second_disconnect() {
        let op_calls = Cell::new(0);
        let reconnect_calls = Cell::new(0);
        let result = retry_after_reconnect(
            || {
                op_calls.set(op_calls.get() + 1);
                Err::<i32, _>(CameraError::Usb("No such device".to_string()))
            },
            || {
                reconnect_calls.set(reconnect_calls.get() + 1);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(result.unwrap_err().is_disconnect());
        assert_eq!(op_calls.get(), 2);
        assert_eq!(reconnect_calls.get(), 1);
    }

    #[test]
    fn retry_does_not_retry_non_disconnect_errors() {
        let op_calls = Cell::new(0);
        let reconnect_calls = Cell::new(0);
        let result = retry_after_reconnect(
            || {
                op_calls.set(op_calls.get() + 1);
                Err::<i32, _>(CameraError::Ptp(0x2001))
            },
            || {
                reconnect_calls.set(reconnect_calls.get() + 1);
                Ok(())
            },
        );
        assert!(matches!(result, Err(CameraError::Ptp(0x2001))));
        assert_eq!(op_calls.get(), 1);
        assert_eq!(reconnect_calls.get(), 0);
    }

    #[test]
    fn retry_returns_reconnect_error_when_reopen_fails() {
        let op_calls = Cell::new(0);
        let reconnect_calls = Cell::new(0);
        let result = retry_after_reconnect(
            || {
                op_calls.set(op_calls.get() + 1);
                Err::<i32, _>(CameraError::Usb("No such device".to_string()))
            },
            || {
                reconnect_calls.set(reconnect_calls.get() + 1);
                Err(CameraError::NotFound)
            },
        );
        assert!(matches!(result, Err(CameraError::NotFound)));
        assert_eq!(op_calls.get(), 1);
        assert_eq!(reconnect_calls.get(), 1);
    }

    #[test]
    fn live_recovery_retries_reopen_after_usb_bump_and_resets_protocol_desync() {
        let fetch_calls = Cell::new(0);
        let reconnect_calls = Cell::new(0);
        let sleeps = Cell::new(0);
        let result = live_frame_with_recovery(
            || {
                let n = fetch_calls.get() + 1;
                fetch_calls.set(n);
                if n == 1 {
                    Err(CameraError::Usb("No such device".to_string()))
                } else {
                    Ok(vec![0xFF, 0xD8, 0xFF, 0xD9])
                }
            },
            || {
                let n = reconnect_calls.get() + 1;
                reconnect_calls.set(n);
                if n < 3 {
                    Err(CameraError::NotFound)
                } else {
                    Ok(())
                }
            },
            || sleeps.set(sleeps.get() + 1),
            4,
        );
        assert_eq!(result.unwrap(), vec![0xFF, 0xD8, 0xFF, 0xD9]);
        assert_eq!(reconnect_calls.get(), 3);
        assert_eq!(sleeps.get(), 2);

        let proto_calls = Cell::new(0);
        let proto_reconnects = Cell::new(0);
        let recovered = live_frame_with_recovery(
            || {
                let n = proto_calls.get() + 1;
                proto_calls.set(n);
                if n == 1 {
                    Err(CameraError::Protocol("transaction ID mismatch".to_string()))
                } else {
                    Ok(vec![0xFF, 0xD8, 0xFF, 0xD9])
                }
            },
            || {
                proto_reconnects.set(proto_reconnects.get() + 1);
                Ok(())
            },
            || {},
            4,
        );
        assert!(recovered.is_ok());
        assert_eq!(proto_reconnects.get(), 1);

        let ptp_reconnects = Cell::new(0);
        let err = live_frame_with_recovery(
            || Err::<Vec<u8>, _>(CameraError::Ptp(0x2002)),
            || {
                ptp_reconnects.set(ptp_reconnects.get() + 1);
                Ok(())
            },
            || {},
            4,
        );
        assert!(matches!(err, Err(CameraError::Ptp(0x2002))));
        assert_eq!(ptp_reconnects.get(), 0);
    }

    #[test]
    fn set_captures_dir_redirects_subsequent_captures_live() {
        let dir_a = TempDir::new("captures-dir-a");
        let dir_b = TempDir::new("captures-dir-b");
        let log = Arc::new(Mutex::new(Vec::new()));
        let log_for_factory = Arc::clone(&log);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                log: Arc::clone(&log_for_factory),
                ..Default::default()
            })))
        });
        let coord = CameraCoordinator::start(factory, dir_a.path.clone(), Duration::from_millis(0));

        let shot1 = coord.capture_blocking().expect("first capture succeeds");
        let shot1_path = shot1.path.as_ref().expect("shot1 saved path");
        assert_eq!(shot1_path.parent(), Some(dir_a.path.as_path()));
        assert!(shot1_path.is_file());

        coord.set_captures_dir(dir_b.path.clone());
        assert_eq!(coord.captures_dir(), dir_b.path);

        let shot2 = coord.capture_blocking().expect("second capture succeeds");
        let shot2_path = shot2.path.as_ref().expect("shot2 saved path");
        assert_eq!(shot2_path.parent(), Some(dir_b.path.as_path()));
        assert!(shot2_path.is_file());

        coord.set_save_to_disk(false);
        assert!(!coord.save_to_disk());
        let dir_c = TempDir::new("ram-only-unused");
        let unused_sub = dir_c.path.join("never-created");
        coord.set_captures_dir(unused_sub.clone());

        let shot3 = coord
            .capture_blocking()
            .expect("ram-only capture succeeds without creating folder");
        assert!(shot3.path.is_none());
        assert!(!unused_sub.exists(), "ram-only mode must not create folder");
        assert_eq!(&shot3.jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(shot3.bytes, shot3.jpeg.len() as u64);

        coord.set_save_to_disk(true);
        assert!(coord.save_to_disk());
        let shot4 = coord
            .capture_blocking()
            .expect("capture after re-enabling disk save succeeds");
        let shot4_path = shot4.path.as_ref().expect("shot4 saved path");
        assert!(shot4_path.is_file());
        assert_eq!(shot4_path.parent(), Some(unused_sub.as_path()));

        assert!(!coord.instant_shutter());
        coord.set_instant_shutter(true);
        assert!(coord.instant_shutter());
        let _shot5 = coord
            .capture_blocking()
            .expect("instant shutter capture succeeds");
        {
            let events = log.lock().unwrap();
            assert!(
                events.iter().any(|(op, _)| *op == "capture_instant"),
                "expected skip_af=true to reach backend: {events:?}"
            );
        }

        coord.shutdown();
    }

    #[test]
    fn probe_status_blocking_recovers_from_claimed_immediately_without_hotplug_wait() {
        let dir = TempDir::new("probe-blocking-claimed");
        let claimed = Arc::new(AtomicBool::new(true));
        let claimed_for_factory = Arc::clone(&claimed);
        let factory: CameraFactory = Arc::new(move || {
            if claimed_for_factory.load(Ordering::SeqCst) {
                Err(CameraError::Claimed("ptpcamerad".to_string()))
            } else {
                Ok(Box::new(FakeBackend::new(FakeBackendConfig::default())))
            }
        });

        let coord = CameraCoordinator::start(factory, dir.path.clone(), Duration::from_millis(0));
        let initial = coord.probe_status_blocking();
        assert_eq!(initial.camera, CameraConnection::Claimed);

        claimed.store(false, Ordering::SeqCst);
        let start = Instant::now();
        let recovered = coord.probe_status_blocking();
        let elapsed = start.elapsed();

        assert_eq!(recovered.camera, CameraConnection::Connected);
        assert!(
            elapsed < HOT_PLUG_PROBE_INTERVAL,
            "blocking probe waited too long: {elapsed:?}"
        );
        coord.shutdown();
    }
}
