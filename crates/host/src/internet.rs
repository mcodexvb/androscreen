//! Reaching this PC from outside the local network, without relay servers.
//!
//! - IPv6: the PC's global IPv6 addresses are reachable directly when the
//!   router lets inbound connections through.
//! - IPv4: the PC asks the router to forward the port (UPnP IGD), and learns
//!   the router's public address. Without UPnP, a public STUN server tells
//!   us the public address (useful if the person forwarded the port by hand).
//!
//! Only tablets that already paired on the local network may connect from
//! the internet (see `is_local` and server.rs), so strangers can't even try
//! to pair. The connection itself is the usual TLS with a pinned certificate.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::service::{Control, Event};

/// How long the router keeps the port open; renewed well before it ends.
const LEASE_SECS: u32 = 3600;
const RENEW: Duration = Duration::from_secs(20 * 60);
const STUN_SERVERS: &[&str] = &["stun.l.google.com:19302", "stun.cloudflare.com:3478"];

/// Whether a peer address is on the local network (or this PC): LAN ranges,
/// link-local, loopback, carrier/VPN range 100.64/10, IPv6 ULA and link-local.
pub fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                // 100.64/10 counts as local on purpose, so tablets can pair over
                // Tailscale. On a carrier-grade NAT it also covers other
                // customers of the same carrier; pairing there still needs
                // approval at the PC and matching codes.
                || (a.octets()[0] == 100 && (a.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(a) => {
            a.is_loopback()
                || (a.segments()[0] & 0xfe00) == 0xfc00
                || (a.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Whether a connection from `ip` counts as local. With internet access on,
/// the router's own address doesn't: hairpin NAT, and routers that rewrite
/// forwarded connections to come from their LAN address, make internet
/// peers look like the router.
pub fn is_local_peer(ip: IpAddr, internet: bool) -> bool {
    let ip = ip.to_canonical();
    is_local(ip) && !(internet && gateways().contains(&ip))
}

/// This PC's default gateways (IPv4 and IPv6).
pub fn gateways() -> Vec<IpAddr> {
    #[cfg(windows)]
    {
        windows_gateways()
    }
    #[cfg(target_os = "linux")]
    {
        let mut v = std::fs::read_to_string("/proc/net/route")
            .map(|t| parse_proc_route(&t))
            .unwrap_or_default();
        v.extend(
            std::fs::read_to_string("/proc/net/ipv6_route")
                .map(|t| parse_proc_ipv6_route(&t))
                .unwrap_or_default(),
        );
        v
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn windows_gateways() -> Vec<IpAddr> {
    use windows::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIpForwardTable2, MIB_IPFORWARD_TABLE2,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};
    let mut out = Vec::new();
    let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    // SAFETY: the table is allocated by Windows, read within its NumEntries
    // and freed with FreeMibTable.
    unsafe {
        if GetIpForwardTable2(AF_UNSPEC, &mut table).is_err() || table.is_null() {
            return out;
        }
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        for r in rows {
            if r.DestinationPrefix.PrefixLength != 0 {
                continue;
            }
            let hop = &r.NextHop;
            let ip = if hop.si_family == AF_INET {
                IpAddr::V4(Ipv4Addr::from(u32::from_be(hop.Ipv4.sin_addr.S_un.S_addr)))
            } else if hop.si_family == AF_INET6 {
                IpAddr::V6(Ipv6Addr::from(hop.Ipv6.sin6_addr.u.Byte))
            } else {
                continue;
            };
            if !ip.is_unspecified() && !out.contains(&ip) {
                out.push(ip);
            }
        }
        FreeMibTable(table as *const _);
    }
    out
}

/// Gateways of default routes in Linux's /proc/net/route (hex, little-endian).
#[cfg(any(target_os = "linux", test))]
fn parse_proc_route(text: &str) -> Vec<IpAddr> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 3 || f[1] != "00000000" {
                return None;
            }
            let g = u32::from_str_radix(f[2], 16).ok()?;
            (g != 0).then(|| IpAddr::V4(Ipv4Addr::from(g.swap_bytes())))
        })
        .collect()
}

/// Next hops of default routes (::/0) in Linux's /proc/net/ipv6_route.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_ipv6_route(text: &str) -> Vec<IpAddr> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 5 || f[0] != "0".repeat(32) || f[1] != "00" {
                return None;
            }
            let v = u128::from_str_radix(f[4], 16).ok()?;
            (v != 0).then(|| IpAddr::V6(Ipv6Addr::from(v)))
        })
        .collect()
}

