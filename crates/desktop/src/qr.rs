//! The "scan to connect" QR code shown in the Phones tab. It carries the
//! PC's addresses, port, name and certificate fingerprint, so the tablet can
//! find the PC without discovery (handy on hotspots) and knows it reached the
//! right one before pairing. With internet access on, it also carries the
//! addresses a paired tablet can use from outside (`i=`, each with its port).

use std::net::Ipv4Addr;

/// `androscreen://connect?a=<ip>,<ip>&p=<port>&n=<name>&f=<sha-256 hex>[&i=<ip:port>,…]`
pub fn link(
    addrs: &[Ipv4Addr],
    internet: &[String],
    port: u16,
    name: &str,
    fingerprint_hex: &str,
) -> String {
    let a = addrs
        .iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut out = format!(
        "androscreen://connect?a={a}&p={port}&n={}&f={}",
        encode(name),
        fingerprint_hex.to_lowercase()
    );
    if !internet.is_empty() {
        out.push_str("&i=");
        out.push_str(&encode(&internet.join(",")));
    }
    out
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
            &[],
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

    #[test]
    fn link_with_internet_addresses() {
        let l = link(
            &[Ipv4Addr::new(192, 168, 0, 204)],
            &["203.0.113.5:40000".into(), "[2001:db8::1]:27183".into()],
            27183,
            "PC",
            "ab",
        );
        assert!(l.ends_with("&i=203.0.113.5%3A40000%2C%5B2001%3Adb8%3A%3A1%5D%3A27183"));
    }
}
