mod cli;
mod deps;
mod extractor;
mod mount;
mod platform;

use clap::Parser;
use cli::{Cli, Commands, ConnectionArgs, CopyArgs, DoctorArgs, ExtractArgs, ListArgs};
use extractor::wait_tracked_child;
use mount::{build_remote_spec, join_remote_path, mount_ephemeral, pick_drive_letter};
use platform::network::{discover_usb_gateways, resolve_host, tcp_probe};
use platform::power::SleepGuard;
use platform::space::{check_space, format_bytes};
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};

type ChildHandle = Arc<Mutex<Option<Child>>>;

/// Registry of active child processes to terminate cleanly on Ctrl+C.
#[derive(Clone, Default)]
struct CleanupRegistry {
    children: Arc<Mutex<Vec<ChildHandle>>>,
}

impl CleanupRegistry {
    fn register(&self, handle: ChildHandle) {
        if let Ok(mut list) = self.children.lock() {
            list.push(handle);
        }
    }

    fn kill_all(&self) {
        if let Ok(list) = self.children.lock() {
            for handle in list.iter() {
                if let Ok(mut slot) = handle.lock() {
                    if let Some(mut child) = slot.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
            }
        }
    }
}

fn install_ctrlc_handler(registry: CleanupRegistry) {
    let _ = ctrlc::set_handler(move || {
        eprintln!("\nInterrupted (Ctrl+C) — cleaning up child processes and mounts...");
        registry.kill_all();
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        std::process::exit(130);
    });
}

fn resolve_and_probe(conn: &ConnectionArgs) -> Result<String, String> {
    let host = resolve_host(conn.host.as_deref()).map_err(|e| e.to_string())?;
    tcp_probe(&host, conn.port).map_err(|e| e.to_string())?;
    Ok(host)
}

fn run_doctor(args: DoctorArgs) -> Result<(), String> {
    println!("Checking dependencies...");
    for status in deps::check_all() {
        match status.path {
            Some(ref p) => println!("  [OK]      {:<12} {}", status.name, deps::display_path(p)),
            None => println!(
                "  [MISSING] {:<12} (winget install {})",
                status.name, status.winget_id
            ),
        }
    }

    deps::ensure_tools(args.install_deps).map_err(|e| e.to_string())?;

    println!("\nChecking USB RNDIS / USB Ethernet gateways...");
    match discover_usb_gateways() {
        Ok(gateways) if gateways.is_empty() => {
            println!("  [WARN] No active USB RNDIS / USB Ethernet adapter found.");
        }
        Ok(gateways) => {
            for gw in &gateways {
                println!(
                    "  [OK]   {} ({}) -> gateway {}",
                    gw.friendly_name, gw.description, gw.gateway_ip
                );
            }
        }
        Err(e) => {
            println!("  [ERR]  {e}");
        }
    }

    if let Ok(host) = resolve_host(args.conn.host.as_deref()) {
        print!("\nProbing {host}:{}... ", args.conn.port);
        match tcp_probe(&host, args.conn.port) {
            Ok(()) => println!("OK (service reachable)"),
            Err(e) => println!("UNREACHABLE\n{e}"),
        }
    }

    Ok(())
}

fn run_list(args: ListArgs) -> Result<(), String> {
    let tools = deps::ensure_tools(false).map_err(|e| e.to_string())?;
    let host = resolve_and_probe(&args.conn)?;
    let remote_spec = build_remote_spec(&tools.rclone, &host, &args.conn).map_err(|e| e.to_string())?;
    let target = join_remote_path(&remote_spec, &args.path);

    let status = Command::new(&tools.rclone)
        .args(["lsf", "--config", "NUL", &target])
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("Failed to run rclone lsf: {e}"))?;

    if !status.success() {
        return Err(format!("rclone lsf exited with {status}"));
    }
    Ok(())
}

