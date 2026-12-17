use std::fs;
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{GetProcessIoCounters, IO_COUNTERS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveInfo {
    pub unpacked_bytes: u64,
    pub file_count: usize,
}

#[derive(Debug, Error)]
pub enum ExtractorError {
    #[error("Failed to run 7z.exe: {0}")]
    SpawnFailed(String),
    #[error("7z.exe list failed ({status}):\n{stderr}")]
    InspectFailed { status: String, stderr: String },
    #[error("7z.exe extraction/test failed with {0}")]
    ExtractFailed(String),
    #[error("Failed to create destination directory '{path}': {reason}")]
    CreateDestFailed { path: String, reason: String },
}

/// Parse `7z.exe l -slt` output and return total unpacked bytes and file count.
pub fn parse_7z_slt_info(output: &str) -> ArchiveInfo {
    let mut in_entries = false;
    let mut is_folder = false;
    let mut entry_size: u64 = 0;
    let mut has_entry = false;
    let mut total: u64 = 0;
    let mut file_count: usize = 0;

    let flush_entry = |has_entry: &mut bool,
                       is_folder: &mut bool,
                       entry_size: &mut u64,
                       total: &mut u64,
                       file_count: &mut usize| {
        if *has_entry && !*is_folder {
            *total = total.saturating_add(*entry_size);
            *file_count += 1;
        }
        *has_entry = false;
        *is_folder = false;
        *entry_size = 0;
    };

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if !in_entries {
            if line == "----------" {
                in_entries = true;
            }
            continue;
        }

        if line.is_empty() {
            flush_entry(
                &mut has_entry,
                &mut is_folder,
                &mut entry_size,
                &mut total,
                &mut file_count,
            );
            continue;
        }

        if let Some((key, val)) = line.split_once('=') {
            let key = key.trim();
            let val = val.trim();
            match key {
                "Path" => {
                    has_entry = true;
                }
                "Folder" => {
                    has_entry = true;
                    is_folder = val == "+";
                }
                "Size" => {
                    has_entry = true;
                    if let Ok(sz) = val.parse::<u64>() {
                        entry_size = sz;
                    }
                }
                _ => {}
            }
        }
    }

    // Flush final entry if output didn't end with a blank line
    flush_entry(
        &mut has_entry,
        &mut is_folder,
        &mut entry_size,
        &mut total,
        &mut file_count,
    );
    ArchiveInfo {
        unpacked_bytes: total,
        file_count,
    }
}

/// Run `7z.exe l -slt <archive_path>` and return unpacked bytes and file count.
pub fn inspect_archive(seven_zip: &Path, archive_path: &Path) -> Result<ArchiveInfo, ExtractorError> {
    let output = Command::new(seven_zip)
        .arg("l")
        .arg("-slt")
        .arg(archive_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| ExtractorError::SpawnFailed(e.to_string()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ExtractorError::InspectFailed {
            status: output.status.to_string(),
            stderr,
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_7z_slt_info(&stdout))
}

fn query_io_counters(child: &Child) -> Option<(u64, u64)> {
    let mut counters: IO_COUNTERS = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetProcessIoCounters(child.as_raw_handle() as HANDLE, &mut counters) };
    if ok != 0 {
        Some((counters.ReadTransferCount, counters.WriteTransferCount))
    } else {
        None
    }
}

fn format_rate(bytes_per_sec: f64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * KIB;
    const GIB: f64 = 1024.0 * MIB;
    if bytes_per_sec >= GIB {
        format!("{:.2} GiB/s", bytes_per_sec / GIB)
    } else if bytes_per_sec >= MIB {
        format!("{:.1} MiB/s", bytes_per_sec / MIB)
    } else if bytes_per_sec >= KIB {
        format!("{:.1} KiB/s", bytes_per_sec / KIB)
    } else {
        format!("{:.0} B/s", bytes_per_sec)
    }
}

fn format_short_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * KIB;
    const GIB: f64 = 1024.0 * MIB;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_eta(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "--".to_string();
    }
    let total = secs.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// Wait on a child process stored in an `Arc<Mutex<Option<Child>>>` without blocking Ctrl+C kill.
pub fn wait_tracked_child(slot: &Arc<Mutex<Option<Child>>>) -> Result<std::process::ExitStatus, std::io::Error> {
    loop {
        {
            let mut guard = slot.lock().unwrap();
            match guard.as_mut() {
                Some(child) => {
                    if let Some(status) = child.try_wait()? {
                        *guard = None;
                        return Ok(status);
                    }
                }
                None => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Process terminated",
                    ));
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Default)]
struct FileProgress {
    current_index: usize,
    current_name: String,
}

fn truncate_filename(path_str: &str, max_chars: usize) -> String {
    let name = Path::new(path_str)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path_str);
    let count = name.chars().count();
    if count <= max_chars {
        name.to_string()
    } else {
        let skip = count.saturating_sub(max_chars.saturating_sub(3));
        let tail: String = name.chars().skip(skip).collect();
        format!("...{tail}")
    }
}

