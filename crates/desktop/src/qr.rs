//! The "scan to connect" QR code shown in the Phones tab. It carries the
//! PC's addresses, port, name and certificate fingerprint, so the tablet can
//! find the PC without discovery (handy on hotspots) and knows it reached the
//! right one before pairing.

use std::net::Ipv4Addr;

/// `androscreen://connect?a=<ip>,<ip>&p=<port>&n=<name>&f=<sha-256 hex>`
pub fn link(addrs: &[Ipv4Addr], port: u16, name: &str, fingerprint_hex: &str) -> String {
    let a = addrs
        .iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "androscreen://connect?a={a}&p={port}&n={}&f={}",
        encode(name),
        fingerprint_hex.to_lowercase()
    )
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// This PC's IPv4 addresses a phone could reach: no loopback or
/// link-local, private ranges first, at most four.
pub fn local_addresses() -> Vec<Ipv4Addr> {
    let mut v: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(a) if !a.is_loopback() && !a.is_link_local() => Some(a),
            _ => None,
        })
        .collect();
    v.sort_by_key(|a| !a.is_private());
    v.dedup();
    v.truncate(4);
    v
}

/// The QR code as an SVG image.
pub fn svg(text: &str) -> Option<String> {
    use qrcode::render::svg;
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    Some(
        code.render::<svg::Color>()
            .min_dimensions(200, 200)
            .quiet_zone(true)
            .dark_color(svg::Color("#000000"))
            .light_color(svg::Color("#ffffff"))
            .build(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_format() {
        let l = link(
            &[Ipv4Addr::new(192, 168, 0, 204), Ipv4Addr::new(10, 0, 0, 2)],
            27183,
            "My PC",
            "ABCD",
        );
        assert_eq!(
            l,
            "androscreen://connect?a=192.168.0.204,10.0.0.2&p=27183&n=My%20PC&f=abcd"
        );
        assert!(svg(&l).unwrap().starts_with("<?xml"));
    }
}
