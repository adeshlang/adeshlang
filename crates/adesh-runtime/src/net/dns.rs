//! Phase 21 Async DNS Resolution (`std:net:dns`).
//!
//! Features:
//! - IPv4 (A), IPv6 (AAAA), and CNAME support.
//! - Strict RFC 1035/1123 hostname validation.
//! - Bounded positive & negative TTL caching with explicit invalidation.
//! - Concurrent single-flight lookup deduplication via Phase 20 oneshot channels.
//! - Dual-engine async resolution:
//!   1. Platform resolver isolated in Phase 20's bounded `BlockingPool` (never blocks executor workers).
//!   2. Async RFC 1035 UDP wire resolver over `UdpEndpoint` for custom nameservers,
//!      deterministic local testing, exact TTL extraction, and strict packet validation.
//! - Note: DNSSEC cryptographic validation is NOT claimed or implemented.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::async_rt::channel::{OneshotSender, oneshot};
use crate::async_rt::executor::global_runtime;
use crate::async_rt::scope::AsyncCancellationToken;
use crate::async_rt::sync::AsyncSemaphore;
use crate::net::diagnostics::{NetTraceCategory, global_net_metrics};
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::tcp_udp::{UdpEndpoint, is_private_ip};
use crate::net::transport::{SocketConfig, run_with_timeout_and_cancel};

/// DNS record type constants (RFC 1035 / RFC 3596).
pub const DNS_TYPE_A: u16 = 1;
pub const DNS_TYPE_CNAME: u16 = 5;
pub const DNS_TYPE_AAAA: u16 = 28;
pub const DNS_CLASS_IN: u16 = 1;

/// Configuration for `AsyncDnsResolver`.
#[derive(Debug, Clone)]
pub struct DnsConfig {
    pub timeout: Duration,
    pub cache_capacity: usize,
    pub min_ttl: Duration,
    pub max_ttl: Duration,
    pub negative_ttl: Duration,
    pub max_pending: usize,
    pub block_private_ips: bool,
    /// Optional custom UDP nameserver (enables direct async RFC 1035 UDP resolution).
    pub nameserver: Option<SocketAddr>,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            cache_capacity: 1024,
            min_ttl: Duration::from_secs(5),
            max_ttl: Duration::from_secs(300),
            negative_ttl: Duration::from_secs(30),
            max_pending: 64,
            block_private_ips: false,
            nameserver: None,
        }
    }
}

/// Outcome of a DNS lookup.
#[derive(Debug, Clone)]
pub struct DnsResolution {
    pub hostname: String,
    pub addresses: Vec<IpAddr>,
    pub cnames: Vec<String>,
    pub ttl: Duration,
    pub from_cache: bool,
}

#[derive(Debug, Clone)]
enum CacheEntryKind {
    Positive {
        addresses: Vec<IpAddr>,
        cnames: Vec<String>,
        ttl: Duration,
    },
    Negative {
        reason: String,
    },
}

#[derive(Debug, Clone)]
struct CacheEntry {
    kind: CacheEntryKind,
    expires_at: Instant,
    last_used: Instant,
}

/// Validate a hostname according to RFC 1035 / RFC 1123 rules.
pub fn validate_hostname(host: &str) -> NetResult<()> {
    if host.is_empty() {
        return Err(NetworkError::new(
            NetworkErrorKind::DnsError,
            "hostname cannot be empty",
        ));
    }
    // IP literals are always accepted directly.
    if host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let normalized = host.strip_suffix('.').unwrap_or(host);
    if normalized.is_empty() || normalized.len() > 253 {
        return Err(NetworkError::new(
            NetworkErrorKind::DnsError,
            format!("invalid hostname length: {}", host.len()),
        ));
    }
    for label in normalized.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                format!("invalid DNS label length in hostname '{host}'"),
            ));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                format!("DNS label cannot start or end with '-' in '{host}'"),
            ));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                format!("invalid character in hostname '{host}'"),
            ));
        }
    }
    Ok(())
}

type InFlightMap = HashMap<String, Vec<OneshotSender<NetResult<DnsResolution>>>>;

