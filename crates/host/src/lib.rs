//! AndroScreen PC host as a library: the command-line tool and the desktop
//! app both drive it through [`service::Service`].

mod adapt;
pub mod adb;
mod appctx;
pub mod approve;
mod capture;
mod convert;
mod discovery;
pub mod drivers;
pub mod encoder;
mod extend;
mod filelink;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod hwenc;
pub mod identity;
mod ink;
mod input;
mod internet;
mod media;
mod pcaudio;
mod privacy;
mod relay;
pub mod server;
pub mod service;
pub mod share;
mod tls;
pub mod transfers;
mod tunnel;
pub mod unlock;
mod wake;

pub use capture::list_displays;
pub use rustls::ServerConfig as TlsServerConfig;
pub use tls::server_config;

use clap::{Parser, ValueEnum};
use std::net::IpAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SourceKind {
    /// Capture a real monitor (Windows only for now).
    Screen,
    /// Synthetic moving pattern; works on any OS, handy for testing the phone app.
    TestPattern,
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "androscreen",
    version,
    about = "Use an Android phone as a screen for this PC"
)]
pub struct Args {
    /// Address to listen on. 0.0.0.0 accepts phones over Wi-Fi and USB;
    /// 127.0.0.1 accepts only USB (adb reverse).
    #[arg(long, default_value = "0.0.0.0")]
    pub bind: IpAddr,

    /// TCP port to listen on.
    #[arg(long, default_value_t = androscreen_protocol::DEFAULT_PORT)]
    pub port: u16,

    /// What to stream.
    #[arg(long, value_enum, default_value_t = default_source())]
    pub source: SourceKind,

    /// Extend the desktop onto the phone as a new monitor instead of
    /// mirroring one (needs the Virtual Display Driver).
    #[arg(long)]
    pub extend: bool,

    /// With --extend: keep the virtual monitor after the phone disconnects.
    #[arg(long)]
    pub keep_display: bool,

    /// Index of the monitor to mirror (see --list-displays).
    #[arg(long, default_value_t = 0)]
    pub display: usize,

    /// List monitors and exit.
    #[arg(long)]
    pub list_displays: bool,

    /// Target frames per second.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=120))]
    pub fps: u32,

    /// Video bitrate in kbit/s.
    #[arg(long, default_value_t = 8000)]
    pub bitrate_kbps: u32,

    /// Video encoder: auto uses the GPU's hardware encoder when there is one.
    #[arg(long, value_enum, default_value_t = encoder::EncoderKind::Auto)]
    pub encoder: encoder::EncoderKind,

    /// Cap for the longer side of the video, in pixels.
    #[arg(long, default_value_t = 2560)]
    pub max_size: u32,

    /// Convert frames on the CPU even when the GPU could (for troubleshooting).
    #[arg(long)]
    pub cpu_convert: bool,

    /// Run `adb reverse` so a USB-connected phone can reach this PC.
    #[arg(long)]
    pub adb: bool,

    /// View only: ignore touches and pen input from the phone.
    #[arg(long)]
    pub no_input: bool,

    /// Don't share the clipboard with the phone.
    #[arg(long)]
    pub no_clipboard: bool,

    /// Refuse files sent from the tablet.
    #[arg(long)]
    pub no_files: bool,

    /// Where files from the tablet go (default: AndroScreen in Downloads).
    #[arg(long, value_name = "FOLDER")]
    pub download_dir: Option<std::path::PathBuf>,

    /// Don't send the PC's sound to the tablet.
    #[arg(long)]
    pub no_sound: bool,

    /// Let paired tablets connect from the internet: listen on IPv6 too and
    /// ask the router to open the port (UPnP). Pairing stays local-only.
    #[arg(long)]
    pub internet: bool,

    /// Cloud relay (https://…, see relay/) for when a paired tablet can't
    /// reach this PC directly or by hole punching. Used with --internet.
    #[arg(long)]
    pub relay: Option<String>,

    /// Don't answer LAN discovery broadcasts (phones must type the address).
    #[arg(long)]
    pub no_discovery: bool,

    /// List paired phones and exit.
    #[arg(long)]
    pub list_paired: bool,

    /// Unpair all phones and exit. They will need to pair again.
    #[arg(long)]
    pub forget_paired: bool,

    /// Optional password a new phone must enter to pair (in addition to
    /// both sides confirming the code). Paired phones don't need it again.
    #[arg(long, env = "ANDROSCREEN_PAIR_PASSWORD", hide_env_values = true)]
    pub pair_password: Option<String>,

    /// Run as the "unlock from tablet" Windows service (started by Windows).
    #[arg(long, hide = true)]
    pub unlock_service: bool,

    /// Lock-screen helper started by the unlock service; WxH of the tablet.
    #[arg(long, hide = true, value_name = "WxH")]
    pub unlock_helper: Option<String>,

    /// Path to adb, if it is not on PATH.
    #[arg(long, default_value = "adb")]
    pub adb_path: String,
}

fn default_source() -> SourceKind {
    if cfg!(windows) {
        SourceKind::Screen
    } else {
        SourceKind::TestPattern
    }
}
