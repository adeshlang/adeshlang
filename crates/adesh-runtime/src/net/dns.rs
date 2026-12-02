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
use crate::async_rt::timer::sleep;
use crate::net::diagnostics::{NetTraceCategory, global_net_metrics};
use crate::net::dnssec::{
    CanonicalRr, DnskeyRdata, DnssecStatus, DsRdata, RrsigRdata, verify_rrsig,
};
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::policy::{NetworkPolicy, current_network_policy};
use crate::net::tcp_udp::{TcpConnection, UdpEndpoint, is_private_ip};
use crate::net::transport::{SocketConfig, run_with_timeout_and_cancel};

/// DNS record type constants (RFC 1035 / RFC 3596 / RFC 4034 / RFC 6891 / RFC 9460).
pub const DNS_TYPE_A: u16 = 1;
pub const DNS_TYPE_NS: u16 = 2;
pub const DNS_TYPE_CNAME: u16 = 5;
pub const DNS_TYPE_SOA: u16 = 6;
pub const DNS_TYPE_PTR: u16 = 12;
pub const DNS_TYPE_MX: u16 = 15;
pub const DNS_TYPE_TXT: u16 = 16;
pub const DNS_TYPE_AAAA: u16 = 28;
pub const DNS_TYPE_SRV: u16 = 33;
pub const DNS_TYPE_OPT: u16 = 41;
pub const DNS_TYPE_DS: u16 = 43;
pub const DNS_TYPE_RRSIG: u16 = 46;
pub const DNS_TYPE_NSEC: u16 = 47;
pub const DNS_TYPE_DNSKEY: u16 = 48;
pub const DNS_TYPE_HTTPS: u16 = 65;
pub const DNS_TYPE_ANY: u16 = 255;
pub const DNS_TYPE_CAA: u16 = 257;
pub const DNS_CLASS_IN: u16 = 1;

pub fn dns_type_from_str(name: &str) -> NetResult<u16> {
    match name.trim().to_ascii_uppercase().as_str() {
        "A" => Ok(DNS_TYPE_A),
        "NS" => Ok(DNS_TYPE_NS),
        "CNAME" => Ok(DNS_TYPE_CNAME),
        "SOA" => Ok(DNS_TYPE_SOA),
        "PTR" => Ok(DNS_TYPE_PTR),
        "MX" => Ok(DNS_TYPE_MX),
        "TXT" => Ok(DNS_TYPE_TXT),
        "AAAA" => Ok(DNS_TYPE_AAAA),
        "SRV" => Ok(DNS_TYPE_SRV),
        "DS" => Ok(DNS_TYPE_DS),
        "RRSIG" => Ok(DNS_TYPE_RRSIG),
        "NSEC" => Ok(DNS_TYPE_NSEC),
        "DNSKEY" => Ok(DNS_TYPE_DNSKEY),
        "HTTPS" => Ok(DNS_TYPE_HTTPS),
        "CAA" => Ok(DNS_TYPE_CAA),
        "ANY" => Ok(DNS_TYPE_ANY),
        other => other.parse::<u16>().map_err(|_| {
            NetworkError::new(
                NetworkErrorKind::DnsError,
                format!("unknown DNS record type '{name}'"),
            )
        }),
    }
}

pub fn dns_type_to_str(rtype: u16) -> &'static str {
    match rtype {
        DNS_TYPE_A => "A",
        DNS_TYPE_NS => "NS",
        DNS_TYPE_CNAME => "CNAME",
        DNS_TYPE_SOA => "SOA",
        DNS_TYPE_PTR => "PTR",
        DNS_TYPE_MX => "MX",
        DNS_TYPE_TXT => "TXT",
        DNS_TYPE_AAAA => "AAAA",
        DNS_TYPE_SRV => "SRV",
        DNS_TYPE_OPT => "OPT",
        DNS_TYPE_DS => "DS",
        DNS_TYPE_RRSIG => "RRSIG",
        DNS_TYPE_NSEC => "NSEC",
        DNS_TYPE_DNSKEY => "DNSKEY",
        DNS_TYPE_HTTPS => "HTTPS",
        DNS_TYPE_CAA => "CAA",
        DNS_TYPE_ANY => "ANY",
        _ => "UNKNOWN",
    }
}

