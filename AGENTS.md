# Implementation Plan: `streamx` (V1 Wrapper CLI)

**Objective:** Build a lightweight, zero-hassle Windows CLI in Rust that automates the validated **Android FTP → USB Tethering → `rclone` + `WinFsp` → `7z.exe`** workflow—eliminating manual `ipconfig` lookups, `rclone obscure` commands, drive-letter juggling, double-space `Temp` traps, and Windows Sleep drops.

**Why V1 is Dramatically Simpler:**
* **Zero `unsafe` COM / FFI:** Shells out to `rclone.exe` and `7z.exe` via `std::process::Command`.
* **Zero custom HTTP/buffer engine:** `rclone` handles the network transport and `WinFsp` exposes a temporary read-only drive letter.
* **Zero Android code:** Works out of the box with existing Android FTP apps (e.g., **Cx File Explorer**, **MiXplorer**, **Material Files**).

---

## Crate Stack (`Cargo.toml`)

```toml
[package]
name = "streamx"
version = "0.1.0"
edition = "2021"

[dependencies]
clap = { version = "4", features = ["derive"] }
thiserror = "2"
ctrlc = "3"
windows-sys = { version = "0.59", features = [
    "Win32_Foundation",
    "Win32_Storage_FileSystem",
    "Win32_System_Power",
    "Win32_NetworkManagement_IpHelper",
    "Win32_Networking_WinSock",
] }
```

---

## Module Layout

```text
streamx/
├── Cargo.toml
└── src/
    ├── main.rs            # CLI dispatcher + global Ctrl+C cleanup coordination
    ├── cli.rs             # clap subcommands: doctor, list, extract, copy
    ├── deps.rs            # Detect WinFsp, rclone.exe, 7z.exe (+ optional winget helper)
    ├── mount.rs           # Ephemeral rclone :ftp: / :http: mount + RAII unmount guard
    ├── extractor.rs       # 7z.exe metadata parser (unpacked size) + direct extraction runner
    └── platform/
        ├── mod.rs
        ├── network.rs     # GetAdaptersAddresses USB RNDIS gateway discovery + TCP probe
        ├── space.rs       # GetDiskFreeSpaceExW + OS drive headroom guard
        └── power.rs       # RAII SetThreadExecutionState sleep guard
```

---

## Phase 1: Dependency Checker & USB Gateway Discovery

### 1.1 Pre-Flight Dependency Check (`src/deps.rs`)
* Locate required external tools (check `PATH` + standard install paths):
  * **`rclone.exe`**: `PATH` or `%LOCALAPPDATA%\Microsoft\WinGet\Links\rclone.exe`.
  * **`7z.exe`**: `PATH` or `C:\Program Files\7-Zip\7z.exe`.
  * **`WinFsp`**: Check for `C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll` (or `C:\Program Files\WinFsp\...`).
* If any tool is missing, print the exact `winget` command (e.g., `winget install WinFsp.WinFsp`, `winget install Rclone.Rclone`, `winget install 7zip.7zip`) and offer an interactive `--install-deps` flag that runs them with user consent (avoids WinFsp GPLv3 bundling issues).

