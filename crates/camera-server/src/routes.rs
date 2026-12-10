//! HTTP routes for the camera bridge on port 4001.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::{Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use camera_core::CameraError;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::coordinator::{CameraConnection, CameraCoordinator, CaptureError};

const DEFAULT_BRIDGE_URL: &str = "http://127.0.0.1:4001";
const ALLOWED_METHODS: &str = "GET, POST, OPTIONS";
const ALLOWED_HEADERS: &str = "Content-Type";
const EXPOSED_HEADERS: &str = "X-Image-Width, X-Image-Height, X-Capture-Filename";

struct RouterState {
    coordinator: Arc<CameraCoordinator>,
    bridge_url: String,
    shutdown_rx: Option<watch::Receiver<bool>>,
    last_ram_capture: Mutex<Option<(String, Arc<Vec<u8>>)>>,
}

fn parse_allowed_origins(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn allowed_origins_from_env() -> Vec<String> {
    std::env::var("CAMERA_ALLOWED_ORIGINS")
        .map(|raw| parse_allowed_origins(&raw))
        .unwrap_or_default()
}

fn is_loopback_with_port(origin: &str, prefix: &str) -> bool {
    let Some(port) = origin.strip_prefix(prefix) else {
        return false;
    };
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

/// Validate an incoming `Origin` header against the allowed Prithalize and loopback origins.
pub fn is_allowed_origin(origin: &str, extra_allowed: &[String]) -> bool {
    if matches!(
        origin,
        "https://prithalize.my.id"
            | "https://www.prithalize.my.id"
            | "http://localhost"
            | "http://127.0.0.1"
    ) {
        return true;
    }
    if is_loopback_with_port(origin, "http://localhost:")
        || is_loopback_with_port(origin, "http://127.0.0.1:")
    {
        return true;
    }
    extra_allowed
        .iter()
        .any(|allowed| !allowed.is_empty() && allowed == origin)
}

/// Validate a capture filename under `/captures/:filename`, rejecting traversal and non-JPEGs.
pub fn validate_capture_filename(name: &str) -> Result<&str, &'static str> {
    if name.is_empty() {
        return Err("capture filename cannot be empty");
    }
    if name.starts_with('.') {
        return Err("capture filename cannot start with '.'");
    }
    let stem = name
        .strip_suffix(".jpg")
        .ok_or("capture filename must end with .jpg")?;
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("capture filename contains invalid characters");
    }
    Ok(name)
}

/// Map a camera error to an HTTP status.
fn camera_error_status(err: &CameraError) -> StatusCode {
    if err.is_disconnect() {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    match err {
        CameraError::Claimed(_) | CameraError::MultipleDevices(_) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn capture_error_status(err: &CaptureError) -> StatusCode {
    match err {
        CaptureError::Busy => StatusCode::CONFLICT,
        CaptureError::Camera(cam_err) => camera_error_status(cam_err),
    }
}

fn error_json(code: StatusCode, message: &str) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "error": message })))
}

fn capture_error_response(err: &CaptureError) -> (StatusCode, Json<Value>) {
    error_json(capture_error_status(err), &err.to_string())
}

fn jpeg_response(body: impl Into<Body>) -> Response {
    ([(header::CONTENT_TYPE, "image/jpeg")], body.into()).into_response()
}

async fn cors_middleware(req: Request<Body>, next: Next) -> Response {
    let extra = allowed_origins_from_env();
    let allowed_origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .filter(|origin| is_allowed_origin(origin, &extra))
        .and_then(|origin| HeaderValue::from_str(origin).ok());

    let mut response = if req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };

    if let Some(origin_header) = allowed_origin {
        let headers = response.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin_header);
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static(ALLOWED_METHODS),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(ALLOWED_HEADERS),
        );
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static(EXPOSED_HEADERS),
        );
        headers.insert(
            HeaderName::from_static("access-control-allow-private-network"),
            HeaderValue::from_static("true"),
        );
    }

    response
}

