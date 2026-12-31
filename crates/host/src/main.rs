//! AndroScreen PC host.
//!
//! Mirrors one PC monitor to an Android phone over USB (via `adb reverse`)
//! or Wi-Fi, or extends the desktop onto it, and turns touches and pen input
//! on the phone into real Windows touch and pen input.

use androscreen_host::{adb, approve, identity, list_displays, server, server_config, Args};
use anyhow::Result;
use clap::Parser;

fn main() -> Result<()> {
    let args = Args::parse();
    let mut logger =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    // The unlock service has no console: it logs next to its key list.
    #[cfg(windows)]
    if args.unlock_service {
        let path =
            androscreen_host::unlock::service::keys_path().with_file_name("unlock-service.log");
        if let Ok(f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            logger.target(env_logger::Target::Pipe(Box::new(f)));
        }
    }
    logger.init();

    #[cfg(windows)]
    if args.unlock_service {
        return androscreen_host::unlock::service::run();
    }
    #[cfg(windows)]
    if let Some(size) = &args.unlock_helper {
        return androscreen_host::unlock::helper::run(size);
    }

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
