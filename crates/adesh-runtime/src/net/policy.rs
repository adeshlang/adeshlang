//! IP addressing, CIDR matching, real OS network interface enumeration,
//! and SSRF-hardened NetworkPolicy enforcement.

#[cfg(unix)]
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::sync::{OnceLock, RwLock};

use super::error::{NetResult, NetworkError};

/// IP address supporting IPv4, IPv6, optional IPv6 zone identifier, and
/// IPv4-mapped IPv6 unwrapping (`::ffff:a.b.c.d`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IpAddress {
    V4(Ipv4Addr),
    V6(Ipv6Addr, Option<String>),
}

impl IpAddress {
    pub fn parse(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("Empty IP address string".to_string());
        }
        let unbracketed = trimmed
            .strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .unwrap_or(trimmed);

        if let Some((addr_part, zone_part)) = unbracketed.split_once('%') {
            if zone_part.is_empty() {
                return Err("Empty zone identifier in IPv6 address".to_string());
            }
            let ipv6 = Ipv6Addr::from_str(addr_part)
                .map_err(|e| format!("Invalid IPv6 address '{}': {}", addr_part, e))?;
            return Ok(Self::V6(ipv6, Some(zone_part.to_string())));
        }

        match IpAddr::from_str(unbracketed) {
            Ok(IpAddr::V4(v4)) => Ok(Self::V4(v4)),
            Ok(IpAddr::V6(v6)) => Ok(Self::V6(v6, None)),
            Err(_) => Err(format!("Invalid IP address: '{}'", s)),
        }
    }

    pub fn from_std(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => Self::V4(v4),
            IpAddr::V6(v6) => Self::V6(v6, None),
        }
    }

    pub fn to_std_ip(&self) -> IpAddr {
        match self {
            Self::V4(v4) => IpAddr::V4(*v4),
            Self::V6(v6, _) => IpAddr::V6(*v6),
        }
    }

    /// Unwraps IPv4-mapped IPv6 (`::ffff:127.0.0.1`) and 6to4/Teredo-less
    /// mapped forms so SSRF checks never get bypassed by `::ffff:...`.
    pub fn normalized_ip(&self) -> IpAddr {
        match self {
            Self::V4(v4) => IpAddr::V4(*v4),
            Self::V6(v6, _) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    IpAddr::V4(mapped)
                } else {
                    IpAddr::V6(*v6)
                }
            }
        }
    }

    pub fn is_v4(&self) -> bool {
        matches!(self, Self::V4(_))
    }

    pub fn is_v6(&self) -> bool {
        matches!(self, Self::V6(_, _))
    }

    pub fn zone(&self) -> Option<&str> {
        match self {
            Self::V4(_) => None,
            Self::V6(_, z) => z.as_deref(),
        }
    }

    pub fn is_loopback(&self) -> bool {
        match self.normalized_ip() {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => v6.is_loopback(),
        }
    }

    pub fn is_private(&self) -> bool {
        match self.normalized_ip() {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                v4.is_private() || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // CGNAT 100.64.0.0/10
            }
            IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
        }
    }

    pub fn is_link_local(&self) -> bool {
        match self.normalized_ip() {
            IpAddr::V4(v4) => v4.is_link_local(),
            IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
        }
    }

    pub fn is_multicast(&self) -> bool {
        match self.normalized_ip() {
            IpAddr::V4(v4) => v4.is_multicast(),
            IpAddr::V6(v6) => v6.is_multicast(),
        }
    }

    pub fn is_unspecified(&self) -> bool {
        match self.normalized_ip() {
            IpAddr::V4(v4) => v4.is_unspecified(),
            IpAddr::V6(v6) => v6.is_unspecified(),
        }
    }

    pub fn is_documentation(&self) -> bool {
        match self.normalized_ip() {
            IpAddr::V4(v4) => v4.is_documentation(),
            IpAddr::V6(v6) => {
                let s = v6.segments();
                s[0] == 0x2001 && s[1] == 0x0db8
            }
        }
    }

    pub fn is_cloud_metadata(&self) -> bool {
        match self.normalized_ip() {
            IpAddr::V4(v4) => v4.octets() == [169, 254, 169, 254],
            IpAddr::V6(v6) => v6.segments() == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254],
        }
    }

    pub fn is_global(&self) -> bool {
        !self.is_loopback()
            && !self.is_private()
            && !self.is_link_local()
            && !self.is_multicast()
            && !self.is_unspecified()
            && !self.is_documentation()
            && !self.is_cloud_metadata()
            && match self.normalized_ip() {
                IpAddr::V4(v4) => !v4.is_broadcast(),
                IpAddr::V6(_) => true,
            }
    }

    pub fn to_canonical_string(&self) -> String {
        match self {
            Self::V4(v4) => v4.to_string(),
            Self::V6(v6, Some(z)) => format!("{}%{}", v6, z),
            Self::V6(v6, None) => v6.to_string(),
        }
    }

    pub fn classification(&self) -> &'static str {
        if self.is_loopback() {
            "loopback"
        } else if self.is_cloud_metadata() {
            "metadata"
        } else if self.is_link_local() {
            "link-local"
        } else if self.is_private() {
            "private"
        } else if self.is_multicast() {
            "multicast"
        } else if self.is_unspecified() {
            "unspecified"
        } else if self.is_documentation() {
            "documentation"
        } else {
            "global"
        }
    }
}

