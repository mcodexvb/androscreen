//! AndroScreen PC host.
//!
//! Mirrors one PC monitor to an Android phone over USB (via `adb reverse`)
//! or Wi-Fi, or extends the desktop onto it, and turns touches and pen input
//! on the phone into real Windows touch and pen input.

use androscreen_host::{adb, approve, identity, list_displays, server, server_config, Args};
use anyhow::Result;
use clap::Parser;

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = Args::parse();

    if args.list_displays {
        for (i, d) in list_displays()?.iter().enumerate() {
            println!("{i}: {d}");
        }
        return Ok(());
    }

    let dir = identity::config_dir()?;
    let paired = std::sync::Arc::new(identity::PairedDevices::load(&dir)?);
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
    let tls = server_config(&identity)?;

    if args.adb {
        adb::reverse(&args.adb_path, args.port)?;
        log::info!("USB ready: open the app on the phone and tap Connect");
    }

    let host = server::Host {
        identity,
        paired,
        tls,
        approver: std::sync::Arc::new(approve::ConsoleApprover::new()),
    };
    server::run(&args, host)
}
