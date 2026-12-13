//! The PC's long-lived identity and the list of paired phones.
//!
//! Stored in the user's config folder (`%APPDATA%\AndroScreen` on Windows,
//! `~/.config/androscreen` on Linux):
//! - `identity.der` / `identity.key`: self-signed TLS certificate and key,
//!   created on first run. Phones pin its SHA-256 fingerprint.
//! - `paired.json`: paired phones, each with the SHA-256 of its access token
//!   (the token itself never touches the disk here).

use androscreen_protocol::pairing::{sha256, to_hex};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub fn config_dir() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("ANDROSCREEN_CONFIG_DIR") {
        return Ok(PathBuf::from(p));
    }
    let base = dirs::config_dir().context("no config directory for this user")?;
    Ok(base.join(if cfg!(windows) {
        "AndroScreen"
    } else {
        "androscreen"
    }))
}

#[derive(Clone)]
pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: [u8; 32],
    pub name: String,
}

impl Identity {
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let (cert_path, key_path) = (dir.join("identity.der"), dir.join("identity.key"));
        let (cert_der, key_der) = match (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            (Ok(c), Ok(k)) => (c, k),
            _ => {
                let ck = rcgen::generate_simple_self_signed(vec!["androscreen".to_string()])
                    .context("generating TLS identity")?;
                let (c, k) = (ck.cert.der().to_vec(), ck.signing_key.serialize_der());
                write_private(&key_path, &k)?;
                std::fs::write(&cert_path, &c)?;
                log::info!("created a new identity in {}", dir.display());
                (c, k)
            }
        };
        let fingerprint = sha256(&cert_der);
        Ok(Self {
            cert_der,
            key_der,
            fingerprint,
            name: computer_name(),
        })
    }

    pub fn fingerprint_hex(&self) -> String {
        to_hex(&self.fingerprint)
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(data)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        // %APPDATA% is already private to the user.
        std::fs::write(path, data).with_context(|| format!("writing {}", path.display()))
    }
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "PC".to_string())
}

/// A phone's self-reported name, made safe to show: no control or
/// bidirectional-override characters (which can make "evil" read as "live"
/// in the pairing dialog), at most 40 characters, never empty.
pub fn clean_device_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
        })
        .take(40)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "Unnamed device".to_string()
    } else {
        cleaned.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PairedDevice {
    pub name: String,
    /// Hex SHA-256 of the access token.
    pub token_hash: String,
    /// Seconds since the Unix epoch.
    pub paired_at: u64,
    /// Hex SubjectPublicKeyInfo of the phone's hardware-held device key.
    /// When present, the phone must sign a challenge on every connection.
    /// Phones paired with older app versions have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_key: Option<String>,
    /// Last time the phone connected, seconds since the Unix epoch (0: never
    /// recorded).
    #[serde(default)]
    pub last_used: u64,
}

/// A pairing nobody has used for this long is forgotten; the phone pairs
/// again. Limits how long a lost or stolen tablet stays welcome.
pub const UNUSED_LIFETIME_SECS: u64 = 180 * 24 * 60 * 60;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl PairedDevice {
    fn expired(&self, now: u64) -> bool {
        let last = self.paired_at.max(self.last_used);
        last != 0 && now > last && now - last > UNUSED_LIFETIME_SECS
    }
}

/// DER prefix of an X.509 SubjectPublicKeyInfo for an uncompressed ECDSA
/// P-256 key; the 65-byte point follows.
pub(crate) const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// The public point of a hex P-256 SubjectPublicKeyInfo, if it is one.
pub fn p256_point(spki_hex: &str) -> Option<Vec<u8>> {
    let der = androscreen_protocol::pairing::from_hex(spki_hex)?;
    let point = der.strip_prefix(&P256_SPKI_PREFIX[..])?;
    (point.len() == 65 && point[0] == 0x04).then(|| point.to_vec())
}

/// Checks the phone's signature over `message` with its registered key.
pub fn verify_device_signature(spki_hex: &str, message: &[u8], signature: &[u8]) -> bool {
    use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
    p256_point(spki_hex).is_some_and(|point| {
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point)
            .verify(message, signature)
            .is_ok()
    })
}