/// Asynchronous DNS resolver with bounded TTL caching and single-flight deduplication.
pub struct AsyncDnsResolver {
    config: DnsConfig,
    cache: Mutex<HashMap<String, CacheEntry>>,
    in_flight: Mutex<InFlightMap>,
    pending_sem: Arc<AsyncSemaphore>,
    txid_seq: AtomicU16,
}

impl AsyncDnsResolver {
    pub fn new(config: DnsConfig) -> Self {
        let permits = config.max_pending.max(1);
        Self {
            config,
            cache: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
            pending_sem: AsyncSemaphore::new(permits),
            txid_seq: AtomicU16::new(0x1234),
        }
    }

    pub fn config(&self) -> &DnsConfig {
        &self.config
    }

    /// Invalidate a single hostname from the DNS cache.
    pub fn cache_invalidate(&self, host: &str) {
        let key = normalize_key(host);
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(&key);
        }
    }

    /// Clear all cached DNS entries.
    pub fn cache_clear(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
    }

    /// Number of currently cached entries (including unexpired negative entries).
    pub fn cache_len(&self) -> usize {
        self.cache.lock().map(|c| c.len()).unwrap_or(0)
    }

    /// Asynchronously resolve `host` into IPv4/IPv6 addresses with caching,
    /// concurrent lookup deduplication, timeout, and cancellation.
    pub async fn lookup(
        &self,
        host: &str,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<DnsResolution> {
        let started = Instant::now();
        validate_hostname(host)?;

        // Fast-path IP literals without touching DNS cache or network.
        if let Ok(ip) = host.parse::<IpAddr>() {
            if self.config.block_private_ips && is_private_ip(ip) {
                return Err(NetworkError::new(
                    NetworkErrorKind::DnsError,
                    format!("DNS rebinding protection blocked private IP {ip}"),
                ));
            }
            return Ok(DnsResolution {
                hostname: host.to_string(),
                addresses: vec![ip],
                cnames: Vec::new(),
                ttl: self.config.max_ttl,
                from_cache: false,
            });
        }

        let key = normalize_key(host);
        let metrics = global_net_metrics();
        metrics.dns_lookups.fetch_add(1, Ordering::Relaxed);

        // 1. Check cache.
        if let Some(cached) = self.lookup_cache(&key) {
            metrics.dns_cache_hits.fetch_add(1, Ordering::Relaxed);
            let elapsed_us = started.elapsed().as_micros() as u64;
            metrics
                .dns_lookup_duration_us
                .fetch_add(elapsed_us, Ordering::Relaxed);
            metrics.record_trace(NetTraceCategory::Dns, "lookup_cache_hit", host, elapsed_us, "ok");
            return cached;
        }
        metrics.dns_cache_misses.fetch_add(1, Ordering::Relaxed);

        // 2. Single-flight deduplication: check if another task is already resolving `key`.
        let follower_rx = {
            let mut map = self
                .in_flight
                .lock()
                .map_err(|_| NetworkError::new(NetworkErrorKind::DnsError, "in-flight lock poisoned"))?;
            if let Some(waiters) = map.get_mut(&key) {
                let (tx, rx) = oneshot();
                waiters.push(tx);
                Some(rx)
            } else {
                map.insert(key.clone(), Vec::new());
                None
            }
        };

        if let Some(rx) = follower_rx {
            let res = run_with_timeout_and_cancel(
                async move {
                    rx.await.map_err(|_| {
                        NetworkError::new(
                            NetworkErrorKind::ResolveFailed,
                            "leader DNS lookup dropped before completing",
                        )
                    })?
                },
                Some(self.config.timeout),
                NetworkErrorKind::ConnectionTimeout,
                cancel,
                "dns_lookup_dedup",
            )
            .await;
            return res;
        }

        // 3. Leader path: perform bounded upstream resolution and broadcast to all followers.
        struct InFlightGuard<'a> {
            resolver: &'a AsyncDnsResolver,
            key: String,
            completed: bool,
        }
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                if !self.completed
                    && let Ok(mut map) = self.resolver.in_flight.lock()
                {
                    map.remove(&self.key);
                }
            }
        }
        let mut guard = InFlightGuard {
            resolver: self,
            key: key.clone(),
            completed: false,
        };

        let result = self.resolve_upstream(&key, cancel).await;
        let elapsed_us = started.elapsed().as_micros() as u64;
        metrics
            .dns_lookup_duration_us
            .fetch_add(elapsed_us, Ordering::Relaxed);

        match &result {
            Ok(res) => {
                self.insert_positive_cache(&key, res);
                metrics.record_trace(NetTraceCategory::Dns, "lookup", host, elapsed_us, "ok");
            }
            Err(err) => {
                if err.kind == NetworkErrorKind::ResolveFailed {
                    self.insert_negative_cache(&key, &err.message);
                }
                metrics.record_trace(
                    NetTraceCategory::Dns,
                    "lookup",
                    host,
                    elapsed_us,
                    err.code(),
                );
            }
        }

        // Notify all single-flight followers.
        let waiters = self
            .in_flight
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&key))
            .unwrap_or_default();
        guard.completed = true;
        for tx in waiters {
            let _ = tx.send(result.clone());
        }

        result
    }

    /// Resolve a `host:port` target into socket addresses.
    pub async fn lookup_socket_addrs(
        &self,
        host: &str,
        port: u16,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Vec<SocketAddr>> {
        let res = self.lookup(host, cancel).await?;
        Ok(res
            .addresses
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect())
    }

    fn lookup_cache(&self, key: &str) -> Option<NetResult<DnsResolution>> {
        let now = Instant::now();
        let mut cache = self.cache.lock().ok()?;
        let entry = cache.get_mut(key)?;
        if now >= entry.expires_at {
            cache.remove(key);
            return None;
        }
        entry.last_used = now;
        match &entry.kind {
            CacheEntryKind::Positive {
                addresses,
                cnames,
                ttl,
            } => Some(Ok(DnsResolution {
                hostname: key.to_string(),
                addresses: addresses.clone(),
                cnames: cnames.clone(),
                ttl: *ttl,
                from_cache: true,
            })),
            CacheEntryKind::Negative { reason } => Some(Err(NetworkError::new(
                NetworkErrorKind::ResolveFailed,
                format!("cached negative DNS lookup for '{key}': {reason}"),
            ))),
        }
    }

    fn evict_if_full(&self, cache: &mut HashMap<String, CacheEntry>, now: Instant) {
        if self.config.cache_capacity == 0 {
            cache.clear();
            return;
        }
        if cache.len() < self.config.cache_capacity {
            return;
        }
        // First evict all expired entries.
        cache.retain(|_, v| now < v.expires_at);
        // If still at capacity, evict least-recently-used entry.
        while cache.len() >= self.config.cache_capacity {
            let oldest_key = cache
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest_key {
                cache.remove(&k);
            } else {
                break;
            }
        }
    }

    fn insert_positive_cache(&self, key: &str, res: &DnsResolution) {
        if self.config.cache_capacity == 0 {
            return;
        }
        let now = Instant::now();
        let ttl = res.ttl.clamp(self.config.min_ttl, self.config.max_ttl);
        if let Ok(mut cache) = self.cache.lock() {
            self.evict_if_full(&mut cache, now);
            cache.insert(
                key.to_string(),
                CacheEntry {
                    kind: CacheEntryKind::Positive {
                        addresses: res.addresses.clone(),
                        cnames: res.cnames.clone(),
                        ttl,
                    },
                    expires_at: now + ttl,
                    last_used: now,
                },
            );
        }
    }

    fn insert_negative_cache(&self, key: &str, reason: &str) {
        if self.config.cache_capacity == 0 || self.config.negative_ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        if let Ok(mut cache) = self.cache.lock() {
            self.evict_if_full(&mut cache, now);
            cache.insert(
                key.to_string(),
                CacheEntry {
                    kind: CacheEntryKind::Negative {
                        reason: reason.to_string(),
                    },
                    expires_at: now + self.config.negative_ttl,
                    last_used: now,
                },
            );
        }
    }

    async fn resolve_upstream(
        &self,
        host: &str,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<DnsResolution> {
        // Acquire bounded pending-DNS concurrency permit.
        let _permit = run_with_timeout_and_cancel(
            async {
                self.pending_sem
                    .acquire()
                    .await
                    .map_err(|_| NetworkError::resource_limit("DNS concurrency semaphore closed"))
            },
            Some(self.config.timeout),
            NetworkErrorKind::ConnectionTimeout,
            cancel,
            "dns_acquire_permit",
        )
        .await?;

        let mut resolution = if let Some(ns) = self.config.nameserver {
            self.resolve_wire_udp(host, ns, cancel).await?
        } else {
            self.resolve_system_blocking_pool(host, cancel).await?
        };

        if self.config.block_private_ips {
            resolution.addresses.retain(|ip| !is_private_ip(*ip));
            if resolution.addresses.is_empty() {
                return Err(NetworkError::new(
                    NetworkErrorKind::DnsError,
                    format!("DNS rebinding protection rejected private addresses for '{host}'"),
                ));
            }
        }
        Ok(resolution)
    }

    async fn resolve_system_blocking_pool(
        &self,
        host: &str,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<DnsResolution> {
        let host_owned = host.to_string();
        let default_ttl = self.config.max_ttl;

        let fut = async move {
            let join = global_runtime()
                .spawn_blocking(move || -> NetResult<Vec<IpAddr>> {
                    let iter = (host_owned.as_str(), 0u16)
                        .to_socket_addrs()
                        .map_err(|e| {
                            NetworkError::new(
                                NetworkErrorKind::ResolveFailed,
                                format!("failed to resolve '{host_owned}': {e}"),
                            )
                            .with_os_code(e.raw_os_error())
                        })?;
                    let mut addrs = Vec::new();
                    for sa in iter {
                        let ip = sa.ip();
                        if !addrs.contains(&ip) {
                            addrs.push(ip);
                        }
                    }
                    if addrs.is_empty() {
                        return Err(NetworkError::new(
                            NetworkErrorKind::ResolveFailed,
                            format!("no addresses returned for '{host_owned}'"),
                        ));
                    }
                    Ok(addrs)
                })
                .map_err(|_| {
                    NetworkError::resource_limit("async blocking pool unavailable for DNS")
                })?;

            let addrs = join
                .await
                .map_err(|e| NetworkError::new(NetworkErrorKind::DnsError, e.to_string()))??;

            Ok(DnsResolution {
                hostname: host.to_string(),
                addresses: addrs,
                cnames: Vec::new(),
                ttl: default_ttl,
                from_cache: false,
            })
        };

        run_with_timeout_and_cancel(
            fut,
            Some(self.config.timeout),
            NetworkErrorKind::ConnectionTimeout,
            cancel,
            "dns_system_lookup",
        )
        .await
    }

    async fn resolve_wire_udp(
        &self,
        host: &str,
        nameserver: SocketAddr,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<DnsResolution> {
        let bind_addr: SocketAddr = match nameserver {
            SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        };
        let udp = UdpEndpoint::bind(bind_addr, SocketConfig::default())?;

        let mut addresses = Vec::new();
        let mut cnames = Vec::new();
        let mut min_ttl_secs: Option<u32> = None;
        let mut saw_nxdomain = false;

        // Query both A (IPv4) and AAAA (IPv6) records asynchronously over UDP.
        for qtype in [DNS_TYPE_A, DNS_TYPE_AAAA] {
            let txid = self.txid_seq.fetch_add(1, Ordering::Relaxed);
            let query = encode_dns_query(txid, host, qtype)?;
            udp.send_to(&query, nameserver, Some(self.config.timeout), cancel)
                .await?;

            let mut resp_buf = [0u8; 4096];
            let (n, _from) = udp
                .recv_from(&mut resp_buf, Some(self.config.timeout), cancel)
                .await?;

            let parsed = parse_dns_response(&resp_buf[..n], txid, host)?;
            if parsed.rcode == 3 {
                saw_nxdomain = true;
                continue;
            }
            if parsed.rcode != 0 {
                return Err(NetworkError::new(
                    NetworkErrorKind::DnsError,
                    format!("DNS server returned RCODE {} for '{host}'", parsed.rcode),
                ));
            }
            for cname in parsed.cnames {
                if !cnames.contains(&cname) {
                    cnames.push(cname);
                }
            }
            for ip in parsed.addresses {
                if !addresses.contains(&ip) {
                    addresses.push(ip);
                }
            }
            if let Some(ttl) = parsed.min_ttl_secs {
                min_ttl_secs = Some(match min_ttl_secs {
                    Some(cur) => cur.min(ttl),
                    None => ttl,
                });
            }
        }

        if addresses.is_empty() {
            let reason = if saw_nxdomain {
                format!("NXDOMAIN for '{host}'")
            } else {
                format!("no A/AAAA records found for '{host}'")
            };
            return Err(NetworkError::new(NetworkErrorKind::ResolveFailed, reason));
        }

        let ttl = min_ttl_secs
            .map(|s| Duration::from_secs(s as u64))
            .unwrap_or(self.config.min_ttl);

        Ok(DnsResolution {
            hostname: host.to_string(),
            addresses,
            cnames,
            ttl,
            from_cache: false,
        })
    }
}

/// Parsed subset of an RFC 1035 DNS response packet.
#[derive(Debug, Clone)]
pub struct ParsedDnsResponse {
    pub txid: u16,
    pub rcode: u8,
    pub addresses: Vec<IpAddr>,
    pub cnames: Vec<String>,
    pub min_ttl_secs: Option<u32>,
}

/// Encode an RFC 1035 DNS query packet (recursion desired).
pub fn encode_dns_query(txid: u16, host: &str, qtype: u16) -> NetResult<Vec<u8>> {
    validate_hostname(host)?;
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(&txid.to_be_bytes());
    buf.extend_from_slice(&0x0100u16.to_be_bytes()); // Standard query, RD=1
    buf.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    buf.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT = 0
    buf.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    buf.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT = 0

    let trimmed = host.strip_suffix('.').unwrap_or(host);
    for label in trimmed.split('.') {
        if label.len() > 63 {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                "DNS label exceeds 63 bytes",
            ));
        }
        buf.push(label.len() as u8);
        buf.extend_from_slice(label.as_bytes());
    }
    buf.push(0); // Root label
    buf.extend_from_slice(&qtype.to_be_bytes());
    buf.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    Ok(buf)
}

/// Strictly parse and validate an RFC 1035 DNS response packet.
pub fn parse_dns_response(
    packet: &[u8],
    expected_txid: u16,
    expected_host: &str,
) -> NetResult<ParsedDnsResponse> {
    if packet.len() < 12 {
        return Err(NetworkError::new(
            NetworkErrorKind::DnsError,
            format!("malformed DNS response: too short ({} bytes)", packet.len()),
        ));
    }

    let txid = u16::from_be_bytes([packet[0], packet[1]]);
    if txid != expected_txid {
        return Err(NetworkError::new(
            NetworkErrorKind::DnsError,
            format!(
                "DNS response TXID mismatch: expected {expected_txid:#06x}, got {txid:#06x}"
            ),
        ));
    }

    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    let is_response = (flags & 0x8000) != 0;
    if !is_response {
        return Err(NetworkError::new(
            NetworkErrorKind::DnsError,
            "malformed DNS response: QR bit is 0 (not a response)",
        ));
    }
    let rcode = (flags & 0x000F) as u8;
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;

    let mut pos = 12usize;
    let expected_norm = normalize_key(expected_host);

    for idx in 0..qdcount {
        let (qname, next_pos) = decode_dns_name(packet, pos)?;
        pos = next_pos;
        if pos + 4 > packet.len() {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                "malformed DNS response: truncated question section",
            ));
        }
        if idx == 0 && normalize_key(&qname) != expected_norm {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                format!(
                    "DNS response question mismatch: expected '{expected_norm}', got '{qname}'"
                ),
            ));
        }
        pos += 4; // QTYPE + QCLASS
    }

    let mut addresses = Vec::new();
    let mut cnames = Vec::new();
    let mut min_ttl_secs: Option<u32> = None;

    for _ in 0..ancount {
        let (_name, next_pos) = decode_dns_name(packet, pos)?;
        pos = next_pos;
        if pos + 10 > packet.len() {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                "malformed DNS response: truncated answer header",
            ));
        }
        let rtype = u16::from_be_bytes([packet[pos], packet[pos + 1]]);
        let rclass = u16::from_be_bytes([packet[pos + 2], packet[pos + 3]]);
        let ttl = u32::from_be_bytes([
            packet[pos + 4],
            packet[pos + 5],
            packet[pos + 6],
            packet[pos + 7],
        ]);
        let rdlength = u16::from_be_bytes([packet[pos + 8], packet[pos + 9]]) as usize;
        pos += 10;

        if pos + rdlength > packet.len() {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                "malformed DNS response: answer RDATA exceeds packet length",
            ));
        }

        if rclass == DNS_CLASS_IN {
            match rtype {
                DNS_TYPE_A => {
                    if rdlength != 4 {
                        return Err(NetworkError::new(
                            NetworkErrorKind::DnsError,
                            format!("malformed A record length: {rdlength}"),
                        ));
                    }
                    let ip = IpAddr::V4(Ipv4Addr::new(
                        packet[pos],
                        packet[pos + 1],
                        packet[pos + 2],
                        packet[pos + 3],
                    ));
                    addresses.push(ip);
                    min_ttl_secs = Some(min_ttl_secs.map_or(ttl, |c| c.min(ttl)));
                }
                DNS_TYPE_AAAA => {
                    if rdlength != 16 {
                        return Err(NetworkError::new(
                            NetworkErrorKind::DnsError,
                            format!("malformed AAAA record length: {rdlength}"),
                        ));
                    }
                    let mut octets = [0u8; 16];
                    octets.copy_from_slice(&packet[pos..pos + 16]);
                    addresses.push(IpAddr::V6(Ipv6Addr::from(octets)));
                    min_ttl_secs = Some(min_ttl_secs.map_or(ttl, |c| c.min(ttl)));
                }
                DNS_TYPE_CNAME => {
                    let (target, _) = decode_dns_name(packet, pos)?;
                    cnames.push(target);
                    min_ttl_secs = Some(min_ttl_secs.map_or(ttl, |c| c.min(ttl)));
                }
                _ => {}
            }
        }
        pos += rdlength;
    }

    Ok(ParsedDnsResponse {
        txid,
        rcode,
        addresses,
        cnames,
        min_ttl_secs,
    })
}

