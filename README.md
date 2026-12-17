# DirectUnpack (`dux`)

A lightweight Windows CLI in Rust that automates streaming and extracting large archives directly from an Android phone over USB tethering (or local Wi-Fi) using **FTP/HTTP → `rclone` + `WinFsp` → `7z.exe`**—without manual `ipconfig` lookups, `rclone.conf` files, `%TEMP%` staging, or Windows sleep interruptions.

---

## Features

- **USB Tether Auto-Discovery:** Detects active USB RNDIS / USB Ethernet / USB NCM (`UsbNcm Host Device`) adapters via Win32 `GetAdaptersAddresses` and finds the phone's IPv4 gateway automatically (or accepts `--host <ip>`).
- **Zero-Disk-Cache Streaming:** Mounts with `--read-only --vfs-cache-mode off` so `rclone` never caches multi-gigabyte archives to `%LOCALAPPDATA%\rclone`, and `7z.exe` extracts directly to `-o <dest>` without `%TEMP%` staging.
- **Pre-Flight Space Guard:** Parses `7z.exe l -slt` to compute total unpacked size before extraction and enforces free-space headroom via `GetDiskFreeSpaceExW` (**10 GiB** on `%SystemDrive%`, **2 GiB** on secondary drives; overrideable with `--force-space`).
- **Windows Sleep Guard:** Holds `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` during `extract` and `copy` so the screen can turn off without shutting down the extract operation.

---

## Prerequisites

- **OS:** Windows (x64)
- **Rust toolchain** (Optional, to build from source)
- **Runtime tools** (can be checked/installed via `dux doctor --install-deps`):
  - [`rclone.exe`](https://rclone.org/) (`winget install Rclone.Rclone`)
  - [`7z.exe`](https://www.7-zip.org/) (`winget install 7zip.7zip`)
  - [`WinFsp`](https://winfsp.dev/) (`winget install WinFsp.WinFsp`)
- **Android app:** Any FTP or HTTP server app (e.g., **Cx File Explorer**, **MiXplorer**, **Material Files**)

---

## Installation

### Option 1: Download Pre-Built Binary (Recommended)
1. Download `direct-unpack-x86_64-pc-windows-msvc.zip` from the [GitHub Releases](../../releases/latest) page.
2. Extract `dux.exe` to a folder of your choice (e.g., `C:\Tools\dux\`).
3. *(Optional)* Add that folder to your Windows `PATH` so you can run `dux` from any terminal.

### Option 2: Install via Cargo (if Rust is installed)
```powershell
cargo install --git https://github.com/afnan47/direct-unpack
```
Or from a local clone:
```powershell
cargo install --path .
```

### Option 3: Build from Source
```powershell
cargo build --release
```
The compiled binary will be at `target\release\dux.exe`.

### First-Time Dependency Setup
Run `doctor` to verify `rclone.exe`, `7z.exe`, and `WinFsp` (or install any missing ones via `winget`):

```powershell
dux doctor
# Or interactively install missing tools via winget:
dux doctor --install-deps
```

---

## Usage

### 1. Start the FTP/HTTP server on your phone
Enable **USB Tethering** on your Android phone (or connect to the same Wi-Fi), open your FTP app (e.g., Cx File Explorer → *Network* → *Access from PC* → *Start service*), and note the IP, port, username, and password if shown.

### 2. `dux doctor`
Checks `rclone.exe`, `7z.exe`, `WinFsp`, active USB gateways, and probes the target port (default `3721`):

```powershell
dux doctor
dux doctor --host 192.168.29.143 --port 6391
```

### 3. `dux list`
Lists files and folders on the phone via `rclone lsf` without mounting a drive:

```powershell
dux list --host <IP> --port <PORT> --user <USER> --pass <PASS>
dux list --host <IP> --port <PORT> --user <USER> --pass <PASS> --path /device/Download
```

### 4. `dux extract`
Mounts the remote read-only on an unused drive letter (`Z:` down to `M:`, or `--drive <LETTER>`), inspects the unpacked size, checks free space, and extracts directly with `7z.exe`:

```powershell
dux extract "/device/Download/archive.rar" -o D:\Extracted --host <IP> --port <PORT> --user <USER> --pass <PASS>
```

Options:
- `--test-only` — Run `7z.exe t` to verify archive CRC without writing files.
- `--drive <LETTER>` — Pin a specific drive letter for the temporary mount.
- `--force-space` — Bypass the 10 GiB / 2 GiB free-space safety guard.
- `--protocol <ftp|http>` — Transport protocol (default: `ftp`).

### 5. `dux copy`
Copies a single file directly to disk via `rclone copyto` (resumable, no `WinFsp` mount needed) with space check and sleep guard:

```powershell
dux copy "/device/Download/video.mp4" -o D:\video.mp4 --host <IP> --port <PORT> --user <USER> --pass <PASS>
```

---

## Project Structure

```text
direct-unpack/
├── Cargo.toml
└── src/
    ├── main.rs            # CLI dispatcher + global Ctrl+C cleanup coordination
    ├── cli.rs             # clap subcommands: doctor, list, extract, copy
    ├── deps.rs            # WinFsp, rclone.exe, 7z.exe detection + winget helper
    ├── mount.rs           # Ephemeral rclone :ftp: / :http: mount + RAII MountGuard
    ├── extractor.rs       # 7z.exe -slt unpacked size parser + direct extraction runner
    └── platform/
        ├── mod.rs
        ├── network.rs     # GetAdaptersAddresses USB RNDIS/NCM discovery + TCP probe
        ├── space.rs       # GetDiskFreeSpaceExW + OS/secondary drive headroom guard
        └── power.rs       # RAII SetThreadExecutionState sleep guard
```

---

## Development

Run the unit tests:

```powershell
cargo test
```

---

## License

Licensed under the [MIT License](LICENSE).