/// Paired phones, persisted to `paired.json` on every change.
pub struct PairedDevices {
    path: PathBuf,
    devices: Mutex<Vec<PairedDevice>>,
}

impl PairedDevices {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("paired.json");
        let devices = match std::fs::read(&path) {
            Ok(b) => {
                serde_json::from_slice(&b).with_context(|| format!("reading {}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let this = Self {
            path,
            devices: Mutex::new(devices),
        };
        let now = now_secs();
        let mut devices = this.devices.lock().unwrap();
        let before = devices.len();
        devices.retain(|d| !d.expired(now));
        if devices.len() != before {
            log::info!(
                "forgot {} phone(s) unused for 180 days",
                before - devices.len()
            );
            let _ = this.save(&devices);
        }
        drop(devices);
        Ok(this)
    }

    pub fn list(&self) -> Vec<PairedDevice> {
        self.devices.lock().unwrap().clone()
    }

    /// Name of the phone holding this token, if it is paired.
    pub fn check(&self, token_hex: &str) -> Option<String> {
        self.find(token_hex).map(|d| d.name)
    }

    /// The paired phone holding this token.
    pub fn find(&self, token_hex: &str) -> Option<PairedDevice> {
        let hash = to_hex(&sha256(token_hex.as_bytes()));
        self.devices
            .lock()
            .unwrap()
            .iter()
            .find(|d| androscreen_protocol::pairing::same(d.token_hash.as_bytes(), hash.as_bytes()))
            .filter(|d| !d.expired(now_secs()))
            .cloned()
    }

    /// Records that the phone holding this token just connected (saved at
    /// most once an hour, so reconnects don't keep rewriting the file).
    pub fn mark_used(&self, token_hex: &str) {
        let hash = to_hex(&sha256(token_hex.as_bytes()));
        let now = now_secs();
        let mut devices = self.devices.lock().unwrap();
        if let Some(d) = devices.iter_mut().find(|d| d.token_hash == hash) {
            if now.saturating_sub(d.last_used) >= 3600 {
                d.last_used = now;
                if let Err(e) = self.save(&devices) {
                    log::warn!("could not update paired.json: {e:#}");
                }
            }
        }
    }

    /// Creates a new token for `name`, stores its hash (and the phone's
    /// device key, if it has one), and returns the token.
    pub fn add(&self, name: &str, device_key: Option<&str>) -> Result<String> {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        let token = to_hex(&raw);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut devices = self.devices.lock().unwrap();
        if let Some(key) = device_key {
            // The same tablet pairing again replaces its old pairing (same
            // key), and one made by an older app version without a key
            // (same name), so stale tokens don't stay valid.
            devices.retain(|d| match &d.device_key {
                Some(k) => k != key,
                None => d.name != name,
            });
        }
        devices.push(PairedDevice {
            name: name.to_string(),
            token_hash: to_hex(&sha256(token.as_bytes())),
            paired_at: now,
            device_key: device_key.map(str::to_string),
            last_used: now,
        });
        self.save(&devices)?;
        Ok(token)
    }

    /// Unpairs one phone (by its index in `list()`), returning its name.
    pub fn remove(&self, index: usize) -> Result<Option<String>> {
        let mut devices = self.devices.lock().unwrap();
        if index >= devices.len() {
            return Ok(None);
        }
        let removed = devices.remove(index);
        self.save(&devices)?;
        Ok(Some(removed.name))
    }

    pub fn clear(&self) -> Result<usize> {
        let mut devices = self.devices.lock().unwrap();
        let n = devices.len();
        devices.clear();
        self.save(&devices)?;
        Ok(n)
    }

    fn save(&self, devices: &[PairedDevice]) -> Result<()> {
        let json = serde_json::to_vec_pretty(devices)?;
        write_private(&self.path, &json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let mut raw = [0u8; 8];
        getrandom::fill(&mut raw).unwrap();
        std::env::temp_dir().join(format!("androscreen-test-{}", to_hex(&raw)))
    }

    #[test]
    fn device_signatures_are_checked() {
        use ring::rand::SystemRandom;
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        // What Android's PublicKey.getEncoded() gives: prefix + point.
        let spki = to_hex(&[&P256_SPKI_PREFIX[..], key.public_key().as_ref()].concat());
        let sig = key.sign(&rng, b"hello").unwrap();
        assert!(verify_device_signature(&spki, b"hello", sig.as_ref()));
        assert!(!verify_device_signature(&spki, b"hellO", sig.as_ref()));
        assert!(!verify_device_signature("00", b"hello", sig.as_ref()));
    }

    #[test]
    fn re_pairing_replaces_and_old_pairings_expire() {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let p = PairedDevices::load(&dir).unwrap();
        let legacy = p.add("Tab", None).unwrap();
        let first = p.add("Tab", Some("k1")).unwrap();
        assert!(
            p.find(&legacy).is_none(),
            "keyless pairing of the same name is replaced"
        );
        let second = p.add("Tab", Some("k1")).unwrap();
        assert!(p.find(&first).is_none(), "same key: old token revoked");
        assert!(p.find(&second).is_some());
        let other = p.add("Pixel", Some("k2")).unwrap();
        assert_eq!(p.list().len(), 2);

        // Pretend the Pixel was last used 181 days ago.
        {
            let mut d = p.devices.lock().unwrap();
            let old = now_secs() - UNUSED_LIFETIME_SECS - 86_400;
            let pixel = d.iter_mut().find(|d| d.name == "Pixel").unwrap();
            pixel.paired_at = old;
            pixel.last_used = old;
            p.save(&d).unwrap();
        }
        assert!(p.find(&other).is_none());
        let reloaded = PairedDevices::load(&dir).unwrap();
        assert_eq!(reloaded.list().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn device_names_are_cleaned() {
        assert_eq!(clean_device_name("Tab S6 Lite"), "Tab S6 Lite");
        assert_eq!(clean_device_name("a\u{202E}lave\nb"), "alaveb");
        assert_eq!(clean_device_name("  \u{200B} "), "Unnamed device");
        assert_eq!(clean_device_name(&"x".repeat(100)).len(), 40);
    }

    #[test]
    fn identity_is_created_once_and_reloaded() {
        let dir = tmp();
        let a = Identity::load_or_create(&dir).unwrap();
        let b = Identity::load_or_create(&dir).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.fingerprint, sha256(&a.cert_der));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn paired_tokens_persist_and_only_hashes_are_stored() {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let p = PairedDevices::load(&dir).unwrap();
        let token = p.add("Tab S6 Lite", None).unwrap();
        assert_eq!(p.check(&token).as_deref(), Some("Tab S6 Lite"));
        assert!(p.check("00").is_none());
        let on_disk = std::fs::read_to_string(dir.join("paired.json")).unwrap();
        assert!(!on_disk.contains(&token), "raw token must not be stored");
        let reloaded = PairedDevices::load(&dir).unwrap();
        assert_eq!(reloaded.check(&token).as_deref(), Some("Tab S6 Lite"));
        let second = reloaded.add("Pixel", Some("ab")).unwrap();
        assert_eq!(
            reloaded.find(&second).unwrap().device_key.as_deref(),
            Some("ab")
        );
        assert_eq!(reloaded.remove(1).unwrap().as_deref(), Some("Pixel"));
        assert!(reloaded.check(&second).is_none());
        assert_eq!(reloaded.remove(5).unwrap(), None);
        assert_eq!(reloaded.clear().unwrap(), 1);
        assert!(reloaded.check(&token).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
