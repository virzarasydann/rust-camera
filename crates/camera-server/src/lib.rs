//! HTTP host for the Canon EOS 3000D on port 4001.
//!
//! The binary in `main.rs` is a thin wrapper around `run()`.
//! The CLI `serve` subcommand calls the same `run()`, while
//! `start_embedded()` lets `camera-desktop` embed the same HTTP
//! bridge in-process on top of a shared `CameraCoordinator`.

pub mod coordinator;
pub mod routes;

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

pub use coordinator::{
    default_camera_factory, CameraConnection, CameraCoordinator, CameraFactory, CameraMode,
    CaptureError, CoordinatorStatus, LiveFrame, LiveSubscription, StoredCapture,
};
pub use routes::{
    is_allowed_origin, router, router_with_bridge_url, validate_capture_filename,
};

const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(200);
const DEFAULT_BRIDGE_ADDR: [u8; 4] = [127, 0, 0, 1];
const DEFAULT_BRIDGE_PORT: u16 = 4001;
const DEFAULT_MIRROR_SETTLE: Duration = Duration::from_millis(900);

/// Handle to an embedded HTTP bridge running on an internal Tokio runtime thread.
pub struct ServerHandle {
    addr: SocketAddr,
    coordinator: Arc<CameraCoordinator>,
    shutdown_tx: Option<watch::Sender<bool>>,
    server_thread: Option<std::thread::JoinHandle<()>>,
}

impl ServerHandle {
    /// Bound socket address of the embedded HTTP server.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Shared camera coordinator serving requests for this bridge.
    pub fn coordinator(&self) -> Arc<CameraCoordinator> {
        Arc::clone(&self.coordinator)
    }

    /// Gracefully stop the HTTP server and wait for its bound port to release.
    /// Does not shut down the shared `CameraCoordinator`.
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(thread) = self.server_thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

async fn wait_for_shutdown_signal(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

async fn serve_with_shutdown(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    mut graceful_rx: watch::Receiver<bool>,
    trigger: impl std::future::Future<Output = ()>,
) -> Result<(), String> {
    let serve = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            wait_for_shutdown_signal(&mut graceful_rx).await;
        })
        .into_future();
    tokio::pin!(serve);
    tokio::select! {
        res = &mut serve => res.map_err(|err| format!("HTTP host failed: {err}")),
        _ = trigger => {
            let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, &mut serve).await;
            Ok(())
        }
    }
}

/// Serve the HTTP bridge backed by `coordinator` on an already-bound `std::net::TcpListener`.
pub fn start_embedded_listener(
    listener: std::net::TcpListener,
    coordinator: Arc<CameraCoordinator>,
) -> Result<ServerHandle, String> {
    let actual_addr = listener
        .local_addr()
        .map_err(|err| format!("failed to read bound listener address: {err}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|err| format!("failed to configure listener on {actual_addr}: {err}"))?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

    let coord_for_thread = Arc::clone(&coordinator);
    let bridge_url = format!("http://{actual_addr}");

    let thread = std::thread::Builder::new()
        .name("camera-server-http".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = ready_tx.send(Err(format!("failed to start async runtime: {err}")));
                    return;
                }
            };

            runtime.block_on(async move {
                let listener = match tokio::net::TcpListener::from_std(listener) {
                    Ok(listener) => listener,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!(
                            "failed to register listener on {actual_addr}: {err}"
                        )));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));

                let app = routes::router_with_shutdown(
                    coord_for_thread,
                    bridge_url,
                    Some(shutdown_rx.clone()),
                );
                let mut select_rx = shutdown_rx.clone();
                if let Err(err) = serve_with_shutdown(
                    listener,
                    app,
                    shutdown_rx,
                    async move {
                        wait_for_shutdown_signal(&mut select_rx).await;
                    },
                )
                .await
                {
                    eprintln!("camera-server: {err}");
                }
            });

            runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
        })
        .map_err(|err| format!("failed to spawn HTTP server thread: {err}"))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(ServerHandle {
            addr: actual_addr,
            coordinator,
            shutdown_tx: Some(shutdown_tx),
            server_thread: Some(thread),
        }),
        Ok(Err(err)) => {
            let _ = thread.join();
            Err(err)
        }
        Err(err) => {
            let _ = thread.join();
            Err(format!("HTTP server thread exited before starting: {err}"))
        }
    }
}

