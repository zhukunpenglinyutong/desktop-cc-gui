use super::LanIpEntry;

/// Best-effort LAN address for the QR/URL. Interface enumeration prefers
/// RFC1918 addresses: a phone on the same Wi-Fi can always reach those, while
/// full-tunnel VPNs (ClashX enhanced mode's 198.18.0.0/15, utun CGNAT) would
/// otherwise win the default-route heuristic below.
pub(super) fn lan_ip() -> Option<String> {
    let ips = interface_ips();
    let pick = ips
        .iter()
        .find(|ip| ip.is_private())
        .or_else(|| {
            ips.iter()
                .find(|ip| !ip.is_loopback() && !ip.is_link_local() && !is_benchmark_range(ip))
        })
        .copied();
    if let Some(ip) = pick {
        return Some(ip.to_string());
    }
    // Fallback: a UDP "connect" picks the outbound interface without sending
    // a single packet.
    let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket
        .connect((std::net::Ipv4Addr::new(192, 0, 2, 1), 80))
        .ok()?;
    let ip = socket.local_addr().ok()?.ip();
    if ip.is_loopback() {
        None
    } else {
        Some(ip.to_string())
    }
}

/// 198.18.0.0/15 — reserved for benchmarks, hijacked by VPN fake interfaces.
fn is_benchmark_range(ip: &std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 198 && (o[1] & 0xFE) == 18
}

#[cfg(unix)]
fn native_interface_ips() -> Vec<(std::net::Ipv4Addr, String)> {
    use std::net::Ipv4Addr;
    let mut out = Vec::new();
    let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
    unsafe {
        if libc::getifaddrs(&mut addrs) != 0 || addrs.is_null() {
            return out;
        }
        let mut cur = addrs;
        while !cur.is_null() {
            let ifa = &*cur;
            let sa = ifa.ifa_addr;
            if !sa.is_null() && (*sa).sa_family == libc::AF_INET as libc::sa_family_t {
                let sin = sa as *const libc::sockaddr_in;
                let ip = Ipv4Addr::from(u32::from_be((*sin).sin_addr.s_addr));
                let name = if !ifa.ifa_name.is_null() {
                    std::ffi::CStr::from_ptr(ifa.ifa_name)
                        .to_string_lossy()
                        .to_string()
                } else {
                    String::new()
                };
                out.push((ip, name));
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(addrs);
    }
    out
}

#[cfg(windows)]
fn native_interface_ips() -> Vec<(std::net::Ipv4Addr, String)> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN};

    let mut out = Vec::new();
    let mut size: u32 = 16384;
    let mut buf: Vec<u8> = vec![0u8; size as usize];

    // The buffer can grow between calls; retry with the reported size, and
    // only parse the buffer once a call actually succeeded — otherwise the
    // tail of a stale buffer would surface as phantom adapters.
    let mut succeeded = false;
    for _ in 0..3 {
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC.0 as u32,
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            )
        };
        if ret == ERROR_SUCCESS.0 {
            succeeded = true;
            break;
        } else if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(size as usize, 0);
        } else {
            return out;
        }
    }
    if !succeeded {
        return out;
    }

    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        let name = unsafe { adapter.FriendlyName.to_string().unwrap_or_default() };
        let mut unicast = adapter.FirstUnicastAddress;
        while !unicast.is_null() {
            let u = unsafe { &*unicast };
            if let Some(sockaddr_ptr) = std::ptr::NonNull::new(u.Address.lpSockaddr) {
                let family = unsafe { sockaddr_ptr.as_ref().sa_family };
                if family == AF_INET {
                    let sin = unsafe { sockaddr_ptr.cast::<SOCKADDR_IN>().as_ref() };
                    let addr_u32 = unsafe { sin.sin_addr.S_un.S_addr };
                    let ip = std::net::Ipv4Addr::from(addr_u32.to_ne_bytes());
                    out.push((ip, name.clone()));
                }
            }
            unicast = u.Next;
        }
        cur = adapter.Next;
    }
    out
}

#[cfg(not(any(unix, windows)))]
fn native_interface_ips() -> Vec<(std::net::Ipv4Addr, String)> {
    Vec::new()
}