async fn wait_for_shutdown(shutdown_rx: &mut Option<watch::Receiver<bool>>) {
    match shutdown_rx {
        Some(rx) => {
            while !*rx.borrow_and_update() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }
        None => std::future::pending::<()>().await,
    }
}

/// GET /status: report camera connectivity, model, coordinator mode, bridge URL, and any error.
async fn get_status(State(state): State<Arc<RouterState>>) -> (StatusCode, Json<Value>) {
    let status = state.coordinator.probe_status().await;
    (
        StatusCode::OK,
        Json(json!({
            "camera": status.camera,
            "model": status.model,
            "mode": status.mode,
            "bridge_url": state.bridge_url,
            "save_to_disk": state.coordinator.save_to_disk(),
            "instant_shutter": state.coordinator.instant_shutter(),
            "error": status.error,
        })),
    )
}

/// GET /live: stream shared MJPEG frames, returning 503 if disconnected on initial connect.
async fn get_live(State(state): State<Arc<RouterState>>) -> Response {
    let status = state.coordinator.probe_status().await;
    if status.camera != CameraConnection::Connected {
        let message = status.error.as_deref().unwrap_or(match status.camera {
            CameraConnection::Claimed => "camera is claimed by another driver or process",
            CameraConnection::NotConnected => "no camera connected",
            CameraConnection::Connected => unreachable!(),
        });
        return error_json(StatusCode::SERVICE_UNAVAILABLE, message).into_response();
    }

    let mut sub = state.coordinator.subscribe_live();
    let mut shutdown_rx = state.shutdown_rx.clone();
    let stream = async_stream::stream! {
        let mut last_seq: u64 = 0;
        loop {
            let maybe_frame = sub.receiver().borrow_and_update().clone();
            if let Some(frame) = maybe_frame {
                if frame.seq > last_seq {
                    last_seq = frame.seq;
                    let mut chunk = Vec::with_capacity(frame.jpeg.len() + 64);
                    chunk.extend_from_slice(b"--frame\r\n");
                    chunk.extend_from_slice(b"Content-Type: image/jpeg\r\n");
                    chunk.extend_from_slice(
                        format!("Content-Length: {}\r\n\r\n", frame.jpeg.len()).as_bytes(),
                    );
                    chunk.extend_from_slice(&frame.jpeg);
                    chunk.extend_from_slice(b"\r\n");
                    yield Ok::<_, std::io::Error>(Bytes::from(chunk));
                }
            }
            let keep_streaming = tokio::select! {
                res = sub.receiver().changed() => res.is_ok(),
                _ = wait_for_shutdown(&mut shutdown_rx) => false,
            };
            if !keep_streaming {
                break;
            }
        }
    };

    (
        [(
            header::CONTENT_TYPE,
            "multipart/x-mixed-replace; boundary=frame",
        )],
        Body::from_stream(stream),
    )
        .into_response()
}

/// GET /preview.jpg: return a single Live View JPEG frame.
async fn get_preview(State(state): State<Arc<RouterState>>) -> Response {
    match state.coordinator.preview_frame().await {
        Ok(jpeg) => jpeg_response(Bytes::copy_from_slice(&jpeg)),
        Err(err) => capture_error_response(&err).into_response(),
    }
}

/// POST /capture: trigger a still capture and return JSON metadata including fetch URL.
async fn post_capture(State(state): State<Arc<RouterState>>) -> Response {
    match state.coordinator.capture().await {
        Ok(stored) => {
            let base = state.bridge_url.trim_end_matches('/');
            let url = format!("{base}/captures/{}", stored.filename);
            let saved = stored.path.is_some();
            {
                let mut cache = state
                    .last_ram_capture
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if saved {
                    *cache = None;
                } else {
                    *cache = Some((stored.filename.clone(), Arc::clone(&stored.jpeg)));
                }
            }
            (
                StatusCode::OK,
                Json(json!({
                    "id": stored.id,
                    "filename": stored.filename,
                    "path": stored.path.as_ref().map(|p| p.display().to_string()),
                    "saved": saved,
                    "url": url,
                    "width": stored.width,
                    "height": stored.height,
                    "bytes": stored.bytes,
                })),
            )
                .into_response()
        }
        Err(err) => capture_error_response(&err).into_response(),
    }
}