/// Wait on `7z.exe` while printing live write/read throughput and current file progress.
fn wait_7z_with_progress(
    slot: &Arc<Mutex<Option<Child>>>,
    info: ArchiveInfo,
    test_only: bool,
    file_progress: &Arc<Mutex<FileProgress>>,
) -> Result<std::process::ExitStatus, std::io::Error> {
    let start = Instant::now();
    let mut last_sample_time = start;
    let mut last_read: u64 = 0;
    let mut last_write: u64 = 0;
    let mut total_read: u64 = 0;
    let mut total_write: u64 = 0;

    loop {
        let mut io_now = None;
        {
            let mut guard = slot.lock().unwrap();
            match guard.as_mut() {
                Some(child) => {
                    if let Some(io) = query_io_counters(child) {
                        io_now = Some(io);
                    }
                    if let Some(status) = child.try_wait()? {
                        *guard = None;
                        if let Some((r, w)) = io_now {
                            total_read = r;
                            total_write = w;
                        }
                        let elapsed = start.elapsed().as_secs_f64().max(0.001);
                        if test_only {
                            eprintln!(
                                "\r  Done in {:.1}s | {} files | Read: {} (avg {})\x1b[K",
                                elapsed,
                                info.file_count,
                                format_short_bytes(total_read),
                                format_rate(total_read as f64 / elapsed),
                            );
                        } else {
                            eprintln!(
                                "\r  Done in {:.1}s | {} files | Written: {} (avg {})\x1b[K",
                                elapsed,
                                info.file_count,
                                format_short_bytes(total_write),
                                format_rate(total_write as f64 / elapsed),
                            );
                        }
                        return Ok(status);
                    }
                }
                None => {
                    eprintln!();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Process terminated",
                    ));
                }
            }
        }

        if let Some((r, w)) = io_now {
            total_read = r;
            total_write = w;
        }

        let dt = last_sample_time.elapsed().as_secs_f64();
        if dt >= 0.5 {
            let write_rate = (total_write.saturating_sub(last_write)) as f64 / dt;
            let read_rate = (total_read.saturating_sub(last_read)) as f64 / dt;
            last_read = total_read;
            last_write = total_write;
            last_sample_time = Instant::now();

            let (cur_idx, cur_name) = file_progress
                .lock()
                .map(|p| (p.current_index, p.current_name.clone()))
                .unwrap_or((0, String::new()));

            let file_tag = if info.file_count > 0 {
                format!("({cur_idx}/{})", info.file_count)
            } else {
                format!("({cur_idx})")
            };
            let name_part = if cur_name.is_empty() {
                String::new()
            } else {
                format!(" | {}", truncate_filename(&cur_name, 28))
            };

            if test_only {
                eprint!(
                    "\r  [testing] {file_tag} Read: {} ({}){name_part}\x1b[K",
                    format_rate(read_rate),
                    format_short_bytes(total_read),
                );
            } else {
                let pct = if info.unpacked_bytes > 0 {
                    ((total_write as f64 / info.unpacked_bytes as f64) * 100.0).min(100.0)
                } else {
                    0.0
                };
                let eta = if info.unpacked_bytes > total_write && write_rate > 1.0 {
                    format_eta((info.unpacked_bytes - total_write) as f64 / write_rate)
                } else {
                    "--".to_string()
                };
                eprint!(
                    "\r  [{pct:5.1}%] {file_tag} Write: {} | {} / {} | ETA {eta}{name_part}\x1b[K",
                    format_rate(write_rate),
                    format_short_bytes(total_write),
                    format_short_bytes(info.unpacked_bytes),
                );
            }
            let _ = io::stderr().flush();
        }

        thread::sleep(Duration::from_millis(100));
    }
}

