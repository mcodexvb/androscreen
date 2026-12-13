use anyhow::{bail, Context, Result};
use std::process::Command;

/// Forwards the phone's `localhost:port` to this PC's `localhost:port`, so the
/// app can connect over the USB cable.
pub fn reverse(adb: &str, port: u16) -> Result<()> {
    let spec = format!("tcp:{port}");
    let out = Command::new(adb)
        .args(["reverse", &spec, &spec])
        .output()
        .with_context(|| {
            format!("could not run `{adb}`; install Android platform-tools or pass --adb-path")
        })?;
    if !out.status.success() {
        bail!(
            "`adb reverse` failed (is the phone plugged in with USB debugging allowed?): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    log::info!("adb reverse {spec} {spec} set up; open the app on the phone and tap Connect");
    Ok(())
}
