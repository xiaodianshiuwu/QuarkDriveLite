//! Multi-IPv4 round-robin DNS resolver with per-IP EWMA speed tracking and
//! slow-node deprioritization for CDN range downloads (AGPL-3.0-only).
//!
//! Empirical benchmarks on Quark CDN (`drive.quark.cn` and `pds.quark.cn`)
//! showed two persistent edge effects:
//! 1. Single-IP keep-alive pooling concentrates all connections onto the first
//!    A record, whereas spreading HTTP/1.1 connections across all returned IPv4
//!    edge records raises throughput and cuts tail latency nearly in half.
//! 2. Individual `pds.quark.cn` / OSS edge IPs can persistently run at <= 0.5x
//!    sibling IP speed; tracking per-IP EWMA throughput lets new connections
//!    prefer fast healthy edge nodes while periodically probing slow/cooled IPs.

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const DNS_CACHE_TTL: Duration = Duration::from_secs(120);
const ERROR_COOLDOWN: Duration = Duration::from_secs(20);
const ERROR_COOLDOWN_THRESHOLD: u32 = 2;
const IPV6_COOLDOWN: Duration = Duration::from_secs(300);
const IPV6_COOLDOWN_THRESHOLD: u32 = 2;
const MIN_SAMPLE_BYTES: u64 = 64 * 1024;
const SLOW_IP_MEDIAN_RATIO: f64 = 0.55;
const EXPLORE_EVERY_N_RESOLVES: usize = 16;
const MAX_CACHED_HOSTS: usize = 256;
const MAX_SCORED_IPS: usize = 1024;

#[derive(Clone, Debug)]
struct CachedHost {
    ips: Vec<IpAddr>,
    fetched_at: Instant,
}

#[derive(Clone, Debug)]
struct IpScore {
    ewma_bps: f64,
    samples: u32,
    consecutive_errors: u32,
    cooldown_until: Option<Instant>,
    last_seen: Instant,
}

#[derive(Default)]
struct PoolInner {
    hosts: HashMap<String, CachedHost>,
    scores: HashMap<(String, IpAddr), IpScore>,
    ipv6_consecutive_errors: u32,
    ipv6_cooldown_until: Option<Instant>,
}

/// Custom `reqwest::dns::Resolve` implementation that caches IPv4 edge pools,
/// rotates healthy fast IPs across concurrent HTTP/1.1 connections, and
/// deprioritizes slow or failing edge nodes.
pub(crate) struct EdgeDnsPool {
    inner: Mutex<PoolInner>,
    rr_counter: AtomicUsize,
}