/// Typed representation of a parsed DNS resource record's RDATA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsRecordData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Cname(String),
    Ns(String),
    Ptr(String),
    Mx {
        preference: u16,
        exchange: String,
    },
    Txt(Vec<String>),
    Soa {
        mname: String,
        rname: String,
        serial: u32,
        refresh: u32,
        retry: u32,
        expire: u32,
        minimum: u32,
    },
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    Caa {
        flags: u8,
        tag: String,
        value: String,
    },
    Dnskey(DnskeyRdata),
    Rrsig(RrsigRdata),
    Ds(DsRdata),
    Unknown {
        rtype: u16,
        raw: Vec<u8>,
    },
}

/// A parsed DNS resource record with canonical RDATA preserved for DNSSEC.
#[derive(Debug, Clone)]
pub struct DnsRecord {
    pub name: String,
    pub rtype: u16,
    pub rclass: u16,
    pub ttl: u32,
    pub data: DnsRecordData,
    pub raw_rdata: Vec<u8>,
}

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
    /// Additional fallback nameservers for wire queries.
    pub nameservers: Vec<SocketAddr>,
    /// EDNS0 UDP payload size (default 4096).
    pub edns_payload_size: u16,
    /// Request DNSSEC DO bit in EDNS0 queries.
    pub dnssec_ok: bool,
    /// Use TCP fallback automatically if UDP response has TC=1.
    pub tcp_fallback: bool,
    /// Require all queries to use TCP.
    pub force_tcp: bool,
    /// Number of UDP retries on timeout.
    pub retries: usize,
    /// Optional SSRF / domain policy applied to DNS queries & responses.
    pub policy: Option<NetworkPolicy>,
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
            nameservers: Vec::new(),
            edns_payload_size: 4096,
            dnssec_ok: false,
            tcp_fallback: true,
            force_tcp: false,
            retries: 1,
            policy: None,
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
            metrics.record_trace(
                NetTraceCategory::Dns,
                "lookup_cache_hit",
                host,
                elapsed_us,
                "ok",
            );
            return cached;
        }
        metrics.dns_cache_misses.fetch_add(1, Ordering::Relaxed);

        // 2. Single-flight deduplication: check if another task is already resolving `key`.
        let follower_rx = {
            let mut map = self.in_flight.lock().map_err(|_| {
                NetworkError::new(NetworkErrorKind::DnsError, "in-flight lock poisoned")
            })?;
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
        let policy = self
            .config
            .policy
            .clone()
            .unwrap_or_else(current_network_policy);
        policy.validate_host(host)?;
        for ip in &resolution.addresses {
            policy.validate_ip(&crate::net::policy::IpAddress::from_std(*ip))?;
        }
        Ok(resolution)
    }

    /// Return the configured nameservers, or system `/etc/resolv.conf` servers,
    /// falling back to `1.1.1.1:53` and `8.8.8.8:53`.
    pub fn effective_nameservers(&self) -> Vec<SocketAddr> {
        let mut servers = Vec::new();
        if let Some(ns) = self.config.nameserver {
            servers.push(ns);
        }
        for ns in &self.config.nameservers {
            if !servers.contains(ns) {
                servers.push(*ns);
            }
        }
        if servers.is_empty() {
            servers = system_nameservers();
        }
        if servers.is_empty() {
            servers.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 53));
            servers.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 53));
        }
        servers
    }

    /// Query arbitrary DNS record types asynchronously over EDNS0 UDP (with TCP fallback on TC=1).
    pub async fn query_records(
        &self,
        host: &str,
        qtype: u16,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<ParsedDnsResponse> {
        let servers = self.effective_nameservers();
        let mut last_err: Option<NetworkError> = None;

        for ns in servers {
            for _attempt in 0..=self.config.retries {
                let txid = self.txid_seq.fetch_add(1, Ordering::Relaxed);
                let res = if self.config.force_tcp {
                    self.query_wire_tcp(txid, host, qtype, ns, cancel).await
                } else {
                    self.query_wire_udp(txid, host, qtype, ns, cancel).await
                };
                match res {
                    Ok(parsed) => {
                        if parsed.truncated && self.config.tcp_fallback && !self.config.force_tcp {
                            let tcp_txid = self.txid_seq.fetch_add(1, Ordering::Relaxed);
                            if let Ok(tcp_parsed) =
                                self.query_wire_tcp(tcp_txid, host, qtype, ns, cancel).await
                            {
                                return Ok(tcp_parsed);
                            }
                        }
                        return Ok(parsed);
                    }
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            NetworkError::new(NetworkErrorKind::DnsError, "no DNS nameservers reachable")
        }))
    }

    async fn query_wire_udp(
        &self,
        txid: u16,
        host: &str,
        qtype: u16,
        nameserver: SocketAddr,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<ParsedDnsResponse> {
        let bind_addr: SocketAddr = match nameserver {
            SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        };
        let udp = UdpEndpoint::bind(bind_addr, SocketConfig::default())?;
        let query = encode_dns_query_ex(
            txid,
            host,
            qtype,
            self.config.edns_payload_size,
            self.config.dnssec_ok,
        )?;
        udp.send_to(&query, nameserver, Some(self.config.timeout), cancel)
            .await?;

        let mut resp_buf = vec![0u8; (self.config.edns_payload_size as usize).max(4096)];
        let (n, _from) = udp
            .recv_from(&mut resp_buf, Some(self.config.timeout), cancel)
            .await?;
        parse_dns_response(&resp_buf[..n], txid, host)
    }

    async fn query_wire_tcp(
        &self,
        txid: u16,
        host: &str,
        qtype: u16,
        nameserver: SocketAddr,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<ParsedDnsResponse> {
        let cfg = SocketConfig {
            connect_timeout: Some(self.config.timeout),
            read_timeout: Some(self.config.timeout),
            write_timeout: Some(self.config.timeout),
            ..SocketConfig::default()
        };
        let mut conn = TcpConnection::connect_addr(nameserver, cfg, cancel).await?;
        let query = encode_dns_query_ex(
            txid,
            host,
            qtype,
            self.config.edns_payload_size,
            self.config.dnssec_ok,
        )?;
        let len_prefix = (query.len() as u16).to_be_bytes();
        let mut framed = Vec::with_capacity(2 + query.len());
        framed.extend_from_slice(&len_prefix);
        framed.extend_from_slice(&query);
        conn.write_all_with_cancel(&framed, cancel).await?;

        let mut hdr = [0u8; 2];
        conn.read_exact_with_cancel(&mut hdr, cancel).await?;
        let resp_len = u16::from_be_bytes(hdr) as usize;
        if !(12..=65535).contains(&resp_len) {
            return Err(NetworkError::new(
                NetworkErrorKind::DnsError,
                format!("invalid TCP DNS response length: {resp_len}"),
            ));
        }
        let mut body = vec![0u8; resp_len];
        conn.read_exact_with_cancel(&mut body, cancel).await?;
        parse_dns_response(&body, txid, host)
    }

    /// Reverse PTR lookup (`1.2.3.4` -> `4.3.2.1.in-addr.arpa`, IPv6 -> nibble `.ip6.arpa`).
    pub async fn reverse_lookup_ptr(
        &self,
        ip: IpAddr,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Vec<String>> {
        let arpa = ip_to_arpa(ip);
        let resp = self.query_records(&arpa, DNS_TYPE_PTR, cancel).await?;
        let mut ptrs = Vec::new();
        for rec in resp.records {
            if let DnsRecordData::Ptr(target) = rec.data
                && !ptrs.contains(&target)
            {
                ptrs.push(target);
            }
        }
        Ok(ptrs)
    }

    /// Discover SRV records sorted by ascending priority and descending weight.
    pub async fn discover_srv(
        &self,
        service_name: &str,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Vec<(u16, u16, u16, String)>> {
        let resp = self
            .query_records(service_name, DNS_TYPE_SRV, cancel)
            .await?;
        let mut out = Vec::new();
        for rec in resp.records {
            if let DnsRecordData::Srv {
                priority,
                weight,
                port,
                target,
            } = rec.data
            {
                out.push((priority, weight, port, target));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
        Ok(out)
    }

    /// Cryptographically verify DNSSEC signatures on `(domain, qtype)` by querying
    /// `qtype` + `DNSKEY` with EDNS0 `DO=1` and running `ring::signature` verification.
    pub async fn verify_dnssec(
        &self,
        domain: &str,
        qtype: u16,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<DnssecStatus> {
        let mut dnssec_cfg = self.config.clone();
        dnssec_cfg.dnssec_ok = true;
        let verifier = AsyncDnsResolver::new(dnssec_cfg);

        let data_resp = verifier.query_records(domain, qtype, cancel).await?;
        let rrsigs: Vec<RrsigRdata> = data_resp
            .records
            .iter()
            .filter_map(|r| match &r.data {
                DnsRecordData::Rrsig(sig) if sig.type_covered == qtype => Some(sig.clone()),
                _ => None,
            })
            .collect();
        if rrsigs.is_empty() {
            return Ok(DnssecStatus::Insecure);
        }

        let signer = rrsigs[0].signer_name.clone();
        let key_resp = verifier
            .query_records(&signer, DNS_TYPE_DNSKEY, cancel)
            .await?;
        let dnskeys: Vec<DnskeyRdata> = key_resp
            .records
            .iter()
            .filter_map(|r| match &r.data {
                DnsRecordData::Dnskey(k) => Some(k.clone()),
                _ => None,
            })
            .collect();
        if dnskeys.is_empty() {
            return Ok(DnssecStatus::Bogus(format!(
                "RRSIG present for '{domain}' but no DNSKEY found for signer '{signer}'"
            )));
        }

        let covered: Vec<CanonicalRr<'_>> = data_resp
            .records
            .iter()
            .filter(|r| r.rtype == qtype)
            .map(|r| CanonicalRr {
                owner: &r.name,
                rtype: r.rtype,
                rclass: r.rclass,
                canonical_rdata: &r.raw_rdata,
            })
            .collect();
        if covered.is_empty() {
            return Ok(DnssecStatus::Indeterminate);
        }

        let mut last_err = None;
        for sig in &rrsigs {
            for key in &dnskeys {
                if key.key_tag() == sig.key_tag && key.algorithm == sig.algorithm {
                    match verify_rrsig(sig, key, &covered, None) {
                        Ok(()) => return Ok(DnssecStatus::Secure),
                        Err(e) => last_err = Some(e),
                    }
                }
            }
        }

        Ok(DnssecStatus::Bogus(last_err.unwrap_or_else(|| {
            "no matching DNSKEY verified the RRSIG".to_string()
        })))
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
                    let iter = (host_owned.as_str(), 0u16).to_socket_addrs().map_err(|e| {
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

/// Parsed RFC 1035 / EDNS0 DNS response packet.
#[derive(Debug, Clone)]
pub struct ParsedDnsResponse {
    pub txid: u16,
    pub rcode: u8,
    pub truncated: bool,
    pub ad: bool,
    pub cd: bool,
    pub addresses: Vec<IpAddr>,
    pub cnames: Vec<String>,
    pub min_ttl_secs: Option<u32>,
    pub records: Vec<DnsRecord>,
    pub authority: Vec<DnsRecord>,
    pub additional: Vec<DnsRecord>,
}

/// Encode an RFC 1035 DNS query packet (recursion desired).
pub fn encode_dns_query(txid: u16, host: &str, qtype: u16) -> NetResult<Vec<u8>> {
    encode_dns_query_ex(txid, host, qtype, 0, false)
}

/// Encode an RFC 1035 + EDNS0 (RFC 6891) DNS query packet.
pub fn encode_dns_query_ex(
    txid: u16,
    host: &str,
    qtype: u16,
    edns_payload_size: u16,
    dnssec_ok: bool,
) -> NetResult<Vec<u8>> {
    validate_hostname(host)?;
    let has_edns = edns_payload_size > 0 || dnssec_ok;
    let mut buf = Vec::with_capacity(80);
    buf.extend_from_slice(&txid.to_be_bytes());
    buf.extend_from_slice(&0x0100u16.to_be_bytes()); // Standard query, RD=1
    buf.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    buf.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT = 0
    buf.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    buf.extend_from_slice(&(if has_edns { 1u16 } else { 0u16 }).to_be_bytes()); // ARCOUNT

    let trimmed = host.strip_suffix('.').unwrap_or(host);
    if !trimmed.is_empty() {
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
    }
    buf.push(0); // Root label
    buf.extend_from_slice(&qtype.to_be_bytes());
    buf.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());

    if has_edns {
        // EDNS0 OPT pseudo-RR (RFC 6891): NAME=0, TYPE=41, CLASS=UDP payload, TTL=flags (DO=0x8000), RDLEN=0
        buf.push(0);
        buf.extend_from_slice(&DNS_TYPE_OPT.to_be_bytes());
        buf.extend_from_slice(&edns_payload_size.max(512).to_be_bytes());
        let edns_flags: u32 = if dnssec_ok { 0x0000_8000 } else { 0 };
        buf.extend_from_slice(&edns_flags.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
    }

    Ok(buf)
}

/// Strictly parse and validate an RFC 1035 DNS response packet across Answer, Authority, and Additional sections.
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
            format!("DNS response TXID mismatch: expected {expected_txid:#06x}, got {txid:#06x}"),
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
    let truncated = (flags & 0x0200) != 0;
    let ad = (flags & 0x0020) != 0;
    let cd = (flags & 0x0010) != 0;
    let rcode = (flags & 0x000F) as u8;
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    let nscount = u16::from_be_bytes([packet[8], packet[9]]) as usize;
    let arcount = u16::from_be_bytes([packet[10], packet[11]]) as usize;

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
        if idx == 0 && !expected_norm.is_empty() && normalize_key(&qname) != expected_norm {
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

    let mut records = Vec::with_capacity(ancount);
    for _ in 0..ancount {
        let (rec, next_pos) = parse_dns_rr(packet, pos)?;
        pos = next_pos;
        if rec.rclass == DNS_CLASS_IN {
            match &rec.data {
                DnsRecordData::A(ip) => {
                    addresses.push(IpAddr::V4(*ip));
                    min_ttl_secs = Some(min_ttl_secs.map_or(rec.ttl, |c| c.min(rec.ttl)));
                }
                DnsRecordData::Aaaa(ip) => {
                    addresses.push(IpAddr::V6(*ip));
                    min_ttl_secs = Some(min_ttl_secs.map_or(rec.ttl, |c| c.min(rec.ttl)));
                }
                DnsRecordData::Cname(target) => {
                    cnames.push(target.clone());
                    min_ttl_secs = Some(min_ttl_secs.map_or(rec.ttl, |c| c.min(rec.ttl)));
                }
                _ => {
                    min_ttl_secs = Some(min_ttl_secs.map_or(rec.ttl, |c| c.min(rec.ttl)));
                }
            }
        }
        records.push(rec);
    }

    let mut authority = Vec::with_capacity(nscount);
    for _ in 0..nscount {
        if pos >= packet.len() {
            break;
        }
        if let Ok((rec, next_pos)) = parse_dns_rr(packet, pos) {
            pos = next_pos;
            authority.push(rec);
        } else {
            break;
        }
    }

    let mut additional = Vec::with_capacity(arcount);
    for _ in 0..arcount {
        if pos >= packet.len() {
            break;
        }
        if let Ok((rec, next_pos)) = parse_dns_rr(packet, pos) {
            pos = next_pos;
            additional.push(rec);
        } else {
            break;
        }
    }

    Ok(ParsedDnsResponse {
        txid,
        rcode,
        truncated,
        ad,
        cd,
        addresses,
        cnames,
        min_ttl_secs,
        records,
        authority,
        additional,
    })
}

fn parse_dns_rr(packet: &[u8], start: usize) -> NetResult<(DnsRecord, usize)> {
    let (name, mut pos) = decode_dns_name(packet, start)?;
    if pos + 10 > packet.len() {
        return Err(NetworkError::new(
            NetworkErrorKind::DnsError,
            "malformed DNS response: truncated RR header",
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
            "malformed DNS response: RR RDATA exceeds packet length",
        ));
    }

    let rdata_slice = &packet[pos..pos + rdlength];
    let raw_rdata = rdata_slice.to_vec();

    let data = if rtype == DNS_TYPE_OPT {
        DnsRecordData::Unknown {
            rtype,
            raw: raw_rdata.clone(),
        }
    } else {
        match rtype {
            DNS_TYPE_A => {
                if rdlength != 4 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        format!("malformed A record length: {rdlength}"),
                    ));
                }
                DnsRecordData::A(Ipv4Addr::new(
                    rdata_slice[0],
                    rdata_slice[1],
                    rdata_slice[2],
                    rdata_slice[3],
                ))
            }
            DNS_TYPE_AAAA => {
                if rdlength != 16 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        format!("malformed AAAA record length: {rdlength}"),
                    ));
                }
                let mut octets = [0u8; 16];
                octets.copy_from_slice(rdata_slice);
                DnsRecordData::Aaaa(Ipv6Addr::from(octets))
            }
            DNS_TYPE_CNAME => {
                let (target, _) = decode_dns_name(packet, pos)?;
                DnsRecordData::Cname(target)
            }
            DNS_TYPE_NS => {
                let (target, _) = decode_dns_name(packet, pos)?;
                DnsRecordData::Ns(target)
            }
            DNS_TYPE_PTR => {
                let (target, _) = decode_dns_name(packet, pos)?;
                DnsRecordData::Ptr(target)
            }
            DNS_TYPE_MX => {
                if rdlength < 3 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed MX record",
                    ));
                }
                let preference = u16::from_be_bytes([rdata_slice[0], rdata_slice[1]]);
                let (exchange, _) = decode_dns_name(packet, pos + 2)?;
                DnsRecordData::Mx {
                    preference,
                    exchange,
                }
            }
            DNS_TYPE_TXT => {
                let mut strings = Vec::new();
                let mut idx = 0usize;
                while idx < rdlength {
                    let slen = rdata_slice[idx] as usize;
                    idx += 1;
                    if idx + slen > rdlength {
                        return Err(NetworkError::new(
                            NetworkErrorKind::DnsError,
                            "malformed TXT record string length",
                        ));
                    }
                    strings
                        .push(String::from_utf8_lossy(&rdata_slice[idx..idx + slen]).into_owned());
                    idx += slen;
                }
                DnsRecordData::Txt(strings)
            }
            DNS_TYPE_SOA => {
                let (mname, after_m) = decode_dns_name(packet, pos)?;
                let (rname, after_r) = decode_dns_name(packet, after_m)?;
                if after_r + 20 > pos + rdlength {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed SOA record",
                    ));
                }
                DnsRecordData::Soa {
                    mname,
                    rname,
                    serial: u32::from_be_bytes([
                        packet[after_r],
                        packet[after_r + 1],
                        packet[after_r + 2],
                        packet[after_r + 3],
                    ]),
                    refresh: u32::from_be_bytes([
                        packet[after_r + 4],
                        packet[after_r + 5],
                        packet[after_r + 6],
                        packet[after_r + 7],
                    ]),
                    retry: u32::from_be_bytes([
                        packet[after_r + 8],
                        packet[after_r + 9],
                        packet[after_r + 10],
                        packet[after_r + 11],
                    ]),
                    expire: u32::from_be_bytes([
                        packet[after_r + 12],
                        packet[after_r + 13],
                        packet[after_r + 14],
                        packet[after_r + 15],
                    ]),
                    minimum: u32::from_be_bytes([
                        packet[after_r + 16],
                        packet[after_r + 17],
                        packet[after_r + 18],
                        packet[after_r + 19],
                    ]),
                }
            }
            DNS_TYPE_SRV => {
                if rdlength < 7 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed SRV record",
                    ));
                }
                let priority = u16::from_be_bytes([rdata_slice[0], rdata_slice[1]]);
                let weight = u16::from_be_bytes([rdata_slice[2], rdata_slice[3]]);
                let port = u16::from_be_bytes([rdata_slice[4], rdata_slice[5]]);
                let (target, _) = decode_dns_name(packet, pos + 6)?;
                DnsRecordData::Srv {
                    priority,
                    weight,
                    port,
                    target,
                }
            }
            DNS_TYPE_CAA => {
                if rdlength < 2 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed CAA record",
                    ));
                }
                let flags = rdata_slice[0];
                let tag_len = rdata_slice[1] as usize;
                if 2 + tag_len > rdlength {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed CAA tag length",
                    ));
                }
                let tag = String::from_utf8_lossy(&rdata_slice[2..2 + tag_len]).into_owned();
                let value = String::from_utf8_lossy(&rdata_slice[2 + tag_len..]).into_owned();
                DnsRecordData::Caa { flags, tag, value }
            }
            DNS_TYPE_DNSKEY => {
                if rdlength < 4 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed DNSKEY record",
                    ));
                }
                DnsRecordData::Dnskey(DnskeyRdata {
                    flags: u16::from_be_bytes([rdata_slice[0], rdata_slice[1]]),
                    protocol: rdata_slice[2],
                    algorithm: rdata_slice[3],
                    public_key: rdata_slice[4..].to_vec(),
                })
            }
            DNS_TYPE_RRSIG => {
                if rdlength < 19 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed RRSIG record",
                    ));
                }
                let type_covered = u16::from_be_bytes([rdata_slice[0], rdata_slice[1]]);
                let algorithm = rdata_slice[2];
                let labels = rdata_slice[3];
                let original_ttl = u32::from_be_bytes([
                    rdata_slice[4],
                    rdata_slice[5],
                    rdata_slice[6],
                    rdata_slice[7],
                ]);
                let expiration = u32::from_be_bytes([
                    rdata_slice[8],
                    rdata_slice[9],
                    rdata_slice[10],
                    rdata_slice[11],
                ]);
                let inception = u32::from_be_bytes([
                    rdata_slice[12],
                    rdata_slice[13],
                    rdata_slice[14],
                    rdata_slice[15],
                ]);
                let key_tag = u16::from_be_bytes([rdata_slice[16], rdata_slice[17]]);
                let (signer_name, sig_start) = decode_dns_name(packet, pos + 18)?;
                if sig_start > pos + rdlength {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed RRSIG signer name",
                    ));
                }
                let signature = packet[sig_start..pos + rdlength].to_vec();
                DnsRecordData::Rrsig(RrsigRdata {
                    type_covered,
                    algorithm,
                    labels,
                    original_ttl,
                    expiration,
                    inception,
                    key_tag,
                    signer_name,
                    signature,
                })
            }
            DNS_TYPE_DS => {
                if rdlength < 4 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::DnsError,
                        "malformed DS record",
                    ));
                }
                DnsRecordData::Ds(DsRdata {
                    key_tag: u16::from_be_bytes([rdata_slice[0], rdata_slice[1]]),
                    algorithm: rdata_slice[2],
                    digest_type: rdata_slice[3],
                    digest: rdata_slice[4..].to_vec(),
                })
            }
            _ => DnsRecordData::Unknown {
                rtype,
                raw: raw_rdata.clone(),
            },
        }
    };

    Ok((
        DnsRecord {
            name,
            rtype,
            rclass,
            ttl,
            data,
            raw_rdata,
        },
        pos + rdlength,
    ))
}

