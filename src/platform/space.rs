use std::env;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};
use thiserror::Error;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

pub const GIB: u64 = 1024 * 1024 * 1024;
pub const SYSTEM_DRIVE_HEADROOM: u64 = 10 * GIB;
pub const SECONDARY_DRIVE_HEADROOM: u64 = 2 * GIB;

#[derive(Debug, Error)]
pub enum SpaceError {
    #[error("Failed to query free disk space for '{path}': {reason}")]
    QueryFailed { path: String, reason: String },
    #[error(
        "Insufficient disk space on {drive_label}:\n  Unpacked size: {}\n  Safety headroom: {}\n  Total required: {}\n  Available free: {}\nPass --force-space to override.",
        format_bytes(*.required_bytes),
        format_bytes(*.headroom_bytes),
        format_bytes(required_bytes.saturating_add(*headroom_bytes)),
        format_bytes(*.available_bytes)
    )]
    InsufficientSpace {
        drive_label: String,
        required_bytes: u64,
        headroom_bytes: u64,
        available_bytes: u64,
    },
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * KIB;
    const GIB_F: f64 = 1024.0 * MIB;
    const TIB: f64 = 1024.0 * GIB_F;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB ({bytes} B)", b / TIB)
    } else if b >= GIB_F {
        format!("{:.2} GiB ({bytes} B)", b / GIB_F)
    } else if b >= MIB {
        format!("{:.2} MiB ({bytes} B)", b / MIB)
    } else if b >= KIB {
        format!("{:.2} KiB ({bytes} B)", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Walk up from `path` to the nearest existing ancestor directory.
fn nearest_existing_ancestor(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    let mut cur = abs.as_path();
    while !cur.exists() {
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => cur = parent,
            _ => break,
        }
    }
    cur.to_path_buf()
}

/// Extract the drive letter (e.g. 'C') if the path has a Windows disk prefix.
fn drive_letter_of(path: &Path) -> Option<char> {
    match path.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some((d as char).to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    }
}

fn is_system_drive(path: &Path) -> bool {
    let sys_drive = env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let sys_letter = sys_drive
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('C');

    match drive_letter_of(path) {
        Some(letter) => letter == sys_letter,
        None => false,
    }
}

/// Query free bytes available to the caller on the volume containing `dest`.
pub fn free_bytes_for_path(dest: &Path) -> Result<(PathBuf, u64), SpaceError> {
    let existing = nearest_existing_ancestor(dest);
    let mut wide: Vec<u16> = OsStr::new(&existing)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut free_available: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_mut_ptr(),
            &mut free_available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };

    if ok == 0 {
        return Err(SpaceError::QueryFailed {
            path: existing.display().to_string(),
            reason: std::io::Error::last_os_error().to_string(),
        });
    }

    Ok((existing, free_available))
}

/// Enforce free space >= `required_bytes + headroom` (10 GiB on %SystemDrive%, 2 GiB on secondary drives).
pub fn check_space(dest: &Path, required_bytes: u64, force_space: bool) -> Result<(), SpaceError> {
    let (existing, available_bytes) = free_bytes_for_path(dest)?;
    let on_sys_drive = is_system_drive(&existing);
    let headroom_bytes = if on_sys_drive {
        SYSTEM_DRIVE_HEADROOM
    } else {
        SECONDARY_DRIVE_HEADROOM
    };

    let drive_label = match drive_letter_of(&existing) {
        Some(d) => format!("{d}:"),
        None => existing.display().to_string(),
    };

    let needed = required_bytes.saturating_add(headroom_bytes);
    if available_bytes < needed && !force_space {
        return Err(SpaceError::InsufficientSpace {
            drive_label,
            required_bytes,
            headroom_bytes,
            available_bytes,
        });
    }

    Ok(())
}