fn interface_ips() -> Vec<std::net::Ipv4Addr> {
    let mut out: Vec<std::net::Ipv4Addr> = native_interface_ips()
        .into_iter()
        .map(|(ip, _)| ip)
        .collect();
    if out.is_empty() {
        let networks = sysinfo::Networks::new_with_refreshed_list();
        for (_name, data) in &networks {
            for ip_net in data.ip_networks() {
                if let std::net::IpAddr::V4(ipv4) = ip_net.addr {
                    out.push(ipv4);
                }
            }
        }
    }
    out
}

pub(super) fn is_tailscale(ip: &std::net::Ipv4Addr, iface: Option<&str>) -> bool {
    let o = ip.octets();
    let is_cgnat = o[0] == 100 && (o[1] & 0xC0) == 64; // 100.64.0.0/10
    let is_named = iface.is_some_and(|name| name.to_lowercase().contains("tailscale"));
    is_cgnat || is_named
}

pub(super) fn format_ip_label(ip: &std::net::Ipv4Addr, iface: Option<&str>) -> String {
    let ip_str = ip.to_string();
    if ip.is_loopback() {
        return format!("{ip_str} (Localhost)");
    }
    if is_tailscale(ip, iface) {
        if let Some(name) = iface {
            if name.to_lowercase().contains("tailscale") {
                return format!("{ip_str} ({name})");
            }
        }
        // Matched on the 100.64.0.0/10 CGNAT range alone: ISPs also use it
        // for carrier-grade NAT, so don't claim the adapter is Tailscale.
        return format!("{ip_str} (CGNAT)");
    }
    if let Some(name) = iface {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return format!("{ip_str} ({trimmed})");
        }
    }
    ip_str
}

pub fn available_lan_ips() -> Vec<LanIpEntry> {
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for (ipv4, interface_name) in native_interface_ips() {
        if ipv4.is_unspecified() || ipv4.is_link_local() || is_benchmark_range(&ipv4) {
            continue;
        }
        let ip_str = ipv4.to_string();
        if seen.insert(ip_str.clone()) {
            let label = format_ip_label(&ipv4, Some(&interface_name));
            entries.push(LanIpEntry {
                ip: ip_str,
                label,
                interface_name: if interface_name.is_empty() {
                    None
                } else {
                    Some(interface_name)
                },
            });
        }
    }

    let networks = sysinfo::Networks::new_with_refreshed_list();
    for (interface_name, data) in &networks {
        for ip_net in data.ip_networks() {
            if let std::net::IpAddr::V4(ipv4) = ip_net.addr {
                if ipv4.is_unspecified() || ipv4.is_link_local() || is_benchmark_range(&ipv4) {
                    continue;
                }
                let ip_str = ipv4.to_string();
                if seen.insert(ip_str.clone()) {
                    let label = format_ip_label(&ipv4, Some(interface_name));
                    entries.push(LanIpEntry {
                        ip: ip_str,
                        label,
                        interface_name: Some(interface_name.clone()),
                    });
                }
            }
        }
    }

    if let Some(primary) = lan_ip() {
        if seen.insert(primary.clone()) {
            let label = if let Ok(parsed) = primary.parse::<std::net::Ipv4Addr>() {
                format_ip_label(&parsed, None)
            } else {
                primary.clone()
            };
            entries.push(LanIpEntry {
                ip: primary,
                label,
                interface_name: None,
            });
        }
    }

    let loopback = "127.0.0.1".to_string();
    if seen.insert(loopback.clone()) {
        entries.push(LanIpEntry {
            ip: loopback,
            label: "127.0.0.1 (Localhost)".to_string(),
            interface_name: Some("Loopback".to_string()),
        });
    }

    entries.sort_by(|a, b| {
        let score = |e: &LanIpEntry| -> i32 {
            if let Ok(ip) = e.ip.parse::<std::net::Ipv4Addr>() {
                if is_tailscale(&ip, e.interface_name.as_deref()) {
                    return 0;
                }
                if ip.is_private() {
                    return 1;
                }
                if ip.is_loopback() {
                    return 3;
                }
                2
            } else {
                2
            }
        };
        score(a).cmp(&score(b)).then_with(|| a.ip.cmp(&b.ip))
    });

    entries
}