/// IPv4 or IPv6 CIDR prefix (e.g., `10.0.0.0/8`, `fe80::/10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CidrBlock {
    pub network: IpAddr,
    pub prefix_len: u8,
}

impl CidrBlock {
    pub fn parse(cidr: &str) -> Result<Self, String> {
        let (addr_str, prefix_str) = cidr
            .trim()
            .split_once('/')
            .ok_or_else(|| format!("Invalid CIDR '{cidr}': expected addr/prefix"))?;
        let ip = IpAddress::parse(addr_str)?.normalized_ip();
        let prefix_len: u8 = prefix_str
            .parse()
            .map_err(|_| format!("Invalid CIDR prefix length in '{cidr}'"))?;
        let max_bits = match ip {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        if prefix_len > max_bits {
            return Err(format!(
                "CIDR prefix length {prefix_len} exceeds {max_bits} bits"
            ));
        }
        Ok(Self {
            network: ip,
            prefix_len,
        })
    }

    pub fn contains(&self, ip: &IpAddress) -> bool {
        match (self.network, ip.normalized_ip()) {
            (IpAddr::V4(net), IpAddr::V4(target)) => {
                if self.prefix_len == 0 {
                    return true;
                }
                let mask = u32::MAX
                    .checked_shl(32 - self.prefix_len as u32)
                    .unwrap_or(0);
                (u32::from(net) & mask) == (u32::from(target) & mask)
            }
            (IpAddr::V6(net), IpAddr::V6(target)) => {
                if self.prefix_len == 0 {
                    return true;
                }
                let mask = u128::MAX
                    .checked_shl(128 - self.prefix_len as u32)
                    .unwrap_or(0);
                (u128::from(net) & mask) == (u128::from(target) & mask)
            }
            _ => false,
        }
    }
}

/// Validated `(IpAddress, port)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SocketAddress {
    pub ip: IpAddress,
    pub port: u16,
}

impl SocketAddress {
    pub fn new(ip: IpAddress, port: u16) -> Self {
        Self { ip, port }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("Empty socket address string".to_string());
        }
        if let Some(rest) = trimmed.strip_prefix('[') {
            let close = rest
                .find(']')
                .ok_or_else(|| "Unclosed bracket in IPv6 socket address".to_string())?;
            let ip_str = &rest[..close];
            let port_part = &rest[close + 1..];
            let port_str = port_part.strip_prefix(':').ok_or_else(|| {
                format!("Missing colon port separator in bracketed address '{s}'")
            })?;
            let port = port_str
                .parse::<u16>()
                .map_err(|_| format!("Invalid port '{port_str}' in socket address"))?;
            return Ok(Self::new(IpAddress::parse(ip_str)?, port));
        }
        let colon_count = trimmed.chars().filter(|&c| c == ':').count();
        if colon_count > 1 {
            return Err(format!(
                "Ambiguous unbracketed IPv6 address '{s}'. Use '[addr]:port'."
            ));
        }
        let (ip_str, port_str) = trimmed
            .rsplit_once(':')
            .ok_or_else(|| format!("Socket address missing port: '{s}'"))?;
        let port = port_str
            .parse::<u16>()
            .map_err(|_| format!("Invalid port '{port_str}' in socket address"))?;
        Ok(Self::new(IpAddress::parse(ip_str)?, port))
    }

    pub fn to_canonical_string(&self) -> String {
        match &self.ip {
            IpAddress::V4(_) => format!("{}:{}", self.ip.to_canonical_string(), self.port),
            IpAddress::V6(_, _) => format!("[{}]:{}", self.ip.to_canonical_string(), self.port),
        }
    }

    pub fn to_std_socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.ip.to_std_ip(), self.port)
    }
}