/// Global IPv6 addresses of this PC (2000::/3), at most three.
fn global_v6() -> Vec<Ipv6Addr> {
    let mut v: Vec<Ipv6Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V6(a) if (a.segments()[0] & 0xe000) == 0x2000 => Some(a),
            _ => None,
        })
        .collect();
    v.sort();
    v.dedup();
    v.truncate(3);
    v
}

struct Mapping {
    gateway: igd_next::Gateway,
    external_port: u16,
    local: SocketAddr,
}

fn map_port(port: u16) -> Result<(Mapping, Ipv4Addr), String> {
    let mut options = igd_next::SearchOptions::default();
    options.timeout = Some(Duration::from_secs(4));
    options.single_search_timeout = Some(Duration::from_secs(2));
    let gateway = igd_next::search_gateway(options).map_err(|e| format!("no UPnP router: {e}"))?;
    // Our address on the interface that reaches the router.
    let probe = UdpSocket::bind(("0.0.0.0", 0)).map_err(|e| e.to_string())?;
    probe.connect(gateway.addr).map_err(|e| e.to_string())?;
    let local_ip = probe.local_addr().map_err(|e| e.to_string())?.ip();
    let local = SocketAddr::new(local_ip, port);
    let desc = "AndroScreen";
    let external_port = match gateway.add_port(
        igd_next::PortMappingProtocol::TCP,
        port,
        local,
        LEASE_SECS,
        desc,
    ) {
        Ok(()) => port,
        // The same port may be taken (another PC); take any free one.
        Err(_) => gateway
            .add_any_port(igd_next::PortMappingProtocol::TCP, local, LEASE_SECS, desc)
            .map_err(|e| format!("the router refused to open a port: {e}"))?,
    };
    let external = match gateway.get_external_ip() {
        Ok(IpAddr::V4(a)) => a,
        Ok(other) => return Err(format!("router reported {other}")),
        Err(e) => return Err(format!("router did not tell its address: {e}")),
    };
    Ok((
        Mapping {
            gateway,
            external_port,
            local,
        },
        external,
    ))
}

/// Asks a public STUN server what address our UDP packets come from.
pub fn stun_public_v4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    for server in STUN_SERVERS {
        let Ok(mut addrs) = std::net::ToSocketAddrs::to_socket_addrs(server) else {
            continue;
        };
        let Some(addr) = addrs.find(|a| a.is_ipv4()) else {
            continue;
        };
        let mut req = [0u8; 20];
        req[1] = 0x01; // Binding request
        req[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes());
        let txid: [u8; 12] =
            std::array::from_fn(|i| (std::process::id() as u8).wrapping_add(i as u8 * 31));
        req[8..20].copy_from_slice(&txid);
        if sock.send_to(&req, addr).is_err() {
            continue;
        }
        let mut buf = [0u8; 512];
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            if let Some(ip) = parse_stun(&buf[..n], &txid) {
                return Some(ip);
            }
        }
    }
    None
}

/// The XOR-MAPPED-ADDRESS (or MAPPED-ADDRESS) of a STUN binding response.
fn parse_stun(msg: &[u8], txid: &[u8; 12]) -> Option<Ipv4Addr> {
    if msg.len() < 20 || msg[0..2] != [0x01, 0x01] || &msg[8..20] != txid {
        return None;
    }
    let len = u16::from_be_bytes([msg[2], msg[3]]) as usize;
    let body = msg.get(20..20 + len)?;
    let mut i = 0;
    while i + 4 <= body.len() {
        let kind = u16::from_be_bytes([body[i], body[i + 1]]);
        let alen = u16::from_be_bytes([body[i + 2], body[i + 3]]) as usize;
        let v = body.get(i + 4..i + 4 + alen)?;
        if v.len() >= 8 && v[1] == 0x01 {
            let raw = [v[4], v[5], v[6], v[7]];
            match kind {
                0x0020 => {
                    let m = 0x2112_A442u32.to_be_bytes();
                    return Some(Ipv4Addr::new(
                        raw[0] ^ m[0],
                        raw[1] ^ m[1],
                        raw[2] ^ m[2],
                        raw[3] ^ m[3],
                    ));
                }
                0x0001 => return Some(Ipv4Addr::from(raw)),
                _ => {}
            }
        }
        i += 4 + ((alen + 3) & !3);
    }
    None
}

/// Opens the way in from the internet and keeps it open until the host stops.
/// Reports the addresses a paired tablet can use through `Event::Internet`.
pub fn spawn(port: u16, ctl: Arc<Control>) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("internet".into())
        .spawn(move || run(port, &ctl))
        .ok()
}