fn parse_7z_stderr_segment(seg: &str, progress: &Arc<Mutex<FileProgress>>) {
    let trimmed = seg.trim();
    if trimmed.is_empty() {
        return;
    }

    // `-bb1` completed entry line: `T path\to\file` or `- path\to\file`
    if let Some(path) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("T ")) {
        if !path.ends_with('\\') && !path.ends_with('/') {
            if let Ok(mut p) = progress.lock() {
                p.current_index += 1;
                p.current_name = path.to_string();
            }
        }
        return;
    }

    // `-bsp2` live progress line: e.g. ` 12% 4 T path\to\file` or ` 12% 4 - path\to\file`
    if trimmed.contains('%') {
        if let Some(idx) = trimmed.find(" T ").or_else(|| trimmed.find(" - ")) {
            let path = trimmed[idx + 3..].trim();
            if !path.is_empty() && !path.ends_with('\\') && !path.ends_with('/') {
                if let Ok(mut p) = progress.lock() {
                    p.current_name = path.to_string();
                }
            }
        }
        return;
    }

    if trimmed.starts_with("ERROR:")
        || trimmed.starts_with("WARNING:")
        || trimmed.contains("Errors:")
    {
        eprintln!("\r{trimmed}\x1b[K");
    }
}

/// Run `7z.exe x` (or `7z.exe t` when `test_only` is true) with live throughput and file progress.
pub fn extract_or_test(
    seven_zip: &Path,
    archive_path: &Path,
    dest_dir: &Path,
    info: ArchiveInfo,
    test_only: bool,
    child_slot: &Arc<Mutex<Option<Child>>>,
) -> Result<(), ExtractorError> {
    if !test_only {
        fs::create_dir_all(dest_dir).map_err(|e| ExtractorError::CreateDestFailed {
            path: dest_dir.display().to_string(),
            reason: e.to_string(),
        })?;
    }

    let mut cmd = Command::new(seven_zip);
    if test_only {
        cmd.arg("t").arg(archive_path);
    } else {
        cmd.arg("x")
            .arg(archive_path)
            .arg(format!("-o{}", dest_dir.display()));
    }
    cmd.args(["-bb1", "-bsp2", "-bso2", "-y"])
        .stdin(Stdio::inherit())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| ExtractorError::SpawnFailed(e.to_string()))?;

    let file_progress = Arc::new(Mutex::new(FileProgress::default()));
    if let Some(mut stderr) = child.stderr.take() {
        let progress_clone = Arc::clone(&file_progress);
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut line_buf = Vec::new();
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        if !line_buf.is_empty() {
                            let s = String::from_utf8_lossy(&line_buf);
                            parse_7z_stderr_segment(&s, &progress_clone);
                        }
                        break;
                    }
                    Ok(n) => {
                        for &b in &buf[..n] {
                            if b == b'\n' || b == b'\r' {
                                if !line_buf.is_empty() {
                                    let s = String::from_utf8_lossy(&line_buf);
                                    parse_7z_stderr_segment(&s, &progress_clone);
                                    line_buf.clear();
                                }
                            } else {
                                line_buf.push(b);
                            }
                        }
                    }
                }
            }
        });
    }

    *child_slot.lock().unwrap() = Some(child);

    let status = wait_7z_with_progress(child_slot, info, test_only, &file_progress)
        .map_err(|e| ExtractorError::ExtractFailed(e.to_string()))?;

    if !status.success() {
        return Err(ExtractorError::ExtractFailed(status.to_string()));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_slt_skipping_folders_and_header() {
        let sample = "\
7-Zip 24.08 (x64) : Copyright (c) 1999-2024 Igor Pavlov

Listing archive: Z:\\mock.zip

--
Path = Z:\\mock.zip
Type = zip
Physical Size = 490

----------
Path = folder_a
Folder = +
Size = 0

Path = folder_a\\hello.txt
Folder = -
Size = 1234

Path = big.bin
Size = 5678
";
        assert_eq!(
            parse_7z_slt_info(sample),
            ArchiveInfo {
                unpacked_bytes: 1234 + 5678,
                file_count: 2,
            }
        );
    }

    #[test]
    fn parses_empty_slt_as_zero() {
        let sample = "----------\n";
        assert_eq!(
            parse_7z_slt_info(sample),
            ArchiveInfo {
                unpacked_bytes: 0,
                file_count: 0,
            }
        );
    }

    #[test]
    fn parses_bb1_and_bsp2_stderr_segments() {
        let progress = Arc::new(Mutex::new(FileProgress::default()));

        // Folder entry should not increment file count or overwrite current_name
        parse_7z_stderr_segment("T Game\\Content\\", &progress);
        {
            let p = progress.lock().unwrap();
            assert_eq!(p.current_index, 0);
            assert_eq!(p.current_name, "");
        }

        // Completed file via -bb1
        parse_7z_stderr_segment("T Read_Me_Instructions.txt", &progress);
        {
            let p = progress.lock().unwrap();
            assert_eq!(p.current_index, 1);
            assert_eq!(p.current_name, "Read_Me_Instructions.txt");
        }

        // In-progress large file via -bsp2 (test mode) should update name without incrementing index
        parse_7z_stderr_segment("  3% 1 T Game\\Content\\Paks\\pakchunk0-Windows.pak", &progress);
        {
            let p = progress.lock().unwrap();
            assert_eq!(p.current_index, 1);
            assert_eq!(p.current_name, "Game\\Content\\Paks\\pakchunk0-Windows.pak");
        }

        // In-progress file via -bsp2 (extract mode)
        parse_7z_stderr_segment(" 14% 2 - bin\\Win64\\game.exe", &progress);
        {
            let p = progress.lock().unwrap();
            assert_eq!(p.current_index, 1);
            assert_eq!(p.current_name, "bin\\Win64\\game.exe");
        }

        // Completed extract entry via -bb1
        parse_7z_stderr_segment("- bin\\Win64\\game.exe", &progress);
        {
            let p = progress.lock().unwrap();
            assert_eq!(p.current_index, 2);
            assert_eq!(p.current_name, "bin\\Win64\\game.exe");
        }
    }

    #[test]
    fn end_to_end_inspect_and_extract_mock_rar() {
        let Some(seven_zip) = crate::deps::find_7z() else {
            return;
        };
        let archive = Path::new(env!("CARGO_MANIFEST_DIR")).join("mock.rar");
        if !archive.is_file() {
            return;
        }

        let info = inspect_archive(&seven_zip, &archive).expect("inspect mock.rar");
        assert_eq!(info.file_count, 2);
        assert_eq!(info.unpacked_bytes, 1_048_473);

        let slot = Arc::new(Mutex::new(None));
        extract_or_test(&seven_zip, &archive, Path::new("."), info, true, &slot)
            .expect("test-only mock.rar");

        let out_dir = std::env::temp_dir().join(format!(
            "directunpack_test_extract_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&out_dir);
        extract_or_test(&seven_zip, &archive, &out_dir, info, false, &slot)
            .expect("extract mock.rar");
        assert!(out_dir.join("README.txt").is_file());
        assert!(out_dir.join("archive_payload.dat").is_file());
        let _ = fs::remove_dir_all(&out_dir);
    }
}