/// POST /capture.jpg: trigger a still capture and return the JPEG directly with dimension headers.
async fn post_capture_jpg(State(state): State<Arc<RouterState>>) -> Response {
    let stored = match state.coordinator.capture().await {
        Ok(stored) => stored,
        Err(err) => return capture_error_response(&err).into_response(),
    };
    let Ok(filename_header) = HeaderValue::from_str(&stored.filename) else {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "captured filename is not a valid HTTP header value",
        )
        .into_response();
    };
    let bytes = Arc::try_unwrap(stored.jpeg).unwrap_or_else(|arc| (*arc).clone());
    let mut response = jpeg_response(Bytes::from(bytes));
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("x-image-width"),
        HeaderValue::from_str(&stored.width.to_string()).expect("digits are valid header value"),
    );
    headers.insert(
        HeaderName::from_static("x-image-height"),
        HeaderValue::from_str(&stored.height.to_string()).expect("digits are valid header value"),
    );
    headers.insert(
        HeaderName::from_static("x-capture-filename"),
        filename_header,
    );
    response
}

/// GET /captures/:filename: serve a previously captured JPEG after strict filename validation.
async fn get_capture_file(
    State(state): State<Arc<RouterState>>,
    Path(filename): Path<String>,
) -> Response {
    let valid_name = match validate_capture_filename(&filename) {
        Ok(name) => name,
        Err(msg) => return error_json(StatusCode::BAD_REQUEST, msg).into_response(),
    };
    let cached = {
        let cache = state
            .last_ram_capture
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .as_ref()
            .filter(|(name, _)| name == valid_name)
            .map(|(_, bytes)| Arc::clone(bytes))
    };
    if let Some(bytes) = cached {
        return jpeg_response(Bytes::copy_from_slice(&bytes));
    }
    let path = state.coordinator.captures_dir().join(valid_name);
    let meta = match tokio::fs::symlink_metadata(&path).await {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return error_json(StatusCode::NOT_FOUND, "capture not found").into_response();
        }
        Err(err) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("failed to inspect capture {}: {err}", path.display()),
            )
            .into_response();
        }
    };
    if meta.file_type().is_symlink() {
        return error_json(StatusCode::BAD_REQUEST, "symlinks are not allowed").into_response();
    }
    if !meta.file_type().is_file() {
        return error_json(StatusCode::NOT_FOUND, "capture not found").into_response();
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => jpeg_response(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            error_json(StatusCode::NOT_FOUND, "capture not found").into_response()
        }
        Err(err) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("failed to read capture {}: {err}", path.display()),
        )
        .into_response(),
    }
}

/// Build the camera bridge router using the default `http://127.0.0.1:4001` bridge URL.
pub fn router(coordinator: Arc<CameraCoordinator>) -> Router {
    router_with_bridge_url(coordinator, DEFAULT_BRIDGE_URL.to_string())
}

/// Build the camera bridge router using an explicit `bridge_url` for `/status` and `/capture`.
pub fn router_with_bridge_url(
    coordinator: Arc<CameraCoordinator>,
    bridge_url: String,
) -> Router {
    router_with_shutdown(coordinator, bridge_url, None)
}