fn run(port: u16, ctl: &Control) {
    let mut mapping: Option<Mapping> = None;
    let mut last_report: Option<(Vec<String>, bool)> = None;
    let mut next = Instant::now();
    while !ctl.stop.load(Ordering::SeqCst) {
        if Instant::now() >= next {
            next = Instant::now() + RENEW;
            let mut addrs = Vec::new();
            let mut upnp = false;
            let mut note = String::new();
            // Renewing re-adds the same mapping.
            match map_port(port) {
                Ok((m, ip)) => {
                    upnp = true;
                    if !is_local(IpAddr::V4(ip)) {
                        addrs.push(SocketAddr::new(IpAddr::V4(ip), m.external_port).to_string());
                        log::debug!("router forwards port {} to {}", m.external_port, m.local);
                    } else {
                        note = "Your router is behind another router or the provider's network, so only IPv6 may work from outside.".into();
                    }
                    mapping = Some(m);
                    ctl.upnp_mapped.store(true, Ordering::SeqCst);
                }
                Err(e) => {
                    ctl.upnp_mapped.store(false, Ordering::SeqCst);
                    log::info!("internet: {e}");
                    if let Some(ip) = stun_public_v4() {
                        // Works only if the port was forwarded by hand.
                        addrs.push(SocketAddr::new(IpAddr::V4(ip), port).to_string());
                    }
                    note = "Your router did not open a port automatically (UPnP is off or not supported). IPv6 may still work; otherwise forward the port by hand.".into();
                }
            }
            for a in global_v6() {
                addrs.push(SocketAddr::new(IpAddr::V6(a), port).to_string());
            }
            let report = (addrs.clone(), upnp);
            if last_report.as_ref() != Some(&report) {
                log::info!(
                    "reachable from the internet at: {}",
                    if addrs.is_empty() {
                        "nothing found".to_string()
                    } else {
                        addrs.join(", ")
                    }
                );
                ctl.emit(Event::Internet {
                    addresses: addrs,
                    upnp,
                    note,
                });
                last_report = Some(report);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    ctl.upnp_mapped.store(false, Ordering::SeqCst);
    if let Some(m) = mapping {
        let _ = m
            .gateway
            .remove_port(igd_next::PortMappingProtocol::TCP, m.external_port);
        log::info!("router port {} closed again", m.external_port);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_routes_are_parsed() {
        let v4 = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\n\
                  eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\n\
                  eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\n";
        assert_eq!(
            parse_proc_route(v4),
            vec!["192.168.1.1".parse::<IpAddr>().unwrap()]
        );
        let v6 = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 \
                  fe800000000000000000000000000001 00000400 00000000 00000000 00450003 eth0\n\
                  20010db8000000000000000000000000 40 00000000000000000000000000000000 00 \
                  00000000000000000000000000000000 00000100 00000000 00000000 00000001 eth0\n";
        assert_eq!(
            parse_proc_ipv6_route(v6),
            vec!["fe80::1".parse::<IpAddr>().unwrap()]
        );
    }

    #[test]
    fn the_router_is_not_local_with_internet_access() {
        if let Some(g) = gateways().into_iter().find(|g| is_local(*g)) {
            assert!(is_local_peer(g, false));
            assert!(!is_local_peer(g, true));
        }
        assert!(
            is_local_peer("192.0.2.1".parse().unwrap(), false)
                == is_local("192.0.2.1".parse().unwrap())
        );
    }

    #[test]
    fn local_ranges() {
        for a in [
            "192.168.1.5",
            "10.0.0.1",
            "172.20.1.1",
            "127.0.0.1",
            "100.100.1.1",
            "169.254.1.1",
            "fd00::1",
            "fe80::1",
            "::1",
            "::ffff:192.168.1.2",
        ] {
            assert!(is_local(a.parse().unwrap()), "{a}");
        }
        for a in ["8.8.8.8", "49.36.1.1", "2401:4900::1", "::ffff:8.8.8.8"] {
            assert!(!is_local(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn parses_stun_xor_mapped_address() {
        let txid = [7u8; 12];
        let mut msg = vec![0x01, 0x01, 0, 12, 0x21, 0x12, 0xA4, 0x42];
        msg.extend(txid);
        // XOR-MAPPED-ADDRESS, family IPv4, port, 203.0.113.9 xor magic
        let m = 0x2112_A442u32.to_be_bytes();
        msg.extend([
            0x00,
            0x20,
            0,
            8,
            0,
            1,
            0,
            0,
            203 ^ m[0],
            m[1],
            113 ^ m[2],
            9 ^ m[3],
        ]);
        assert_eq!(parse_stun(&msg, &txid), Some(Ipv4Addr::new(203, 0, 113, 9)));
    }
}