/// Decode an RFC 1035 domain name with compression-pointer loop detection.
fn decode_dns_name(packet: &[u8], start: usize) -> NetResult<(String, usize)> {
    let mut labels = Vec::new();
    let mut pos = start;
    let mut end_pos = None;
    let mut jumps = 0usize;

    loop {
        if pos >= packet.len() {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                "malformed DNS name: unexpected end of packet",
            ));
        }
        let len = packet[pos];
        if len == 0 {
            let final_pos = end_pos.unwrap_or(pos + 1);
            return Ok((labels.join("."), final_pos));
        }
        if (len & 0xC0) == 0xC0 {
            if pos + 1 >= packet.len() {
                return Err(NetworkError::new(
                    NetworkErrorKind::DnsError,
                    "malformed DNS compression pointer",
                ));
            }
            jumps += 1;
            if jumps > 16 {
                return Err(NetworkError::new(
                    NetworkErrorKind::DnsError,
                    "malformed DNS response: compression pointer loop detected",
                ));
            }
            let offset = (((len & 0x3F) as usize) << 8) | (packet[pos + 1] as usize);
            if offset >= packet.len() {
                return Err(NetworkError::new(
                    NetworkErrorKind::DnsError,
                    "malformed DNS compression pointer out of bounds",
                ));
            }
            if end_pos.is_none() {
                end_pos = Some(pos + 2);
            }
            pos = offset;
            continue;
        }
        if (len & 0xC0) != 0 {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                "malformed DNS label length prefix",
            ));
        }
        let label_len = len as usize;
        pos += 1;
        if pos + label_len > packet.len() {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                "malformed DNS label exceeds packet bounds",
            ));
        }
        let label = std::str::from_utf8(&packet[pos..pos + label_len]).map_err(|_| {
            NetworkError::new(NetworkErrorKind::DnsError, "non-UTF8 DNS label in response")
        })?;
        labels.push(label.to_string());
        pos += label_len;
        if labels.len() > 128 {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                "malformed DNS name: too many labels",
            ));
        }
    }
}

fn normalize_key(host: &str) -> String {
    host.trim()
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Global shared async DNS resolver instance.
pub fn global_dns_resolver() -> &'static AsyncDnsResolver {
    static RESOLVER: OnceLock<AsyncDnsResolver> = OnceLock::new();
    RESOLVER.get_or_init(|| AsyncDnsResolver::new(DnsConfig::default()))
}
