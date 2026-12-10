//! Persistent operator settings (saved photo folder) and HTTP bridge endpoint reference.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

fn default_save_to_disk() -> bool {
    true
}

/// Persisted desktop operator preferences stored as JSON in the user config directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    pub captures_dir: Option<PathBuf>,
    #[serde(default = "default_save_to_disk")]
    pub save_to_disk: bool,
    #[serde(default)]
    pub instant_shutter: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            captures_dir: None,
            save_to_disk: true,
            instant_shutter: false,
        }
    }
}

/// Documentation entry displayed in the Bridge API Endpoints info dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointDoc {
    pub method: &'static str,
    pub path: &'static str,
    pub response_type: &'static str,
    pub description: &'static str,
}

/// Complete list of local HTTP bridge endpoints served on `http://127.0.0.1:4001`.
pub const API_ENDPOINTS: &[EndpointDoc] = &[
    EndpointDoc {
        method: "GET",
        path: "/status",
        response_type: "JSON",
        description: "Checks whether the Canon camera is connected, its detected model name, current mode (idle, live, capturing), and any driver or USB error.",
    },
    EndpointDoc {
        method: "GET",
        path: "/live",
        response_type: "MJPEG stream",
        description: "Streams continuous Live View frames (multipart/x-mixed-replace) for an HTML <img> tag. Stays connected automatically when a capture fires.",
    },
    EndpointDoc {
        method: "GET",
        path: "/preview.jpg",
        response_type: "image/jpeg",
        description: "Returns a single Live View JPEG frame without keeping a continuous stream open.",
    },
    EndpointDoc {
        method: "POST",
        path: "/capture",
        response_type: "JSON",
        description: "Pauses Live View, shoots an 18MP JPEG into your saved photo folder, resumes Live View, and returns filename, dimensions, byte size, and download URL.",
    },
    EndpointDoc {
        method: "POST",
        path: "/capture.jpg",
        response_type: "image/jpeg",
        description: "Runs the same 18MP capture flow and returns raw JPEG bytes directly with X-Image-Width, X-Image-Height, and X-Capture-Filename headers.",
    },
    EndpointDoc {
        method: "GET",
        path: "/captures/:filename",
        response_type: "image/jpeg",
        description: "Downloads a previously captured JPEG from your active saved photo folder using the filename returned by POST /capture.",
    },
];

/// Default captures directory (`<cwd>/captures`, falling back to relative `captures`).
pub fn default_captures_dir() -> PathBuf {
    std::env::current_dir()
        .map(|cwd| cwd.join("captures"))
        .unwrap_or_else(|_| PathBuf::from("captures"))
}

/// Resolve the platform-standard JSON settings file path without external crate dependencies.
pub fn default_config_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|dir| dir.join("prithalize-cam").join("settings.json"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("prithalize-cam").join("settings.json"));
            }
        }
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".config").join("prithalize-cam").join("settings.json"))
    }
}

/// Load settings from `path`, returning defaults cleanly if missing or malformed.
pub fn load_settings_from(path: &Path) -> AppSettings {
    let Ok(raw) = fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str::<AppSettings>(&raw).unwrap_or_default()
}

/// Persist settings to `path`, creating parent directories as needed.
pub fn save_settings_to(path: &Path, settings: &AppSettings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "Could not create settings folder {}: {err}",
                parent.display()
            )
        })?;
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|err| format!("Could not serialize settings: {err}"))?;
    fs::write(path, json).map_err(|err| format!("Could not save settings to {}: {err}", path.display()))
}

/// Build the platform command to open a local folder in the OS file manager.
pub fn open_folder_command(path: &Path) -> (&'static str, Vec<String>) {
    let target = path.display().to_string();
    #[cfg(target_os = "macos")]
    {
        ("open", vec![target])
    }
    #[cfg(target_os = "windows")]
    {
        ("explorer", vec![target])
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        ("xdg-open", vec![target])
    }
}

/// Ensure `path` exists and open it in the system file manager.
pub fn open_folder_in_file_manager(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path)
        .map_err(|err| format!("Could not create folder {}: {err}", path.display()))?;
    let (program, args) = open_folder_command(path);
    std::process::Command::new(program)
        .args(&args)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Could not open folder ({program}): {err}"))
}

/// Validate and normalize a user-entered folder path before applying it.
pub fn validate_captures_folder_input(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Folder path cannot be empty. Pick a folder or enter a valid path.".to_string());
    }
    let path = PathBuf::from(trimmed);
    if path.exists() && !path.is_dir() {
        return Err(format!(
            "Path {} is a file, not a folder. Choose a directory instead.",
            path.display()
        ));
    }
    fs::create_dir_all(&path)
        .map_err(|err| format!("Could not use folder {}: {err}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "camera-desktop-settings-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn settings_save_and_load_round_trip_and_handle_malformed_json() {
        let dir = TempDir::new("roundtrip");
        let cfg = dir.path.join("nested").join("settings.json");

        assert_eq!(load_settings_from(&cfg), AppSettings::default());

        let chosen = dir.path.join("my-booth-photos");
        let saved = AppSettings {
            captures_dir: Some(chosen.clone()),
            save_to_disk: false,
            instant_shutter: true,
        };
        save_settings_to(&cfg, &saved).expect("save succeeds");
        assert_eq!(load_settings_from(&cfg), saved);

        fs::write(&cfg, format!(r#"{{"captures_dir": {:?}}}"#, chosen.display().to_string())).unwrap();
        assert_eq!(
            load_settings_from(&cfg),
            AppSettings {
                captures_dir: Some(chosen),
                save_to_disk: true,
                instant_shutter: false,
            }
        );

        fs::write(&cfg, "{not valid json").unwrap();
        assert_eq!(load_settings_from(&cfg), AppSettings::default());
    }

    #[test]
    fn validate_captures_folder_input_rejects_empty_and_files_and_creates_dir() {
        let dir = TempDir::new("validate");
        assert!(validate_captures_folder_input("   ").is_err());

        let file_path = dir.path.join("not-a-dir.txt");
        fs::write(&file_path, "hi").unwrap();
        assert!(validate_captures_folder_input(file_path.to_str().unwrap()).is_err());

        let target_dir = dir.path.join("event-photos");
        let resolved =
            validate_captures_folder_input(target_dir.to_str().unwrap()).expect("creates folder");
        assert_eq!(resolved, target_dir);
        assert!(resolved.is_dir());
    }

    #[test]
    fn api_endpoints_catalog_covers_all_routes_without_em_dashes() {
        let paths: Vec<&str> = API_ENDPOINTS.iter().map(|e| e.path).collect();
        assert_eq!(
            paths,
            vec![
                "/status",
                "/live",
                "/preview.jpg",
                "/capture",
                "/capture.jpg",
                "/captures/:filename",
            ]
        );
        for ep in API_ENDPOINTS {
            assert!(!ep.description.trim().is_empty());
            assert!(
                !ep.description.contains('\u{2014}'),
                "em dash found in {}: {}",
                ep.path,
                ep.description
            );
        }
    }
}
