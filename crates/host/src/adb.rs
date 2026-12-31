use anyhow::{bail, Context, Result};
use std::process::Command;

/// Forwards the phone's `localhost:port` to this PC's `localhost:port`, so the
/// app can connect over the USB cable.
pub fn reverse(adb: &str, port: u16) -> Result<()> {
    let spec = format!("tcp:{port}");
    let mut cmd = Command::new(adb);
    cmd.args(["reverse", &spec, &spec]);
    #[cfg(windows)]
    {
        // Don't flash a console window when called from the desktop app.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().with_context(|| {
        format!("could not run `{adb}`; install Android platform-tools or set the adb path")
    })?;
    if !out.status.success() {
        bail!(
            "`adb reverse` failed (is the phone plugged in with USB debugging allowed?): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    log::debug!("adb reverse {spec} {spec} set up");
    Ok(())
}
