use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DepsError {
    #[error("Missing required dependencies: {0}")]
    Missing(String),
    #[error("Failed to run winget: {0}")]
    WingetFailed(String),
}

#[derive(Debug, Clone)]
pub struct ToolPaths {
    pub rclone: PathBuf,
    pub seven_zip: PathBuf,
    #[allow(dead_code)]
    pub winfsp_dll: PathBuf,
}

#[derive(Debug)]
pub struct DepStatus {
    pub name: &'static str,
    pub winget_id: &'static str,
    pub path: Option<PathBuf>,
}

/// Locate an executable on PATH or in a list of fallback absolute paths.
fn find_tool(exe_name: &str, fallbacks: &[PathBuf]) -> Option<PathBuf> {
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    fallbacks.iter().find(|p| p.is_file()).cloned()
}

pub fn find_rclone() -> Option<PathBuf> {
    let mut fallbacks = Vec::new();
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        fallbacks.push(
            PathBuf::from(local_app_data)
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
                .join("rclone.exe"),
        );
    }
    fallbacks.push(PathBuf::from(r"C:\Program Files\rclone\rclone.exe"));
    find_tool("rclone.exe", &fallbacks)
}

pub fn find_7z() -> Option<PathBuf> {
    let fallbacks = [
        PathBuf::from(r"C:\Program Files\7-Zip\7z.exe"),
        PathBuf::from(r"C:\Program Files (x86)\7-Zip\7z.exe"),
    ];
    find_tool("7z.exe", &fallbacks)
}

pub fn find_winfsp() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from(r"C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll"),
        PathBuf::from(r"C:\Program Files\WinFsp\bin\winfsp-x64.dll"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

pub fn check_all() -> [DepStatus; 3] {
    [
        DepStatus {
            name: "rclone.exe",
            winget_id: "Rclone.Rclone",
            path: find_rclone(),
        },
        DepStatus {
            name: "7z.exe",
            winget_id: "7zip.7zip",
            path: find_7z(),
        },
        DepStatus {
            name: "WinFsp",
            winget_id: "WinFsp.WinFsp",
            path: find_winfsp(),
        },
    ]
}

/// Verify all dependencies are present; optionally prompt to install missing ones via winget.
pub fn ensure_tools(install_deps: bool) -> Result<ToolPaths, DepsError> {
    let statuses = check_all();
    let missing: Vec<&DepStatus> = statuses.iter().filter(|s| s.path.is_none()).collect();

    if !missing.is_empty() {
        eprintln!("Missing required tools:");
        for m in &missing {
            eprintln!("  - {}  (install with: winget install {})", m.name, m.winget_id);
        }

        if install_deps {
            for m in &missing {
                if confirm_install(m.name, m.winget_id) {
                    run_winget_install(m.winget_id)?;
                }
            }
            // Re-check after installation attempts
            let recheck = check_all();
            let still_missing: Vec<&str> = recheck
                .iter()
                .filter(|s| s.path.is_none())
                .map(|s| s.name)
                .collect();
            if !still_missing.is_empty() {
                return Err(DepsError::Missing(still_missing.join(", ")));
            }
            return Ok(ToolPaths {
                rclone: recheck[0].path.clone().unwrap(),
                seven_zip: recheck[1].path.clone().unwrap(),
                winfsp_dll: recheck[2].path.clone().unwrap(),
            });
        }

        let names: Vec<&str> = missing.iter().map(|m| m.name).collect();
        return Err(DepsError::Missing(names.join(", ")));
    }

    Ok(ToolPaths {
        rclone: statuses[0].path.clone().unwrap(),
        seven_zip: statuses[1].path.clone().unwrap(),
        winfsp_dll: statuses[2].path.clone().unwrap(),
    })
}

fn confirm_install(name: &str, winget_id: &str) -> bool {
    print!("Install {name} via `winget install {winget_id}`? [y/N]: ");
    let _ = io::stdout().flush();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn run_winget_install(winget_id: &str) -> Result<(), DepsError> {
    let status = Command::new("winget")
        .args(["install", "--id", winget_id, "-e"])
        .status()
        .map_err(|e| DepsError::WingetFailed(e.to_string()))?;
    if !status.success() {
        return Err(DepsError::WingetFailed(format!(
            "winget exited with status {status}"
        )));
    }
    Ok(())
}

/// Format a path nicely for display.
pub fn display_path(p: &Path) -> String {
    p.display().to_string()
}
