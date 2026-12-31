//! The free drivers some features need, which AndroScreen can't ship: the
//! app checks for them and sends the user to their download page.

/// Which of the optional drivers are installed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Drivers {
    /// Virtual Display Driver: the tablet as a second screen.
    pub display: bool,
    /// VB-CABLE: the tablet as the PC's microphone.
    pub cable: bool,
}

/// Official download pages (fixed: the app never opens any other address).
pub const DISPLAY_DRIVER_URL: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest";
pub const CABLE_URL: &str = "https://vb-audio.com/Cable/";
/// Installs the Virtual Display Driver from the Windows package manager.
pub const DISPLAY_DRIVER_WINGET: &str =
    "winget install --id=VirtualDrivers.Virtual-Display-Driver -e";

/// The download page for a driver name used by the desktop app.
pub fn download_page(driver: &str) -> Option<&'static str> {
    match driver {
        "display" => Some(DISPLAY_DRIVER_URL),
        "cable" => Some(CABLE_URL),
        _ => None,
    }
}

pub fn check() -> Drivers {
    #[cfg(windows)]
    {
        Drivers {
            display: crate::extend::driver_installed(),
            cable: crate::media::cable_installed(),
        }
    }
    #[cfg(not(windows))]
    Drivers::default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_known_pages_open() {
        assert!(super::download_page("display")
            .unwrap()
            .starts_with("https://github.com/VirtualDrivers/"));
        assert!(super::download_page("cable")
            .unwrap()
            .starts_with("https://vb-audio.com/"));
        assert!(super::download_page("https://evil.example").is_none());
    }
}