fn run_extract(args: ExtractArgs, registry: &CleanupRegistry) -> Result<(), String> {
    let tools = deps::ensure_tools(false).map_err(|e| e.to_string())?;
    let host = resolve_and_probe(&args.conn)?;
    let remote_spec = build_remote_spec(&tools.rclone, &host, &args.conn).map_err(|e| e.to_string())?;
    let drive_letter = pick_drive_letter(args.drive.as_deref()).map_err(|e| e.to_string())?;

    println!("Mounting {host}:{} on {drive_letter}: (zero-disk-cache)...", args.conn.port);
    let mut mount_guard =
        mount_ephemeral(&tools.rclone, &remote_spec, drive_letter).map_err(|e| e.to_string())?;
    registry.register(mount_guard.child_handle());

    let rel_archive = args.remote_archive.trim_start_matches(['/', '\\']);
    let archive_path = mount_guard.drive_root().join(rel_archive);

    println!("Inspecting archive unpacked size...");
    let archive_info =
        extractor::inspect_archive(&tools.seven_zip, &archive_path).map_err(|e| e.to_string())?;
    println!(
        "  Unpacked size: {} ({} files)",
        format_bytes(archive_info.unpacked_bytes),
        archive_info.file_count
    );

    if !args.test_only {
        check_space(&args.dest, archive_info.unpacked_bytes, args.force_space)
            .map_err(|e| e.to_string())?;
    }

    let _sleep_guard = SleepGuard::new();
    let seven_zip_slot: ChildHandle = Arc::new(Mutex::new(None));
    registry.register(Arc::clone(&seven_zip_slot));

    let action_label = if args.test_only { "Testing" } else { "Extracting" };
    println!("{action_label} {}...", archive_path.display());

    extractor::extract_or_test(
        &tools.seven_zip,
        &archive_path,
        &args.dest,
        archive_info,
        args.test_only,
        &seven_zip_slot,
    )
    .map_err(|e| e.to_string())?;

    mount_guard.unmount();
    println!("Done.");
    Ok(())
}

fn query_remote_file_size(rclone: &Path, remote_target: &str) -> Option<u64> {
    let output = Command::new(rclone)
        .args(["lsf", "--config", "NUL", "--format", "s", remote_target])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    let first = lines.next()?.trim();
    if lines.next().is_some() {
        return None;
    }
    first.parse::<u64>().ok()
}

fn run_copy(args: CopyArgs, registry: &CleanupRegistry) -> Result<(), String> {
    let tools = deps::ensure_tools(false).map_err(|e| e.to_string())?;
    let host = resolve_and_probe(&args.conn)?;
    let remote_spec = build_remote_spec(&tools.rclone, &host, &args.conn).map_err(|e| e.to_string())?;
    let remote_target = join_remote_path(&remote_spec, &args.remote_file);

    let file_size = query_remote_file_size(&tools.rclone, &remote_target).unwrap_or(0);
    if file_size > 0 {
        println!("Remote file size: {}", format_bytes(file_size));
    }
    check_space(&args.dest, file_size, args.force_space).map_err(|e| e.to_string())?;

    if let Some(parent) = args.dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create parent directory: {e}"))?;
        }
    }

    let _sleep_guard = SleepGuard::new();
    let copy_slot: ChildHandle = Arc::new(Mutex::new(None));
    registry.register(Arc::clone(&copy_slot));

    let child = Command::new(&tools.rclone)
        .args([
            "copyto",
            "--config",
            "NUL",
            "--progress",
            "--retries",
            "10",
            "--low-level-retries",
            "20",
            &remote_target,
        ])
        .arg(&args.dest)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("Failed to spawn rclone copyto: {e}"))?;

    *copy_slot.lock().unwrap() = Some(child);
    let status = wait_tracked_child(&copy_slot).map_err(|e| format!("rclone copyto error: {e}"))?;
    if !status.success() {
        return Err(format!("rclone copyto exited with {status}"));
    }

    println!("Done.");
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let registry = CleanupRegistry::default();
    install_ctrlc_handler(registry.clone());

    let result = match cli.command {
        Commands::Doctor(args) => run_doctor(args),
        Commands::List(args) => run_list(args),
        Commands::Extract(args) => run_extract(args, &registry),
        Commands::Copy(args) => run_copy(args, &registry),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("Error: {msg}");
            ExitCode::FAILURE
        }
    }
}