/// Convert an `IpAddr` to its `.in-addr.arpa` / `.ip6.arpa` reverse DNS name.
pub fn ip_to_arpa(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0])
        }
        IpAddr::V6(v6) => {
            let mut out = String::with_capacity(73);
            for b in v6.octets().iter().rev() {
                out.push_str(&format!("{:x}.{:x}.", b & 0x0F, (b >> 4) & 0x0F));
            }
            out.push_str("ip6.arpa");
            out
        }
    }
}

/// Parse system `/etc/resolv.conf` nameservers on Unix.
pub fn system_nameservers() -> Vec<SocketAddr> {
    let mut out = Vec::new();
    if let Ok(content) = std::fs::read_to_string("/etc/resolv.conf") {
        for line in content.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some(rest) = line.strip_prefix("nameserver") {
                let ip_str = rest.trim();
                if let Ok(ip) = ip_str.parse::<IpAddr>() {
                    out.push(SocketAddr::new(ip, 53));
                }
            }
        }
    }
    out
}

/// RFC 8305 Happy Eyeballs connection racing: resolves `host`, interleaves
/// IPv6 and IPv4 addresses, and staggers concurrent connection attempts by 250ms.
pub async fn connect_happy_eyeballs(
    host: &str,
    port: u16,
    config: SocketConfig,
    cancel: Option<&AsyncCancellationToken>,
) -> NetResult<TcpConnection> {
    let res = global_dns_resolver().lookup(host, cancel).await?;
    let mut v6 = Vec::new();
    let mut v4 = Vec::new();
    for ip in res.addresses {
        match ip {
            IpAddr::V6(_) => v6.push(ip),
            IpAddr::V4(_) => v4.push(ip),
        }
    }
    let mut ordered = Vec::with_capacity(v6.len() + v4.len());
    let max_len = v6.len().max(v4.len());
    for i in 0..max_len {
        if let Some(ip6) = v6.get(i) {
            ordered.push(SocketAddr::new(*ip6, port));
        }
        if let Some(ip4) = v4.get(i) {
            ordered.push(SocketAddr::new(*ip4, port));
        }
    }
    if ordered.is_empty() {
        return Err(NetworkError::new(
            NetworkErrorKind::ResolveFailed,
            format!("no IP addresses resolved for '{host}'"),
        ));
    }
    if ordered.len() == 1 {
        return TcpConnection::connect_addr(ordered[0], config, cancel).await;
    }

    let (tx, rx) = crate::async_rt::channel::bounded(ordered.len());
    let total = ordered.len();
    for (idx, addr) in ordered.into_iter().enumerate() {
        let cfg = config.clone();
        let tx_c = tx.clone();
        global_runtime().spawn(async move {
            if idx > 0 {
                sleep(Duration::from_millis((idx as u64) * 250)).await;
            }
            let r = TcpConnection::connect_addr(addr, cfg, None).await;
            let _ = tx_c.send(r).await;
        });
    }
    drop(tx);

    let mut last_err = None;
    for _ in 0..total {
        match rx.recv().await {
            Some(Ok(conn)) => return Ok(conn),
            Some(Err(e)) => last_err = Some(e),
            None => break,
        }
    }

    Err(last_err.unwrap_or_else(|| {
        NetworkError::new(
            NetworkErrorKind::ConnectionRefused,
            format!("Happy Eyeballs failed to connect to {host}:{port}"),
        )
    }))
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
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Global shared async DNS resolver instance.
pub fn global_dns_resolver() -> &'static AsyncDnsResolver {
    static RESOLVER: OnceLock<AsyncDnsResolver> = OnceLock::new();
    RESOLVER.get_or_init(|| AsyncDnsResolver::new(DnsConfig::default()))
}
