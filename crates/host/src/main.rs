//! AndroScreen PC host.
//!
//! Mirrors one PC monitor to an Android phone over USB (via `adb reverse`)
//! or Wi-Fi, and turns touches and pen input on the phone into real Windows
//! touch and pen input on that monitor.

mod adb;
mod approve;
mod capture;
mod convert;
mod discovery;
mod encoder;
mod extend;
mod identity;
mod input;
mod server;
mod tls;

use anyhow::Result;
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

    /// Cap for the longer side of the video, in pixels.
    #[arg(long, default_value_t = 2560)]
    pub max_size: u32,

    /// Run `adb reverse` so a USB-connected phone can reach this PC.
    #[arg(long)]
    pub adb: bool,

    /// View only: ignore touches and pen input from the phone.
    #[arg(long)]
    pub no_input: bool,

    /// Don't answer LAN discovery broadcasts (phones must type the address).
    #[arg(long)]
    pub no_discovery: bool,

    /// List paired phones and exit.
    #[arg(long)]
    pub list_paired: bool,

    /// Unpair all phones and exit. They will need to pair again.
    #[arg(long)]
    pub forget_paired: bool,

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

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = Args::parse();

    if args.list_displays {
        for (i, d) in capture::list_displays()?.iter().enumerate() {
            println!("{i}: {d}");
        }
        return Ok(());
    }

    let dir = identity::config_dir()?;
    let paired = identity::PairedDevices::load(&dir)?;
    if args.list_paired {
        for d in paired.list() {
            println!("{}", d.name);
        }
        return Ok(());
    }
    if args.forget_paired {
        println!("Unpaired {} phone(s).", paired.clear()?);
        return Ok(());
    }
    let identity = identity::Identity::load_or_create(&dir)?;
    let tls = tls::server_config(&identity)?;

    if args.adb {
        adb::reverse(&args.adb_path, args.port)?;
    }

    let host = server::Host {
        identity,
        paired,
        tls,
        approver: std::sync::Arc::new(approve::ConsoleApprover::new()),
    };
    server::run(&args, host)
}
