use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs, UdpSocket};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedIp {
    pub ip: Ipv4Addr,
    pub label: &'static str,
    pub priority: u8,
}

impl DetectedIp {
    pub fn display_with_port(&self, port: u16) -> String {
        format!("{}:{port}", self.ip)
    }
}

/// Bilgisayardaki IPv4 adreslerini tespit eder ve Radmin VPN (26.x.x.x) adresini en üste alır.
pub fn detect_local_ips() -> Vec<DetectedIp> {
    let mut found: Vec<Ipv4Addr> = Vec::new();

    // 1) Windows/OS hostname çözümlemesi tüm adaptörlerin (Radmin, Tailscale, Wi-Fi, Ethernet) IP'sini verir
    let host_candidates = [
        std::env::var("COMPUTERNAME").ok(),
        std::env::var("HOSTNAME").ok(),
    ];
    for host in host_candidates.into_iter().flatten() {
        if let Ok(addrs) = format!("{host}:0").to_socket_addrs() {
            for sa in addrs {
                if let IpAddr::V4(v4) = sa.ip() {
                    if !v4.is_loopback() && !v4.is_link_local() && !found.contains(&v4) {
                        found.push(v4);
                    }
                }
            }
        }
    }

    // 2) Yedek: varsayılan ağ arayüzü IP'si (gerçek paket göndermez, sadece rota seçer)
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(local_addr) = sock.local_addr() {
                if let IpAddr::V4(v4) = local_addr.ip() {
                    if !v4.is_loopback() && !v4.is_link_local() && !found.contains(&v4) {
                        found.push(v4);
                    }
                }
            }
        }
    }

    let mut tagged: Vec<DetectedIp> = found.into_iter().map(classify_ipv4).collect();
    tagged.sort_by_key(|d| (d.priority, d.ip));
    tagged
}

fn classify_ipv4(ip: Ipv4Addr) -> DetectedIp {
    let [a, b, _, _] = ip.octets();
    let (label, priority) = if a == 26 {
        ("Radmin VPN", 0)
    } else if a == 100 && (64..=127).contains(&b) {
        ("Tailscale / CGNAT", 1)
    } else if a == 25 {
        ("Hamachi", 2)
    } else if a == 192 && b == 168 {
        ("Yerel Ağ (LAN)", 3)
    } else if a == 10 {
        ("Yerel Ağ (10.x)", 4)
    } else if a == 172 && (16..=31).contains(&b) {
        ("Sanal / Yerel Ağ", 5)
    } else {
        ("Diğer IP", 6)
    };

    DetectedIp {
        ip,
        label,
        priority,
    }
}

/// Tek satırlık davet kodunu (`26.142.88.15:8080/K7M9P2` veya `http://26.142.88.15:8080/K7M9P2`)
/// sunucu adresi ve oda kodu olarak ayrıştırır.
pub fn parse_invite(input: &str) -> (String, Option<String>) {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }

    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .or_else(|| trimmed.strip_prefix("ws://"))
        .or_else(|| trimmed.strip_prefix("wss://"))
        .unwrap_or(trimmed);

    let scheme = if trimmed.starts_with("https://") || trimmed.starts_with("wss://") {
        "https://"
    } else {
        "http://"
    };

    if let Some((host_port, rest)) = without_scheme.split_once('/') {
        let code = rest.trim().trim_matches('/').to_uppercase();
        let code_opt = if code.is_empty() { None } else { Some(code) };
        let normalized_host = ensure_default_port(host_port.trim());
        (format!("{scheme}{normalized_host}"), code_opt)
    } else {
        let normalized_host = ensure_default_port(without_scheme.trim());
        (format!("{scheme}{normalized_host}"), None)
    }
}

fn ensure_default_port(host_port: &str) -> String {
    if host_port.contains(':') || host_port.is_empty() {
        host_port.to_string()
    } else {
        format!("{host_port}:8080")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_radmin_first() {
        let radmin = classify_ipv4(Ipv4Addr::new(26, 45, 12, 9));
        let lan = classify_ipv4(Ipv4Addr::new(192, 168, 1, 25));
        assert_eq!(radmin.label, "Radmin VPN");
        assert!(radmin.priority < lan.priority);
    }

    #[test]
    fn parses_radmin_invite() {
        let (url, code) = parse_invite("26.10.20.30:8080/K7M9P2");
        assert_eq!(url, "http://26.10.20.30:8080");
        assert_eq!(code.as_deref(), Some("K7M9P2"));

        let (url2, code2) = parse_invite("26.10.20.30/ab12cd");
        assert_eq!(url2, "http://26.10.20.30:8080");
        assert_eq!(code2.as_deref(), Some("AB12CD"));
    }
}
