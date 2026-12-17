use crate::cli::{ConnectionArgs, Protocol};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

#[derive(Debug, Error)]
pub enum MountError {
    #[error("Failed to obscure password via `rclone obscure`: {0}")]
    ObscureFailed(String),
    #[error("No free drive letters available in M:..Z:")]
    NoFreeDriveLetter,
    #[error("Drive letter '{0}:' is invalid or already in use")]
    InvalidDriveLetter(char),
    #[error("Failed to spawn rclone: {0}")]
    SpawnFailed(String),
    #[error("rclone mount exited prematurely ({status}):\n{stderr}")]
    ExitedEarly { status: String, stderr: String },
    #[error("Timed out waiting for virtual drive {drive}:\\ to become ready.\nrclone stderr:\n{stderr}")]
    MountTimeout { drive: char, stderr: String },
}

/// Obscure a plaintext password in memory using `rclone obscure`.
pub fn obscure_password(rclone_path: &Path, password: &str) -> Result<String, MountError> {
    let output = Command::new(rclone_path)
        .arg("obscure")
        .arg(password)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| MountError::ObscureFailed(e.to_string()))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(MountError::ObscureFailed(err));
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Build an on-the-fly rclone connection string (no rclone.conf written to disk).
pub fn build_remote_spec(
    rclone_path: &Path,
    host: &str,
    conn: &ConnectionArgs,
) -> Result<String, MountError> {
    match conn.protocol {
        Protocol::Ftp => {
            let mut parts = vec![
                ":ftp".to_string(),
                format!("host={host}"),
                format!("port={}", conn.port),
            ];
            if let Some(ref user) = conn.user {
                parts.push(format!("user={user}"));
            }
            if let Some(ref pass) = conn.pass {
                let obscured = obscure_password(rclone_path, pass)?;
                parts.push(format!("pass={obscured}"));
            }
            Ok(format!("{}:", parts.join(",")))
        }
        Protocol::Http => {
            let url = format!("http://{host}:{}", conn.port);
            Ok(format!(":http,url={url}:"))
        }
    }
}

/// Combine a remote spec (ending in `:`) with a remote path.
pub fn join_remote_path(remote_spec: &str, remote_path: &str) -> String {
    let trimmed = remote_path.trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        remote_spec.to_string()
    } else {
        format!("{remote_spec}/{trimmed}")
    }
}

/// Pick an unused drive letter from Z: down to M:, or validate an explicit `--drive`.
pub fn pick_drive_letter(preferred: Option<&str>) -> Result<char, MountError> {
    let mask = unsafe { GetLogicalDrives() };

    if let Some(pref) = preferred {
        let ch = pref
            .trim()
            .trim_end_matches([':', '\\', '/'])
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase())
            .ok_or(MountError::InvalidDriveLetter('?'))?;

        if !ch.is_ascii_uppercase() {
            return Err(MountError::InvalidDriveLetter(ch));
        }
        let bit = (ch as u8 - b'A') as u32;
        if (mask & (1 << bit)) != 0 {
            return Err(MountError::InvalidDriveLetter(ch));
        }
        return Ok(ch);
    }

    for ch in ('M'..='Z').rev() {
        let bit = (ch as u8 - b'A') as u32;
        if (mask & (1 << bit)) == 0 {
            return Ok(ch);
        }
    }

    Err(MountError::NoFreeDriveLetter)
}

/// RAII guard for an ephemeral `rclone mount` process.
/// Terminates `rclone` on Drop so WinFsp cleanly tears down the virtual drive.
pub struct MountGuard {
    child: Arc<Mutex<Option<Child>>>,
    drive_letter: char,
}

impl MountGuard {
    pub fn drive_root(&self) -> PathBuf {
        PathBuf::from(format!("{}:\\", self.drive_letter))
    }

    /// Return a handle to the child process so a Ctrl+C handler can terminate it.
    pub fn child_handle(&self) -> Arc<Mutex<Option<Child>>> {
        Arc::clone(&self.child)
    }

    /// Explicitly unmount and wait for `rclone` to exit.
    pub fn unmount(&mut self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        self.unmount();
    }
}

/// Spawn `rclone mount` with strict zero-disk-cache settings and wait until `<DRIVE>:\` is readable.
pub fn mount_ephemeral(
    rclone_path: &Path,
    remote_spec: &str,
    drive_letter: char,
) -> Result<MountGuard, MountError> {
    let mount_target = format!("{drive_letter}:");
    let mut cmd = Command::new(rclone_path);
    cmd.args([
        "mount",
        remote_spec,
        &mount_target,
        "--config",
        "NUL",
        "--read-only",
        "--vfs-cache-mode",
        "off",
        "--no-modtime",
        "--ftp-concurrency",
        "2",
        "--retries",
        "10",
        "--low-level-retries",
        "20",
        "--contimeout",
        "10s",
        "--timeout",
        "30s",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| MountError::SpawnFailed(e.to_string()))?;

    // Drain stderr on a background thread so the pipe never fills and blocks rclone,
    // while keeping recent output available if mount fails.
    let stderr_buf = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let buf_clone = Arc::clone(&stderr_buf);
        thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut s) = buf_clone.lock() {
                            if s.len() < 32 * 1024 {
                                s.push_str(&String::from_utf8_lossy(&chunk[..n]));
                            }
                        }
                    }
                }
            }
        });
    }

    let root = PathBuf::from(format!("{drive_letter}:\\"));
    let deadline = Instant::now() + Duration::from_secs(10);

    loop {
        // Check if rclone exited prematurely
        if let Ok(Some(status)) = child.try_wait() {
            let stderr = stderr_buf
                .lock()
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            return Err(MountError::ExitedEarly {
                status: status.to_string(),
                stderr,
            });
        }

        // Check if the WinFsp drive root is readable
        if fs::read_dir(&root).is_ok() {
            return Ok(MountGuard {
                child: Arc::new(Mutex::new(Some(child))),
                drive_letter,
            });
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let stderr = stderr_buf
                .lock()
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            return Err(MountError::MountTimeout {
                drive: drive_letter,
                stderr,
            });
        }

        thread::sleep(Duration::from_millis(250));
    }
}