pub(crate) fn router_with_shutdown(
    coordinator: Arc<CameraCoordinator>,
    bridge_url: String,
    shutdown_rx: Option<watch::Receiver<bool>>,
) -> Router {
    let state = Arc::new(RouterState {
        coordinator,
        bridge_url,
        shutdown_rx,
        last_ram_capture: Mutex::new(None),
    });
    Router::new()
        .route("/status", get(get_status))
        .route("/live", get(get_live))
        .route("/preview.jpg", get(get_preview))
        .route("/capture", post(post_capture))
        .route("/capture.jpg", post(post_capture_jpg))
        .route("/captures/:filename", get(get_capture_file))
        .with_state(state)
        .layer(middleware::from_fn(cors_middleware))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::{CameraFactory, LiveFrame};
    use camera_core::{CameraBackend, CapturedImage};
    use serde_json::Value;
    use std::io::{Read, Write};
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Notify;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "camera-server-routes-{label}-{}-{n}",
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
        width: u32,
        height: u32,
        capture_gate: Option<(Arc<Notify>, Arc<(Mutex<bool>, Condvar)>)>,
    }

    impl Default for FakeBackendConfig {
        fn default() -> Self {
            Self {
                model: "Canon EOS 3000D (Fake)".to_string(),
                width: 5184,
                height: 3456,
                capture_gate: None,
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
            Ok(())
        }

        fn start_live_view(&self) -> Result<(), CameraError> {
            Ok(())
        }

        fn stop_live_view(&self) {}

        fn live_view_frame(&self) -> Result<Vec<u8>, CameraError> {
            std::thread::sleep(Duration::from_millis(10));
            let n = self.live_calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(minimal_jpeg((n & 0xFF) as u8))
        }

        fn capture_bytes(&self) -> Result<CapturedImage, CameraError> {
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
                width: self.cfg.width,
                height: self.cfg.height,
            })
        }
    }

    struct HttpResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl HttpResponse {
        fn header(&self, name: &str) -> Option<&str> {
            let needle = name.to_ascii_lowercase();
            self.headers
                .iter()
                .find(|(k, _)| k == &needle)
                .map(|(_, v)| v.as_str())
        }

        fn body_text(&self) -> String {
            String::from_utf8_lossy(&self.body).into_owned()
        }
    }

    fn parse_http_response(raw: &[u8]) -> HttpResponse {
        let sep = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("missing HTTP header terminator");
        let head = std::str::from_utf8(&raw[..sep]).expect("invalid UTF-8 headers");
        let mut lines = head.split("\r\n");
        let status_line = lines.next().expect("missing HTTP status line");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .expect("missing status code")
            .parse::<u16>()
            .expect("invalid status code");
        let mut headers = Vec::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        HttpResponse {
            status,
            headers,
            body: raw[sep + 4..].to_vec(),
        }
    }

    async fn send_http(addr: SocketAddr, request: &str) -> HttpResponse {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        parse_http_response(&buf)
    }

    fn send_http_blocking(addr: SocketAddr, request: &str) -> HttpResponse {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).unwrap();
        parse_http_response(&buf)
    }

    async fn spawn_router(app: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, task)
    }

    async fn next_live_frame(
        rx: &mut tokio::sync::watch::Receiver<Option<LiveFrame>>,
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

    fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
        if needle.is_empty() || haystack.len() < needle.len() {
            return 0;
        }
        haystack.windows(needle.len()).filter(|w| *w == needle).count()
    }

    async fn read_until_part_count(
        stream: &mut tokio::net::TcpStream,
        buf: &mut Vec<u8>,
        target_parts: usize,
    ) {
        let mut chunk = [0u8; 4096];
        tokio::time::timeout(Duration::from_secs(4), async {
            while count_occurrences(buf, b"--frame\r\nContent-Type: image/jpeg\r\n") < target_parts {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "MJPEG stream ended unexpectedly before {target_parts} parts");
                buf.extend_from_slice(&chunk[..n]);
            }
        })
        .await
        .expect("timed out waiting for MJPEG multipart frame");
    }

    fn connected_coordinator(dir: &TempDir) -> Arc<CameraCoordinator> {
        let factory: CameraFactory =
            Arc::new(|| Ok(Box::new(FakeBackend::new(FakeBackendConfig::default()))));
        Arc::new(CameraCoordinator::start(
            factory,
            dir.path.clone(),
            Duration::from_millis(20),
        ))
    }

    fn disconnected_coordinator(dir: &TempDir) -> Arc<CameraCoordinator> {
        let factory: CameraFactory = Arc::new(|| Err(CameraError::NotFound));
        Arc::new(CameraCoordinator::start(
            factory,
            dir.path.clone(),
            Duration::from_millis(20),
        ))
    }

    #[test]
    fn disconnect_errors_map_to_503() {
        assert_eq!(
            camera_error_status(&CameraError::NotFound),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            camera_error_status(&CameraError::Usb("No such device".to_string())),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            camera_error_status(&CameraError::Usb("Operation timed out".to_string())),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            camera_error_status(&CameraError::Usb("Input/Output Error".to_string())),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            camera_error_status(&CameraError::Claimed("busy".to_string())),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            camera_error_status(&CameraError::MultipleDevices(vec![0x32d9])),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            camera_error_status(&CameraError::Ptp(0x2001)),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            camera_error_status(&CameraError::Protocol("bad".to_string())),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            camera_error_status(&CameraError::Usb("Input/output error".to_string())),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn allowed_origins_accept_prithalize_localhost_and_reject_untrusted() {
        let extra = parse_allowed_origins(" https://staging.prithalize.my.id , ");
        assert_eq!(extra, vec!["https://staging.prithalize.my.id"]);
        assert!(is_allowed_origin("https://prithalize.my.id", &extra));
        assert!(is_allowed_origin("https://www.prithalize.my.id", &extra));
        assert!(is_allowed_origin("http://localhost:5173", &extra));
        assert!(is_allowed_origin("http://localhost", &extra));
        assert!(is_allowed_origin("http://127.0.0.1:4001", &extra));
        assert!(is_allowed_origin("http://127.0.0.1", &extra));
        assert!(is_allowed_origin(
            "https://staging.prithalize.my.id",
            &extra
        ));

        assert!(!is_allowed_origin("https://evil.example", &extra));
        assert!(!is_allowed_origin(
            "https://prithalize.my.id.evil.com",
            &extra
        ));
        assert!(!is_allowed_origin("http://prithalize.my.id", &extra));
        assert!(!is_allowed_origin("http://localhost.evil.com", &extra));
        assert!(!is_allowed_origin("http://localhost:99999", &extra));
        assert!(!is_allowed_origin("http://localhost:", &extra));
    }

    #[test]
    fn validate_capture_filename_rejects_traversal_and_non_jpg() {
        assert_eq!(
            validate_capture_filename("capture-1733000000-1.jpg"),
            Ok("capture-1733000000-1.jpg")
        );
        assert!(validate_capture_filename("../Cargo.toml").is_err());
        assert!(validate_capture_filename("sub/file.jpg").is_err());
        assert!(validate_capture_filename(r"a\b.jpg").is_err());
        assert!(validate_capture_filename(".hidden.jpg").is_err());
        assert!(validate_capture_filename("file.png").is_err());
        assert!(validate_capture_filename("").is_err());
    }

    #[tokio::test]
    async fn options_preflight_sets_cors_and_private_network_headers() {
        let dir = TempDir::new("cors-options");
        let coord = disconnected_coordinator(&dir);
        let (addr, server_task) = spawn_router(router(Arc::clone(&coord))).await;

        let allowed = send_http(
            addr,
            "OPTIONS /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://prithalize.my.id\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Private-Network: true\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(allowed.status, 204);
        assert_eq!(
            allowed.header("access-control-allow-origin"),
            Some("https://prithalize.my.id")
        );
        assert_eq!(
            allowed.header("access-control-allow-private-network"),
            Some("true")
        );
        assert_eq!(allowed.header("vary"), Some("Origin"));
        assert_eq!(
            allowed.header("access-control-expose-headers"),
            Some("X-Image-Width, X-Image-Height, X-Capture-Filename")
        );

        let blocked = send_http(
            addr,
            "OPTIONS /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Private-Network: true\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(blocked.status, 204);
        assert_eq!(blocked.header("access-control-allow-origin"), None);
        assert_eq!(blocked.header("access-control-allow-private-network"), None);

        server_task.abort();
        coord.shutdown();
    }

    #[tokio::test]
    async fn capture_json_and_get_captures_serve_jpeg_while_live_active() {
        let dir = TempDir::new("capture-json");
        let coord = connected_coordinator(&dir);
        let mut sub = coord.subscribe_live();
        let first_frame = next_live_frame(sub.receiver(), 0).await;

        let (addr, server_task) = spawn_router(router(Arc::clone(&coord))).await;

        let res = send_http(
            addr,
            "POST /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://prithalize.my.id\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(res.status, 200, "body: {}", res.body_text());
        assert_eq!(
            res.header("access-control-allow-origin"),
            Some("https://prithalize.my.id")
        );
        assert_eq!(
            res.header("access-control-allow-private-network"),
            Some("true")
        );

        let body: Value = serde_json::from_slice(&res.body).unwrap();
        let filename = body["filename"].as_str().expect("missing filename");
        assert!(body["id"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(body["path"].as_str().is_some_and(|s| !s.is_empty()));
        let url = body["url"].as_str().expect("missing url");
        assert!(
            url.starts_with("http://127.0.0.1:4001/captures/"),
            "unexpected url: {url}"
        );
        assert_eq!(url, format!("http://127.0.0.1:4001/captures/{filename}"));
        assert_eq!(body["width"], 5184);
        assert_eq!(body["height"], 3456);
        assert!(body["bytes"].as_u64().is_some_and(|n| n > 0));

        let fetch_ok = send_http(
            addr,
            &format!(
                "GET /captures/{filename} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(fetch_ok.status, 200);
        assert_eq!(fetch_ok.header("content-type"), Some("image/jpeg"));
        assert!(fetch_ok.body.starts_with(&[0xFF, 0xD8]));

        let fetch_missing = send_http(
            addr,
            "GET /captures/capture-missing.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(fetch_missing.status, 404);

        let fetch_traversal = send_http(
            addr,
            "GET /captures/..%2Fsecret.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(fetch_traversal.status, 400);

        let resumed_frame = next_live_frame(sub.receiver(), first_frame.seq).await;
        assert!(resumed_frame.seq > first_frame.seq);

        drop(sub);
        server_task.abort();
        coord.shutdown();
    }

    #[tokio::test]
    async fn post_capture_jpg_returns_raw_jpeg_with_dimension_headers() {
        let dir = TempDir::new("capture-jpg");
        let coord = connected_coordinator(&dir);
        let (addr, server_task) = spawn_router(router(Arc::clone(&coord))).await;

        let res = send_http(
            addr,
            "POST /capture.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://localhost:5173\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(res.status, 200, "body: {}", res.body_text());
        assert_eq!(res.header("content-type"), Some("image/jpeg"));
        assert_eq!(res.header("x-image-width"), Some("5184"));
        assert_eq!(res.header("x-image-height"), Some("3456"));
        let filename = res
            .header("x-capture-filename")
            .expect("missing X-Capture-Filename");
        assert!(filename.ends_with(".jpg"));
        assert_eq!(
            res.header("access-control-allow-origin"),
            Some("http://localhost:5173")
        );
        assert_eq!(
            res.header("access-control-expose-headers"),
            Some("X-Image-Width, X-Image-Height, X-Capture-Filename")
        );
        assert!(res.body.starts_with(&[0xFF, 0xD8]));

        server_task.abort();
        coord.shutdown();
    }

    #[tokio::test]
    async fn concurrent_capture_returns_409_and_disconnected_live_returns_503() {
        let dir_busy = TempDir::new("concurrent-409");
        let entered = Arc::new(Notify::new());
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let entered_clone = Arc::clone(&entered);
        let gate_clone = Arc::clone(&gate);
        let factory: CameraFactory = Arc::new(move || {
            Ok(Box::new(FakeBackend::new(FakeBackendConfig {
                capture_gate: Some((Arc::clone(&entered_clone), Arc::clone(&gate_clone))),
                ..Default::default()
            })))
        });
        let busy_coord = Arc::new(CameraCoordinator::start(
            factory,
            dir_busy.path.clone(),
            Duration::from_millis(10),
        ));
        let (busy_addr, busy_task) = spawn_router(router(Arc::clone(&busy_coord))).await;

        let first_task = tokio::spawn(async move {
            send_http(
                busy_addr,
                "POST /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("first capture never reached backend");

        let second_res = send_http(
            busy_addr,
            "POST /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(second_res.status, 409);

        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let first_res = first_task.await.unwrap();
        assert_eq!(first_res.status, 200);
        busy_task.abort();
        busy_coord.shutdown();

        let dir_disc = TempDir::new("disconnected-503");
        let disc_coord = disconnected_coordinator(&dir_disc);
        let (disc_addr, disc_task) = spawn_router(router(Arc::clone(&disc_coord))).await;

        let live_res = send_http(
            disc_addr,
            "GET /live HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(live_res.status, 503);

        let preview_res = send_http(
            disc_addr,
            "GET /preview.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(preview_res.status, 503);

        disc_task.abort();
        disc_coord.shutdown();
    }

    #[tokio::test]
    async fn live_stream_delivers_mjpeg_across_capture_pause_and_status_reports_fields() {
        let dir = TempDir::new("live-mjpeg");
        let coord = connected_coordinator(&dir);
        let (addr, server_task) = spawn_router(router(Arc::clone(&coord))).await;

        let status_res = send_http(
            addr,
            "GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(status_res.status, 200);
        let status_json: Value = serde_json::from_slice(&status_res.body).unwrap();
        assert_eq!(status_json["camera"], "connected");
        assert_eq!(status_json["model"], "Canon EOS 3000D (Fake)");
        assert_eq!(status_json["mode"], "idle");
        assert_eq!(status_json["bridge_url"], "http://127.0.0.1:4001");
        assert!(status_json["error"].is_null());

        let preview_res = send_http(
            addr,
            "GET /preview.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(preview_res.status, 200);
        assert_eq!(preview_res.header("content-type"), Some("image/jpeg"));
        assert!(preview_res.body.starts_with(&[0xFF, 0xD8]));

        let mut live_stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        live_stream
            .write_all(b"GET /live HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut live_buf = Vec::new();
        read_until_part_count(&mut live_stream, &mut live_buf, 1).await;
        let head = String::from_utf8_lossy(&live_buf[..live_buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap()]);
        assert!(head.contains("200"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("multipart/x-mixed-replace; boundary=frame"),
            "{head}"
        );
        assert!(live_buf.windows(2).any(|w| w == [0xFF, 0xD8]));

        let cap_res = send_http(
            addr,
            "POST /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(cap_res.status, 200);

        let before_count = count_occurrences(&live_buf, b"--frame\r\nContent-Type: image/jpeg\r\n");
        read_until_part_count(&mut live_stream, &mut live_buf, before_count + 1).await;

        drop(live_stream);
        server_task.abort();
        coord.shutdown();
    }

    #[test]
    fn start_embedded_binds_and_shuts_down_cleanly_and_reports_port_in_use() {
        let dir = TempDir::new("embedded");
        let coord = disconnected_coordinator(&dir);
        let handle = crate::start_embedded(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            Arc::clone(&coord),
        )
        .expect("start_embedded should bind on ephemeral port");
        let bound_addr = handle.addr();
        assert_ne!(bound_addr.port(), 0);
        assert!(Arc::ptr_eq(&handle.coordinator(), &coord));

        let status_res = send_http_blocking(
            bound_addr,
            "GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(status_res.status, 200);
        let status_json: Value = serde_json::from_slice(&status_res.body).unwrap();
        assert_eq!(status_json["camera"], "not_connected");
        assert_eq!(status_json["bridge_url"], format!("http://{bound_addr}"));

        let in_use = crate::start_embedded(bound_addr, Arc::clone(&coord));
        assert!(in_use.is_err(), "binding occupied port should fail");

        handle.shutdown();

        std::net::TcpListener::bind(bound_addr)
            .expect("bound port should be released after ServerHandle::shutdown");
        coord.shutdown();
    }

    #[tokio::test]
    async fn get_captures_rejects_symlinks_and_directories() {
        let dir = TempDir::new("captures-hardening");
        let sub_dir = dir.path.join("dir.jpg");
        std::fs::create_dir(&sub_dir).unwrap();

        #[cfg(unix)]
        let _outside_dir = {
            let outside_dir = TempDir::new("captures-outside");
            let secret_path = outside_dir.path.join("secret.txt");
            std::fs::write(&secret_path, b"top-secret").unwrap();
            let link_path = dir.path.join("leak.jpg");
            std::os::unix::fs::symlink(&secret_path, &link_path).unwrap();
            outside_dir
        };

        let coord = disconnected_coordinator(&dir);
        let (addr, server_task) = spawn_router(router(Arc::clone(&coord))).await;

        let dir_res = send_http(
            addr,
            "GET /captures/dir.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(dir_res.status, 404, "directory body: {}", dir_res.body_text());

        #[cfg(unix)]
        {
            let link_res = send_http(
                addr,
                "GET /captures/leak.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(link_res.status, 400, "symlink body: {}", link_res.body_text());
            let body: Value = serde_json::from_slice(&link_res.body).unwrap();
            assert_eq!(body["error"], "symlinks are not allowed");
        }

        server_task.abort();
        coord.shutdown();
    }

    #[tokio::test]
    async fn memory_only_mode_serves_capture_jpg_and_json_without_writing_files() {
        let dir = TempDir::new("ram-only-routes");
        let unused_folder = dir.path.join("must-not-exist");
        let factory: CameraFactory =
            Arc::new(|| Ok(Box::new(FakeBackend::new(FakeBackendConfig::default()))));
        let coord = Arc::new(CameraCoordinator::start(
            factory,
            unused_folder.clone(),
            Duration::from_millis(10),
        ));
        coord.set_save_to_disk(false);
        coord.set_instant_shutter(true);

        let (addr, server_task) = spawn_router(router(Arc::clone(&coord))).await;

        let status_res = send_http(
            addr,
            "GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(status_res.status, 200);
        let status_json: Value = serde_json::from_slice(&status_res.body).unwrap();
        assert_eq!(status_json["save_to_disk"], false);
        assert_eq!(status_json["instant_shutter"], true);

        let jpg_res = send_http(
            addr,
            "POST /capture.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://prithalize.my.id\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(jpg_res.status, 200);
        assert_eq!(jpg_res.header("content-type"), Some("image/jpeg"));
        assert_eq!(jpg_res.header("x-image-width"), Some("5184"));
        assert_eq!(jpg_res.header("x-image-height"), Some("3456"));
        assert_eq!(&jpg_res.body[..2], &[0xFF, 0xD8]);
        assert!(!unused_folder.exists(), "POST /capture.jpg must not create folder");

        let json_res = send_http(
            addr,
            "POST /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(json_res.status, 200);
        let body: Value = serde_json::from_slice(&json_res.body).unwrap();
        assert_eq!(body["saved"], false);
        assert!(body["path"].is_null());
        let filename = body["filename"].as_str().expect("missing filename");
        assert!(!unused_folder.exists(), "POST /capture must not create folder");

        let get_res = send_http(
            addr,
            &format!("GET /captures/{filename} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(get_res.status, 200);
        assert_eq!(get_res.header("content-type"), Some("image/jpeg"));
        assert_eq!(&get_res.body[..2], &[0xFF, 0xD8]);

        server_task.abort();
        coord.shutdown();
    }
}
