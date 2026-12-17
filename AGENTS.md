# AGENTS.md — Developer & Coding Agent Guide for `DirectUnpack` (`dux`)

`DirectUnpack` (crate `directunpack`, CLI binary `dux.exe`) is a lightweight, Windows-only (x64) Rust CLI that automates streaming and extracting large archives directly from an Android phone over USB tethering or local Wi-Fi via **FTP/HTTP → `rclone` + `WinFsp` → `7z.exe`**.

It shells out to external Windows binaries (`rclone.exe`, `7z.exe`, `WinFsp`) and uses `windows-sys` for USB adapter discovery, disk space checks, process I/O counters, and sleep prevention.

---

## Build, Test, and Release

```powershell
cargo check          # Fast compile check (Windows target only)
cargo test           # Run unit tests (4 tests in src/extractor.rs)
cargo build --release
```

- **Test notes:** `extractor::tests::end_to_end_inspect_and_extract_mock_rar` silently returns early if `7z.exe` or `mock.rar` is absent in the environment; the other 3 tests in `src/extractor.rs` are pure unit tests for `7z.exe` output parsing.
- **CI / Releases:** [.github/workflows/release.yml](.github/workflows/release.yml) runs on `windows-latest` when pushing `v*` tags (or via `workflow_dispatch` with a `tag` input), executes `cargo test` and `cargo build --release`, and packages `dux.exe`, `README.md`, and optional `LICENSE` into `direct-unpack-x86_64-pc-windows-msvc.zip`.

---

## Non-Negotiable Architecture Invariants

Preserve these core design guarantees whenever adding features or modifying behavior:

1. **Zero Disk Cache & Zero Config Files (`rclone`):**
   - Always pass `--config NUL` to every `rclone` invocation (`lsf`, `mount`, `copyto`).
   - Always pass `--read-only` and `--vfs-cache-mode off` to `rclone mount` so multi-gigabyte archives are never cached to `%LOCALAPPDATA%\rclone`.
   - Never write plaintext passwords to disk; obscure them in memory via `mount::obscure_password` (`rclone obscure <pass>`) and pass connection strings inline (`:ftp,...:` or `:http,url=...:`).
2. **No `%TEMP%` Staging:**
   - Extract directly from the mounted WinFsp drive letter (`<DRIVE>:\<remote_path>`) into `-o <dest>` using `7z.exe x`.
3. **Pre-Flight Space Guard:**
   - Query free space on the nearest existing ancestor of `-o <dest>` via `platform::space::check_space` (`GetDiskFreeSpaceExW`) **before** starting `extract` or `copy`.
   - Default headroom: **10 GiB** on `%SystemDrive%`, **2 GiB** on secondary drives (overrideable via `--force-space`).
4. **Sleep Guard & Clean Teardown:**
   - Hold `platform::power::SleepGuard` (`SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`) across `extract` and `copy`.
   - Register every long-running `Child` in `CleanupRegistry` and wrap mounts in `MountGuard` so both normal exit and `Ctrl+C` kill child processes, tear down the WinFsp drive letter, and restore `ES_CONTINUOUS`.

---

## Repository & Module Map

```text
direct-unpack/
├── Cargo.toml                  # Crate: directunpack, [[bin]]: dux; deps: clap 4, thiserror 2, ctrlc 3, windows-sys 0.59
├── .github/workflows/release.yml
└── src/
    ├── main.rs                 # Entry point, CleanupRegistry, Ctrl+C handler, command handlers
    ├── cli.rs                  # clap structs/enums: Cli, Commands, ConnectionArgs, Protocol
    ├── deps.rs                 # Locate rclone.exe, 7z.exe, WinFsp (+ interactive winget install)
    ├── mount.rs                # Remote spec builder, drive picker, MountGuard, rclone mount runner
    ├── extractor.rs            # 7z.exe l -slt parser, live stderr/IO-counter progress, x/t runner
    └── platform/
        ├── mod.rs              # Exports network, power, space
        ├── network.rs          # GetAdaptersAddresses USB RNDIS/NCM discovery + 1.5s TCP probe
        ├── space.rs            # GetDiskFreeSpaceExW + %SystemDrive%/secondary headroom checks
        └── power.rs            # RAII SleepGuard around SetThreadExecutionState
```

### Key Symbols by Module

- **`src/cli.rs`**:
  - `Commands`: `Doctor(DoctorArgs)`, `List(ListArgs)`, `Extract(ExtractArgs)`, `Copy(CopyArgs)`.
  - `ConnectionArgs`: shared `--host`, `--port` (default `3721`), `--user`, `--pass` (alias `--password`), `--protocol` (`ftp` | `http`).
- **`src/main.rs`**:
  - `CleanupRegistry` / `ChildHandle = Arc<Mutex<Option<Child>>>`: tracks active `rclone` and `7z.exe` children so `install_ctrlc_handler` can kill them and exit with code `130`.
  - `resolve_and_probe`: calls `resolve_host` then `tcp_probe`.
  - `run_doctor`, `run_list`, `run_extract`, `run_copy`, `query_remote_file_size`.
- **`src/deps.rs`**:
  - `find_rclone()`, `find_7z()`, `find_winfsp()` check `PATH` and standard Windows install locations (`%LOCALAPPDATA%\Microsoft\WinGet\Links\rclone.exe`, `Program Files`, `Program Files (x86)`).
  - `ensure_tools(install_deps: bool) -> Result<ToolPaths, DepsError>`.