### 1.2 USB RNDIS Gateway Discovery (`src/platform/network.rs`)
* Call Win32 `GetAdaptersAddresses` (`GAA_FLAG_INCLUDE_GATEWAYS`) to find active (`IfOperStatusUp`) adapters whose description/friendly name matches `Remote NDIS`, `USB Ethernet`, or `RNDIS`.
* Extract the IPv4 **Default Gateway** (the Android phone's IP on the USB tether subnet).
* Run a fast TCP connect probe (1.5 s timeout) against `<gateway>:<port>` (default port `3721` for Cx File Explorer, configurable via `--port` / `--host`).
* If unreachable, print plain-language remediation ("Enable USB tethering on phone", "Tap 'Start service' in your FTP app", or "Pass `--host <ip>` for Wi-Fi").

---

## Phase 2: Ephemeral `rclone` Mount Manager (`src/mount.rs`)

### 2.1 Zero-Config Credentials
* Never write plaintext passwords to `rclone.conf`.
* If `--password` (or prompt) is provided, invoke `rclone obscure <password>` in memory and capture stdout.
* Pass backend parameters strictly via environment variables or on-the-fly connection strings with `--config NUL` (e.g., `:ftp,host=<ip>,port=<port>,user=<user>,pass=<obscured>:` — also support `--protocol http` for `:http,url=http://<ip>:<port>:` if the user runs an Android HTTP server).

### 2.2 Zero-Disk-Cache Mount Flags
* Scan `Z:` down to `M:` via `GetLogicalDrives()` to pick an unused drive letter automatically (overrideable via `--drive`).
* Spawn `rclone mount` with **strict zero-disk-cache settings**:
  ```text
  rclone mount <remote> <DRIVE>: \
    --config NUL \
    --read-only \
    --vfs-cache-mode off \
    --no-modtime \
    --ftp-concurrency 2 \
    --retries 10 \
    --low-level-retries 20 \
    --contimeout 10s \
    --timeout 30s
  ```
  *(Note: `--vfs-cache-mode off` is mandatory so `rclone` never caches a 195 GB archive to `C:\Users\...\AppData\Local\rclone`.)*
* Poll `<DRIVE>:\` every 250 ms (up to 10 s) until readable; if the `rclone` child exits early, surface its captured `stderr` directly.

### 2.3 Clean Unmount & `Ctrl+C` Guard
* Wrap the `rclone` child process in an RAII `MountGuard` that kills and waits on `rclone` on `Drop` (which cleanly tears down the WinFsp virtual drive).
* Register a `ctrlc` handler so pressing `Ctrl+C` mid-extraction terminates `7z.exe` and `rclone`, preventing orphaned ghost drive letters.

---

## Phase 3: Pre-Flight Space Guard & Direct Extraction

### 3.1 Space Guard (`src/platform/space.rs`)
* Call `GetDiskFreeSpaceExW` on the destination directory (walking up to nearest existing ancestor).
* Enforce safety headroom: **10 GiB** on `%SystemDrive%` (`C:`), **2 GiB** on secondary drives (overrideable via `--force-space`).

### 3.2 Archive Inspection & Direct Extract (`src/extractor.rs`)
* **Pre-Flight Unpacked Size:** Run `7z.exe l -slt <DRIVE>:\<remote_path>` and parse blocks:
  * Skip directory entries (`Folder = +`).
  * Sum `Size = <u64>` across all files to compute exact `total_unpacked_bytes`.
  * Compare against `check_space(&dest, total_unpacked_bytes)`—abort **before** extracting if it won't fit.
* **Direct Extraction (No `Temp` Staging):**
  * Invoke `7z.exe x <DRIVE>:\<remote_path> -o<dest> -bb1 -bsp1 -y` (optionally `--test-only` runs `7z.exe t` for CRC verification).
  * Inherit stdout/stderr so the user sees live `7z.exe` progress and percentage directly in the terminal.
* **Direct File Copy (`streamx copy`):**
  * Skip mounting entirely—invoke `rclone copyto --config NUL --progress --retries 10 --low-level-retries 20 <remote>/<file> <dest>` (uses `rclone`'s built-in resume/progress directly to disk without WinFsp overhead).

---

## Phase 4: Sleep Guard & CLI UX (`src/platform/power.rs`, `src/cli.rs`)

### 4.1 Win32 Sleep Guard (`src/platform/power.rs`)
* RAII `SleepGuard`:
  * On start: `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` (screen can turn off; Windows will not sleep).
  * On `Drop`: `SetThreadExecutionState(ES_CONTINUOUS)`.
* Active for the entire duration of `extract` and `copy`.

### 4.2 CLI Subcommands (`src/cli.rs`)
* `streamx doctor` — Verifies `WinFsp`, `rclone`, `7z.exe`, and detects the active USB RNDIS gateway IP.
* `streamx list [--host <ip>] [--port 3721] [--path /]` — Lists files/archives on the phone via `rclone lsf` (no mount needed).
* `streamx extract <remote_archive> -o <dest_dir> [--host <ip>] [--port 3721] [--user ...] [--pass ...] [--test-only] [--force-space]` — Full automated pipeline: discover → mount → inspect unpacked size → space check → sleep guard → `7z.exe x` → unmount.
* `streamx copy <remote_file> -o <dest_file> [...]` — Direct resumable copy via `rclone copyto` + space check + sleep guard.

---

## Phase 5: V1 Verification Matrix

| # | Test Case | How to Verify | Pass Condition |
| :--- | :--- | :--- | :--- |
| 1 | **Tool & USB check** | Run `streamx doctor` with phone USB tethering ON | Detects `WinFsp`, `rclone`, `7z`, and prints phone's RNDIS gateway IP. |
| 2 | **Remote browse** | Run `streamx list` against phone FTP app | Prints top-level folders/archives without creating a drive letter or config file. |
| 3 | **Zero-disk-cache check** | Run `streamx extract` on a 1–5 GB `.rar`/`.zip` | `%TEMP%` and `%LOCALAPPDATA%\rclone` stay at 0 bytes added; extracted files appear directly in `-o <dest>`. |
| 4 | **Space-guard block** | Point `-o` to a drive/mock threshold with insufficient free space | Aborts *before* `7z.exe x` starts, printing required unpacked size vs. free space. |
| 5 | **Clean Ctrl+C teardown** | Press `Ctrl+C` halfway through extraction | `7z.exe` and `rclone` exit cleanly; temporary drive letter disappears immediately; sleep lock released. |
| 6 | **Screen-off endurance** | Extract a multi-GB archive with PC screen locked (plugged in) | Windows stays awake (`powercfg /requests` shows `streamx` active while running, cleared after exit) and extraction finishes. |

---

## Execution Order for Agent
1. Implement **Phase 1** (`deps.rs`, `platform/network.rs`, `cli.rs` with `doctor` and `list`).
2. Implement **Phase 2** (`mount.rs` with `--vfs-cache-mode off`, `--config NUL`, `MountGuard`, and `ctrlc` teardown).
3. Implement **Phase 3 & 4** (`platform/space.rs`, `platform/power.rs`, `extractor.rs`, `extract` and `copy` commands).
4. Run **Phase 5** verification against a real Android phone over USB tethering (or a local FTP/HTTP test server).