impl EdgeDnsPool {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(PoolInner::default()),
            rr_counter: AtomicUsize::new(0),
        })
    }

    fn normalize_host(host: &str) -> String {
        host.trim().trim_end_matches('.').to_ascii_lowercase()
    }

    /// Record a completed payload transfer from `ip` on `host`.
    /// Small probes (< 64 KiB) are ignored so 1-byte Range checks do not skew EWMA.
    pub(crate) fn record_sample(&self, host: &str, ip: IpAddr, bytes: u64, elapsed: Duration) {
        if bytes < MIN_SAMPLE_BYTES {
            return;
        }
        let host = Self::normalize_host(host);
        if host.is_empty() || ip.is_loopback() {
            return;
        }
        let bps = (bytes as f64) / elapsed.as_secs_f64().max(0.001);
        let now = Instant::now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.scores.len() >= MAX_SCORED_IPS && !inner.scores.contains_key(&(host.clone(), ip)) {
            Self::prune_oldest_scores(&mut inner.scores);
        }
        let entry = inner.scores.entry((host, ip)).or_insert(IpScore {
            ewma_bps: bps,
            samples: 0,
            consecutive_errors: 0,
            cooldown_until: None,
            last_seen: now,
        });
        if entry.samples == 0 {
            entry.ewma_bps = bps;
        } else {
            entry.ewma_bps = entry.ewma_bps * 0.70 + bps * 0.30;
        }
        entry.samples = entry.samples.saturating_add(1);
        entry.consecutive_errors = 0;
        entry.cooldown_until = None;
        entry.last_seen = now;
        if ip.is_ipv6() {
            inner.ipv6_consecutive_errors = 0;
            inner.ipv6_cooldown_until = None;
        }
    }

    /// Record a transport, stall, or rate-limit failure for `ip` on `host`.
    pub(crate) fn record_error(&self, host: &str, ip: IpAddr) {
        let host = Self::normalize_host(host);
        if host.is_empty() || ip.is_loopback() {
            return;
        }
        let now = Instant::now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.scores.len() >= MAX_SCORED_IPS && !inner.scores.contains_key(&(host.clone(), ip)) {
            Self::prune_oldest_scores(&mut inner.scores);
        }
        let entry = inner.scores.entry((host, ip)).or_insert(IpScore {
            ewma_bps: 0.0,
            samples: 0,
            consecutive_errors: 0,
            cooldown_until: None,
            last_seen: now,
        });
        entry.consecutive_errors = entry.consecutive_errors.saturating_add(1);
        entry.ewma_bps *= 0.50;
        if entry.consecutive_errors >= ERROR_COOLDOWN_THRESHOLD {
            entry.cooldown_until = Some(now + ERROR_COOLDOWN);
        }
        entry.last_seen = now;
        if ip.is_ipv6() {
            inner.ipv6_consecutive_errors = inner.ipv6_consecutive_errors.saturating_add(1);
            if inner.ipv6_consecutive_errors >= IPV6_COOLDOWN_THRESHOLD {
                inner.ipv6_cooldown_until = Some(now + IPV6_COOLDOWN);
            }
        }
    }

    fn prune_oldest_scores(scores: &mut HashMap<(String, IpAddr), IpScore>) {
        if scores.len() < MAX_SCORED_IPS {
            return;
        }
        let mut oldest: Vec<_> = scores
            .iter()
            .map(|(k, v)| (k.clone(), v.last_seen))
            .collect();
        oldest.sort_by_key(|(_, ts)| *ts);
        let drop_count = (scores.len() / 4).max(1);
        for (key, _) in oldest.into_iter().take(drop_count) {
            scores.remove(&key);
        }
    }

    fn cached_ips(&self, host: &str, now: Instant) -> Option<Vec<IpAddr>> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .hosts
            .get(host)
            .filter(|c| now.saturating_duration_since(c.fetched_at) < DNS_CACHE_TTL && !c.ips.is_empty())
            .map(|c| c.ips.clone())
    }

    fn store_cached_ips(&self, host: String, ips: Vec<IpAddr>, now: Instant) {
        if ips.is_empty() {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.hosts.len() >= MAX_CACHED_HOSTS && !inner.hosts.contains_key(&host) {
            inner
                .hosts
                .retain(|_, v| now.saturating_duration_since(v.fetched_at) < DNS_CACHE_TTL);
            if inner.hosts.len() >= MAX_CACHED_HOSTS {
                if let Some(oldest_key) = inner
                    .hosts
                    .iter()
                    .min_by_key(|(_, v)| v.fetched_at)
                    .map(|(k, _)| k.clone())
                {
                    inner.hosts.remove(&oldest_key);
                }
            }
        }
        inner.hosts.insert(
            host,
            CachedHost {
                ips,
                fetched_at: now,
            },
        );
    }

    /// Order candidate IPs for the next TCP connection:
    /// - Healthy fast (and unobserved) IPs first, rotated via round-robin so
    ///   concurrent connections spread evenly across the fast edge pool.
    /// - Slow IPs (< 55% of sibling median EWMA) placed after fast IPs, with a
    ///   1-in-16 exploration probe so recovered edges can rejoin.
    /// - Cooled-down error IPs placed last as emergency fallback (never empty).
    pub(crate) fn select_ordered_ips(&self, host: &str, ips: &[IpAddr], now: Instant) -> Vec<SocketAddr> {
        if ips.len() <= 1 {
            return ips.iter().map(|&ip| SocketAddr::new(ip, 0)).collect();
        }
        let host_norm = Self::normalize_host(host);
        let tick = self.rr_counter.fetch_add(1, Ordering::Relaxed);
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let ipv6_cooled = inner
            .ipv6_cooldown_until
            .is_some_and(|until| until > now);
        let has_ipv4 = ips.iter().any(IpAddr::is_ipv4);

        let mut active: Vec<(IpAddr, Option<&IpScore>)> = Vec::with_capacity(ips.len());
        let mut cooled: Vec<(IpAddr, f64)> = Vec::new();
        for &ip in ips {
            if ipv6_cooled && has_ipv4 && ip.is_ipv6() {
                cooled.push((ip, 0.0));
                continue;
            }
            let score = inner.scores.get(&(host_norm.clone(), ip));
            let in_cooldown = score
                .and_then(|s| s.cooldown_until)
                .is_some_and(|until| until > now);
            if in_cooldown {
                cooled.push((ip, score.map_or(0.0, |s| s.ewma_bps)));
            } else {
                active.push((ip, score));
            }
        }

        let mut sampled_rates: Vec<f64> = active
            .iter()
            .filter_map(|(_, s)| s.filter(|sc| sc.samples > 0 && sc.ewma_bps > 0.0).map(|sc| sc.ewma_bps))
            .collect();
        sampled_rates.sort_by(|a, b| a.total_cmp(b));
        let median_bps = if sampled_rates.len() >= 2 {
            sampled_rates[sampled_rates.len() / 2]
        } else {
            0.0
        };

        let mut preferred: Vec<IpAddr> = Vec::with_capacity(active.len());
        let mut slow: Vec<(IpAddr, f64)> = Vec::new();
        for (ip, score) in active {
            if median_bps > 0.0 {
                if let Some(sc) = score.filter(|s| s.samples > 0) {
                    if sc.ewma_bps < median_bps * SLOW_IP_MEDIAN_RATIO {
                        slow.push((ip, sc.ewma_bps));
                        continue;
                    }
                }
            }
            preferred.push(ip);
        }

        slow.sort_by(|a, b| b.1.total_cmp(&a.1));
        cooled.sort_by(|a, b| b.1.total_cmp(&a.1));

        // Periodically promote one slow IP for recovery probing.
        if !slow.is_empty() && tick.is_multiple_of(EXPLORE_EVERY_N_RESOLVES) {
            let (probe_ip, _) = slow.remove(0);
            preferred.push(probe_ip);
        }

        // Happy Eyeballs dual-stack interleaving (`[v6_0, v4_0, v6_1, v4_1, ...]`) so both
        // IPv6 and IPv4 edge pools are probed and EWMA promotes whichever family is faster.
        let mut v6_pref: Vec<IpAddr> = preferred.iter().copied().filter(IpAddr::is_ipv6).collect();
        let mut v4_pref: Vec<IpAddr> = preferred.iter().copied().filter(IpAddr::is_ipv4).collect();
        if !v6_pref.is_empty() && !v4_pref.is_empty() {
            let mut interleaved = Vec::with_capacity(preferred.len());
            let mut i6 = 0;
            let mut i4 = 0;
            while i6 < v6_pref.len() || i4 < v4_pref.len() {
                if i6 < v6_pref.len() {
                    interleaved.push(v6_pref[i6]);
                    i6 += 1;
                }
                if i4 < v4_pref.len() {
                    interleaved.push(v4_pref[i4]);
                    i4 += 1;
                }
            }
            preferred = interleaved;
        } else {
            let _ = (&mut v6_pref, &mut v4_pref);
        }

        if preferred.len() > 1 {
            let offset = tick % preferred.len();
            preferred.rotate_left(offset);
        }

        let mut out = Vec::with_capacity(ips.len());
        for ip in preferred {
            out.push(SocketAddr::new(ip, 0));
        }
        for (ip, _) in slow {
            out.push(SocketAddr::new(ip, 0));
        }
        for (ip, _) in cooled {
            out.push(SocketAddr::new(ip, 0));
        }
        out
    }

    fn filter_resolved(_host: &str, raw: Vec<IpAddr>) -> Vec<IpAddr> {
        let mut dedup = Vec::with_capacity(raw.len());
        for ip in raw {
            if !dedup.contains(&ip) {
                dedup.push(ip);
            }
        }
        dedup
    }
}