- **`src/mount.rs`**:
  - `build_remote_spec`, `join_remote_path`, `pick_drive_letter` (`Z:` down to `M:` via `GetLogicalDrives()`, or explicit `--drive`).
  - `mount_ephemeral` spawns `rclone mount`, drains `stderr` on a background thread (capped at 32 KiB), and polls `<DRIVE>:\` every 250 ms for up to 10 s.
  - `MountGuard` kills and waits on the `rclone` child in `unmount()` / `Drop`.
- **`src/extractor.rs`**:
  - `inspect_archive` / `parse_7z_slt_info`: parses `7z.exe l -slt`, skips `Folder = +`, sums `Size = <u64>` into `ArchiveInfo { unpacked_bytes, file_count }`.
  - `wait_tracked_child`: shared non-blocking `try_wait()` loop (100 ms interval) used by both `extract` and `copy`.
  - `extract_or_test`: spawns `7z.exe x` or `t` with `-bb1 -bsp2 -bso2 -y`, parses `stderr` via `parse_7z_stderr_segment` on a background thread, and polls `GetProcessIoCounters` in `wait_7z_with_progress` (0.5 s display refresh).
- **`src/platform/network.rs`**:
  - `discover_usb_gateways`: queries `GetAdaptersAddresses(AF_INET, GAA_FLAG_INCLUDE_GATEWAYS)` for `IfOperStatusUp` adapters matching `remote ndis`, `rndis`, `usb ethernet`, `usbncm`, `usb ncm`, or `cdc ncm`.
  - `resolve_host` and `tcp_probe` (1500 ms `TcpStream::connect_timeout`).
- **`src/platform/space.rs`**:
  - `free_bytes_for_path`, `check_space`, `format_bytes`. Constants: `SYSTEM_DRIVE_HEADROOM` (`10 * GIB`), `SECONDARY_DRIVE_HEADROOM` (`2 * GIB`).
- **`src/platform/power.rs`**:
  - `SleepGuard::new()` / `Drop`.

---

## Coding Conventions & Patterns

- **Error handling:** Library modules (`deps`, `mount`, `extractor`, `platform::network`, `platform::space`) define structured `thiserror::Error` enums with actionable, user-facing remediation hints. `src/main.rs` converts module errors to `Result<(), String>` and prints `Error: {msg}` with `ExitCode::FAILURE`.
- **Unsafe isolation:** Keep all `windows-sys` FFI inside `src/platform/` (or tightly scoped helpers like `extractor::query_io_counters`), and document any new required `windows-sys` feature flags in `Cargo.toml`.
- **Windows-only assumption:** The crate targets Windows unconditionally (`windows-sys`, `std::os::windows`, `NUL` config path, drive letters).
- **Keep docs aligned:** Update `README.md` whenever CLI subcommands, flags, protocols, or prerequisites change.

---

## Common Extension Playbooks

### 1. Adding a New CLI Subcommand
1. Add a variant to `Commands` and a `*Args` struct in `src/cli.rs` (flatten `ConnectionArgs` if it connects to the phone).
2. Implement `run_<command>(...) -> Result<(), String>` in `src/main.rs` and dispatch to it in `main()`.
3. Follow the standard pipeline where relevant: `deps::ensure_tools(false)` → `resolve_and_probe` → `build_remote_spec` → `check_space` → `SleepGuard::new()` → register `ChildHandle` with `CleanupRegistry` and wait via `wait_tracked_child`.
4. Document the subcommand in `README.md`.

### 2. Adding a New Transport Protocol / `rclone` Backend
1. Add the variant to `Protocol` in `src/cli.rs`.
2. Handle it in `mount::build_remote_spec` (`src/mount.rs`), building an inline `:backend,key=val,...:` spec and using `obscure_password` for passwords.
3. Verify whether `rclone mount` flags (e.g., `--ftp-concurrency`) or default `--port` in `ConnectionArgs` need protocol-specific defaults or documentation.

### 3. Modifying `7z.exe` Invocation or Progress Output
- `extract_or_test` passes `-bb1 -bsp2 -bso2 -y` with `stdout = Stdio::null()` and `stderr = Stdio::piped()`, redirecting 7-Zip's stdout stream to stderr so one reader thread captures both completed entries (`- ` / `T `) and live percentage lines (`...% ... - <path>`).
- Any changes to 7-Zip output flags or parsing must preserve `parse_7z_stderr_segment` behavior and be covered by unit tests in `src/extractor.rs`.

---

## Pitfalls to Avoid

- **Never block while holding `ChildHandle`:** Do not call `child.wait()` while holding the `Mutex<Option<Child>>` lock—this deadlocks `CleanupRegistry::kill_all` when the user presses `Ctrl+C`. Always poll with `try_wait()` (via `wait_tracked_child` or `wait_7z_with_progress`), releasing the lock between 100 ms sleeps.
- **Always drain piped child output:** When spawning a child with `Stdio::piped()` (`rclone mount` and `7z.exe` `stderr`), spawn a background thread to continuously read until EOF; otherwise a full OS pipe buffer stalls the child process.
- **Remote vs. mounted path normalization:** `mount::join_remote_path` trims leading `/` and `\` and joins with `/` for `rclone` specs; `run_extract` trims leading `/` and `\` before joining with `<DRIVE>:\` (`PathBuf::join` on Windows treats a leading `\` as root-relative and drops the drive letter).
- **Avoid `rclone` flags that enable disk buffering:** Never add `--vfs-cache-mode writes|minimal|full` or omit `--config NUL`.