/// Real OS network interface descriptor.
#[derive(Debug, Clone)]
pub struct NetworkInterfaceInfo {
    pub name: String,
    pub index: u32,
    pub addresses: Vec<String>,
    pub is_up: bool,
    pub is_loopback: bool,
    pub is_multicast: bool,
    pub mac_address: Option<String>,
}

/// Enumerate local network interfaces using OS `getifaddrs` on Unix, with a
/// clean fallback on non-Unix targets.
pub fn list_network_interfaces() -> Vec<NetworkInterfaceInfo> {
    #[cfg(unix)]
    {
        if let Some(ifaces) = unix_getifaddrs()
            && !ifaces.is_empty()
        {
            return ifaces;
        }
    }

    vec![NetworkInterfaceInfo {
        name: "lo0".to_string(),
        index: 1,
        addresses: vec!["127.0.0.1".to_string(), "::1".to_string()],
        is_up: true,
        is_loopback: true,
        is_multicast: true,
        mac_address: None,
    }]
}

#[cfg(unix)]
fn unix_getifaddrs() -> Option<Vec<NetworkInterfaceInfo>> {
    use std::ffi::CStr;

    let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` initializes `addrs` on success (return 0) and we free
    // it unconditionally via `freeifaddrs`.
    let rc = unsafe { libc::getifaddrs(&mut addrs) };
    if rc != 0 || addrs.is_null() {
        return None;
    }

    let mut by_name: BTreeMap<String, NetworkInterfaceInfo> = BTreeMap::new();
    let mut cur = addrs;
    while !cur.is_null() {
        // SAFETY: `cur` is a valid node in the linked list returned by `getifaddrs`.
        let ifa = unsafe { &*cur };
        if !ifa.ifa_name.is_null() {
            let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                .to_string_lossy()
                .into_owned();
            let flags = ifa.ifa_flags as i32;
            let idx = unsafe { libc::if_nametoindex(ifa.ifa_name) };
            let entry = by_name
                .entry(name.clone())
                .or_insert_with(|| NetworkInterfaceInfo {
                    name,
                    index: idx,
                    addresses: Vec::new(),
                    is_up: (flags & libc::IFF_UP) != 0,
                    is_loopback: (flags & libc::IFF_LOOPBACK) != 0,
                    is_multicast: (flags & libc::IFF_MULTICAST) != 0,
                    mac_address: None,
                });

            if !ifa.ifa_addr.is_null() {
                // SAFETY: `ifa_addr` points to a `sockaddr` of family `sa_family`.
                let family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
                if family == libc::AF_INET {
                    let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)).to_string();
                    if !entry.addresses.contains(&ip) {
                        entry.addresses.push(ip);
                    }
                } else if family == libc::AF_INET6 {
                    let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                    let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr).to_string();
                    if !entry.addresses.contains(&ip) {
                        entry.addresses.push(ip);
                    }
                }
                #[cfg(target_os = "linux")]
                if family == libc::AF_PACKET {
                    let sll = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_ll) };
                    if sll.sll_halen == 6 {
                        let b = &sll.sll_addr[..6];
                        if b.iter().any(|&x| x != 0) {
                            entry.mac_address = Some(format!(
                                "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                                b[0], b[1], b[2], b[3], b[4], b[5]
                            ));
                        }
                    }
                }
            }
        }
        cur = ifa.ifa_next;
    }

    unsafe { libc::freeifaddrs(addrs) };
    Some(by_name.into_values().collect())
}

/// Configurable network egress/ingress security policy (SSRF protection, CIDR
/// filtering, port restrictions, host allow/deny lists).
#[derive(Debug, Clone)]
pub struct NetworkPolicy {
    pub allow_tcp: bool,
    pub allow_udp: bool,
    pub allow_ipv4: bool,
    pub allow_ipv6: bool,
    pub deny_private_networks: bool,
    pub deny_loopback: bool,
    pub deny_link_local: bool,
    pub deny_metadata: bool,
    pub allowed_ports: Vec<u16>,
    pub denied_ports: Vec<u16>,
    pub allowed_hosts: Vec<String>,
    pub denied_hosts: Vec<String>,
    pub allowed_cidrs: Vec<CidrBlock>,
    pub denied_cidrs: Vec<CidrBlock>,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self {
            allow_tcp: true,
            allow_udp: true,
            allow_ipv4: true,
            allow_ipv6: true,
            deny_private_networks: false,
            deny_loopback: false,
            deny_link_local: false,
            deny_metadata: false,
            allowed_ports: Vec::new(),
            denied_ports: Vec::new(),
            allowed_hosts: Vec::new(),
            denied_hosts: Vec::new(),
            allowed_cidrs: Vec::new(),
            denied_cidrs: Vec::new(),
        }
    }
}

impl NetworkPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    /// Strict SSRF defense preset for outbound requests to untrusted URLs.
    pub fn ssrf_strict() -> Self {
        Self {
            deny_private_networks: true,
            deny_loopback: true,
            deny_link_local: true,
            deny_metadata: true,
            ..Self::default()
        }
    }

    pub fn validate_ip(&self, ip: &IpAddress) -> NetResult<()> {
        let norm = IpAddress::from_std(ip.normalized_ip());
        if norm.is_v4() && !self.allow_ipv4 {
            return Err(NetworkError::policy_denied("IPv4 denied by network policy"));
        }
        if norm.is_v6() && !self.allow_ipv6 {
            return Err(NetworkError::policy_denied("IPv6 denied by network policy"));
        }
        if self.deny_metadata && norm.is_cloud_metadata() {
            return Err(NetworkError::policy_denied(
                "cloud metadata endpoint denied by network policy (SSRF protection)",
            ));
        }
        if self.deny_loopback && norm.is_loopback() {
            return Err(NetworkError::policy_denied(
                "loopback address denied by network policy",
            ));
        }
        if self.deny_link_local && norm.is_link_local() {
            return Err(NetworkError::policy_denied(
                "link-local address denied by network policy",
            ));
        }
        if self.deny_private_networks && norm.is_private() {
            return Err(NetworkError::policy_denied(
                "private network address denied by network policy (SSRF protection)",
            ));
        }
        if self.denied_cidrs.iter().any(|c| c.contains(&norm)) {
            return Err(NetworkError::policy_denied(format!(
                "IP {} matched denied CIDR rule",
                norm.to_canonical_string()
            )));
        }
        if !self.allowed_cidrs.is_empty() && !self.allowed_cidrs.iter().any(|c| c.contains(&norm)) {
            return Err(NetworkError::policy_denied(format!(
                "IP {} is not within any allowed CIDR rule",
                norm.to_canonical_string()
            )));
        }
        Ok(())
    }

    pub fn validate_port(&self, port: u16) -> NetResult<()> {
        if self.denied_ports.contains(&port) {
            return Err(NetworkError::policy_denied(format!(
                "port {port} denied by network policy"
            )));
        }
        if !self.allowed_ports.is_empty() && !self.allowed_ports.contains(&port) {
            return Err(NetworkError::policy_denied(format!(
                "port {port} not in allowed ports list"
            )));
        }
        Ok(())
    }

    pub fn validate_host(&self, host: &str) -> NetResult<()> {
        let low = host.trim().to_ascii_lowercase();
        if self.denied_hosts.iter().any(|h| host_matches(&low, h)) {
            return Err(NetworkError::policy_denied(format!(
                "host '{host}' denied by network policy"
            )));
        }
        if !self.allowed_hosts.is_empty()
            && !self.allowed_hosts.iter().any(|h| host_matches(&low, h))
        {
            return Err(NetworkError::policy_denied(format!(
                "host '{host}' not in allowed hosts list"
            )));
        }
        if let Ok(ip) = IpAddress::parse(&low) {
            self.validate_ip(&ip)?;
        }
        Ok(())
    }

    pub fn validate_socket_addr(&self, addr: SocketAddr) -> NetResult<()> {
        self.validate_ip(&IpAddress::from_std(addr.ip()))?;
        self.validate_port(addr.port())
    }
}

fn host_matches(host: &str, pattern: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    if let Some(suffix) = p.strip_prefix("*.") {
        host == suffix || host.ends_with(&format!(".{suffix}"))
    } else {
        host == p
    }
}

static GLOBAL_NETWORK_POLICY: OnceLock<RwLock<NetworkPolicy>> = OnceLock::new();

pub fn global_network_policy() -> &'static RwLock<NetworkPolicy> {
    GLOBAL_NETWORK_POLICY.get_or_init(|| RwLock::new(NetworkPolicy::default()))
}

pub fn set_global_network_policy(policy: NetworkPolicy) {
    if let Ok(mut g) = global_network_policy().write() {
        *g = policy;
    }
}

pub fn current_network_policy() -> NetworkPolicy {
    global_network_policy()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}
