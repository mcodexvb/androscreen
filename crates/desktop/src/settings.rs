//! The app's settings, saved as `settings.json` next to the host's identity.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The phone shows one of the PC's monitors.
    Mirror,
    /// The phone becomes an extra monitor (needs the Virtual Display Driver).
    Extend,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    /// Monitor to mirror, as listed by `list_displays`.
    pub display: usize,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub max_size: u32,
    /// Let touches and the pen on the phone control the PC.
    pub allow_input: bool,
    /// Keep the PC's and the phone's clipboards in step.
    pub share_clipboard: bool,
    /// Accept files sent from the tablet.
    pub allow_files: bool,
    /// Let the tablet play the PC's sound.
    pub allow_sound: bool,
    /// Accept phones over Wi-Fi (otherwise USB only).
    pub wifi: bool,
    /// Answer "find my PC" broadcasts on the local network.
    pub discovery: bool,
    /// Keep `adb reverse` set up so a phone on a USB cable can connect.
    pub usb: bool,
    pub adb_path: String,
    pub port: u16,
    /// Start sharing as soon as the app opens.
    pub start_sharing_on_launch: bool,
    /// Optional password a new tablet must enter to pair. Empty: none.
    pub pair_password: String,
    /// "auto" (GPU encoder when available), "hardware" or "software".
    pub encoder: String,
    /// Let paired tablets connect from the internet (IPv6 and a router port
    /// opened with UPnP). New tablets still pair only on the local network.
    pub internet: bool,
    /// Cloud relay address (https://…), the last resort for internet
    /// connections. Empty: none.
    #[serde(default)]
    pub relay: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // Second screen needs the Virtual Display Driver, which is Windows-only.
            mode: if cfg!(windows) {
                Mode::Extend
            } else {
                Mode::Mirror
            },
            display: 0,
            fps: 30,
            bitrate_kbps: 8000,
            max_size: 2560,
            allow_input: true,
            share_clipboard: true,
            allow_files: true,
            allow_sound: true,
            wifi: true,
            discovery: true,
            usb: true,
            adb_path: "adb".into(),
            port: 27183,
            start_sharing_on_launch: true,
            pair_password: String::new(),
            encoder: "auto".into(),
            internet: false,
            relay: String::new(),
        }
    }
}

impl Settings {
    /// The same settings with what a tablet may do left out: those change
    /// live, without restarting sharing.
    pub fn without_permissions(&self) -> Self {
        Self {
            allow_input: true,
            share_clipboard: true,
            allow_files: true,
            allow_sound: true,
            ..self.clone()
        }
    }

    fn path(dir: &Path) -> PathBuf {
        dir.join("settings.json")
    }

    pub fn load(dir: &Path) -> Self {
        match std::fs::read(Self::path(dir)) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                log::warn!("settings.json is damaged ({e}); using defaults");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = Self::path(dir);
        std::fs::write(&path, serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Command-line arguments for the host with these settings.
    pub fn host_args(&self) -> Vec<String> {
        let mut a: Vec<String> = vec![
            "androscreen".into(),
            "--bind".into(),
            if self.wifi { "0.0.0.0" } else { "127.0.0.1" }.into(),
            "--port".into(),
            self.port.to_string(),
            "--display".into(),
            self.display.to_string(),
            "--fps".into(),
            self.fps.clamp(1, 120).to_string(),
            "--bitrate-kbps".into(),
            self.bitrate_kbps.clamp(500, 100_000).to_string(),
            "--max-size".into(),
            self.max_size.clamp(320, 7680).to_string(),
            "--adb-path".into(),
            self.adb_path.clone(),
        ];
        if self.mode == Mode::Extend && cfg!(windows) {
            a.push("--extend".into());
        }
        if !self.allow_input {
            a.push("--no-input".into());
        }
        if !self.share_clipboard {
            a.push("--no-clipboard".into());
        }
        if !self.allow_files {
            a.push("--no-files".into());
        }
        if !self.allow_sound {
            a.push("--no-sound".into());
        }
        if !self.discovery {
            a.push("--no-discovery".into());
        }
        let encoder = match self.encoder.as_str() {
            "hardware" | "software" => self.encoder.as_str(),
            _ => "auto",
        };
        a.push(format!("--encoder={encoder}"));
        if self.internet && self.wifi {
            a.push("--internet".into());
            if self.relay.trim().starts_with("https://") {
                a.push(format!("--relay={}", self.relay.trim()));
            }
        }
        if !self.pair_password.is_empty() {
            // One argument, so a password starting with "-" isn't read as a flag.
            a.push(format!("--pair-password={}", self.pair_password));
        }
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use androscreen_host::Args;
    use clap::Parser;

    #[test]
    fn defaults_make_valid_host_arguments() {
        let s = Settings::default();
        let args = Args::try_parse_from(s.host_args()).unwrap();
        assert_eq!(args.port, 27183);
        assert!(args.bind.is_unspecified());
        assert!(!args.no_input);
        assert_eq!(args.extend, cfg!(windows));
    }

    #[test]
    fn pairing_password_is_passed_on() {
        let s = Settings {
            pair_password: "-tricky pass".into(),
            ..Settings::default()
        };
        let args = Args::try_parse_from(s.host_args()).unwrap();
        assert_eq!(args.pair_password.as_deref(), Some("-tricky pass"));
    }

    #[test]
    fn usb_only_view_only() {
        let s = Settings {
            wifi: false,
            allow_input: false,
            discovery: false,
            mode: Mode::Mirror,
            ..Settings::default()
        };
        let args = Args::try_parse_from(s.host_args()).unwrap();
        assert!(args.bind.is_loopback());
        assert!(args.no_input && args.no_discovery && !args.extend);
    }

    #[test]
    fn old_or_partial_files_still_load() {
        let s: Settings = serde_json::from_str(r#"{"mode":"mirror","fps":60}"#).unwrap();
        assert_eq!(s.mode, Mode::Mirror);
        assert_eq!(s.fps, 60);
        assert!(s.allow_input);
    }
}
