//! Muting the PC's own speakers while its sound plays on the tablet.

use anyhow::{Context, Result};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};

fn endpoint() -> Result<IAudioEndpointVolume> {
    unsafe {
        // Already initialised in another mode is fine too.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("audio devices")?;
        let device = devices
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("no speakers")?;
        device
            .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
            .context("speaker volume")
    }
}

/// Mutes the default speakers; puts them back as they were when dropped.
pub struct MutedSpeakers {
    was_muted: bool,
}

impl MutedSpeakers {
    pub fn mute() -> Result<Self> {
        let volume = endpoint()?;
        unsafe {
            let was_muted = volume.GetMute()?.as_bool();
            volume.SetMute(true, std::ptr::null())?;
            log::info!("PC speakers muted while the sound plays on the tablet");
            Ok(Self { was_muted })
        }
    }
}

impl Drop for MutedSpeakers {
    fn drop(&mut self) {
        if self.was_muted {
            return;
        }
        match endpoint().and_then(|v| unsafe { Ok(v.SetMute(false, std::ptr::null())?) }) {
            Ok(()) => log::info!("PC speakers on again"),
            Err(e) => log::warn!("could not turn the PC speakers back on: {e:#}"),
        }
    }
}
