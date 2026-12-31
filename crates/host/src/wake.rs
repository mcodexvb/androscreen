//! The PC's network card addresses (MAC), so the tablet can wake the PC
//! with a Wake-on-LAN "magic packet" later. Waking also needs Wake-on-LAN
//! turned on in the PC's firmware and network card settings, and usually a
//! cable: most Wi-Fi cards can't wake a sleeping PC.

/// MAC addresses of the PC's physical network cards, wired ones first, as
/// "aa:bb:cc:dd:ee:ff". At most four.
pub fn macs() -> Vec<String> {
    let mut v = list();
    v.dedup();
    v.truncate(4);
    v
}

fn format(mac: &[u8]) -> Option<String> {
    (mac.len() == 6 && mac.iter().any(|&b| b != 0) && mac[0] & 1 == 0).then(|| {
        mac.iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":")
    })
}

#[cfg(windows)]
fn list() -> Vec<String> {
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
    const ETHERNET: u32 = 6;
    const WIFI: u32 = 71;
    let mut wired = Vec::new();
    let mut wireless = Vec::new();
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: Windows allocates the table; we read NumEntries rows and free it.
    unsafe {
        if GetIfTable2(&mut table).is_err() || table.is_null() {
            return Vec::new();
        }
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        for r in rows {
            let hardware = r.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
            if !hardware {
                continue;
            }
            let len = (r.PhysicalAddressLength as usize).min(32);
            let Some(mac) = format(&r.PermanentPhysicalAddress[..len])
                .or_else(|| format(&r.PhysicalAddress[..len]))
            else {
                continue;
            };
            match r.Type {
                ETHERNET => wired.push(mac),
                WIFI => wireless.push(mac),
                _ => {}
            }
        }
        FreeMibTable(table as *const _);
    }
    wired.extend(wireless);
    wired
}

#[cfg(not(windows))]
fn list() -> Vec<String> {
    let Ok(dir) = std::fs::read_dir("/sys/class/net") else {
        return Vec::new();
    };
    let mut wired = Vec::new();
    let mut wireless = Vec::new();
    for e in dir.flatten() {
        let p = e.path();
        // Physical cards have a device link; lo, bridges and VPNs don't.
        if !p.join("device").exists() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(p.join("address")) else {
            continue;
        };
        let bytes: Vec<u8> = text
            .trim()
            .split(':')
            .filter_map(|h| u8::from_str_radix(h, 16).ok())
            .collect();
        if let Some(mac) = format(&bytes) {
            if p.join("wireless").exists() {
                wireless.push(mac);
            } else {
                wired.push(mac);
            }
        }
    }
    wired.extend(wireless);
    wired
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unicast_macs_only() {
        assert_eq!(
            format(&[0x00, 0x1a, 0x2b, 0x3c, 0x4d, 0x5e]).as_deref(),
            Some("00:1a:2b:3c:4d:5e")
        );
        assert_eq!(format(&[0; 6]), None);
        assert_eq!(format(&[0x01, 0, 0x5e, 0, 0, 1]), None);
        assert_eq!(format(&[1, 2, 3]), None);
    }
}
