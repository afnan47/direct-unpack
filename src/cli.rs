use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Zero-hassle Windows CLI for streaming and extracting archives from Android over USB tethering.
#[derive(Parser, Debug)]
#[command(name = "streamx", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Verify WinFsp, rclone, 7z.exe, and detect the active USB RNDIS gateway IP.
    Doctor(DoctorArgs),

    /// List files and archives on the phone via rclone lsf (no mount needed).
    List(ListArgs),

    /// Mount remote via rclone (zero-disk-cache), check unpacked size, and extract directly with 7z.exe.
    Extract(ExtractArgs),

    /// Copy a remote file directly to disk via rclone copyto (resumable, no mount needed).
    Copy(CopyArgs),
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Protocol {
    #[default]
    Ftp,
    Http,
}

#[derive(Args, Debug, Clone)]
pub struct ConnectionArgs {
    /// Remote host IP (auto-discovers USB RNDIS gateway if omitted).
    #[arg(long)]
    pub host: Option<String>,

    /// Remote FTP/HTTP server port.
    #[arg(long, default_value_t = 3721)]
    pub port: u16,

    /// Remote username (if required by the server).
    #[arg(long)]
    pub user: Option<String>,

    /// Remote password (obscured in memory via `rclone obscure`, never written to disk).
    #[arg(long = "pass", alias = "password")]
    pub pass: Option<String>,

    /// Transport protocol to use with rclone.
    #[arg(long, value_enum, default_value_t = Protocol::Ftp)]
    pub protocol: Protocol,
}

#[derive(Args, Debug)]
pub struct DoctorArgs {
    /// Offer to install missing dependencies via winget (with confirmation).
    #[arg(long)]
    pub install_deps: bool,

    #[command(flatten)]
    pub conn: ConnectionArgs,
}

#[derive(Args, Debug)]
pub struct ListArgs {
    /// Remote directory path to list.
    #[arg(long, default_value = "/")]
    pub path: String,

    #[command(flatten)]
    pub conn: ConnectionArgs,
}

#[derive(Args, Debug)]
pub struct ExtractArgs {
    /// Path to the archive on the remote server (e.g. /Download/backup.rar).
    pub remote_archive: String,

    /// Destination directory on local disk.
    #[arg(short = 'o', long = "out")]
    pub dest: PathBuf,

    /// Preferred drive letter for the temporary WinFsp mount (e.g. Z or Z:).
    #[arg(long)]
    pub drive: Option<String>,

    /// Run `7z.exe t` to verify archive CRC without writing extracted files.
    #[arg(long)]
    pub test_only: bool,

    /// Bypass the OS/secondary drive free-space safety guard.
    #[arg(long)]
    pub force_space: bool,

    #[command(flatten)]
    pub conn: ConnectionArgs,
}

#[derive(Args, Debug)]
pub struct CopyArgs {
    /// Path to the file on the remote server.
    pub remote_file: String,

    /// Destination file path on local disk.
    #[arg(short = 'o', long = "out")]
    pub dest: PathBuf,

    /// Bypass the OS/secondary drive free-space safety guard.
    #[arg(long)]
    pub force_space: bool,

    #[command(flatten)]
    pub conn: ConnectionArgs,
}
