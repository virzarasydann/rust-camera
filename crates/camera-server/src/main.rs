//! `camera-server`: HTTP host for the Canon EOS 3000D on port 4001.
//!
//! Thin wrapper around `camera_server::run()`; the routes live in
//! `routes.rs` and the CLI `serve` subcommand calls the same
//! `run()`.

fn main() {
    if let Err(err) = camera_server::run() {
        eprintln!("camera-server: {err}");
        std::process::exit(1);
    }
}