/// Bind `addr` synchronously and serve the HTTP bridge backed by `coordinator`.
/// Returns `Err(...)` immediately if `addr` is already in use.
pub fn start_embedded(
    addr: SocketAddr,
    coordinator: Arc<CameraCoordinator>,
) -> Result<ServerHandle, String> {
    let listener =
        std::net::TcpListener::bind(addr).map_err(|err| format!("cannot bind {addr}: {err}"))?;
    start_embedded_listener(listener, coordinator)
}

async fn bind_and_serve(
    addr: SocketAddr,
    factory: CameraFactory,
    captures_dir: std::path::PathBuf,
    trigger: impl std::future::Future<Output = ()>,
) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| format!("cannot bind {addr}: {err}"))?;
    let actual_addr = listener.local_addr().unwrap_or(addr);

    let coordinator = Arc::new(CameraCoordinator::start(
        factory,
        captures_dir,
        DEFAULT_MIRROR_SETTLE,
    ));

    eprintln!(
        "camera-server {} listening on {actual_addr}",
        camera_core::version()
    );
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let app = routes::router_with_shutdown(
        Arc::clone(&coordinator),
        format!("http://{actual_addr}"),
        Some(shutdown_rx.clone()),
    );
    let result = serve_with_shutdown(listener, app, shutdown_rx, async {
        trigger.await;
        let _ = shutdown_tx.send(true);
    })
    .await;

    coordinator.shutdown();
    result
}

/// Start the HTTP host on `127.0.0.1:4001` and serve until Ctrl-C.
/// Builds its own multi-threaded Tokio runtime, so callers do not need one.
pub fn run() -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("failed to start async runtime: {err}"))?;

    let addr = SocketAddr::from((DEFAULT_BRIDGE_ADDR, DEFAULT_BRIDGE_PORT));
    runtime.block_on(bind_and_serve(
        addr,
        default_camera_factory(),
        std::path::PathBuf::from("captures"),
        async {
            let _ = tokio::signal::ctrl_c().await;
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn bind_and_serve_port_conflict_returns_err_without_calling_camera_factory() {
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("bind occupied port");
        let occupied_addr = occupied.local_addr().expect("read occupied addr");

        let open_calls = Arc::new(AtomicUsize::new(0));
        let open_calls_for_factory = Arc::clone(&open_calls);
        let factory: CameraFactory = Arc::new(move || {
            open_calls_for_factory.fetch_add(1, Ordering::SeqCst);
            Err(camera_core::CameraError::NotFound)
        });

        let err = bind_and_serve(
            occupied_addr,
            factory,
            std::env::temp_dir().join("camera-server-bind-conflict-test"),
            std::future::pending::<()>(),
        )
        .await
        .expect_err("port conflict must fail bind_and_serve");

        assert!(err.contains("cannot bind"), "unexpected error: {err}");
        assert_eq!(
            open_calls.load(Ordering::SeqCst),
            0,
            "port conflict must fail before spawning coordinator or probing USB"
        );
    }

    #[test]
    fn start_embedded_listener_serves_prebound_socket_and_shuts_down_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "camera-server-listener-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let expected_addr = listener.local_addr().expect("read listener addr");
        let factory: CameraFactory = Arc::new(|| Err(camera_core::CameraError::NotFound));
        let coord = Arc::new(CameraCoordinator::start(
            factory,
            dir.clone(),
            Duration::from_millis(10),
        ));

        let handle = start_embedded_listener(listener, Arc::clone(&coord))
            .expect("start_embedded_listener should serve pre-bound listener");
        assert_eq!(handle.addr(), expected_addr);

        handle.shutdown();
        std::net::TcpListener::bind(expected_addr)
            .expect("pre-bound port should be released after shutdown");
        coord.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
