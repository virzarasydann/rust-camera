//! `photobooth-cam`: CLI for the Canon EOS 3000D.
//!
//! Subcommands: `list`, `capture --output <path>`, `preview --output
//! <path>`, `serve`. The camera dial must be in a photo mode for
//! `capture` and `preview`; still shooting is invalid in Movie mode.
//! `serve` starts the HTTP host from Task 6 on port 4001.

use std::path::PathBuf;
use std::process::ExitCode;

use camera_core::ptp::parse_jpeg_dimensions;
use camera_core::Camera;
use clap::{Parser, Subcommand};

/// CLI for Canon EOS 3000D camera control.
#[derive(Parser)]
#[command(name = "photobooth-cam", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// List the connected Canon camera and print its device info.
    List,
    /// Capture one still and download the JPEG to a file.
    Capture {
        /// Path to write the captured JPEG to.
        #[arg(long)]
        output: PathBuf,
    },
    /// Fetch one Live View frame and save it as a JPEG.
    Preview {
        /// Path to write the Live View JPEG frame to.
        #[arg(long)]
        output: PathBuf,
    },
    /// Start the HTTP host on port 4001 (Task 6).
    Serve,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Commands) -> Result<(), String> {
    match command {
        Commands::List => {
            let camera = Camera::open().map_err(|err| err.to_string())?;
            let info = camera.device_info().map_err(|err| err.to_string())?;
            println!("manufacturer: {}", info.manufacturer);
            println!("model: {}", info.model);
            println!("device version: {}", info.device_version);
            println!("serial number: {}", info.serial_number);
            Ok(())
        }
        Commands::Capture { output } => {
            let camera = Camera::open().map_err(|err| err.to_string())?;
            let result = camera
                .capture_to(&output)
                .map_err(|err| err.to_string())?;
            println!(
                "captured {} ({}x{}, {} bytes)",
                result.path.display(),
                result.width,
                result.height,
                result.bytes
            );
            Ok(())
        }
        Commands::Preview { output } => {
            let camera = Camera::open().map_err(|err| err.to_string())?;
            let frame = camera
                .live_view_frame()
                .map_err(|err| err.to_string())?;
            let (width, height) =
                parse_jpeg_dimensions(&frame).map_err(|err| err.to_string())?;
            std::fs::write(&output, &frame).map_err(|err| {
                format!("failed to write preview to {}: {err}", output.display())
            })?;
            println!(
                "preview {} ({}x{}, {} bytes)",
                output.display(),
                width,
                height,
                frame.len()
            );
            Ok(())
        }
        Commands::Serve => camera_server::run(),
    }
}