/// Wrapper implementing `reqwest::dns::Resolve` over `Arc<EdgeDnsPool>` so async
/// cache fills safely retain an owned `Arc` with zero `unsafe` code.
#[derive(Clone)]
pub(crate) struct SharedEdgeDnsPool(pub(crate) Arc<EdgeDnsPool>);

impl Resolve for SharedEdgeDnsPool {
    fn resolve(&self, name: Name) -> Resolving {
        let pool = self.0.clone();
        let host = EdgeDnsPool::normalize_host(name.as_str());
        Box::pin(async move {
            let now = Instant::now();
            if let Ok(ip) = host.parse::<IpAddr>() {
                let iter: Addrs = Box::new(std::iter::once(SocketAddr::new(ip, 0)));
                return Ok(iter);
            }
            let ips = if let Some(cached) = pool.cached_ips(&host, now) {
                cached
            } else {
                let lookup_host = host.clone();
                let resolved = tokio::task::spawn_blocking(move || {
                    (lookup_host.as_str(), 0u16)
                        .to_socket_addrs()
                        .map(|iter| iter.map(|sa| sa.ip()).collect::<Vec<_>>())
                })
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
                let filtered = EdgeDnsPool::filter_resolved(&host, resolved);
                pool.store_cached_ips(host.clone(), filtered.clone(), Instant::now());
                filtered
            };
            let ordered = pool.select_ordered_ips(&host, &ips, Instant::now());
            let iter: Addrs = Box::new(ordered.into_iter());
            Ok(iter)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn round_robin_rotates_healthy_ips_and_preserves_dual_stack_ipv6_for_quark_hosts() {
        let pool = EdgeDnsPool::new();
        let ips = vec![
            IpAddr::V4(Ipv4Addr::new(111, 62, 115, 86)),
            IpAddr::V4(Ipv4Addr::new(111, 62, 115, 87)),
            IpAddr::V4(Ipv4Addr::new(111, 62, 115, 88)),
        ];
        let now = Instant::now();
        let first_a = pool.select_ordered_ips("dl-sz.drive.quark.cn", &ips, now)[0].ip();
        let first_b = pool.select_ordered_ips("dl-sz.drive.quark.cn", &ips, now)[0].ip();
        let first_c = pool.select_ordered_ips("dl-sz.drive.quark.cn", &ips, now)[0].ip();
        assert_ne!(first_a, first_b);
        assert_ne!(first_b, first_c);
        assert_ne!(first_a, first_c);

        let v6_a = IpAddr::V6("2409:8c54:1005:606:3::2a".parse::<Ipv6Addr>().unwrap());
        let v4_a = IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4));
        let mixed = vec![v6_a, v4_a, v4_a];
        let filtered = EdgeDnsPool::filter_resolved("pds-sz.pds.quark.cn", mixed);
        assert_eq!(filtered, vec![v6_a, v4_a], "dual-stack must preserve IPv6 + IPv4");

        // Interleaved dual-stack probes both IPv6 and IPv4 across consecutive selections.
        let pool2 = EdgeDnsPool::new();
        let first = pool2.select_ordered_ips("dl-c-sz-u.drive.quark.cn", &filtered, now)[0].ip();
        let second = pool2.select_ordered_ips("dl-c-sz-u.drive.quark.cn", &filtered, now)[0].ip();
        assert_ne!(first.is_ipv6(), second.is_ipv6());
    }

    #[test]
    fn ipv6_two_consecutive_errors_trigger_300s_ipv4_only_fallback() {
        let pool = EdgeDnsPool::new();
        let v6_a = IpAddr::V6("2409:8c54:1005:606:3::2a".parse::<Ipv6Addr>().unwrap());
        let v6_b = IpAddr::V6("2409:8c54:1005:606:3::29".parse::<Ipv6Addr>().unwrap());
        let v4_a = IpAddr::V4(Ipv4Addr::new(111, 62, 115, 86));
        let v4_b = IpAddr::V4(Ipv4Addr::new(111, 62, 115, 87));
        let ips = vec![v6_a, v6_b, v4_a, v4_b];

        pool.record_error("dl-c-sz-u.drive.quark.cn", v6_a);
        pool.record_error("dl-c-sz-u.drive.quark.cn", v6_b);

        let now = Instant::now();
        for _ in 0..6 {
            let ordered = pool.select_ordered_ips("dl-c-sz-u.drive.quark.cn", &ips, now);
            assert!(ordered[0].ip().is_ipv4(), "IPv4 must be prioritized during 300s IPv6 cooldown");
            assert!(ordered[1].ip().is_ipv4());
        }
        // After 300s cooldown expires, IPv6 becomes eligible again.
        let after = now + IPV6_COOLDOWN + Duration::from_secs(1);
        let recovered = pool.select_ordered_ips("dl-c-sz-u.drive.quark.cn", &ips, after);
        assert!(recovered.iter().take(2).any(|sa| sa.ip().is_ipv6()));
    }

    #[test]
    fn slow_ip_is_deprioritized_behind_fast_siblings_and_cooled_ip_goes_last() {
        let pool = EdgeDnsPool::new();
        let fast_a = IpAddr::V4(Ipv4Addr::new(111, 62, 115, 86));
        let fast_b = IpAddr::V4(Ipv4Addr::new(111, 62, 115, 87));
        let slow_c = IpAddr::V4(Ipv4Addr::new(111, 62, 115, 192));
        let bad_d = IpAddr::V4(Ipv4Addr::new(111, 62, 115, 193));
        let ips = vec![fast_a, fast_b, slow_c, bad_d];

        pool.record_sample("dl.pds.quark.cn", fast_a, 4 * 1024 * 1024, Duration::from_millis(650));
        pool.record_sample("dl.pds.quark.cn", fast_b, 4 * 1024 * 1024, Duration::from_millis(700));
        pool.record_sample("dl.pds.quark.cn", slow_c, 4 * 1024 * 1024, Duration::from_millis(2500));
        pool.record_error("dl.pds.quark.cn", bad_d);
        pool.record_error("dl.pds.quark.cn", bad_d);

        // Skip tick 0 (exploration tick) and verify subsequent selections prefer fast_a/fast_b.
        let now = Instant::now();
        let _explore = pool.select_ordered_ips("dl.pds.quark.cn", &ips, now);
        for _ in 0..8 {
            let ordered = pool.select_ordered_ips("dl.pds.quark.cn", &ips, now);
            assert_eq!(ordered.len(), 4);
            assert!(
                ordered[0].ip() == fast_a || ordered[0].ip() == fast_b,
                "expected fast edge IP first, got {:?}",
                ordered
            );
            assert_eq!(ordered[2].ip(), slow_c, "slow IP should follow fast siblings");
            assert_eq!(ordered[3].ip(), bad_d, "cooled IP must remain last as fallback");
        }
    }

    #[test]
    fn small_probes_and_loopback_do_not_pollute_scores() {
        let pool = EdgeDnsPool::new();
        let edge = IpAddr::V4(Ipv4Addr::new(111, 62, 115, 86));
        pool.record_sample("dl.drive.quark.cn", edge, 1, Duration::from_secs(5));
        pool.record_sample(
            "127.0.0.1",
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            1024 * 1024,
            Duration::from_secs(1),
        );
        let inner = pool.inner.lock().unwrap();
        assert!(inner.scores.is_empty());
    }
}
