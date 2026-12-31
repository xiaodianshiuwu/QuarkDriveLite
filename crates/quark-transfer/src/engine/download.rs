use crate::{
    manager::{
        cancellable, check, err, io_err, net_err, Result, RunTelemetry, ShareDownloadContext,
        Task, TransferManager, TransferRateLimiter,
    },
    protocol::{content_range, is_windows_reserved_name, safe_name},
};
use super::LiveProgress;
use futures_util::StreamExt;
use md5::{Digest, Md5};
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::json;
#[cfg(test)]
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ops::Range,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex, RwLock},
    time::{Duration, Instant},
};
use tokio::{
    fs::{self, OpenOptions},
    io::AsyncWriteExt,
    task::JoinSet,
};
#[cfg(test)]
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::sync::CancellationToken;
const PART: u64 = 1024 * 1024;
// 2 MiB write buffer cuts blocking pwrite syscalls 4x at 100+ MiB/s while staying memory-bounded.
const WRITE_BUF_CAP: usize = 2 * 1024 * 1024;
const HASH_BUF_CAP: usize = 4 * 1024 * 1024;
const CHECKPOINT_VERSION: u32 = 2;
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_PROBE_BUDGET: ProbeBudget = ProbeBudget {
    long_retry: false,
    total: Duration::from_secs(20),
    attempt: Duration::from_secs(7),
    refresh: Duration::from_secs(4),
};
// A shared link can take longer than a normal probe. Keep a single deadline
// and reserve most of it for the refreshed endpoint instead of three equal waits.
const SHARE_PROBE_BUDGET: ProbeBudget = ProbeBudget {
    long_retry: true,
    total: Duration::from_secs(20),
    attempt: Duration::from_secs(4),
    refresh: Duration::from_secs(4),
};
const SLOW_NODE_SWITCH_COOLDOWN: Duration = Duration::from_secs(20);
const AUTO_RAMP_INITIAL_PARALLEL: usize = 4;
const AUTO_RAMP_MIN_EXPAND_BPS: u64 = 10 * 1024 * 1024;
const GLOBAL_AUTO_SOCKET_BUDGET: usize = 24;
const GLOBAL_UNCAPPED_AUTO_SOCKET_BUDGET: usize = 48;
const GLOBAL_FAST_TRANSFER_AUTO_BUDGET: usize = 12;
const GLOBAL_PDS_AUTO_SOCKET_BUDGET: usize = 10;
const PDS_HARD_MAX_PARALLEL: usize = 16;
const UNCAPPED_48_GATE_BPS: u64 = 40 * 1024 * 1024;
const REGIME_RAMP_MIN_WINDOW: Duration = Duration::from_millis(2500);
const TAIL_HEDGE_MIN_ELAPSED: Duration = Duration::from_secs(6);
const TAIL_HEDGE_MAX_CHUNK_BYTES: u64 = 16 * PART;

/// Empirical 5-regime classifier derived from Quark CDN URL host and `token=` fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadRegime {
    /// `*.pds.quark.cn` / AliyunOSS origin: `8-16 MiB` sweet-spot chunks, `4-10` lanes
    /// (converged cap prevents 16w+ latency blowup).
    PdsOrigin,
    /// `*.drive.quark.cn` with `active_cap_kbps == 0 && nominal_kbps >= 51200 && tier != 9`:
    /// gigabit uncapped SVIP mode (`8 -> 16 -> 24 -> 32`, `48` only if `32w > 40 MiB/s` & `>=1.2x`).
    DriveUncapped,
    /// `*.drive.quark.cn` free fast-transfer (`dfi=479/480` or `tier=9` / `nom < 51200` with `cap=0`):
    /// empirically `3.1-4.5 MiB/s` near `nom=5120`; strictly capped at `6..=12` lanes (`8-16 MiB` chunks)
    /// and never ramped to 32-48 lanes (which triggers timeouts & Tier-3 throttling).
    DriveFastTransfer,
    /// `*.drive.quark.cn` with `active_cap_kbps > 0` (account-capped bucket, e.g. 7680 KiB/s):
    /// `4-10` lanes saturate ~98% of cap; high concurrency or hedging causes contention collapse.
    DriveCapped(u64),
    /// Loopback fixtures or non-Quark hosts: keep general conservative adaptive trial.
    Generic,
}

/// Inspect CDN host and `token=` query structure:
/// `token=<ver>-<uid>-<tier>-<flag>-<nominal_kbps>-<fid>-<active_cap_kbps>-0-0-0-<ts>-<sig>`.
pub(crate) fn inspect_download_regime(raw_url: &str) -> DownloadRegime {
    let Ok(url) = reqwest::Url::parse(raw_url) else {
        return DownloadRegime::Generic;
    };
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if host == "pds.quark.cn"
        || host.ends_with(".pds.quark.cn")
        || host.ends_with(".aliyuncs.com")
    {
        return DownloadRegime::PdsOrigin;
    }
    if host == "drive.quark.cn" || host.ends_with(".drive.quark.cn") {
        let mut dfi: Option<String> = None;
        let mut token_parsed: Option<(u64, u64, u64)> = None;
        for (k, v) in url.query_pairs() {
            if k == "token" {
                let parts: Vec<&str> = v.split('-').collect();
                if parts.len() >= 11 {
                    if let (Ok(tier), Ok(nominal_kbps), Ok(active_cap_kbps)) = (
                        parts[2].parse::<u64>(),
                        parts[4].parse::<u64>(),
                        parts[6].parse::<u64>(),
                    ) {
                        token_parsed = Some((tier, nominal_kbps, active_cap_kbps));
                    }
                }
            } else if k == "dfi" {
                dfi = Some(v.into_owned());
            }
        }
        let is_fast_dfi = matches!(dfi.as_deref(), Some("479" | "480"));
        if let Some((tier, nominal_kbps, active_cap_kbps)) = token_parsed {
            if active_cap_kbps > 0 {
                return DownloadRegime::DriveCapped(active_cap_kbps);
            }
            if !is_fast_dfi && tier != 9 && nominal_kbps >= 51_200 {
                return DownloadRegime::DriveUncapped;
            }
            return DownloadRegime::DriveFastTransfer;
        }
        if is_fast_dfi {
            return DownloadRegime::DriveFastTransfer;
        }
    }
    DownloadRegime::Generic
}

/// Regime-aware chunk sizing: strictly below the ~384 MiB CDN single-range cliff and tuned
/// per CDN regime (`PdsOrigin` jumps to 8 MiB at >=32 MiB for the OSS QoS half-step sweet spot).
fn choose_chunk_size_for_regime(
    total: u64,
    member_tier: &str,
    regime: DownloadRegime,
    tuning: &super::EngineTuning,
) -> u64 {
    match regime {
        DownloadRegime::DriveUncapped => {
            if total <= 8 * PART {
                PART
            } else if total <= 128 * PART {
                2 * PART
            } else if total <= 512 * PART {
                4 * PART
            } else if total <= 4096 * PART {
                8 * PART
            } else if total <= 20 * 1024 * PART {
                16 * PART
            } else {
                32 * PART
            }
        }
        DownloadRegime::DriveFastTransfer => {
            if total <= 16 * PART {
                2 * PART
            } else if total <= 128 * PART {
                4 * PART
            } else if total <= 1024 * PART {
                8 * PART
            } else {
                16 * PART
            }
        }
        DownloadRegime::PdsOrigin => {
            if total <= 16 * PART {
                2 * PART
            } else if total < 32 * PART {
                4 * PART
            } else if total <= 1024 * PART {
                8 * PART
            } else {
                16 * PART
            }
        }
        DownloadRegime::DriveCapped(_) => {
            let base = if total <= 32 * PART {
                PART
            } else if total <= 512 * PART {
                4 * PART
            } else {
                8 * PART
            };
            if member_tier.eq_ignore_ascii_case("NORMAL") {
                base.min(4 * PART)
            } else {
                base
            }
        }
        DownloadRegime::Generic => tuning.choose_chunk_size_for_tier(total, member_tier),
    }
}

/// Returns `(initial_parallel, max_parallel, use_regime_multiplicative_ramp)`.
fn regime_parallel_plan(
    settings: &serde_json::Value,
    total: u64,
    count: u64,
    active_downloads: usize,
    member_tier: &str,
    regime: DownloadRegime,
) -> (usize, usize, bool) {
    let part_cap = count.clamp(1, 64) as usize;
    let strategy = settings["downloadStrategy"].as_str().unwrap_or("auto");
    if strategy == "sequential" {
        return (1, 1, false);
    }
    if strategy == "parallel" {
        let manual = settings["downloadParallel"]
            .as_u64()
            .unwrap_or(16)
            .clamp(1, 64) as usize;
        let capped = match regime {
            DownloadRegime::PdsOrigin => manual.min(PDS_HARD_MAX_PARALLEL),
            DownloadRegime::DriveFastTransfer => manual.min(GLOBAL_FAST_TRANSFER_AUTO_BUDGET),
            _ => manual,
        };
        let p = capped.min(part_cap).max(1);
        return (p, p, false);
    }
    match regime {
        DownloadRegime::DriveUncapped => {
            let max_p = (GLOBAL_UNCAPPED_AUTO_SOCKET_BUDGET / active_downloads.max(1))
                .clamp(8, GLOBAL_UNCAPPED_AUTO_SOCKET_BUDGET)
                .min(part_cap)
                .max(1);
            let init_p = 8usize.min(max_p).max(1);
            let ramp = max_p > init_p && count >= 12;
            (init_p, max_p, ramp)
        }
        DownloadRegime::DriveFastTransfer => {
            let max_p = (GLOBAL_FAST_TRANSFER_AUTO_BUDGET / active_downloads.max(1))
                .clamp(4, GLOBAL_FAST_TRANSFER_AUTO_BUDGET)
                .min(part_cap)
                .max(1);
            let init_p = 6usize.min(max_p).max(1);
            let ramp = max_p > init_p && count >= 8;
            (init_p, max_p, ramp)
        }
        DownloadRegime::PdsOrigin => {
            let max_p = (GLOBAL_PDS_AUTO_SOCKET_BUDGET / active_downloads.max(1))
                .clamp(4, GLOBAL_PDS_AUTO_SOCKET_BUDGET)
                .min(part_cap)
                .max(1);
            let init_p = 4usize.min(max_p).max(1);
            let ramp = max_p > init_p && count >= 8;
            (init_p, max_p, ramp)
        }
        DownloadRegime::DriveCapped(cap_kbps) => {
            let budget = if cap_kbps >= 4096 { 10 } else { 6 };
            let max_p = (budget / active_downloads.max(1))
                .clamp(2, budget)
                .min(part_cap)
                .max(1);
            let init_p = (if cap_kbps >= 4096 { 6 } else { 4 }).min(max_p).max(1);
            let ramp = max_p > init_p && count >= 8;
            (init_p, max_p, ramp)
        }
        DownloadRegime::Generic => {
            let max_p = effective_max_parallel(settings, total, active_downloads, member_tier);
            (max_p, max_p, false)
        }
    }
}

/// Adaptive concurrency controller with gain-knee step-back:
/// - `DriveUncapped`: `8 -> 16 -> 24 -> 32`, stepping to `48` only if `32w >= 40 MiB/s` & `>= 1.2x` gain.
/// - `DriveFastTransfer`: `6 -> 8 -> 10 -> 12` (never 32-48).
/// - `PdsOrigin`: `4 -> 8 -> 10`.
/// - `DriveCapped`: `6 -> 8 -> 10` or `4 -> 6`.
struct RegimeRampState {
    regime: DownloadRegime,
    current: usize,
    prev_parallel: usize,
    max_parallel: usize,
    min_parallel: usize,
    prev_bps: u64,
    locked: bool,
    transition_parts: usize,
    window_parts: u32,
    window_start: Instant,
    window_start_bytes: u64,
}

impl RegimeRampState {
    fn new(
        regime: DownloadRegime,
        initial: usize,
        max_parallel: usize,
        min_parallel: usize,
        start_bytes: u64,
    ) -> Self {
        Self {
            regime,
            current: initial,
            prev_parallel: initial,
            max_parallel,
            min_parallel: min_parallel.min(initial).max(1),
            prev_bps: 0,
            locked: initial >= max_parallel,
            transition_parts: 0,
            window_parts: 0,
            window_start: Instant::now(),
            window_start_bytes: start_bytes,
        }
    }

    fn next_step(&self, window_bps: u64) -> Option<usize> {
        if self.current >= self.max_parallel {
            return None;
        }
        let next = match self.regime {
            DownloadRegime::DriveUncapped => {
                if self.current < 16 {
                    16
                } else if self.current < 24 {
                    24
                } else if self.current < 32 {
                    32
                } else if window_bps >= UNCAPPED_48_GATE_BPS
                    && (self.prev_bps == 0 || measured_gain(self.prev_bps, window_bps, 120))
                {
                    48
                } else {
                    return None;
                }
            }
            DownloadRegime::DriveFastTransfer | DownloadRegime::DriveCapped(_) => {
                self.current.saturating_add(2)
            }
            DownloadRegime::PdsOrigin => {
                if self.current < 8 {
                    8
                } else {
                    self.current.saturating_add(2)
                }
            }
            DownloadRegime::Generic => self.current.saturating_add(2),
        };
        let clamped = next.min(self.max_parallel);
        (clamped > self.current).then_some(clamped)
    }

    fn on_retry_or_congestion(&mut self) -> usize {
        if self.current > self.min_parallel {
            self.current = (self.current / 2).max(self.min_parallel);
        }
        self.locked = true;
        self.current
    }

    /// Evaluate a clean part completion; returns `Some(new_parallel)` if concurrency changed.
    fn on_clean_part(
        &mut self,
        now_bytes: u64,
        elapsed: Duration,
        remaining_parts: u64,
        min_window: Duration,
    ) -> Option<usize> {
        if self.locked {
            return None;
        }
        if self.transition_parts > 0 {
            self.transition_parts -= 1;
            if self.transition_parts == 0 {
                self.window_start = Instant::now();
                self.window_start_bytes = now_bytes;
                self.window_parts = 0;
            }
            return None;
        }
        self.window_parts = self.window_parts.saturating_add(1);
        let min_parts = (self.current / 2).clamp(4, 8) as u32;
        if self.window_parts < min_parts || elapsed < min_window {
            return None;
        }
        let delta = now_bytes.saturating_sub(self.window_start_bytes);
        let window_bps = ramp_rate(delta, elapsed);
        self.window_parts = 0;
        self.window_start = Instant::now();
        self.window_start_bytes = now_bytes;
        if window_bps == 0 {
            self.locked = true;
            return None;
        }
        let next_opt = self.next_step(window_bps);
        if self.prev_bps == 0 {
            if let Some(next_p) = next_opt {
                if remaining_parts >= (next_p as u64).max(4) {
                    self.prev_parallel = self.current;
                    self.prev_bps = window_bps;
                    self.current = next_p;
                    self.transition_parts = self.prev_parallel.min(4);
                    return Some(self.current);
                }
            }
            self.locked = true;
            return None;
        }
        if measured_gain(self.prev_bps, window_bps, 112) {
            if let Some(next_p) = next_opt {
                if remaining_parts >= (next_p as u64).max(4) {
                    self.prev_parallel = self.current;
                    self.prev_bps = window_bps;
                    self.current = next_p;
                    self.transition_parts = self.prev_parallel.min(4);
                    return Some(self.current);
                }
            }
            self.locked = true;
            return None;
        }
        if !measured_gain(self.prev_bps, window_bps, 105) {
            // Congestion knee or plateau reached: step back to the previous winning level.
            let back = self.prev_parallel.max(self.min_parallel);
            self.locked = true;
            if back != self.current {
                self.current = back;
                return Some(self.current);
            }
            return None;
        }
        // Modest 5%-12% gain: keep the current level and lock without pushing further.
        self.locked = true;
        None
    }
}

type PartWorkerOutcome = (u64, Result<(u64, DonePart, u32)>, Duration);
type HedgeWorkerOutcome = (u64, Result<(Vec<u8>, DonePart)>);

struct InFlightPart {
    started_at: Instant,
    cancel: CancellationToken,
}

fn median_duration(samples: &VecDeque<Duration>) -> Option<Duration> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted: Vec<Duration> = samples.iter().copied().collect();
    sorted.sort_unstable();
    Some(sorted[sorted.len() / 2])
}

fn pick_tail_hedge_candidate(
    in_flight: &HashMap<u64, InFlightPart>,
    hedged_parts: &HashSet<u64>,
    p50: Duration,
    min_elapsed: Duration,
    now: Instant,
) -> Option<u64> {
    let threshold = min_elapsed.max(p50.saturating_mul(5) / 2);
    in_flight
        .iter()
        .filter(|(idx, _)| !hedged_parts.contains(*idx))
        .filter_map(|(&idx, part)| {
            let elapsed = now.saturating_duration_since(part.started_at);
            (elapsed >= threshold).then_some((idx, elapsed))
        })
        .max_by_key(|(_, elapsed)| *elapsed)
        .map(|(idx, _)| idx)
}

fn compact_trial_parts(baseline: usize, trial: usize) -> u64 {
    // Drain the old requests at each change, measure both worker counts,
    // and leave two parts to benefit from a confirmed gain.
    (baseline.saturating_sub(1) + trial + trial.saturating_sub(1) + baseline + 2) as u64
}

fn measured_gain(baseline: u64, candidate: u64, percent: u64) -> bool {
    baseline > 0 && u128::from(candidate) * 100 >= u128::from(baseline) * u128::from(percent)
}

// Sample bytes received on the wire, not parts completing in a scheduler burst.
// A slow-link trial spans two waves. A burst in just one must not pay for the other.
fn ramp_rate(bytes: u64, elapsed: Duration) -> u64 {
    let rate = u128::from(bytes) * 1_000_000 / elapsed.as_micros().max(1);
    rate.min(u128::from(u64::MAX)) as u64
}

fn sustained_rate(bytes: u64, elapsed: Duration, midpoint: Option<(u64, Duration)>) -> u64 {
    let Some((first_bytes, first_time)) = midpoint else {
        return ramp_rate(bytes, elapsed);
    };
    if first_time.is_zero() || elapsed <= first_time {
        return 0;
    }
    ramp_rate(first_bytes, first_time)
        .min(ramp_rate(bytes.saturating_sub(first_bytes), elapsed - first_time))
}

fn cdn_host_class(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("");
    if host.is_empty() {
        return "other".into();
    }
    if host == "quark.cn" || host.ends_with(".quark.cn") {
        if let Some(prefix) = host.split('.').next() {
            let clean: String = prefix
                .chars()
                .take(20)
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            if clean.starts_with("dl-") && clean.len() >= 4 {
                return clean;
            }
        }
        return "quark-cdn".into();
    }
    if host.ends_with(".aliyuncs.com") {
        return "aliyun-oss".into();
    }
    if host.ends_with(".uc.cn") {
        return "uc-cdn".into();
    }
    if host == "127.0.0.1" || host == "localhost" {
        return "loopback".into();
    }
    "other".into()
}

fn cdn_cache_status(headers: &reqwest::header::HeaderMap) -> Option<&'static str> {
    for key in ["x-cache", "x-cache-status", "cf-cache-status"] {
        if let Some(val) = headers.get(key).and_then(|v| v.to_str().ok()) {
            let up = val.to_ascii_uppercase();
            for tok in ["HIT", "MISS", "BYPASS"] {
                if up
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|w| w == tok)
                {
                    return Some(tok);
                }
            }
        }
    }
    None
}

#[cfg(test)]
fn choose_chunk_size(total: u64) -> u64 {
    super::EngineTuning::default().choose_chunk_size(total)
}

struct DownloadLinkMeta {
    url: String,
    name: Option<String>,
    size: Option<u64>,
    md5: Option<String>,
    sha1: Option<String>,
    sha256: Option<String>,
}

struct RetryWindow {
    timestamps: VecDeque<Instant>,
    window: Duration,
    threshold: usize,
    cumulative_stalls: u32,
}

impl RetryWindow {
    fn new(window: Duration, threshold: usize) -> Self {
        Self {
            timestamps: VecDeque::new(),
            window,
            threshold: threshold.max(1),
            cumulative_stalls: 0,
        }
    }
    #[cfg(test)]
    fn record_and_should_switch(&mut self, now: Instant) -> bool {
        self.record_code_and_should_switch(now, "")
    }
    fn record_code_and_should_switch(&mut self, now: Instant, code: &str) -> bool {
        while let Some(&front) = self.timestamps.front() {
            if now.saturating_duration_since(front) > self.window {
                self.timestamps.pop_front();
            } else {
                break;
            }
        }
        self.timestamps.push_back(now);
        let stall_trigger = if code == "STALL_TIMEOUT" {
            self.cumulative_stalls = self.cumulative_stalls.saturating_add(1);
            self.cumulative_stalls.is_multiple_of(3)
        } else {
            false
        };
        if self.timestamps.len() >= self.threshold || stall_trigger {
            self.timestamps.clear();
            true
        } else {
            false
        }
    }
}

/// Zero-dependency CRC-64/ECMA-182 (AliyunOSS `x-oss-hash-crc64ecma` / Go `crc64.ECMA` variant:
/// reflected polynomial `0xC96C5795D7870F42`, init `0xFFFF_FFFF_FFFF_FFFF`, xorout `0xFFFF_FFFF_FFFF_FFFF`).
struct Crc64Ecma {
    state: u64,
}

impl Crc64Ecma {
    const POLY: u64 = 0xC96C_5795_D787_0F42;

    const fn make_table() -> [u64; 256] {
        let mut table = [0u64; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut crc = i as u64;
            let mut j = 0;
            while j < 8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ Self::POLY;
                } else {
                    crc >>= 1;
                }
                j += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    }

    const TABLE: [u64; 256] = Self::make_table();

    fn new() -> Self {
        Self { state: !0u64 }
    }

    fn update(&mut self, data: &[u8]) {
        let mut crc = self.state;
        for &b in data {
            crc = Self::TABLE[((crc ^ u64::from(b)) & 0xff) as usize] ^ (crc >> 8);
        }
        self.state = crc;
    }

    fn finalize(self) -> u64 {
        !self.state
    }
}

fn parse_oss_crc64_header(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get("x-oss-hash-crc64ecma")?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

/// Best-effort physical preallocation for large temp files to avoid fragmentation under high
/// random-offset multipart write concurrency. Silently ignores unsupported filesystems.
fn preallocate_file_sync(file: &std::fs::File, total: u64) {
    if total < 4 * PART {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        if let Ok(len) = i64::try_from(total) {
            let mut store = libc::fstore_t {
                fst_flags: libc::F_ALLOCATECONTIG,
                fst_posmode: libc::F_PEOFPOSMODE,
                fst_offset: 0,
                fst_length: len,
                fst_bytesalloc: 0,
            };
            // SAFETY: valid open file descriptor and aligned `fstore_t` struct.
            let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut store) };
            if rc != 0 {
                store.fst_flags = libc::F_ALLOCATEALL;
                unsafe {
                    libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut store);
                }
            }
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::io::AsRawFd;
        if let Ok(len) = libc::off_t::try_from(total) {
            // SAFETY: valid open file descriptor; returns error code directly without setting errno.
            unsafe {
                let _ = libc::posix_fallocate(file.as_raw_fd(), 0, len);
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = file;
    }
}

/// Background ordered watermark hasher: hashes contiguous completed `[0..watermark)` ranges
/// straight out of the hot OS page cache while later parts are still downloading, eliminating
/// the multi-ten-second post-download full-disk rescan on gigabit transfers.
type WatermarkDigest = (String, String, String, u64);

struct WatermarkState {
    watermark: u64,
    closed: bool,
}

struct WatermarkHasher {
    state: Arc<(Mutex<WatermarkState>, std::sync::Condvar)>,
    handle: Option<tokio::task::JoinHandle<Result<WatermarkDigest>>>,
    next_offset: u64,
    total: u64,
}

impl Drop for WatermarkHasher {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.0.lock() {
            guard.closed = true;
            self.state.1.notify_all();
        }
    }
}

impl WatermarkHasher {
    fn spawn(
        temp: &Path,
        total: u64,
        need_md5: bool,
        need_sha1: bool,
        need_sha256: bool,
        need_crc64: bool,
        token: CancellationToken,
    ) -> Option<Self> {
        if total == 0 || (!need_md5 && !need_sha1 && !need_sha256 && !need_crc64) {
            return None;
        }
        let path = fs_path(temp);
        let state = Arc::new((
            Mutex::new(WatermarkState {
                watermark: 0,
                closed: false,
            }),
            std::sync::Condvar::new(),
        ));
        let worker_state = state.clone();
        let handle = tokio::task::spawn_blocking(move || -> Result<(String, String, String, u64)> {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(&path).map_err(io_err)?;
            let mut md5 = need_md5.then(Md5::new);
            let mut sha1 = need_sha1.then(|| digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY));
            let mut sha256 = need_sha256.then(|| digest::Context::new(&digest::SHA256));
            let mut crc64 = need_crc64.then(Crc64Ecma::new);
            let active_crypto = (need_md5 as u8) + (need_sha1 as u8) + (need_sha256 as u8);
            let mut buf = vec![0u8; HASH_BUF_CAP];
            let mut cursor = 0u64;
            loop {
                let target = {
                    let mut guard = worker_state.0.lock().unwrap();
                    loop {
                        check(&token)?;
                        if guard.watermark > cursor {
                            break guard.watermark;
                        }
                        if guard.closed {
                            break cursor;
                        }
                        let (g, _) = worker_state
                            .1
                            .wait_timeout(guard, Duration::from_millis(200))
                            .unwrap();
                        guard = g;
                    }
                };
                if target == cursor {
                    break;
                }
                check(&token)?;
                if target < cursor || target > total {
                    return Err(err("CONTENT_MISMATCH", "水位线哈希偏移不连续"));
                }
                file.seek(SeekFrom::Start(cursor)).map_err(io_err)?;
                let mut left = target - cursor;
                while left > 0 {
                    check(&token)?;
                    let cap = (left as usize).min(buf.len());
                    let n = file.read(&mut buf[..cap]).map_err(io_err)?;
                    if n == 0 {
                        return Err(err("CONTENT_MISMATCH", "水位线哈希读取临时文件提前结束"));
                    }
                    let slice = &buf[..n];
                    if active_crypto >= 2 && n >= 256 * 1024 {
                        std::thread::scope(|s| -> Result<()> {
                            let h1 = md5.as_mut().map(|h| s.spawn(move || h.update(slice)));
                            let h2 = sha1.as_mut().map(|h| s.spawn(move || h.update(slice)));
                            if let Some(h) = sha256.as_mut() {
                                h.update(slice);
                            }
                            if let Some(c) = crc64.as_mut() {
                                c.update(slice);
                            }
                            let first = h1.map(|j| j.join());
                            let second = h2.map(|j| j.join());
                            if first.is_some_and(|v| v.is_err())
                                || second.is_some_and(|v| v.is_err())
                            {
                                return Err(err("LOCAL_IO", "水位线摘要计算中断"));
                            }
                            Ok(())
                        })?;
                    } else {
                        if let Some(h) = md5.as_mut() {
                            h.update(slice);
                        }
                        if let Some(h) = sha1.as_mut() {
                            h.update(slice);
                        }
                        if let Some(h) = sha256.as_mut() {
                            h.update(slice);
                        }
                        if let Some(c) = crc64.as_mut() {
                            c.update(slice);
                        }
                    }
                    left -= n as u64;
                }
                cursor = target;
            }
            if cursor != total {
                return Err(err("CONTENT_MISMATCH", "水位线哈希未覆盖完整文件"));
            }
            Ok((
                md5.map(|h| format!("{:x}", h.finalize())).unwrap_or_default(),
                sha1.map(|h| hex::encode(h.finish().as_ref())).unwrap_or_default(),
                sha256.map(|h| hex::encode(h.finish().as_ref())).unwrap_or_default(),
                crc64.map(Crc64Ecma::finalize).unwrap_or(0),
            ))
        });
        Some(Self {
            state,
            handle: Some(handle),
            next_offset: 0,
            total,
        })
    }

    fn advance(&mut self, range: Range<u64>) {
        if range.start != self.next_offset || range.end <= range.start || range.end > self.total {
            return;
        }
        self.next_offset = range.end;
        let mut guard = self.state.0.lock().unwrap();
        if range.end > guard.watermark {
            guard.watermark = range.end;
            self.state.1.notify_one();
        }
    }

    async fn finish(mut self) -> Result<Option<(String, String, String, u64)>> {
        {
            let mut guard = self.state.0.lock().unwrap();
            guard.closed = true;
            self.state.1.notify_all();
        }
        let Some(handle) = self.handle.take() else {
            return Ok(None);
        };
        let res = handle
            .await
            .map_err(|_| err("LOCAL_IO", "水位线校验任务异常退出"))??;
        if self.next_offset != self.total {
            return Err(err("CONTENT_MISMATCH", "水位线哈希未覆盖完整文件"));
        }
        Ok(Some(res))
    }
}

const PROACTIVE_URL_REFRESH_LEAD_SECS: u64 = 1800;
const PROACTIVE_URL_REFRESH_MIN_LEAD_SECS: u64 = 30;
const PROACTIVE_URL_REFRESH_DISABLE_TTL_SECS: u64 = 60;
const PROACTIVE_URL_REFRESH_COOLDOWN: Duration = Duration::from_secs(60);
const MIN_VALID_UNIX_EXPIRY_SECS: u64 = 1_600_000_000;
const MAX_VALID_UNIX_EXPIRY_SECS: u64 = 10_000_000_000;

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn parse_expiry_timestamp(raw: &str) -> Option<u64> {
    let first = raw.trim().split('-').next()?;
    let exp = first.parse::<u64>().ok()?;
    (exp > MIN_VALID_UNIX_EXPIRY_SECS && exp < MAX_VALID_UNIX_EXPIRY_SECS).then_some(exp)
}

/// Extract the earliest valid Unix expiry timestamp from a signed CDN URL's
/// `auth_key` or `Expires` query parameters.
fn url_expiry_secs(url: &reqwest::Url) -> Option<u64> {
    let mut earliest: Option<u64> = None;
    for (k, v) in url.query_pairs() {
        if k.eq_ignore_ascii_case("auth_key") || k.eq_ignore_ascii_case("expires") {
            if let Some(exp) = parse_expiry_timestamp(&v) {
                earliest = Some(earliest.map_or(exp, |cur| cur.min(exp)));
            }
        }
    }
    earliest
}

/// Compute the effective proactive refresh lead window for a newly minted or refreshed URL.
/// Normal long-lived links (> 30m TTL) keep the 30-minute lead; shorter-TTL links scale down
/// to `(ttl / 3).clamp(30, 1800)`; ultra-short TTLs or clock-skewed links (`ttl <= 60s`) disable
/// proactive refresh altogether and rely on reactive HTTP 403 refresh to avoid per-chunk API storms.
fn compute_proactive_lead_secs(url: &reqwest::Url, now_secs: u64) -> Option<u64> {
    let exp = url_expiry_secs(url)?;
    let ttl = exp.saturating_sub(now_secs);
    if ttl <= PROACTIVE_URL_REFRESH_DISABLE_TTL_SECS {
        return None;
    }
    if ttl <= PROACTIVE_URL_REFRESH_LEAD_SECS {
        Some((ttl / 3).clamp(PROACTIVE_URL_REFRESH_MIN_LEAD_SECS, PROACTIVE_URL_REFRESH_LEAD_SECS))
    } else {
        Some(PROACTIVE_URL_REFRESH_LEAD_SECS)
    }
}

fn compute_proactive_lead_secs_str(raw: &str, now_secs: u64) -> Option<u64> {
    let url = reqwest::Url::parse(raw).ok()?;
    compute_proactive_lead_secs(&url, now_secs)
}

fn is_short_ttl_url_str(raw: &str, now_secs: u64) -> bool {
    reqwest::Url::parse(raw)
        .ok()
        .and_then(|u| url_expiry_secs(&u))
        .is_some_and(|exp| exp.saturating_sub(now_secs) <= PROACTIVE_URL_REFRESH_LEAD_SECS)
}

fn url_near_expiry_with_lead(url: &reqwest::Url, now_secs: u64, lead_secs: u64) -> bool {
    url_expiry_secs(url).is_some_and(|exp| now_secs.saturating_add(lead_secs) >= exp)
}

fn url_str_near_expiry_with_lead(raw: &str, now_secs: u64, lead_secs: u64) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    url_near_expiry_with_lead(&url, now_secs, lead_secs)
}

/// Returns true when a signed CDN URL's `auth_key` or `Expires` timestamp is within 30 minutes
/// of expiring, matching official Quark Desktop proactive refresh (`01_download_engine.js`).
#[cfg(test)]
fn url_near_expiry(url: &reqwest::Url, now_secs: u64) -> bool {
    url_near_expiry_with_lead(url, now_secs, PROACTIVE_URL_REFRESH_LEAD_SECS)
}

fn should_single_proactively_refresh(
    raw_url: &str,
    proactive_lead_secs: Option<u64>,
    last_proactive_refresh: Option<Instant>,
    now_secs: u64,
    now_inst: Instant,
) -> bool {
    let Some(lead_secs) = proactive_lead_secs else {
        return false;
    };
    if !url_str_near_expiry_with_lead(raw_url, now_secs, lead_secs) {
        return false;
    }
    !last_proactive_refresh
        .is_some_and(|at| now_inst.saturating_duration_since(at) < PROACTIVE_URL_REFRESH_COOLDOWN)
}

async fn flush_session_before_link_refresh(
    m: &TransferManager,
    url: &str,
    token: &CancellationToken,
) {
    if cfg!(test)
        && reqwest::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h == "127.0.0.1" || h == "localhost"))
            .unwrap_or(false)
    {
        return;
    }
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        cancellable(token, m.inner.core.flush_session_keepalive()),
    )
    .await;
}

/// Fetch `fs.info` bound to the expected session generation to prevent cross-account races.
async fn fetch_file_info_in_session(
    m: &TransferManager,
    fid: &str,
    generation: u64,
    token: &CancellationToken,
) -> Result<serde_json::Value> {
    let info = cancellable(
        token,
        m.inner.core.call(
            "fs.info",
            json!({ "fid": fid, "_expectedSessionGeneration": generation }),
        ),
    )
    .await?;
    m.inner.core.ensure_session(generation)?;
    Ok(info)
}

struct SharedLink {
    task_id: Option<String>,
    state: RwLock<(String, u64)>,
    refresh_lock: tokio::sync::Mutex<()>,
    last_switch_at: Mutex<Option<Instant>>,
    last_flush_at: tokio::sync::Mutex<Option<Instant>>,
    last_proactive_refresh: Mutex<Option<Instant>>,
    proactive_lead_secs: std::sync::atomic::AtomicU64,
    fast: std::sync::atomic::AtomicBool,
    fast_cfg: Option<u64>,
    allow_http80: std::sync::atomic::AtomicBool,
}
impl SharedLink {
    #[cfg(test)]
    fn new(url: String) -> Self {
        Self::new_inner(url, None, false, None, false)
    }
    #[cfg(test)]
    fn new_at(url: String, now_secs: u64, now_inst: Instant) -> Self {
        Self::new_inner_at(url, None, false, None, false, now_secs, now_inst)
    }
    fn for_task_ex(
        url: String,
        id: &str,
        fast: bool,
        fast_cfg: Option<u64>,
        allow_http80: bool,
    ) -> Self {
        Self::new_inner(url, Some(id.to_owned()), fast, fast_cfg, allow_http80)
    }
    fn new_inner(
        url: String,
        task_id: Option<String>,
        fast: bool,
        fast_cfg: Option<u64>,
        allow_http80: bool,
    ) -> Self {
        Self::new_inner_at(
            url,
            task_id,
            fast,
            fast_cfg,
            allow_http80,
            unix_now_secs(),
            Instant::now(),
        )
    }
    fn new_inner_at(
        url: String,
        task_id: Option<String>,
        fast: bool,
        fast_cfg: Option<u64>,
        allow_http80: bool,
        now_secs: u64,
        now_inst: Instant,
    ) -> Self {
        let lead = compute_proactive_lead_secs_str(&url, now_secs).unwrap_or(0);
        let initial_cooldown = is_short_ttl_url_str(&url, now_secs).then_some(now_inst);
        Self {
            task_id,
            state: RwLock::new((url, 0)),
            refresh_lock: tokio::sync::Mutex::new(()),
            last_switch_at: Mutex::new(None),
            last_flush_at: tokio::sync::Mutex::new(None),
            last_proactive_refresh: Mutex::new(initial_cooldown),
            proactive_lead_secs: std::sync::atomic::AtomicU64::new(lead),
            fast: std::sync::atomic::AtomicBool::new(fast),
            fast_cfg,
            allow_http80: std::sync::atomic::AtomicBool::new(allow_http80),
        }
    }
    async fn maybe_flush_session_with<F, Fut>(&self, token: &CancellationToken, flush: F)
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let mut last = self.last_flush_at.lock().await;
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(15)) {
            return;
        }
        flush().await;
        if !token.is_cancelled() {
            *last = Some(Instant::now());
        }
    }
    async fn maybe_flush_session(&self, m: &TransferManager, url: &str, token: &CancellationToken) {
        self.maybe_flush_session_with(token, || flush_session_before_link_refresh(m, url, token))
            .await;
    }
    fn needs_proactive_refresh(&self, url: &str, now_secs: u64, now_inst: Instant) -> bool {
        let lead = self.proactive_lead_secs.load(Ordering::Relaxed);
        if lead == 0 {
            return false;
        }
        if !url_str_near_expiry_with_lead(url, now_secs, lead) {
            return false;
        }
        let last = self
            .last_proactive_refresh
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !last.is_some_and(|at| now_inst.saturating_duration_since(at) < PROACTIVE_URL_REFRESH_COOLDOWN)
    }
    fn record_url_locked(
        &self,
        fresh: String,
        now_secs: u64,
        now_inst: Instant,
        proactive: bool,
    ) -> u64 {
        let lead = compute_proactive_lead_secs_str(&fresh, now_secs).unwrap_or(0);
        self.proactive_lead_secs.store(lead, Ordering::Relaxed);
        if proactive || is_short_ttl_url_str(&fresh, now_secs) {
            *self
                .last_proactive_refresh
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now_inst);
        }
        let mut cur = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cur.0 = fresh;
        cur.1 = cur.1.wrapping_add(1);
        cur.1
    }
    fn is_fast(&self) -> bool {
        self.fast.load(Ordering::SeqCst)
    }
    fn allow_http80(&self) -> bool {
        self.allow_http80.load(Ordering::Relaxed)
    }
    fn trip_http80_to_https(&self) -> bool {
        self.allow_http80.swap(false, Ordering::SeqCst)
    }
    fn current(&self) -> (String, u64) {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    fn share_ctx(&self, m: &TransferManager) -> Option<ShareDownloadContext> {
        self.task_id
            .as_deref()
            .and_then(|id| m.task(id).ok())
            .and_then(|t| t.share_context)
    }
    async fn refresh_fast_link(
        &self,
        m: &TransferManager,
        fid: &str,
        token: &CancellationToken,
        tel: Option<&RunTelemetry>,
    ) -> Result<String> {
        let (Some(generation), Some(id)) = (self.fast_cfg, self.task_id.as_deref()) else {
            self.fast.store(false, Ordering::SeqCst);
            return Err(err("FAST_CHANNEL_LOST", "快传配置不可用，切换普通通道"));
        };
        match m.inner.engine.fast_transfer.mint_fast_download_link(m, id, generation, fid, token)
            .await
        {
            super::fast_transfer::FastOutcome::Ready(fl) => Ok(fl.url),
            super::fast_transfer::FastOutcome::Fallback(reason) => {
                self.fast.store(false, Ordering::SeqCst);
                if let Some(t) = tel {
                    t.set_download_channel("standard");
                    t.set_fallback_reason(reason);
                }
                if let Some(tid) = self.task_id.as_deref() {
                    m.set_task_channel(tid, Some("standard"), Some(reason));
                }
                Err(err("FAST_CHANNEL_LOST", "快传链路刷新失败，切换普通通道"))
            }
        }
    }
    async fn fetch_refreshed_url(
        &self,
        m: &TransferManager,
        fid: &str,
        token: &CancellationToken,
        tel: Option<&RunTelemetry>,
    ) -> Result<String> {
        if self.is_fast() {
            self.refresh_fast_link(m, fid, token, tel).await
        } else {
            let share_ctx = self.share_ctx(m);
            Ok(get_link_meta_with_switch(
                m,
                self.task_id.as_deref(),
                fid,
                share_ctx.as_ref(),
                None,
                token,
            )
            .await?
            .url)
        }
    }
    async fn refresh_if_near_expiry_with<F, Fut>(
        &self,
        seen_gen: u64,
        now_secs: u64,
        now_inst: Instant,
        tel: Option<&RunTelemetry>,
        fetch: F,
    ) -> Result<(String, u64)>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<String>>,
    {
        {
            let (cur_url, cur_gen) = self.current();
            if cur_gen != seen_gen || !self.needs_proactive_refresh(&cur_url, now_secs, now_inst) {
                return Ok((cur_url, cur_gen));
            }
        }
        let _guard = self.refresh_lock.lock().await;
        {
            let cur = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cur.1 != seen_gen || !self.needs_proactive_refresh(&cur.0, now_secs, now_inst) {
                return Ok(cur.clone());
            }
        }
        let fresh = match fetch().await {
            Ok(url) => url,
            Err(e) => {
                // Stamp cooldown before releasing `refresh_lock` so transient refresh errors
                // cannot cause per-chunk retry storms; reactive 403 (`refresh_if_stale`) bypasses cooldown.
                *self
                    .last_proactive_refresh
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now_inst);
                return Err(e);
            }
        };
        if let Some(tel) = tel {
            tel.inc_link_refresh();
        }
        let new_gen = self.record_url_locked(fresh.clone(), now_secs, now_inst, true);
        Ok((fresh, new_gen))
    }
    async fn refresh_if_near_expiry(
        &self,
        seen_gen: u64,
        m: &TransferManager,
        fid: &str,
        token: &CancellationToken,
        tel: Option<&RunTelemetry>,
    ) -> Result<(String, u64)> {
        self.refresh_if_near_expiry_with(
            seen_gen,
            unix_now_secs(),
            Instant::now(),
            tel,
            || self.fetch_refreshed_url(m, fid, token, tel),
        )
        .await
    }
    async fn refresh_if_stale(
        &self,
        seen_gen: u64,
        m: &TransferManager,
        fid: &str,
        token: &CancellationToken,
        tel: Option<&RunTelemetry>,
    ) -> Result<String> {
        let _guard = self.refresh_lock.lock().await;
        {
            let cur = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cur.1 != seen_gen {
                return Ok(cur.0.clone());
            }
        }
        let fresh = self.fetch_refreshed_url(m, fid, token, tel).await?;
        if let Some(tel) = tel {
            tel.inc_link_refresh();
        }
        self.record_url_locked(fresh.clone(), unix_now_secs(), Instant::now(), false);
        Ok(fresh)
    }
    /// Best-effort slow/stalled CDN node switch using official `old_dl_url` + `dns_sw` hint.
    async fn refresh_for_slow_node(
        &self,
        seen_gen: u64,
        m: &TransferManager,
        fid: &str,
        token: &CancellationToken,
        tel: Option<&RunTelemetry>,
    ) -> Result<()> {
        let _guard = self.refresh_lock.lock().await;
        let prev_url = {
            let cur = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cur.1 != seen_gen {
                return Ok(());
            }
            cur.0.clone()
        };
        {
            let last = self
                .last_switch_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if last.is_some_and(|at| at.elapsed() < SLOW_NODE_SWITCH_COOLDOWN) {
                return Ok(());
            }
        }
        let prev_regime = inspect_download_regime(&prev_url);
        if prev_regime == DownloadRegime::PdsOrigin {
            // Empirical protection: passing `old_dl_url` on `pds.quark.cn` switches `abt` and
            // demotes fast AliyunOSS origin downloads onto throttled `drive.quark.cn` edges.
            // EdgeDnsPool already penalized the slow/failing IP and rotates to sibling IPs.
            *self
                .last_switch_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
            return Ok(());
        }
        let fresh_opt = if self.is_fast() {
            match self.refresh_fast_link(m, fid, token, tel).await {
                Ok(u) => Some(u),
                Err(e) if e.code == "FAST_CHANNEL_LOST" => return Err(e),
                Err(_) => None,
            }
        } else {
            let share_ctx = self.share_ctx(m);
            get_link_meta_with_switch(
                m,
                self.task_id.as_deref(),
                fid,
                share_ctx.as_ref(),
                Some(&prev_url),
                token,
            )
            .await
            .ok()
            .map(|meta| meta.url)
        };
        if let Some(fresh) = fresh_opt {
            if prev_regime == DownloadRegime::DriveUncapped
                && matches!(inspect_download_regime(&fresh), DownloadRegime::DriveCapped(_))
            {
                // Do not downgrade an uncapped CDN route into an account-capped bucket during
                // a transient stall; let EdgeDnsPool rotate healthy edge IPs instead.
                *self
                    .last_switch_at
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
                return Ok(());
            }
            *self
                .last_switch_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
            if let Some(tel) = tel {
                tel.inc_link_refresh();
                let old_host = reqwest::Url::parse(&prev_url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned));
                let new_host = reqwest::Url::parse(&fresh)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned));
                if old_host.is_some() && new_host.is_some() && old_host != new_host {
                    tel.inc_cdn_node_switch();
                }
            }
            self.record_url_locked(fresh, unix_now_secs(), Instant::now(), false);
        }
        Ok(())
    }
}

fn valid_chunk_size(size: u64) -> bool {
    (PART..=128 * PART).contains(&size) && size.is_multiple_of(PART)
}

/// Fast-channel download plan: only tiny files (`<= ft_single_max_mib`, default 8 MiB) use
/// a single stream; larger files use `DriveFastTransfer` chunks (`4-16 MiB`, well below the
/// 384 MiB cliff) and safe concurrency (`<= ft_max_lanes`, default 12) so free fast-transfer
/// never triggers Tier-3 throttling.
fn fast_plan(total: u64, tuning: &super::EngineTuning) -> (bool, u64, usize) {
    let single_max = tuning.ft_single_max_mib.clamp(1, 32) * PART;
    if total <= single_max {
        return (true, PART, 1);
    }
    let chunk = choose_chunk_size_for_regime(total, "", DownloadRegime::DriveFastTransfer, tuning)
        .min(tuning.ft_chunk_mib.clamp(1, 64) * PART)
        .max(PART);
    let max_lanes = tuning.ft_max_lanes.clamp(1, 32);
    let lanes = (total.div_ceil(chunk) as usize).clamp(1, max_lanes);
    (false, chunk, lanes)
}

/// Convert long absolute Windows paths to extended-length `\\?\` paths to avoid MAX_PATH (260) errno 3.
pub(crate) fn fs_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if raw.len() >= 240 && !raw.starts_with(r"\\?\") {
            let norm = raw.replace('/', r"\");
            if let Some(unc) = norm.strip_prefix(r"\\") {
                return PathBuf::from(format!(r"\\?\UNC\{unc}"));
            }
            if norm.as_bytes().get(1) == Some(&b':') {
                return PathBuf::from(format!(r"\\?\{norm}"));
            }
        }
    }
    path.to_path_buf()
}

/// TOCTOU-free temp file opener: always sets Unix `O_NOFOLLOW` + `0o600` and verifies regular file on the FD.
fn open_owned_temp_sync(
    path: &Path,
    read: bool,
    write: bool,
    create: bool,
    truncate: bool,
) -> Result<std::fs::File> {
    let target = fs_path(path);
    let mut opts = std::fs::OpenOptions::new();
    opts.read(read).write(write).create(create).truncate(truncate);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let file = opts.open(&target).map_err(|e| {
        #[cfg(unix)]
        if e.raw_os_error() == Some(libc::ELOOP) {
            return err("CONFLICT", "下载临时路径已被替换为符号链接");
        }
        io_err(e)
    })?;
    let meta = file.metadata().map_err(io_err)?;
    if !meta.is_file() {
        return Err(err("CONFLICT", "下载临时路径已被替换为非普通文件"));
    }
    Ok(file)
}

async fn open_owned_temp(
    path: &Path,
    read: bool,
    write: bool,
    create: bool,
    truncate: bool,
) -> Result<fs::File> {
    let owned = path.to_path_buf();
    let std_file = tokio::task::spawn_blocking(move || {
        open_owned_temp_sync(&owned, read, write, create, truncate)
    })
    .await
    .map_err(|_| err("LOCAL_IO", "打开下载临时文件失败"))??;
    Ok(fs::File::from_std(std_file))
}

async fn reset_owned_temp_for_multipart(path: &Path, total: u64) -> Result<()> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = open_owned_temp_sync(&owned, false, true, true, true)?;
        file.set_len(total).map_err(io_err)?;
        preallocate_file_sync(&file, total);
        Ok(())
    })
    .await
    .map_err(|_| err("LOCAL_IO", "重置下载临时文件失败"))?
}

/// Parse RFC 1864 Base64 `Content-MD5` response header into 32-char lowercase hex MD5.
fn parse_content_md5_header(headers: &reqwest::header::HeaderMap) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let raw = headers.get("content-md5")?.to_str().ok()?.trim();
    if raw.len() != 24 {
        return None;
    }
    let decoded = STANDARD.decode(raw).ok()?;
    if decoded.len() != 16 {
        return None;
    }
    Some(hex::encode(decoded))
}

/// Reconcile a freshly probed strong ETag against the checkpoint:
/// preserve verified parts only when the strong ETag matches; otherwise clear parts.
fn reconcile_probe_etag(cp: &mut Checkpoint, raw_etag: &str) {
    let bound_etag = strong_etag(raw_etag).unwrap_or("").to_string();
    if bound_etag.is_empty() || cp.etag != bound_etag {
        cp.parts.clear();
    }
    cp.etag = bound_etag;
}

/// Probe a download link, reconcile its ETag with the checkpoint, and safely pre-allocate `temp` via `O_NOFOLLOW`.
#[allow(clippy::too_many_arguments)]
async fn prepare_multipart_temp(
    m: &TransferManager,
    id: &str,
    fid: &str,
    link: &mut String,
    temp: &Path,
    cp: &mut Checkpoint,
    total: u64,
    active_fast: &mut bool,
    tel: &Arc<RunTelemetry>,
    token: &CancellationToken,
) -> Result<bool> {
    tel.set_stage("probe");
    let probe_res = if *active_fast {
        // Bound the accelerated probe as well. Its normal fallback still performs
        // the full Range / ETag validation against a new standard link.
        let started = Instant::now();
        let result = tokio::time::timeout(
            DOWNLOAD_PROBE_BUDGET.attempt,
            send_ex(m, link, Some((0, 0)), None, token, true, true),
        ).await.unwrap_or_else(|_| Err(probe_timeout()));
        tel.record_download_probe_request(started.elapsed());
        result
    } else {
        let share = m.task(id)?.share_context.is_some();
        let budget = if share { SHARE_PROBE_BUDGET } else { DOWNLOAD_PROBE_BUDGET };
        probe_download(m, link, tel, token, budget, |previous| {
            async move {
                let share_ctx = m.task(id).ok().and_then(|t| t.share_context);
                get_link_meta_with_switch(m, Some(id), fid, share_ctx.as_ref(), previous.as_deref(), token)
                    .await
                    .map(|meta| meta.url)
            }
        })
        .await
    };
    let fast_probe_bad_status = |p: &reqwest::Response| -> bool {
        let st = p.status();
        let status_bad = if st == reqwest::StatusCode::PARTIAL_CONTENT {
            content_range(
                p.headers()
                    .get("content-range")
                    .and_then(|s| s.to_str().ok())
                    .unwrap_or(""),
            ) != Some((0, 0, total))
        } else {
            st != reqwest::StatusCode::OK
                && !(total == 0 && st == reqwest::StatusCode::RANGE_NOT_SATISFIABLE)
        };
        status_bad || validate_encoding(p).is_err()
    };
    let probe = match probe_res {
        Ok(p) if *active_fast && fast_probe_bad_status(&p) => {
            let status = p.status();
            let reason = match status {
                reqwest::StatusCode::PRECONDITION_FAILED => {
                    tel.inc_http_412();
                    "cdn_412"
                }
                reqwest::StatusCode::FORBIDDEN => "fast_403",
                s if s.is_server_error() => "fast_5xx",
                _ => "fast_probe_err",
            };
            drop(p);
            if matches!(
                status,
                reqwest::StatusCode::PRECONDITION_FAILED | reqwest::StatusCode::FORBIDDEN
            ) {
                flush_session_before_link_refresh(m, link, token).await;
            }
            *active_fast = false;
            tel.set_fast_ramp_hit(false);
            tel.set_download_channel("standard");
            tel.set_fallback_reason(reason);
            m.set_task_channel(id, Some("standard"), Some(reason));
            *link = request_link_timed(m, id, fid, tel, token).await?;
            probe_download(m, link, tel, token, DOWNLOAD_PROBE_BUDGET, |previous| {
                async move {
                    let share_ctx = m.task(id).ok().and_then(|t| t.share_context);
                    get_link_meta_with_switch(m, Some(id), fid, share_ctx.as_ref(), previous.as_deref(), token)
                        .await
                        .map(|meta| meta.url)
                }
            })
            .await?
        }
        Ok(p) => p,
        Err(e) if *active_fast && is_fast_fallback_eligible(&e) => {
            let reason = fast_fallback_reason(&e);
            *active_fast = false;
            tel.set_fast_ramp_hit(false);
            tel.set_download_channel("standard");
            tel.set_fallback_reason(reason);
            m.set_task_channel(id, Some("standard"), Some(reason));
            *link = request_link_timed(m, id, fid, tel, token).await?;
            probe_download(m, link, tel, token, DOWNLOAD_PROBE_BUDGET, |previous| {
                async move {
                    let share_ctx = m.task(id).ok().and_then(|t| t.share_context);
                    get_link_meta_with_switch(m, Some(id), fid, share_ctx.as_ref(), previous.as_deref(), token)
                        .await
                        .map(|meta| meta.url)
                }
            })
            .await?
        }
        Err(e) => return Err(e),
    };
    validate_encoding(&probe)?;
    let range = probe.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    if range {
        if content_range(
            probe
                .headers()
                .get("content-range")
                .and_then(|s| s.to_str().ok())
                .unwrap_or(""),
        ) != Some((0, 0, total))
        {
            return Err(err("CONTENT_MISMATCH", "探测响应范围与文件大小不符"));
        }
    } else if probe.status() != reqwest::StatusCode::OK
        && !(total == 0 && probe.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE)
    {
        let e = http_error(probe.status());
        if let Some(st) = e.http_status {
            tel.set_http_status(st);
        }
        return Err(e);
    }
    let etag = probe
        .headers()
        .get("etag")
        .and_then(|s| s.to_str().ok())
        .unwrap_or("")
        .to_string();
    let header_crc64 = parse_oss_crc64_header(probe.headers());
    let drain_start = Instant::now();
    let drained = drain_range_probe(probe, range, token).await;
    tel.add_probe_ms(drain_start.elapsed().as_millis() as u64);
    drained?;
    reconcile_probe_etag(cp, &etag);
    if header_crc64.is_some() {
        cp.expected_crc64 = header_crc64;
    }

    if range && total > 0 && !cp.etag.is_empty() {
        let file = open_owned_temp(temp, true, true, true, false).await?;
        let existing_len = file.metadata().await.map_err(io_err)?.len();
        if existing_len != total {
            cp.parts.clear();
            file.set_len(total).await.map_err(io_err)?;
            let std_file = file.into_std().await;
            let _ = tokio::task::spawn_blocking(move || preallocate_file_sync(&std_file, total)).await;
        } else {
            drop(file);
        }
    } else {
        cp.parts.clear();
    }
    store(m, id, cp)?;
    Ok(range)
}

fn should_seed_first_part(cp: &Checkpoint, total: u64) -> bool {
    let chunk_size = if valid_chunk_size(cp.chunk_size) {
        cp.chunk_size
    } else {
        PART
    };
    total > chunk_size && chunk_size <= 32 * PART && cp.parts.is_empty() && cp.etag.is_empty()
}

/// Eliminate the redundant `Range: bytes=0-0` probe RTT (200-500ms) on fresh known-size
/// multipart downloads (regular, fast-transfer, and share) by requesting part 0 directly.
/// Returns `Ok(true)` if part 0 was validated, written, and committed (caller skips
/// `prepare_multipart_temp` and starts multipart from part 1), or `Ok(false)` to
/// transparently fall back to standard probing.
#[allow(clippy::too_many_arguments)]
async fn probe_and_seed_first_part(
    m: &TransferManager,
    id: &str,
    link: &str,
    temp: &Path,
    cp: &mut Checkpoint,
    total: u64,
    tel: &Arc<RunTelemetry>,
    token: &CancellationToken,
    fast: bool,
    allow_http80: bool,
    limiter: Option<&Arc<TransferRateLimiter>>,
) -> Result<bool> {
    let chunk_size = if valid_chunk_size(cp.chunk_size) {
        cp.chunk_size
    } else {
        PART
    };
    if !should_seed_first_part(cp, total) {
        return Ok(false);
    }
    let first_len = chunk_size.min(total);
    tel.set_stage("probe");
    let started = Instant::now();
    let resp = match tokio::time::timeout(
        DOWNLOAD_PROBE_BUDGET.attempt,
        send_ex_with_http(m, link, Some((0, first_len - 1)), None, token, true, fast, allow_http80),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) if e.code == "ABORTED" => return Err(e),
        _ => return Ok(false),
    };
    tel.record_download_probe_request(started.elapsed());
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT || validate_encoding(&resp).is_err() {
        return Ok(false);
    }
    if content_range(
        resp.headers()
            .get("content-range")
            .and_then(|s| s.to_str().ok())
            .unwrap_or(""),
    ) != Some((0, first_len - 1, total))
    {
        return Ok(false);
    }
    if resp.content_length().is_some_and(|cl| cl != first_len) {
        return Ok(false);
    }
    let raw_etag = resp
        .headers()
        .get("etag")
        .and_then(|s| s.to_str().ok())
        .unwrap_or("")
        .to_string();
    let Some(bound_etag) = strong_etag(&raw_etag).map(str::to_owned) else {
        return Ok(false);
    };
    let header_crc64 = parse_oss_crc64_header(resp.headers());
    let peer_info = resp
        .url()
        .host_str()
        .zip(resp.remote_addr())
        .map(|(h, a)| (h.to_owned(), a.ip()));
    if m.inner.engine.anti_throttle.observe_qos_headers(resp.headers()) {
        tel.mark_throttle_guard_triggered();
    }
    let file = open_owned_temp(temp, true, true, true, false).await?;
    let existing_len = file.metadata().await.map_err(io_err)?.len();
    if existing_len != total {
        file.set_len(total).await.map_err(io_err)?;
    }
    let std_file = Arc::new(file.into_std().await);
    let prealloc_file = std_file.clone();
    let _ = tokio::task::spawn_blocking(move || preallocate_file_sync(&prealloc_file, total)).await;

    let mut hash = digest::Context::new(&digest::SHA256);
    let part_started = Instant::now();
    let body_res = download_body_limited(
        resp,
        std_file,
        0..first_len,
        token,
        Some(tel.as_ref()),
        limiter.map(Arc::as_ref),
        |chunk| hash.update(chunk),
        |received| m.progress_with_telemetry(id, received, total, Some(tel.as_ref())),
    )
    .await;
    match body_res {
        Ok(()) => {
            if let Some((host, ip)) = peer_info.as_ref() {
                m.inner
                    .engine
                    .dns_pool
                    .record_sample(host, *ip, first_len, part_started.elapsed());
            }
            cp.etag = bound_etag;
            cp.expected_crc64 = header_crc64;
            cp.parts.insert(
                0,
                DonePart {
                    len: first_len,
                    sha256: hex::encode(hash.finish().as_ref()),
                },
            );
            store(m, id, cp)?;
            Ok(true)
        }
        Err(e) if e.code == "ABORTED" => Err(e),
        Err(_) => {
            if let Some((host, ip)) = peer_info.as_ref() {
                m.inner.engine.dns_pool.record_error(host, *ip);
            }
            Ok(false)
        }
    }
}

fn write_exact_at(file: &std::fs::File, mut offset: u64, mut data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(data, offset)?;
        let _ = (&mut offset, &mut data);
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        while !data.is_empty() {
            let n = file.seek_write(data, offset)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "write_exact_at returned 0",
                ));
            }
            offset += n as u64;
            data = &data[n..];
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DonePart {
    len: u64,
    #[serde(default)]
    sha256: String,
}
#[derive(Clone, Default, Serialize, Deserialize)]
struct Checkpoint {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    chunk_size: u64,
    #[serde(default)]
    target: String,
    #[serde(default)]
    publish_target: Option<String>,
    #[serde(default)]
    temp: String,
    #[serde(default)]
    total: u64,
    #[serde(default)]
    etag: String,
    #[serde(default)]
    single_prefix_len: u64,
    #[serde(default)]
    single_prefix_sha256: String,
    #[serde(default)]
    parts: BTreeMap<u64, DonePart>,
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    md5: String,
    #[serde(default)]
    sha1: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    expected_crc64: Option<u64>,
}

fn is_fast_fallback_eligible(e: &quark_core::Error) -> bool {
    !matches!(
        e.code.as_str(),
        "ABORTED" | "NEED_LOGIN" | "LOCAL_IO" | "CONFLICT" | "ACCOUNT_MISMATCH"
    )
}

fn fast_fallback_reason(e: &quark_core::Error) -> &'static str {
    if e.http_status == Some(412) || e.code == "FAST_CDN_412" {
        "cdn_412"
    } else if e.code == "FAST_CHANNEL_LOST" {
        "fast_refresh_err"
    } else if e.http_status == Some(403) {
        "fast_403"
    } else if e.http_status.is_some_and(|s| s >= 500) {
        "fast_5xx"
    } else {
        "fast_err"
    }
}

async fn hash_file_prefix_sha256(path: &Path, len: u64) -> Result<Option<String>> {
    if len == 0 {
        return Ok(None);
    }
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        use std::io::Read;
        let mut file = open_owned_temp_sync(&path, true, false, false, false)?;
        let mut ctx = digest::Context::new(&digest::SHA256);
        let mut remaining = len;
        let mut buf = vec![0u8; 256 * 1024];
        while remaining > 0 {
            let take = (remaining as usize).min(buf.len());
            let n = file.read(&mut buf[..take]).map_err(io_err)?;
            if n == 0 {
                return Ok(None);
            }
            ctx.update(&buf[..n]);
            remaining -= n as u64;
        }
        Ok(Some(hex::encode(ctx.finish().as_ref())))
    })
    .await
    .map_err(|_| err("LOCAL_IO", "校验单流下载前缀失败"))?
}
fn parse_checkpoint(t: &Task) -> Result<Checkpoint> {
    if t.checkpoint.as_object().is_some_and(|o| o.is_empty()) {
        Ok(Checkpoint::default())
    } else {
        serde_json::from_value(t.checkpoint.clone())
            .map_err(|_| err("LOCAL_IO", "下载进度格式无效，原文件已保留"))
    }
}
fn store(m: &TransferManager, id: &str, cp: &Checkpoint) -> Result<()> {
    m.checkpoint(
        id,
        serde_json::to_value(cp).map_err(|_| err("LOCAL_IO", "下载进度无法序列化"))?,
    )
}
fn path_key(path: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        path.nfc().collect::<String>().to_lowercase()
    } else {
        path.into()
    }
}

fn should_publish_confirmed_zero_byte_locally(
    was_share: bool,
    has_share_ctx: bool,
    size_known: bool,
    digest_from_info: bool,
    total: u64,
) -> bool {
    !was_share && !has_share_ctx && total == 0 && (size_known || digest_from_info)
}

pub(crate) async fn run(
    m: &TransferManager,
    id: &str,
    token: &CancellationToken,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    tel.set_stage("fs_info");
    let generation = m.bound_generation()?;
    let task = m.task(id)?;
    if !m.task_belongs_to_current_account(&task) {
        return Err(err("ACCOUNT_MISMATCH", "传输所属账号已改变"));
    }
    let limiter = TransferRateLimiter::new(task.rate_limit_bps);
    m.inner.core.ensure_session(generation)?;
    let fid = task
        .fid
        .clone()
        .ok_or_else(|| err("INVALID_ARG", "缺少下载文件 id"))?;
    let share_ctx = task.share_context.clone();
    let mut digest_from_info = false;
    let tuning = super::EngineTuning::from_profile(&m.inner.core.tuning());
    let settings = m.inner.core.settings();
    let mut active_fast = false;
    let mut fast_meta: Option<super::fast_transfer::FastLinkResult> = None;
    let info_start = Instant::now();
    let mut initial_share_link: Option<String> = None;
    if share_ctx.is_some() {
        tel.set_download_channel("standard");
        tel.set_fallback_reason("share_direct");
        m.set_task_channel(id, Some("standard"), Some("share_direct"));
    } else if !tuning.ft_enabled {
        tel.set_download_channel("standard");
        tel.set_fallback_reason("ft_disabled");
        m.set_task_channel(id, Some("standard"), Some("ft_disabled"));
    } else if settings["downloadChannel"] != "fast" {
        tel.set_download_channel("standard");
        tel.set_fallback_reason("user_standard");
        m.set_task_channel(id, Some("standard"), Some("user_standard"));
    } else if !task.was_share && task.size_known && task.size == 0 {
        tel.set_download_channel("standard");
        m.set_task_channel(id, Some("standard"), None);
    } else if task.size_known && task.size <= crate::manager::SMALL_DOWNLOAD_CONCURRENCY_THRESHOLD_BYTES {
        tel.set_download_channel("standard");
        tel.set_fallback_reason("small_file_direct");
        m.set_task_channel(id, Some("standard"), Some("small_file_direct"));
    } else if task.self_delivery.is_some() {
        tel.set_stage("get_link");
        match m.inner.engine.fast_transfer.mint_fast_download_link(m, id, generation, &fid, token)
            .await
        {
            super::fast_transfer::FastOutcome::Ready(fl) => {
                tel.add_link_ms(info_start.elapsed().as_millis() as u64);
                tel.set_delivery_dfi(&fl.dfi);
                tel.set_token_ms(fl.token_ms);
                if super::fast_transfer::is_confirmed_fast_dfi(&fl.dfi) {
                    tel.set_download_channel("fast");
                    m.set_task_channel(id, Some("fast"), None);
                    active_fast = true;
                } else {
                    tel.set_download_channel("standard");
                    tel.set_fallback_reason("fast_delivery_other");
                    m.set_task_channel(id, Some("standard"), Some("fast_delivery_other"));
                }
                fast_meta = Some(fl);
            }
            super::fast_transfer::FastOutcome::Fallback(reason) => {
                tel.set_download_channel("standard");
                tel.set_fallback_reason(reason);
                m.set_task_channel(id, Some("standard"), Some(reason));
            }
        }
    } else {
        tel.set_download_channel("standard");
        let reason = "user_standard";
        tel.set_fallback_reason(reason);
        m.set_task_channel(id, Some("standard"), Some(reason));
    }
    let (total, name, mut info_md5, mut info_sha1, mut info_sha256) = if let Some(fl) = fast_meta.as_ref() {
        let total = match fl.size.or_else(|| task.size_known.then_some(task.size)) {
            Some(sz) => sz,
            None => {
                let info = fetch_file_info_in_session(m, &fid, generation, token).await?;
                if info["fid"].as_str() != Some(fid.as_str()) || info["dir"] == true {
                    return Err(err("CONFLICT", "快传文件详情与下载目标不一致"));
                }
                verified_info_size(&info)
                    .ok_or_else(|| err("SERVER", "服务端没有返回有效文件大小，请稍后重试"))?
            }
        };
        let name = safe_name(fl.name.as_deref().unwrap_or(&task.name));
        (total, name, None, fl.sha1.clone(), fl.sha256.clone())
    } else if let Some(ref sc) = share_ctx {
        tel.set_stage("get_link");
        let meta = get_link_meta_with_switch(m, Some(id), &fid, Some(sc), None, token).await?;
        tel.add_link_ms(info_start.elapsed().as_millis() as u64);
        let total = meta
            .size
            .or_else(|| task.size_known.then_some(task.size))
            .ok_or_else(|| err("SERVER", "分享下载链接未返回文件大小"))?;
        let name = safe_name(meta.name.as_deref().unwrap_or(&task.name));
        initial_share_link = Some(meta.url);
        (total, name, meta.md5, meta.sha1, meta.sha256)
    } else if !task.was_share && task.size_known && task.size == 0 {
        tel.add_link_ms(info_start.elapsed().as_millis() as u64);
        (0, safe_name(&task.name), None, None, None)
    } else if task.size_known
        && task.size <= crate::manager::SMALL_DOWNLOAD_CONCURRENCY_THRESHOLD_BYTES
        && task.checkpoint.as_object().is_none_or(|o| o.is_empty())
    {
        if let Some(meta) = try_take_or_prefetch_small_link(m, &fid, generation, token).await {
            tel.add_link_ms(info_start.elapsed().as_millis() as u64);
            let total = meta.size.unwrap_or(task.size);
            let name = safe_name(meta.name.as_deref().unwrap_or(&task.name));
            initial_share_link = Some(meta.url);
            (total, name, meta.md5, meta.sha1, meta.sha256)
        } else {
            tel.add_link_ms(info_start.elapsed().as_millis() as u64);
            (task.size, safe_name(&task.name), None, None, None)
        }
    } else if task.size_known && task.size > 0 {
        // Telemetry fix: skip redundant fs.info round-trip when size is already known from listing.
        tel.add_link_ms(info_start.elapsed().as_millis() as u64);
        (task.size, safe_name(&task.name), None, None, None)
    } else {
        let info = fetch_file_info_in_session(m, &fid, generation, token).await?;
        tel.add_link_ms(info_start.elapsed().as_millis() as u64);
        digest_from_info = true;
        if info["fid"].as_str() != Some(fid.as_str()) {
            return Err(err("CONFLICT", "文件详情与下载目标不一致，请刷新目录"));
        }
        if info["dir"].as_bool().unwrap_or(false) {
            return Err(err("INVALID_ARG", "请进入文件夹选择要下载的文件"));
        }
        let mut md5 = info["md5"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let mut sha1 = info["sha1"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let mut sha256 = info["sha256"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let mut name = safe_name(info["name"].as_str().unwrap_or(&task.name));
        let total = match verified_info_size(&info) {
            Some(sz) => sz,
            None => {
                // X01: `fs.info` reported an unknown size (`sizeKnown == false` / missing / <0).
                // Never treat unknown size as a 0-byte file; attempt to resolve a verified size
                // through the download-link metadata endpoint, or fail cleanly as retryable.
                match request_link_meta_timed(m, id, &fid, tel, token).await {
                    Ok(meta) => {
                        if let Some(sz) = meta.size {
                            if let Some(n) = meta.name.as_deref() {
                                name = safe_name(n);
                            }
                            if md5.is_none() {
                                md5 = meta.md5;
                            }
                            if sha1.is_none() {
                                sha1 = meta.sha1;
                            }
                            if sha256.is_none() {
                                sha256 = meta.sha256;
                            }
                            initial_share_link = Some(meta.url);
                            sz
                        } else {
                            return Err(err("SERVER", "服务端没有返回有效文件大小，请稍后重试"));
                        }
                    }
                    Err(e) if matches!(e.code.as_str(), "ABORTED" | "NEED_LOGIN") => return Err(e),
                    Err(_) => {
                        return Err(err("SERVER", "服务端没有返回有效文件大小，请稍后重试"));
                    }
                }
            }
        };
        (total, name, md5, sha1, sha256)
    };
    let initial_fast_link = if active_fast {
        fast_meta.map(|fl| fl.url)
    } else {
        if let Some(fl) = fast_meta {
            initial_share_link = Some(fl.url);
        }
        None
    };
    if share_ctx.is_none() && total > 0 && !digest_from_info
        && info_md5.is_none() && info_sha1.is_none() && info_sha256.is_none()
        && !task.checkpoint.get("ready").and_then(|v| v.as_bool()).unwrap_or(false)
        && (initial_share_link.is_some() || active_fast)
    {
        let started = Instant::now();
        let info = fetch_file_info_in_session(m, &fid, generation, token).await?;
        tel.add_link_ms(started.elapsed().as_millis() as u64);
        (info_md5, info_sha1, info_sha256) = file_digests(&info, &fid, total)?;
        digest_from_info = true;
    }
    tel.set_size(total);
    let strategy_pref = settings["downloadStrategy"].as_str().unwrap_or("auto");
    let (fast_single, fast_chunk, raw_fast_lanes) = fast_plan(total, &tuning);
    let fast_lanes = match strategy_pref {
        "sequential" => 1,
        "parallel" => raw_fast_lanes
            .min(settings["downloadParallel"].as_u64().unwrap_or(16).max(1) as usize)
            .max(1),
        _ => raw_fast_lanes,
    };
    let mut cp = parse_checkpoint(&task)?;
    if !cp.temp.is_empty() && (cp.version != CHECKPOINT_VERSION || !valid_chunk_size(cp.chunk_size))
    {
        return Err(err(
            "CHECKPOINT_VERSION",
            "旧版下载分片格式不兼容，请取消此任务后重新下载；原文件已保留",
        ));
    }
    if !cp.temp.is_empty() && cp.total != total {
        return Err(err("CONFLICT", "云端文件大小已改变，请取消并重新下载"));
    }
    let use_small_direct = !cp.ready && cp.parts.is_empty()
        && !active_fast
        && strategy_pref != "parallel"
        && (total == 0 || (tuning.small_file_direct_max_bytes > 0 && total <= tuning.small_file_direct_max_bytes));
    let mut prefetched_link: Option<Result<DownloadLinkMeta>> = None;
    if cp.target.is_empty() {
        tel.set_stage("reserve");
        let reserve_started = Instant::now();
        let dir = PathBuf::from(task.local_dir.as_deref().unwrap_or(""));
        fs::create_dir_all(fs_path(&dir)).await.map_err(io_err)?;
        check(token)?;
        let reserved = async {
            cp.version = CHECKPOINT_VERSION;
            let member_tier = m.inner.core.member_tier();
            cp.chunk_size = if active_fast && !fast_single {
                fast_chunk
            } else {
                tuning.choose_chunk_size_for_tier(total, &member_tier)
            };
            cp.total = total;
            cp.target = reserve(m, id, &dir, &name).await?.to_string_lossy().into_owned();
            cp.temp = format!("{}.{}.qkdownloading", cp.target, id);
            // Commit the reservation and its visible destination in one queue write.
            let checkpoint = serde_json::to_value(&cp)
                .map_err(|_| err("LOCAL_IO", "下载进度序列化失败"))?;
            let manager = m.clone();
            let task_id = id.to_owned();
            let target = cp.target.clone();
            let display_name = name.clone();
            let saved = tokio::task::spawn_blocking(move || {
                manager.update_durable(&task_id, |task| {
                    task.checkpoint = checkpoint;
                    task.local_path = Some(target);
                    task.name = display_name;
                    task.size = total;
                })
            }).await.unwrap_or_else(|_| Err(err("LOCAL_IO", "保存下载目标失败")));
            if saved.is_err() {
                let _ = fs::remove_file(format!("{}.qkreserve", cp.target)).await;
            }
            saved
        };
        let prepare_destination = async {
            let result = reserved.await;
            tel.add_download_reserve_time(reserve_started.elapsed());
            result
        };
        if use_small_direct && total > 0 && initial_share_link.is_none() {
            // Resolve the link during the local save. The file request still waits for ownership to be durable.
            let link_token = token.child_token();
            let prepare = async {
                let result = prepare_destination.await;
                if result.is_err() {
                    link_token.cancel();
                }
                result
            };
            let (result, link) = tokio::join!(prepare, request_link_meta_timed(m, id, &fid, tel, &link_token));
            result?;
            prefetched_link = Some(link);
        } else {
            prepare_destination.await?;
        }
    }
    tel.set_chunk_size(cp.chunk_size);
    let temp = fs_path(Path::new(&cp.temp));
    validate_owned(&task, &cp)?;
    if cp.ready {
        tel.set_strategy("ready_resume");
        tel.set_resumed(true);
        tel.set_stage("publish");
        let finished_path = cp.publish_target.as_deref().unwrap_or(&cp.target);
        if Path::new(finished_path).parent() != Path::new(&cp.target).parent() {
            return Err(err("CONFLICT", "下载落盘路径无效"));
        }
        let published = !fs::try_exists(&temp).await.map_err(io_err)?
            && fs::try_exists(finished_path).await.map_err(io_err)?;
        let path = if published { Path::new(finished_path) } else { temp.as_path() };
        let started = Instant::now();
        let matched = verify_ready_file(path, &cp, token).await?;
        tel.add_hash_ms(started.elapsed().as_millis() as u64);
        if !matched {
            if !published {
                // A corrupt ready file must not enter the same publish-only branch forever.
                invalidate_failed_digest(&mut cp);
                store(m, id, &cp)?;
                tel.set_stage("hash_checkpoint");
            }
            return Err(if published {
                err("CONFLICT", "下载目标已被其他文件占用")
            } else {
                err("CONTENT_MISMATCH", "无法确认已完成下载的临时文件，原文件已保留")
            });
        }
        if published {
            for path in [&cp.target, finished_path] {
                let lock = reserve_lock_path(Path::new(path));
                if fs::read_to_string(&lock).await.ok().as_deref() == Some(id) {
                    let _ = fs::remove_file(&lock).await;
                }
            }
            m.update(id, |task| task.local_path = Some(finished_path.to_owned()), true)?;
            return m.progress_with_telemetry(id, total, total, Some(tel));
        }
        m.check_session()?;
        publish_for_task(m, id, &name, &temp, &mut cp, token).await?;
        return m.progress_with_telemetry(id, total, total, Some(tel));
    }

    let confirmed_local_zero = should_publish_confirmed_zero_byte_locally(
        task.was_share,
        share_ctx.is_some(),
        task.size_known,
        digest_from_info,
        total,
    );
    let inline_digest = if confirmed_local_zero {
        if !cp.etag.is_empty() || !cp.single_prefix_sha256.is_empty() {
            cp.etag.clear();
            cp.single_prefix_len = 0;
            cp.single_prefix_sha256.clear();
            store(m, id, &cp)?;
        }
        tel.set_strategy("single_zero");
        tel.set_stage("single");
        create_empty_download_file(&temp, (info_md5.is_some(), info_sha1.is_some())).await?
    } else if active_fast && total > 0 && fast_single {
        if !cp.etag.is_empty() || !cp.single_prefix_sha256.is_empty() {
            cp.etag.clear();
            cp.single_prefix_len = 0;
            cp.single_prefix_sha256.clear();
            store(m, id, &cp)?;
        }
        tel.set_strategy("single_fast_direct");
        tel.set_stage("single");
        let link = initial_fast_link.clone().unwrap_or_default();
        let xfer_start = Instant::now();
        let fast_cfg = Some(generation);
        let fast_res = single_with_tel_ex(
            m,
            id,
            &fid,
            &link,
            &temp,
            &mut cp,
            token,
            Some(tel),
            (info_md5.is_some(), info_sha1.is_some()),
            true,
            fast_cfg,
            limiter.as_ref(),
        )
        .await;
        match fast_res {
            Ok(digests) => {
                if total >= 32 * PART {
                    tel.set_fast_ramp_hit(true);
                }
                tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                digests
            }
            Err(e) if is_fast_fallback_eligible(&e) => {
                let reason = fast_fallback_reason(&e);
                let _ = active_fast;
                tel.set_fast_ramp_hit(false);
                tel.set_download_channel("standard");
                tel.set_fallback_reason(reason);
                m.set_task_channel(id, Some("standard"), Some(reason));
                cp.etag.clear();
                cp.single_prefix_len = 0;
                cp.single_prefix_sha256.clear();
                store(m, id, &cp)?;
                let std_meta = request_link_meta_timed(m, id, &fid, tel, token).await?;
                if info_sha1.is_none() {
                    info_sha1 = std_meta.sha1;
                }
                if info_sha256.is_none() {
                    info_sha256 = std_meta.sha256;
                }
                tel.set_strategy("single_fallback");
                let digests = single_with_tel_ex(
                    m,
                    id,
                    &fid,
                    &std_meta.url,
                    &temp,
                    &mut cp,
                    token,
                    Some(tel),
                    (info_md5.is_some(), info_sha1.is_some()),
                    false,
                    None,
                    limiter.as_ref(),
                )
                .await?;
                tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                digests
            }
            Err(e) => {
                tel.set_fast_ramp_hit(false);
                tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                return Err(e);
            }
        }
    } else if use_small_direct && total == 0 {
        if !cp.etag.is_empty() || !cp.single_prefix_sha256.is_empty() {
            cp.etag.clear();
            cp.single_prefix_len = 0;
            cp.single_prefix_sha256.clear();
            store(m, id, &cp)?;
        }
        tel.set_strategy("single_zero");
        tel.set_stage("single");
        create_empty_download_file(&temp, (info_md5.is_some(), info_sha1.is_some())).await?
    } else if use_small_direct {
        // Fast path for small files: skip the 1-byte Range probe and download in one direct stream
        // with inline hashing (eliminates 1 RTT + full post-download disk re-read).
        tel.set_stage("get_link");
        let link = match prefetched_link {
            Some(result) => {
                let meta = result?;
                if info_sha1.is_none() {
                    info_sha1 = meta.sha1;
                }
                if info_sha256.is_none() {
                    info_sha256 = meta.sha256;
                }
                meta.url
            }
            None => match initial_share_link {
                Some(url) => url,
                None => {
                    let meta = request_link_meta_timed(m, id, &fid, tel, token).await?;
                    if info_sha1.is_none() {
                        info_sha1 = meta.sha1;
                    }
                    if info_sha256.is_none() {
                        info_sha256 = meta.sha256;
                    }
                    meta.url
                }
            },
        };
        if !cp.etag.is_empty() || !cp.single_prefix_sha256.is_empty() {
            cp.etag.clear();
            cp.single_prefix_len = 0;
            cp.single_prefix_sha256.clear();
            store(m, id, &cp)?;
        }
        tel.set_strategy(if total == 0 {
            "single_zero"
        } else {
            "single_small_direct"
        });
        tel.set_stage("single");
        let xfer_start = Instant::now();
        let digests = single_with_tel_ex(
            m,
            id,
            &fid,
            &link,
            &temp,
            &mut cp,
            token,
            Some(tel),
            (info_md5.is_some(), info_sha1.is_some()),
            false,
            None,
            limiter.as_ref(),
        )
        .await;
        tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
        digests?
    } else {
        // Probe before touching the temporary file or verifying existing chunks.
        tel.set_stage("get_link");
        let mut link = if let Some(fl) = initial_fast_link {
            fl
        } else {
            match initial_share_link {
                Some(url) => url,
                None => {
                    let meta = request_link_meta_timed(m, id, &fid, tel, token).await?;
                    if info_sha1.is_none() {
                        info_sha1 = meta.sha1;
                    }
                    if info_sha256.is_none() {
                        info_sha256 = meta.sha256;
                    }
                    meta.url
                }
            }
        };
        // Refine chunk size for fresh downloads once we know the actual CDN URL regime
        // (`pds.quark.cn` vs uncapped `drive.quark.cn` vs capped `drive.quark.cn`), always
        // keeping closed-range chunks well below the ~384 MiB CDN throttle cliff.
        if cp.parts.is_empty() && !cp.ready && total > 0 {
            let link_regime = inspect_download_regime(&link);
            let member_tier = m.inner.core.member_tier();
            let refined = choose_chunk_size_for_regime(total, &member_tier, link_regime, &tuning);
            if refined != cp.chunk_size && valid_chunk_size(refined) {
                cp.chunk_size = refined;
                tel.set_chunk_size(refined);
            }
        }
        let opt_in_http = settings["allowHttpTransfer"].as_bool().unwrap_or(false);
        let has_known_digest = info_md5.is_some() || info_sha1.is_some() || info_sha256.is_some();
        let mut seeded_part_zero = false;
        let range = if should_seed_first_part(&cp, total) {
            if probe_and_seed_first_part(
                m,
                id,
                &link,
                &temp,
                &mut cp,
                total,
                tel,
                token,
                active_fast,
                opt_in_http && has_known_digest,
                limiter.as_ref(),
            )
            .await?
            {
                seeded_part_zero = true;
                true
            } else {
                prepare_multipart_temp(
                    m,
                    id,
                    &fid,
                    &mut link,
                    &temp,
                    &mut cp,
                    total,
                    &mut active_fast,
                    tel,
                    token,
                )
                .await?
            }
        } else {
            prepare_multipart_temp(
                m,
                id,
                &fid,
                &mut link,
                &temp,
                &mut cp,
                total,
                &mut active_fast,
                tel,
                token,
            )
            .await?
        };
        let allow_http80 = opt_in_http && (has_known_digest || cp.expected_crc64.is_some());
        let mp_hash_needs = (
            info_md5.is_some(),
            info_sha1.is_some(),
            info_sha256.is_some(),
        );
        let fast_cfg = active_fast.then_some(generation);
        if range && total > 0 && !cp.etag.is_empty() {
            let strat = if active_fast {
                "multipart_fast"
            } else if strategy_pref == "sequential" {
                "sequential"
            } else {
                "multipart"
            };
            tel.set_strategy(strat);
            tel.set_stage("multipart");
            let xfer_start = Instant::now();
            let fast_fixed_lanes = if active_fast {
                match strategy_pref {
                    "sequential" => Some(1),
                    "parallel" => Some(fast_lanes),
                    _ => None,
                }
            } else {
                None
            };
            match multipart_with_tel_ex(
                m,
                id,
                &fid,
                &link,
                &temp,
                &mut cp,
                token,
                Some(tel),
                active_fast,
                fast_fixed_lanes,
                fast_cfg,
                limiter.as_ref(),
                seeded_part_zero,
                allow_http80,
                mp_hash_needs,
            )
            .await
            {
                Ok(wm_digests) => {
                    if active_fast && total >= 32 * PART {
                        tel.set_fast_ramp_hit(true);
                    }
                    tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                    wm_digests
                }
                Err(e) if allow_http80 && e.code == "CONTENT_MISMATCH" => {
                    // HTTP/80 integrity mismatch: reset partial state safely (symlink-safe +
                    // preallocated) and retry cleanly over HTTPS while preserving expected_crc64.
                    cp.parts.clear();
                    cp.single_prefix_len = 0;
                    cp.single_prefix_sha256.clear();
                    reset_owned_temp_for_multipart(&temp, total).await?;
                    store(m, id, &cp)?;
                    let wm_digests = multipart_with_tel_ex(
                        m,
                        id,
                        &fid,
                        &link,
                        &temp,
                        &mut cp,
                        token,
                        Some(tel),
                        active_fast,
                        fast_fixed_lanes,
                        fast_cfg,
                        limiter.as_ref(),
                        false,
                        false,
                        mp_hash_needs,
                    )
                    .await?;
                    if active_fast && total >= 32 * PART {
                        tel.set_fast_ramp_hit(true);
                    }
                    tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                    wm_digests
                }
                Err(e) if active_fast && is_fast_fallback_eligible(&e) && e.code != "RANGE_UNSUPPORTED" => {
                    let reason = fast_fallback_reason(&e);
                    active_fast = false;
                    tel.set_fast_ramp_hit(false);
                    tel.set_download_channel("standard");
                    tel.set_fallback_reason(reason);
                    m.set_task_channel(id, Some("standard"), Some(reason));
                    // Audit fix #1: ALWAYS re-probe standard link & reconcile ETag before reusing parts.
                    let std_meta = request_link_meta_timed(m, id, &fid, tel, token).await?;
                    if info_sha1.is_none() {
                        info_sha1 = std_meta.sha1;
                    }
                    if info_sha256.is_none() {
                        info_sha256 = std_meta.sha256;
                    }
                    let mut std_link = std_meta.url;
                    let std_range = prepare_multipart_temp(
                        m,
                        id,
                        &fid,
                        &mut std_link,
                        &temp,
                        &mut cp,
                        total,
                        &mut active_fast,
                        tel,
                        token,
                    )
                    .await?;
                    if std_range && total > 0 && !cp.etag.is_empty() {
                        tel.set_strategy(if strategy_pref == "sequential" {
                            "sequential"
                        } else {
                            "multipart"
                        });
                        let std_allow_http = opt_in_http
                            && (info_md5.is_some()
                                || info_sha1.is_some()
                                || info_sha256.is_some()
                                || cp.expected_crc64.is_some());
                        let wm_digests = multipart_with_tel_ex(
                            m,
                            id,
                            &fid,
                            &std_link,
                            &temp,
                            &mut cp,
                            token,
                            Some(tel),
                            false,
                            None,
                            None,
                            limiter.as_ref(),
                            false,
                            std_allow_http,
                            (info_md5.is_some(), info_sha1.is_some(), info_sha256.is_some()),
                        )
                        .await?;
                        tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                        wm_digests
                    } else {
                        cp.etag.clear();
                        cp.single_prefix_len = 0;
                        cp.single_prefix_sha256.clear();
                        store(m, id, &cp)?;
                        tel.set_strategy("single_fallback");
                        tel.set_stage("single");
                        let digests = single_with_tel_ex(
                            m,
                            id,
                            &fid,
                            &std_link,
                            &temp,
                            &mut cp,
                            token,
                            Some(tel),
                            (info_md5.is_some(), info_sha1.is_some()),
                            false,
                            None,
                            limiter.as_ref(),
                        )
                        .await?;
                        tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                        digests
                    }
                }
                Err(e) if e.code == "RANGE_UNSUPPORTED" => {
                    tel.set_strategy("single_fallback");
                    tel.set_stage("single");
                    cp.parts.clear();
                    cp.etag.clear();
                    cp.single_prefix_len = 0;
                    cp.single_prefix_sha256.clear();
                    store(m, id, &cp)?;
                    let single_res = single_with_tel_ex(
                        m,
                        id,
                        &fid,
                        &link,
                        &temp,
                        &mut cp,
                        token,
                        Some(tel),
                        (info_md5.is_some(), info_sha1.is_some()),
                        active_fast,
                        fast_cfg,
                        limiter.as_ref(),
                    )
                    .await;
                    match single_res {
                        Ok(digests) => {
                            if active_fast && total >= 32 * PART {
                                tel.set_fast_ramp_hit(true);
                            }
                            tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                            digests
                        }
                        Err(fe) if active_fast && is_fast_fallback_eligible(&fe) => {
                            let reason = fast_fallback_reason(&fe);
                            let _ = active_fast;
                            tel.set_fast_ramp_hit(false);
                            tel.set_download_channel("standard");
                            tel.set_fallback_reason(reason);
                            m.set_task_channel(id, Some("standard"), Some(reason));
                            cp.etag.clear();
                            cp.single_prefix_len = 0;
                            cp.single_prefix_sha256.clear();
                            store(m, id, &cp)?;
                            let std_meta = request_link_meta_timed(m, id, &fid, tel, token).await?;
                            if info_sha1.is_none() {
                                info_sha1 = std_meta.sha1;
                            }
                            if info_sha256.is_none() {
                                info_sha256 = std_meta.sha256;
                            }
                            let digests = single_with_tel_ex(
                                m,
                                id,
                                &fid,
                                &std_meta.url,
                                &temp,
                                &mut cp,
                                token,
                                Some(tel),
                                (info_md5.is_some(), info_sha1.is_some()),
                                false,
                                None,
                                limiter.as_ref(),
                            )
                            .await?;
                            tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                            digests
                        }
                        Err(fe) => {
                            if active_fast {
                                tel.set_fast_ramp_hit(false);
                            }
                            tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                            return Err(fe);
                        }
                    }
                }
                Err(e) => {
                    tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                    return Err(e);
                }
            }
        } else {
            tel.set_strategy(if !range {
                "single_no_range"
            } else if cp.etag.is_empty() {
                "single_no_etag"
            } else {
                "single_zero"
            });
            tel.set_stage("single");
            let xfer_start = Instant::now();
            let single_res = single_with_tel_ex(
                m,
                id,
                &fid,
                &link,
                &temp,
                &mut cp,
                token,
                Some(tel),
                (info_md5.is_some(), info_sha1.is_some()),
                active_fast,
                fast_cfg,
                limiter.as_ref(),
            )
            .await;
            let digests = match single_res {
                Ok(digests) => {
                    if active_fast && total >= 32 * PART {
                        tel.set_fast_ramp_hit(true);
                    }
                    digests
                }
                Err(e) if active_fast && is_fast_fallback_eligible(&e) => {
                    let reason = fast_fallback_reason(&e);
                    let _ = active_fast;
                    tel.set_fast_ramp_hit(false);
                    tel.set_download_channel("standard");
                    tel.set_fallback_reason(reason);
                    m.set_task_channel(id, Some("standard"), Some(reason));
                    cp.etag.clear();
                    cp.single_prefix_len = 0;
                    cp.single_prefix_sha256.clear();
                    store(m, id, &cp)?;
                    let std_meta = request_link_meta_timed(m, id, &fid, tel, token).await?;
                    if info_sha1.is_none() {
                        info_sha1 = std_meta.sha1;
                    }
                    if info_sha256.is_none() {
                        info_sha256 = std_meta.sha256;
                    }
                    tel.set_strategy("single_fallback");
                    single_with_tel_ex(
                        m,
                        id,
                        &fid,
                        &std_meta.url,
                        &temp,
                        &mut cp,
                        token,
                        Some(tel),
                        (info_md5.is_some(), info_sha1.is_some()),
                        false,
                        None,
                        limiter.as_ref(),
                    )
                    .await?
                }
                Err(e) => {
                    if active_fast {
                        tel.set_fast_ramp_hit(false);
                    }
                    tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
                    return Err(e);
                }
            };
            tel.add_transfer_ms(xfer_start.elapsed().as_millis() as u64);
            digests
        }
    };
    if share_ctx.is_none() && !digest_from_info && total > 0
        && info_md5.is_none() && info_sha1.is_none() && info_sha256.is_none()
    {
        tel.set_stage("fs_info");
        let started = Instant::now();
        let info = fetch_file_info_in_session(m, &fid, generation, token).await?;
        tel.add_link_ms(started.elapsed().as_millis() as u64);
        (info_md5, info_sha1, info_sha256) = file_digests(&info, &fid, total)?;
        digest_from_info = true;
    }
    let need_md5 = info_md5.is_some();
    let need_sha1 = info_sha1.is_some();
    // A resumed single stream may have no inline digest or verified part map.
    // Persist a local recovery proof if there is no authoritative remote digest.
    let need_sha256 = info_sha256.is_some() || (!need_md5 && !need_sha1 && cp.parts.is_empty());
    check(token)?;
    let metadata = fs::metadata(&temp).await.map_err(io_err)?;
    if metadata.len() != total {
        invalidate_failed_digest(&mut cp);
        store(m, id, &cp)?;
        return Err(err("CONTENT_MISMATCH", "下载文件长度不符"));
    }
    tel.set_stage("final_hash");
    // G12: Always flush temp file to durable storage before marking `cp.ready = true`
    // and publishing, even when inline/watermark hashing already covered all digests.
    open_owned_temp(&temp, false, true, false, false)
        .await?
        .sync_all()
        .await
        .map_err(io_err)?;
    let (md5, sha1, sha256) = if let Some(digests) = inline_digest.filter(|d| {
        (!need_md5 || !d.0.is_empty())
            && (!need_sha1 || !d.1.is_empty())
            && (!need_sha256 || !d.2.is_empty())
    }) {
        digests
    } else {
        let need_crc64 = cp.expected_crc64.is_some();
        if need_md5 || need_sha1 || need_sha256 || need_crc64 {
            let hash_start = Instant::now();
            let (md5, sha1, sha256, actual_crc64) = hash_file_selected_with_crc64(
                &temp,
                need_md5,
                need_sha1,
                need_sha256,
                need_crc64,
                token,
            )
            .await?;
            tel.add_hash_ms(hash_start.elapsed().as_millis() as u64);
            if let Some(expected_crc) = cp.expected_crc64 {
                if actual_crc64 != expected_crc {
                    invalidate_failed_digest(&mut cp);
                    store(m, id, &cp)?;
                    tel.set_stage("hash_crc64");
                    return Err(err(
                        "CONTENT_MISMATCH",
                        "下载文件 CRC64 校验不符，已保留临时文件。重试将重新获取文件内容",
                    ));
                }
            }
            (md5, sha1, sha256)
        } else {
            (String::new(), String::new(), String::new())
        }
    };
    if let Some(algorithm) = digest_conflict(
        [info_md5.as_deref(), info_sha1.as_deref(), info_sha256.as_deref()],
        [&md5, &sha1, &sha256],
    ) {
        invalidate_failed_digest(&mut cp);
        store(m, id, &cp)?;
        let source = if digest_from_info { "info" } else if share_ctx.is_some() { "share" } else { "link" };
        let stage = match (source, algorithm) {
            ("info", "md5") => "hash_info_md5",
            ("info", "sha1") => "hash_info_sha1",
            ("info", _) => "hash_info_sha256",
            ("share", "sha1") => "hash_share_sha1",
            ("share", _) => "hash_share_sha256",
            (_, "sha1") => "hash_link_sha1",
            _ => "hash_link_sha256",
        };
        tel.set_stage(stage);
        if share_ctx.is_none() {
            // A changed object must not inherit a reservation for another version.
            if let Ok(fresh) = fetch_file_info_in_session(m, &fid, generation, token).await {
                let updated = file_digests(&fresh, &fid, total)?;
                let previous = [info_md5.as_ref(), info_sha1.as_ref(), info_sha256.as_ref()];
                if previous.into_iter().zip([updated.0, updated.1, updated.2]).any(|(old, new)| {
                    old.zip(new).is_some_and(|(a,b)| !a.eq_ignore_ascii_case(&b))
                }) {
                    return Err(err("CONFLICT", "云端文件版本已变化，临时文件已保留，请刷新目录"));
                }
            }
            check(token)?;
            m.inner.core.ensure_session(generation)?;
        }
        return Err(err("CONTENT_MISMATCH", "下载校验未通过，已保留临时文件。重试将重新获取文件内容"));
    }
    cp.ready = true;
    cp.md5 = md5;
    cp.sha1 = sha1;
    cp.sha256 = sha256;
    let checkpoint_started = Instant::now();
    let saved = store(m, id, &cp);
    tel.add_download_checkpoint_time(checkpoint_started.elapsed());
    saved?;
    m.check_session()?;
    tel.set_stage("publish");
    let pub_start = Instant::now();
    publish_for_task(m, id, &name, &temp, &mut cp, token).await?;
    tel.add_publish_ms(pub_start.elapsed().as_millis() as u64);
    m.progress_with_telemetry(id, total, total, Some(tel))
}
type ExpectedDigests = (Option<String>, Option<String>, Option<String>);

fn verified_info_size(info: &serde_json::Value) -> Option<u64> {
    if info["sizeKnown"].as_bool() == Some(false) {
        return None;
    }
    let size = info["size"].as_u64()?;
    if size == 0 && info["sizeKnown"].as_bool() != Some(true) {
        return None;
    }
    Some(size)
}

fn file_digests(info: &serde_json::Value, fid: &str, total: u64) -> Result<ExpectedDigests> {
    if info["dir"] == true
        || info["fid"].as_str() != Some(fid)
        || verified_info_size(info) != Some(total)
    {
        return Err(err("CONFLICT", "云端文件已改变，请刷新目录后重新下载"));
    }
    let get = |key: &str| info[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    Ok((get("md5"), get("sha1"), get("sha256")))
}

fn digest_conflict(expected: [Option<&str>; 3], actual: [&str; 3]) -> Option<&'static str> {
    ["md5", "sha1", "sha256"].into_iter().enumerate().find_map(|(i, alg)| {
        expected[i].filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(actual[i])).map(|_| alg)
    })
}

fn invalidate_failed_digest(cp: &mut Checkpoint) {
    cp.ready = false;
    cp.parts.clear();
    cp.etag.clear();
    cp.single_prefix_len = 0;
    cp.single_prefix_sha256.clear();
    cp.sha1.clear();
    cp.md5.clear();
    cp.sha256.clear();
    cp.expected_crc64 = None;
}

async fn verify_ready_file(path: &Path, checkpoint: &Checkpoint, token: &CancellationToken) -> Result<bool> {
    let metadata = fs::symlink_metadata(path).await.map_err(io_err)?;
    if !metadata.is_file() || metadata.len() != checkpoint.total {
        return Ok(false);
    }
    if !checkpoint.sha256.is_empty() || !checkpoint.sha1.is_empty() || !checkpoint.md5.is_empty() {
        let sha256 = !checkpoint.sha256.is_empty();
        let sha1 = !sha256 && !checkpoint.sha1.is_empty();
        let md5 = !sha256 && !sha1;
        let (actual_md5, actual_sha1, actual_sha256) = hash_file_selected(path, md5, sha1, sha256, token).await?;
        return Ok((!md5 || actual_md5.eq_ignore_ascii_case(&checkpoint.md5))
            && (!sha1 || actual_sha1.eq_ignore_ascii_case(&checkpoint.sha1))
            && (!sha256 || actual_sha256.eq_ignore_ascii_case(&checkpoint.sha256)));
    }
    if checkpoint.total == 0 {
        return Ok(true);
    }
    // Multipart downloads without a cloud digest still have a SHA-256 for each verified part.
    if !valid_chunk_size(checkpoint.chunk_size)
        || checkpoint.parts.len() as u64 != checkpoint.total.div_ceil(checkpoint.chunk_size)
    {
        return Ok(false);
    }
    let proof = check_saved_parts(path, checkpoint, token)
        .await
        .map_err(|_| err("LOCAL_IO", "校验下载断点失败"))??;
    Ok(proof.invalid.is_empty())
}

#[derive(Default)]
struct SavedPartsProof {
    bytes: u64,
    invalid: Vec<u64>,
}

fn check_saved_parts(
    temp: &Path,
    cp: &Checkpoint,
    token: &CancellationToken,
) -> tokio::task::JoinHandle<Result<SavedPartsProof>> {
    let chunk_size = if valid_chunk_size(cp.chunk_size) {
        cp.chunk_size
    } else {
        PART
    };
    let path = temp.to_path_buf();
    let total = cp.total;
    let parts = cp.parts.clone();
    let tok = token.clone();
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(&path).map_err(io_err)?;
        let mut buf = vec![0u8; HASH_BUF_CAP];
        let mut proof = SavedPartsProof::default();
        for (index, done) in parts {
            check(&tok)?;
            if index >= total.div_ceil(chunk_size) {
                proof.invalid.push(index);
                continue;
            }
            let start = index * chunk_size;
            let len = chunk_size.min(total - start);
            if done.len != len {
                proof.invalid.push(index);
                continue;
            }
            file.seek(SeekFrom::Start(start)).map_err(io_err)?;
            let mut hash = digest::Context::new(&digest::SHA256);
            let mut left = len;
            let mut ok = true;
            while left > 0 {
                check(&tok)?;
                let cap = (left as usize).min(buf.len());
                let n = file.read(&mut buf[..cap]).map_err(io_err)?;
                if n == 0 {
                    ok = false;
                    break;
                }
                hash.update(&buf[..n]);
                left -= n as u64;
            }
            if !ok || hex::encode(hash.finish().as_ref()) != done.sha256 {
                proof.invalid.push(index);
            } else {
                proof.bytes += len;
            }
        }
        Ok(proof)
    })
}
/// Ensure `dir + sep + name + .{uuid}.qkdownloading` stays within classic Windows MAX_PATH (260)
/// when downloading deeply nested subdirectories, preserving extension and UTF-8 char boundaries.
fn fit_name_for_dir(dir: &Path, name: &str) -> String {
    let dir_len = dir.to_string_lossy().len();
    // Reserve room for path separator (1) + "(9999)" suffix (6) + ".{36-char-uuid}.qkdownloading" (51) + margin
    let overhead = dir_len.saturating_add(62);
    let max_name = 250usize.saturating_sub(overhead).max(24);
    let trimmed = name.trim_end_matches(['.', ' ']);
    let name = if trimmed.is_empty() { "file" } else { trimmed };
    if name.len() <= max_name {
        return if is_windows_reserved_name(name) {
            format!("_{name}")
        } else {
            name.to_string()
        };
    }
    let p = Path::new(name);
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| {
            let mut end = s.len().min(16);
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            format!(".{}", &s[..end])
        })
        .unwrap_or_default();
    let stem_raw = if ext.is_empty() {
        name
    } else {
        name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name)
    };
    let stem_budget = max_name.saturating_sub(ext.len()).max(8);
    let mut end = stem_raw.len().min(stem_budget);
    while !stem_raw.is_char_boundary(end) {
        end -= 1;
    }
    let stem = stem_raw[..end].trim_end_matches(['.', ' ']);
    let stem = if stem.is_empty() { "file" } else { stem };
    let mut out = format!("{stem}{ext}");
    if is_windows_reserved_name(&out) {
        out = format!("_{out}");
    }
    out
}

async fn reserve(m: &TransferManager, id: &str, dir: &Path, name: &str) -> Result<PathBuf> {
    let fitted = fit_name_for_dir(dir, name);
    let name = fitted.as_str();
    let p = Path::new(name);
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    for i in 0..10000 {
        let candidate = dir.join(if i == 0 {
            name.to_string()
        } else {
            format!("{stem}({i}){ext}")
        });
        let key = path_key(&candidate.to_string_lossy());
        // Check in-memory task reservations in O(N) without serializing all tasks to JSON on every attempt.
        let reserved = m.is_local_path_reserved(id, &key, path_key);
        if reserved || fs::try_exists(&candidate).await.map_err(io_err)? {
            continue;
        }
        // A create_new sidecar reserves the target against other processes; it contains no credentials.
        let lock = PathBuf::from(format!("{}.qkreserve", candidate.to_string_lossy()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&lock).await {
            Ok(mut f) => {
                f.write_all(id.as_bytes()).await.map_err(io_err)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(e)),
        }
    }
    Err(err("CONFLICT", "目标目录同名文件过多"))
}
async fn request_link_meta_timed(
    m: &TransferManager,
    id: &str,
    fid: &str,
    tel: &RunTelemetry,
    token: &CancellationToken,
) -> Result<DownloadLinkMeta> {
    let started = Instant::now();
    let share_ctx = m.task(id).ok().and_then(|t| t.share_context);
    let result = get_link_meta_with_switch(m, Some(id), fid, share_ctx.as_ref(), None, token).await;
    tel.add_link_ms(started.elapsed().as_millis() as u64);
    result
}

async fn request_link_timed(
    m: &TransferManager,
    id: &str,
    fid: &str,
    tel: &RunTelemetry,
    token: &CancellationToken,
) -> Result<String> {
    request_link_meta_timed(m, id, fid, tel, token)
        .await
        .map(|meta| meta.url)
}

#[derive(Clone, Copy)]
struct ProbeBudget {
    total: Duration,
    attempt: Duration,
    refresh: Duration,
    long_retry: bool,
}

impl ProbeBudget {
    fn attempt_limit(&self, completed: u32, refreshed: bool) -> Duration {
        if completed > 0 && refreshed && self.long_retry {
            // No new deadline: timeout_at caps this at the remaining total.
            self.total
        } else {
            self.attempt
        }
    }
}

async fn probe_download<Renewal>(
    m: &TransferManager,
    link: &mut String,
    tel: &RunTelemetry,
    token: &CancellationToken,
    budget: ProbeBudget,
    renew_link: impl Fn(Option<String>) -> Renewal,
) -> Result<reqwest::Response>
where
    Renewal: std::future::Future<Output = Result<String>> + Send,
{
    let deadline = tokio::time::Instant::now() + budget.total;
    let mut refreshed = false;
    let mut attempts = 0;
    loop {
        check(token)?;
        let started = tokio::time::Instant::now();
        if started >= deadline {
            return Err(probe_timeout());
        }
        let attempt = budget.attempt_limit(attempts, refreshed);
        let result = cancellable(token, async {
            tokio::time::timeout_at(
                deadline.min(started + attempt),
                send(m, link, Some((0, 0)), None, token, true),
            )
            .await
            .map_err(|_| probe_timeout())?
        })
        .await;
        tel.record_download_probe_request(started.elapsed());
        attempts += 1;
        if attempts == 3 || tokio::time::Instant::now() >= deadline {
            return result;
        }

        let expired = !refreshed
            && result.as_ref().is_ok_and(|response| response.status() == reqwest::StatusCode::FORBIDDEN);
        let auth_or_412 = result.as_ref().is_ok_and(|response| {
            matches!(
                response.status(),
                reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::PRECONDITION_FAILED
            )
        });
        let switch_node = !refreshed && result.as_ref().is_err_and(|error| {
            matches!(error.code.as_str(), "PROBE_CONNECT_FAILED" | "PROBE_CONNECT_TIMEOUT" | "PROBE_TIMEOUT")
        });
        let delay_ms = match &result {
            Ok(_) if expired => 0,
            Ok(response) if retryable_probe_status(response.status()) => 600,
            Err(error) if matches!(error.code.as_str(),
                "PROBE_CONNECT_FAILED" | "PROBE_CONNECT_TIMEOUT" | "PROBE_TIMEOUT" | "PROBE_TRANSPORT" | "NETWORK"
            ) => 400,
            _ => return result,
        };
        // Release the failed response without waiting for its body.
        drop(result);
        if auth_or_412 {
            flush_session_before_link_refresh(m, link, token).await;
        }
        if expired || switch_node {
            refreshed = true;
            tel.inc_link_refresh();
            tel.set_stage("get_link");
            let refresh_started = tokio::time::Instant::now();
            let renewed = cancellable(token, async {
                tokio::time::timeout_at(
                    deadline.min(refresh_started + budget.refresh),
                    renew_link(switch_node.then(|| link.clone())),
                )
                .await
                .map_err(|_| err("PROBE_LINK_TIMEOUT", "刷新下载链接超时，请稍后重试"))?
            })
            .await;
            tel.add_link_ms(refresh_started.elapsed().as_millis() as u64);
            match renewed {
                Ok(new_link) => *link = new_link,
                Err(error) if expired
                    || matches!(error.code.as_str(), "ABORTED" | "ACCOUNT_MISMATCH" | "NEED_LOGIN" | "AUTH_EXPIRED") =>
                {
                    return Err(error);
                }
                // A best-effort node switch can fail independently of the original link.
                Err(_) => {}
            }
            tel.set_stage("probe");
        }
        let backoff = tokio::time::Instant::now();
        let retry_at = backoff + Duration::from_millis(delay_ms << (attempts - 1));
        let waited = cancellable(token, async {
            tokio::time::sleep_until(deadline.min(retry_at)).await;
            Ok(())
        })
        .await;
        tel.add_probe_ms(backoff.elapsed().as_millis() as u64);
        waited?;
    }
}

fn probe_timeout() -> quark_core::Error {
    err("PROBE_TIMEOUT", "下载服务器未及时响应探测，请检查连接后重试")
}

fn retryable_probe_status(status: reqwest::StatusCode) -> bool {
    use reqwest::StatusCode;
    matches!(
        status,
        StatusCode::PRECONDITION_FAILED
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::REQUEST_TIMEOUT
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

async fn drain_range_probe(mut response: reqwest::Response, range: bool, token: &CancellationToken) -> Result<()> {
    // Only the known one-byte success body is worth draining for connection reuse.
    if range && response.content_length() == Some(1) {
        cancellable(token, async {
            let _ = tokio::time::timeout(Duration::from_secs(1), response.chunk()).await;
            Ok(())
        })
        .await?;
    }
    Ok(())
}

fn build_download_payload(
    fid: &str,
    sc: Option<&ShareDownloadContext>,
    old_dl_url: Option<&str>,
) -> serde_json::Value {
    let mut payload = json!({"fids": [fid], "support_error_code": ["41060"], "dns_sw": "open"});
    if let Some(old) = old_dl_url.filter(|s| !s.is_empty()) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("old_dl_url".into(), json!(old));
        }
    }
    if let Some(ctx) = sc {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("pwd_id".into(), json!(ctx.pwd_id));
            obj.insert("stoken".into(), json!(ctx.stoken));
            obj.insert("fids_token".into(), json!([ctx.share_fid_token]));
        }
    }
    payload
}

async fn get_link_meta_with_switch(
    m: &TransferManager,
    task_id: Option<&str>,
    fid: &str,
    share_ctx: Option<&ShareDownloadContext>,
    old_dl_url: Option<&str>,
    token: &CancellationToken,
) -> Result<DownloadLinkMeta> {
    let generation = m.bound_generation()?;
    let env = match cancellable(
        token,
        m.inner.core.post_in_session(
            generation,
            "/1/clouddrive/file/download",
            build_download_payload(fid, share_ctx, old_dl_url),
        ),
    )
    .await
    {
        Ok(env) => env,
        Err(e) if (e.code == "SHARE_STOKEN_EXPIRED" || e.biz_code == Some(41016)) && share_ctx.is_some() => {
            let ctx = share_ctx.unwrap();
            let refreshed = cancellable(
                token,
                m.inner.core.post_in_session(
                    generation,
                    "/1/clouddrive/share/sharepage/token",
                    json!({
                        "pwd_id": ctx.pwd_id,
                        "passcode": ctx.passcode.as_deref().unwrap_or(""),
                        "support_visit_limit_private_share": true,
                    }),
                ),
            )
            .await?;
            let next_stoken = refreshed["data"]["stoken"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| err("SHARE_STOKEN_EXPIRED", "分享访问凭证已过期，请重新解析"))?
                .to_owned();
            if let Some(id) = task_id {
                let updated = next_stoken.clone();
                let _ = m.update(
                    id,
                    |t| {
                        if let Some(sc) = &mut t.share_context {
                            sc.stoken = updated;
                        }
                    },
                    true,
                );
            }
            let next_ctx = ShareDownloadContext {
                pwd_id: ctx.pwd_id.clone(),
                stoken: next_stoken,
                share_fid_token: ctx.share_fid_token.clone(),
                passcode: ctx.passcode.clone(),
            };
            cancellable(
                token,
                m.inner.core.post_in_session(
                    generation,
                    "/1/clouddrive/file/download",
                    build_download_payload(fid, Some(&next_ctx), old_dl_url),
                ),
            )
            .await?
        }
        Err(e) => return Err(e),
    };

    let list = env["data"]
        .as_array()
        .or_else(|| env["data"]["list"].as_array())
        .ok_or_else(|| err("SERVER", "服务端未返回下载链接"))?;
    let rec = select_download_record(list, fid)?;
    let (_, meta) = parse_download_link_record(rec)
        .ok_or_else(|| err("SERVER", "服务端未返回下载链接"))?;
    Ok(meta)
}

pub(super) fn select_download_record<'a>(list: &'a [serde_json::Value], fid: &str) -> Result<&'a serde_json::Value> {
    if let [only] = list {
        if only["fid"].is_null() || only["fid"] == "" {
            return Ok(only);
        }
    }
    let mut matches = list.iter().filter(|r| r["fid"].as_str() == Some(fid));
    let target = matches.next().ok_or_else(|| err("SERVER", "未返回目标文件的下载链接，请刷新目录"))?;
    if matches.next().is_some() {
        return Err(err("CONFLICT", "下载链接重复，请刷新目录"));
    }
    Ok(target)
}

fn parse_download_link_record(rec: &serde_json::Value) -> Option<(Option<String>, DownloadLinkMeta)> {
    let url = rec["download_url"]
        .as_str()
        .or_else(|| rec["url"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let rec_fid = rec["fid"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let name = rec["file_name"]
        .as_str()
        .or_else(|| rec["name"].as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let size = rec["size"].as_u64().or_else(|| {
        rec["size"]
            .as_str()
            .and_then(|s| s.trim().parse::<u64>().ok())
    });
    let hash_field = |k: &str, expected_len: usize| {
        rec[k]
            .as_str()
            .filter(|s| s.len() == expected_len && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase)
    };
    Some((
        rec_fid,
        DownloadLinkMeta {
            url,
            name,
            size,
            // File-link md5 is not an authoritative content digest.
            md5: None,
            sha1: hash_field("sha1", 40),
            sha256: hash_field("sha256", 64),
        },
    ))
}

fn take_cached_download_link(
    m: &TransferManager,
    generation: u64,
    fid: &str,
) -> Option<DownloadLinkMeta> {
    let mut cache = m.inner.engine.download_link_cache.lock().unwrap();
    cache.retain(|(g, _), entry| {
        *g == generation && entry.fetched_at.elapsed() < super::DOWNLOAD_LINK_CACHE_TTL
    });
    cache
        .remove(&(generation, fid.to_owned()))
        .filter(|entry| entry.size.is_some())
        .map(|entry| DownloadLinkMeta {
            url: entry.url,
            name: entry.name,
            size: entry.size,
            md5: entry.md5,
            sha1: entry.sha1,
            sha256: entry.sha256,
        })
}

async fn try_take_or_prefetch_small_link(
    m: &TransferManager,
    fid: &str,
    generation: u64,
    token: &CancellationToken,
) -> Option<DownloadLinkMeta> {
    try_take_or_prefetch_small_link_with(m, fid, generation, token, |payload| async move {
        m.inner
            .core
            .post_in_session(generation, "/1/clouddrive/file/download", payload)
            .await
    })
    .await
}

async fn try_take_or_prefetch_small_link_with<F, Fut>(
    m: &TransferManager,
    fid: &str,
    generation: u64,
    token: &CancellationToken,
    fetch: F,
) -> Option<DownloadLinkMeta>
where
    F: FnOnce(serde_json::Value) -> Fut,
    Fut: std::future::Future<Output = crate::manager::Result<serde_json::Value>>,
{
    if let Some(hit) = take_cached_download_link(m, generation, fid) {
        return Some(hit);
    }
    let _batch_guard = cancellable(token, async {
        Ok(m.inner.engine.download_batch_lock.lock().await)
    })
    .await
    .ok()?;
    if let Some(hit) = take_cached_download_link(m, generation, fid) {
        return Some(hit);
    }
    let mut batch_fids = Vec::with_capacity(24);
    batch_fids.push(fid.to_owned());
    batch_fids.extend(m.small_regular_download_fids(fid, 23));
    let payload = json!({"fids": batch_fids, "support_error_code": ["41060"], "dns_sw": "open"});
    let env = cancellable(token, fetch(payload)).await.ok()?;
    let list = env["data"]
        .as_array()
        .or_else(|| env["data"]["list"].as_array())?;
    let now = Instant::now();
    let mut current = None;
    // No unrequested or ambiguous response may populate the cache.
    let mut seen = std::collections::HashSet::new();
    let mut duplicates = std::collections::HashSet::new();
    for rec in list {
        if let Some(key) = rec["fid"].as_str().map(str::trim) {
            if !seen.insert(key) { duplicates.insert(key); }
        }
    }
    let mut cache = m.inner.engine.download_link_cache.lock().unwrap();
    cache.retain(|(g, _), entry| {
        *g == generation && entry.fetched_at.elapsed() < super::DOWNLOAD_LINK_CACHE_TTL
    });
    let single_request = batch_fids.len() == 1 && list.len() == 1;
    for rec in list {
        let Some((rec_fid_opt, meta)) = parse_download_link_record(rec) else {
            continue;
        };
        if meta.size.is_none() {
            continue;
        }
        let rec_fid = match rec_fid_opt {
            Some(f) => f,
            None if single_request => fid.to_owned(),
            None => continue,
        };
        if !batch_fids.contains(&rec_fid) || duplicates.contains(rec_fid.as_str()) {
            continue;
        }
        if rec_fid == fid && current.is_none() {
            current = Some(meta);
        } else if cache.len() < super::DOWNLOAD_LINK_CACHE_CAP {
            cache.insert(
                (generation, rec_fid),
                super::CachedDownloadLink {
                    fetched_at: now,
                    url: meta.url,
                    name: meta.name,
                    size: meta.size,
                    md5: meta.md5,
                    sha1: meta.sha1,
                    sha256: meta.sha256,
                },
            );
        }
    }
    current
}

async fn create_empty_download_file(
    temp: &Path,
    (need_md5, need_sha1): (bool, bool),
) -> Result<Option<(String, String, String)>> {
    match fs::symlink_metadata(temp).await {
        Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() => {
            return Err(err("CONFLICT", "下载临时路径已被替换"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_err(error)),
    }
    let temp_path = temp.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
        }
        let file = options.open(&temp_path).map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
        Ok::<(), quark_core::Error>(())
    })
    .await
    .unwrap_or_else(|_| Err(err("LOCAL_IO", "创建空下载文件失败")))?;
    let md5 = if need_md5 {
        hex::encode(Md5::digest([]))
    } else {
        String::new()
    };
    let sha1 = if need_sha1 {
        hex::encode(digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &[]).as_ref())
    } else {
        String::new()
    };
    let sha256 = hex::encode(digest::digest(&digest::SHA256, &[]).as_ref());
    Ok(Some((md5, sha1, sha256)))
}
fn permitted_cookie_host(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|h| h == "quark.cn" || h.ends_with(".quark.cn"))
}
fn strong_etag(value: &str) -> Option<&str> {
    let bytes = value.as_bytes();
    (bytes.len() >= 2
        && bytes[0] == b'"'
        && bytes[bytes.len() - 1] == b'"'
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|b| *b >= 0x21 && *b != b'"' && *b != 0x7f))
    .then_some(value)
}
fn validate_etag(response: &reqwest::Response, expected: &str) -> Result<()> {
    if !expected.is_empty()
        && response.headers().get("etag").and_then(|h| h.to_str().ok()) != Some(expected)
    {
        return Err(err(
            "CONFLICT",
            "下载对象的 ETag 已改变或丢失，未拼接不同版本",
        ));
    }
    Ok(())
}
fn validate_encoding(response: &reqwest::Response) -> Result<()> {
    if response
        .headers()
        .get("content-encoding")
        .is_some_and(|h| h.as_bytes() != b"identity")
    {
        return Err(err("CONTENT_MISMATCH", "下载响应使用了非预期压缩编码"));
    }
    Ok(())
}
fn connections(settings: &serde_json::Value, total: u64, active_downloads: usize) -> usize {
    match settings["downloadStrategy"].as_str().unwrap_or("auto") {
        "sequential" => 1,
        "parallel" => settings["downloadParallel"].as_u64().unwrap_or(16).max(1) as usize,
        _ if total <= 16 * PART => {
            let budget = (GLOBAL_AUTO_SOCKET_BUDGET / active_downloads.max(1)).max(2);
            budget.min(total.div_ceil(PART).clamp(1, 4) as usize)
        }
        _ => (GLOBAL_AUTO_SOCKET_BUDGET / active_downloads.max(1)).max(2),
    }
}

const NORMAL_TIER_GLOBAL_SOCKET_BUDGET: usize = 12;

fn effective_max_parallel(
    settings: &serde_json::Value,
    total: u64,
    active_downloads: usize,
    member_tier: &str,
) -> usize {
    let raw = connections(settings, total, active_downloads);
    if member_tier.eq_ignore_ascii_case("NORMAL") && raw > 4 {
        let tier_cap = (NORMAL_TIER_GLOBAL_SOCKET_BUDGET / active_downloads.max(1)).clamp(2, 8);
        raw.min(tier_cap)
    } else {
        raw
    }
}

fn should_refresh_slow_node(code: &str, attempt: u32) -> bool {
    (code == "STALL_TIMEOUT" && attempt >= 1)
        || (matches!(code, "NETWORK" | "RATE_LIMIT") && attempt >= 2)
}

#[allow(clippy::too_many_arguments)]
fn check_live_aimd_downshift(
    tel: &RunTelemetry,
    last_observed_live_retries: &mut u64,
    threshold: u32,
    effective_parallel: &mut usize,
    min_parallel: usize,
    ramp_locked: &mut bool,
    recent_retries: &mut u32,
    clean_streak: &mut u32,
) {
    let live_retries = tel.part_retries.load(Ordering::Relaxed);
    if *effective_parallel > min_parallel
        && live_retries.saturating_sub(*last_observed_live_retries) >= u64::from(threshold)
    {
        *effective_parallel = (*effective_parallel / 2).max(min_parallel);
        *ramp_locked = true;
        *recent_retries = 0;
        *clean_streak = 0;
        *last_observed_live_retries = live_retries;
        tel.record_aimd_downshift(*effective_parallel);
    }
}
async fn send(
    m: &TransferManager,
    url: &str,
    range: Option<(u64, u64)>,
    etag: Option<&str>,
    token: &CancellationToken,
    probe: bool,
) -> Result<reqwest::Response> {
    send_ex(m, url, range, etag, token, probe, false).await
}

async fn send_ex(
    m: &TransferManager,
    url: &str,
    range: Option<(u64, u64)>,
    etag: Option<&str>,
    token: &CancellationToken,
    probe: bool,
    fast: bool,
) -> Result<reqwest::Response> {
    send_ex_with_http(m, url, range, etag, token, probe, fast, false).await
}

#[allow(clippy::too_many_arguments)]
async fn send_ex_with_http(
    m: &TransferManager,
    url: &str,
    range: Option<(u64, u64)>,
    _etag: Option<&str>,
    token: &CancellationToken,
    probe: bool,
    _fast: bool,
    allow_http80: bool,
) -> Result<reqwest::Response> {
    let mut url = reqwest::Url::parse(url).map_err(|_| err("SERVER", "下载链接无效"))?;
    for _ in 0..6 {
        m.check_session()?;
        let effective_url = super::oss_protocol::maybe_downgrade_data_url_to_http80(&url, allow_http80);
        let http80_permitted = allow_http80
            && effective_url.scheme() == "http"
            && effective_url
                .host_str()
                .is_some_and(|h| h.to_ascii_lowercase().ends_with(".pds.quark.cn"));
        if effective_url.scheme() != "https"
            && !http80_permitted
            && !(cfg!(test)
                && effective_url.scheme() == "http"
                && effective_url.host_str() == Some("127.0.0.1"))
        {
            return Err(err("SERVER", "下载链接必须使用 HTTPS"));
        }
        let regime = inspect_download_regime(effective_url.as_str());
        let host = effective_url.host_str().unwrap_or("");
        let client = m
            .inner
            .engine
            .download_client_for(regime, range.is_none() && !probe, host);
        let mut req = client
            .get(effective_url.clone())
            .header(
                "cache-control",
                "no-store, no-cache, must-revalidate, proxy-revalidate, max-age=0",
            )
            .header("referer", "https://pan.quark.cn/");
        if permitted_cookie_host(&effective_url) {
            let cookie_str = m.inner.core.cookie_header_for_url(&url);
            if !cookie_str.is_empty() {
                let mut cookie = reqwest::header::HeaderValue::from_str(&cookie_str)
                    .map_err(|_| err("INVALID_ARG", "Cookie 格式无效"))?;
                cookie.set_sensitive(true);
                req = req.header("cookie", cookie);
            }
        }
        if let Some((start, end)) = range {
            req = req.header("range", format!("bytes={start}-{end}"));
        }
        m.check_session()?;
        let response = cancellable(token, async {
            tokio::time::timeout(Duration::from_secs(60), req.send())
                .await
                .map_err(|_| err("NETWORK", "下载响应超时"))?
                .map_err(|error| {
                    if !probe {
                        return net_err(error);
                    }
                    match (error.is_connect(), error.is_timeout()) {
                        (true, true) => err("PROBE_CONNECT_TIMEOUT", "连接下载服务器超时，请稍后重试"),
                        (true, false) => err("PROBE_CONNECT_FAILED", "无法连接下载服务器，请检查网络或代理"),
                        (false, true) => probe_timeout(),
                        (false, false) => err("PROBE_TRANSPORT", "下载探测连接中断，请检查网络后重试"),
                    }
                })
        })
        .await?;
        m.check_session()?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get("location")
                .and_then(|s| s.to_str().ok())
                .ok_or_else(|| err("SERVER", "下载重定向缺少地址"))?;
            url = url
                .join(location)
                .map_err(|_| err("SERVER", "下载重定向地址无效"))?;
            continue;
        }
        return Ok(response);
    }
    Err(err("NETWORK", "下载重定向次数过多"))
}

#[cfg(test)]
#[allow(dead_code)]
async fn send_body_request(
    m: &TransferManager,
    url: &str,
    range: Option<(u64, u64)>,
    etag: Option<&str>,
    token: &CancellationToken,
    tel: Option<&RunTelemetry>,
) -> Result<reqwest::Response> {
    send_body_request_ex(m, url, range, etag, token, tel, false).await
}

async fn send_body_request_ex(
    m: &TransferManager,
    url: &str,
    range: Option<(u64, u64)>,
    etag: Option<&str>,
    token: &CancellationToken,
    tel: Option<&RunTelemetry>,
    fast: bool,
) -> Result<reqwest::Response> {
    send_body_request_with_http(m, url, range, etag, token, tel, fast, false).await
}

#[allow(clippy::too_many_arguments)]
async fn send_body_request_with_http(
    m: &TransferManager,
    url: &str,
    range: Option<(u64, u64)>,
    etag: Option<&str>,
    token: &CancellationToken,
    tel: Option<&RunTelemetry>,
    fast: bool,
    allow_http80: bool,
) -> Result<reqwest::Response> {
    let start = Instant::now();
    let result = send_ex_with_http(m, url, range, etag, token, false, fast, allow_http80).await;
    if let Some(tel) = tel {
        tel.add_download_request_time(start.elapsed());
    }
    result
}

fn http_error(status: reqwest::StatusCode) -> quark_core::Error {
    let mut e = if status == reqwest::StatusCode::PRECONDITION_FAILED {
        err("RATE_LIMIT", "下载节点触发限流校验（HTTP 412），正在退避重试")
    } else if status == reqwest::StatusCode::FORBIDDEN {
        err("LINK_EXPIRED", "下载链接已过期")
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        err("RATE_LIMIT", "下载请求过于频繁，正在限速重试")
    } else if matches!(
        status,
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE
    ) {
        err("NOT_FOUND", format!("下载资源不可用（HTTP {}）", status.as_u16()))
    } else if status == reqwest::StatusCode::BAD_REQUEST {
        err("SERVER", "下载服务器拒绝请求（HTTP 400）")
    } else {
        err(
            "NETWORK",
            format!("下载服务器返回 HTTP {}", status.as_u16()),
        )
    };
    e.http_status = Some(status.as_u16());
    e
}
#[cfg(test)]
async fn multipart(
    m: &TransferManager,
    id: &str,
    fid: &str,
    link: &str,
    temp: &Path,
    cp: &mut Checkpoint,
    token: &CancellationToken,
) -> Result<()> {
    multipart_with_tel(m, id, fid, link, temp, cp, token, None).await
}
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn multipart_with_tel(
    m: &TransferManager,
    id: &str,
    fid: &str,
    link: &str,
    temp: &Path,
    cp: &mut Checkpoint,
    token: &CancellationToken,
    tel: Option<&Arc<RunTelemetry>>,
) -> Result<()> {
    multipart_with_tel_ex(
        m,
        id,
        fid,
        link,
        temp,
        cp,
        token,
        tel,
        false,
        None,
        None,
        None,
        false,
        false,
        (false, false, false),
    )
    .await
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
async fn multipart_with_tel_ex(
    m: &TransferManager,
    id: &str,
    fid: &str,
    link: &str,
    temp: &Path,
    cp: &mut Checkpoint,
    token: &CancellationToken,
    tel: Option<&Arc<RunTelemetry>>,
    fast: bool,
    fixed_lanes: Option<usize>,
    fast_cfg: Option<u64>,
    limiter: Option<&Arc<TransferRateLimiter>>,
    seeded_part_zero: bool,
    allow_http80: bool,
    hash_needs: (bool, bool, bool),
) -> Result<Option<(String, String, String)>> {
    let chunk_size = if valid_chunk_size(cp.chunk_size) {
        cp.chunk_size
    } else {
        PART
    };
    let count = cp.total.div_ceil(chunk_size);
    let settings = m.inner.core.settings();
    let tuning = super::EngineTuning::from_profile(&m.inner.core.tuning());
    let strategy_pref = settings["downloadStrategy"].as_str().unwrap_or("auto");
    let member_tier = m.inner.core.member_tier();
    let regime = inspect_download_regime(link);
    struct CappedBucketGuard {
        manager: TransferManager,
        id: String,
    }
    impl Drop for CappedBucketGuard {
        fn drop(&mut self) {
            self.manager.set_capped_large_download(&self.id, false);
        }
    }
    let _capped_guard = (cp.total > crate::manager::SMALL_DOWNLOAD_CONCURRENCY_THRESHOLD_BYTES
        && matches!(regime, DownloadRegime::DriveCapped(_)))
    .then(|| {
        m.set_capped_large_download(id, true);
        CappedBucketGuard {
            manager: m.clone(),
            id: id.to_owned(),
        }
    });
    let (regime_init_parallel, max_parallel, use_regime_ramp) = if let Some(fixed) = fixed_lanes {
        let p = fixed.max(1);
        (p, p, false)
    } else if regime != DownloadRegime::Generic {
        regime_parallel_plan(
            &settings,
            cp.total,
            count,
            m.active_large_download_count(),
            &member_tier,
            regime,
        )
    } else {
        let max_p = effective_max_parallel(
            &settings,
            cp.total,
            m.active_large_download_count(),
            &member_tier,
        );
        (max_p, max_p, false)
    };
    // Generic loopback/unknown hosts keep the legacy conservative trial; Quark CDN regimes
    // (`DriveUncapped`, `PdsOrigin`, `DriveCapped`) use fast multiplicative-doubling ramp.
    let auto_ramp = !use_regime_ramp
        && regime == DownloadRegime::Generic
        && !fast
        && fixed_lanes.is_none()
        && strategy_pref == "auto"
        && max_parallel > AUTO_RAMP_INITIAL_PARALLEL
        && count > 4;
    let compact_trial = count <= 32;
    let min_parallel = if fixed_lanes.is_some() {
        max_parallel.max(1)
    } else {
        tuning.aimd_min_parallel.min(max_parallel).max(1)
    };
    let mut effective_parallel = if use_regime_ramp {
        regime_init_parallel.min(max_parallel).max(1)
    } else if auto_ramp {
        AUTO_RAMP_INITIAL_PARALLEL.min(max_parallel)
    } else {
        max_parallel
    };
    let mut ramp_locked = !auto_ramp;
    let mut ramp_window_parts: u32 = 0;
    let mut ramp_window_start = Instant::now();
    let mut initial_window_bps = 0;
    let mut ramp_prev_bps: u64 = 0;
    let mut baseline_window_parts = None;
    let mut confirm_parallel_trial = false;
    let mut trial_bps = 0;
    let mut trial_midpoint = None;
    let mut ramp_transition_parts = 0;
    let mut recent_retries: u32 = 0;
    let mut clean_streak: u32 = 0;
    if let Some(tel) = tel {
        tel.set_parallel(effective_parallel);
        tel.set_chunk_size(chunk_size);
    }
    let shared_link = Arc::new(SharedLink::for_task_ex(
        link.to_string(),
        id,
        fast,
        fast_cfg,
        allow_http80,
    ));
    let retry_window = Arc::new(Mutex::new(RetryWindow::new(Duration::from_secs(15), 4)));
    // Audit fix #5: open temp file via TOCTOU-free O_NOFOLLOW helper instead of plain OpenOptions.
    let shared_file = Arc::new(open_owned_temp_sync(temp, false, true, false, false)?);
    let mut cursor = 0u64;
    let mut repairs = VecDeque::new();
    let mut workers: JoinSet<PartWorkerOutcome> = JoinSet::new();
    let mut in_flight: HashMap<u64, InFlightPart> = HashMap::new();
    let mut completed_durations: VecDeque<Duration> = VecDeque::with_capacity(32);
    let tail_hedge_eligible = !matches!(
        regime,
        DownloadRegime::DriveCapped(_) | DownloadRegime::DriveFastTransfer
    ) && chunk_size <= TAIL_HEDGE_MAX_CHUNK_BYTES
        && count >= 6;
    let mut hedged_parts: HashSet<u64> = HashSet::new();
    let mut active_hedge: Option<(u64, CancellationToken)> = None;
    let mut hedge_tasks: JoinSet<HedgeWorkerOutcome> = JoinSet::new();
    let mut pending_hedge_commits: HashMap<u64, (Vec<u8>, DonePart)> = HashMap::new();
    let mut hedge_tick = tokio::time::interval(Duration::from_millis(500));
    hedge_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut throttle_window_start = Instant::now();
    let mut throttle_window_bytes = tel.map_or(0, |t| t.transferred_bytes.load(Ordering::Relaxed));
    let workers_token = token.child_token();
    let _cancel_workers = workers_token.clone().drop_guard();
    let mut failure = None;
    let mut complete = if seeded_part_zero {
        cp.parts.get(&0).map_or(0, |p| p.len)
    } else {
        0
    };
    let wire_bytes = |tel: &RunTelemetry| tel.transferred_bytes.load(Ordering::Relaxed);
    let retries_at_start = tel.map_or(0, |tel| tel.part_retries.load(Ordering::Relaxed));
    let mut last_observed_live_retries: u64 = retries_at_start;
    let mut ramp_window_start_bytes = tel.map_or(0, |tel| wire_bytes(tel));
    let mut regime_ramp = use_regime_ramp.then(|| {
        RegimeRampState::new(
            regime,
            effective_parallel,
            max_parallel,
            min_parallel,
            ramp_window_start_bytes,
        )
    });
    let mut unsaved_parts: u32 = 0;
    let mut last_flush = tokio::time::Instant::now();
    let mut checkpoint_write = None;
    m.progress_with_telemetry(id, complete, cp.total, tel.map(Arc::as_ref))?;
    let live = Arc::new(Mutex::new(LiveProgress::new(complete)));
    // Sample actual response bytes, independent of the throttled display updates.
    let rate_bytes = || tel.map_or_else(|| live.lock().unwrap().received(), |tel| wire_bytes(tel));
    let verification_started = Instant::now();
    let mut verification = (!seeded_part_zero && !cp.parts.is_empty()).then(|| {
        if let Some(tel) = tel {
            tel.set_resumed(true);
        }
        check_saved_parts(temp, cp, &workers_token)
    });
    let (wm_need_md5, wm_need_sha1, wm_need_sha256) = hash_needs;
    let wm_need_crc64 = cp.expected_crc64.is_some();
    let mut watermark_part: u64 = 0;
    let mut watermark_hasher = WatermarkHasher::spawn(
        temp,
        cp.total,
        wm_need_md5,
        wm_need_sha1,
        wm_need_sha256,
        wm_need_crc64,
        workers_token.clone(),
    );
    if verification.is_none() {
        while watermark_part < count && cp.parts.contains_key(&watermark_part) {
            let start = watermark_part * chunk_size;
            let len = chunk_size.min(cp.total - start);
            if let Some(ref mut wm) = watermark_hasher {
                wm.advance(start..start + len);
            }
            watermark_part += 1;
        }
    }
    loop {
        if regime != DownloadRegime::Generic && m.inner.engine.anti_throttle.is_throttled() {
            if let Some(tel) = tel {
                tel.mark_throttle_guard_triggered();
            }
            if let Some(ref mut rr) = regime_ramp {
                rr.locked = true;
            }
            ramp_locked = true;
            if effective_parallel > 4 {
                effective_parallel = 4.min(max_parallel).max(min_parallel);
                if let Some(ref mut rr) = regime_ramp {
                    rr.current = effective_parallel;
                }
                if let Some(tel) = tel {
                    tel.set_parallel(effective_parallel);
                }
            }
        }
        if tuning.aimd_enabled {
            if let Some(tel) = tel {
                let prev_p = effective_parallel;
                check_live_aimd_downshift(
                    tel,
                    &mut last_observed_live_retries,
                    tuning.aimd_retry_threshold,
                    &mut effective_parallel,
                    min_parallel,
                    &mut ramp_locked,
                    &mut recent_retries,
                    &mut clean_streak,
                );
                if effective_parallel < prev_p {
                    if let Some(ref mut rr) = regime_ramp {
                        rr.on_retry_or_congestion();
                        rr.current = effective_parallel;
                    }
                }
            }
        }
        while failure.is_none() && workers.len() < effective_parallel {
            let index = match repairs.pop_front() {
                Some(index) => index,
                None if cursor < count => {
                    let index = cursor;
                    cursor += 1;
                    index
                }
                None => break,
            };
            // Saved ranges belong to the verifier until it has checked their digests.
            if cp.parts.contains_key(&index) {
                continue;
            }
            let live = live.clone();
            let manager = m.clone();
            let task_id = id.to_string();
            let total = cp.total;
            let progress_tel = tel.cloned();
            let progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |bytes| {
                let mut live = live.lock().unwrap();
                let received = live.record(index, bytes);
                let _ = manager.progress_with_telemetry(&task_id, received, total, progress_tel.as_deref());
            });
            let manager = m.clone();
            let fid = fid.to_owned();
            let shared_link = shared_link.clone();
            let retry_window = retry_window.clone();
            let shared_file = shared_file.clone();
            let etag = cp.etag.clone();
            let part_token = workers_token.child_token();
            let part_started = Instant::now();
            in_flight.insert(
                index,
                InFlightPart {
                    started_at: part_started,
                    cancel: part_token.clone(),
                },
            );
            let part_tel = tel.cloned();
            let part_limiter = limiter.cloned();
            workers.spawn(async move {
                let res = fetch_part_file_ex(
                    &manager, &fid, shared_link, Some(retry_window), shared_file, index, chunk_size, total,
                    etag, part_token, Some(progress), part_tel.as_deref(), fast, part_limiter.as_deref(),
                )
                .await;
                (index, res, part_started.elapsed())
            });
        }
        if checkpoint_write.is_none()
            && unsaved_parts > 0
            && (workers.is_empty()
                || unsaved_parts >= 16
                || last_flush.elapsed() >= Duration::from_millis(1500))
        {
            let manager = m.clone();
            let task_id = id.to_owned();
            let snapshot = cp.clone();
            let checkpoint_tel = tel.cloned();
            // Serialize disk writes per download, so an older snapshot can never replace a newer one.
            checkpoint_write = Some(tokio::task::spawn_blocking(move || {
                let start = Instant::now();
                let saved = store(&manager, &task_id, &snapshot);
                if let Some(tel) = checkpoint_tel {
                    tel.add_download_checkpoint_time(start.elapsed());
                }
                saved
            }));
            unsaved_parts = 0;
            last_flush = tokio::time::Instant::now();
        }
        let next = tokio::select! {
            biased;
            saved = async { checkpoint_write.as_mut().unwrap().await }, if checkpoint_write.is_some() => {
                checkpoint_write = None;
                let result = saved.unwrap_or_else(|_| Err(err("LOCAL_IO", "保存下载进度失败")));
                if let Err(e) = result {
                    if failure.is_none() {
                        failure = Some(e);
                        workers_token.cancel();
                    }
                }
                continue;
            }
            checked = async { verification.as_mut().unwrap().await }, if verification.is_some() => {
                verification = None;
                let result = checked.unwrap_or_else(|_| Err(err("LOCAL_IO", "校验下载断点失败")));
                if let Some(tel) = tel {
                    let elapsed_ms = verification_started.elapsed().as_millis() as u64;
                    tel.add_hash_ms(elapsed_ms);
                    let verified_bytes = result.as_ref().map_or(0, |proof| proof.bytes);
                    tel.record_download_resume_verification(elapsed_ms, verified_bytes);
                }
                match result {
                    Ok(proof) => {
                        if !proof.invalid.is_empty() {
                            unsaved_parts = unsaved_parts.saturating_add(1);
                        }
                        for index in proof.invalid {
                            cp.parts.remove(&index);
                            if index < cursor {
                                repairs.push_back(index);
                            }
                        }
                        while watermark_part < count && cp.parts.contains_key(&watermark_part) {
                            let start = watermark_part * chunk_size;
                            let len = chunk_size.min(cp.total - start);
                            if let Some(ref mut wm) = watermark_hasher {
                                wm.advance(start..start + len);
                            }
                            watermark_part += 1;
                        }
                        if proof.bytes > 0 && failure.is_none() {
                            complete += proof.bytes;
                            // Reused bytes count toward completion, not connection speed.
                            if tel.is_none() {
                                ramp_window_start_bytes += proof.bytes;
                                if let Some(ref mut rr) = regime_ramp {
                                    rr.window_start_bytes += proof.bytes;
                                }
                            }
                            let progress = {
                                let mut live = live.lock().unwrap();
                                live.completed = complete;
                                m.reset_sample(id);
                                m.progress_with_telemetry(id, live.received(), cp.total, tel.map(Arc::as_ref))
                            };
                            if let Err(e) = progress {
                                failure = Some(e);
                                workers_token.cancel();
                            }
                        }
                    }
                    Err(e) if failure.is_none() => {
                        if let Some(tel) = tel {
                            tel.set_stage("verify_parts");
                        }
                        failure = Some(e);
                        workers_token.cancel();
                    }
                    Err(_) => {}
                }
                continue;
            }
            hedged = hedge_tasks.join_next(), if !hedge_tasks.is_empty() => {
                if let Some(Ok((h_idx, outcome))) = hedged {
                    if active_hedge.as_ref().is_some_and(|(hi, _)| *hi == h_idx) {
                        active_hedge = None;
                    }
                    if let Ok((bytes, done)) = outcome {
                        if failure.is_none() && !cp.parts.contains_key(&h_idx) {
                            if let Some(flight) = in_flight.get(&h_idx) {
                                // Queue the verified hedge payload and cancel the stalled worker;
                                // disk write happens only after the original worker exits cleanly,
                                // guaranteeing zero overlapping positional writes.
                                pending_hedge_commits.insert(h_idx, (bytes, done));
                                flight.cancel.cancel();
                            }
                        }
                    }
                } else {
                    active_hedge = None;
                }
                continue;
            }
            _ = hedge_tick.tick(), if failure.is_none()
                && tail_hedge_eligible
                && !m.inner.engine.anti_throttle.is_throttled()
                && cursor >= count
                && repairs.is_empty()
                && active_hedge.is_none()
                && hedge_tasks.is_empty()
                && !in_flight.is_empty()
                && completed_durations.len() >= 4 =>
            {
                if let Some(p50) = median_duration(&completed_durations) {
                    if let Some(h_idx) = pick_tail_hedge_candidate(
                        &in_flight,
                        &hedged_parts,
                        p50,
                        TAIL_HEDGE_MIN_ELAPSED,
                        Instant::now(),
                    ) {
                        hedged_parts.insert(h_idx);
                        let h_tok = workers_token.child_token();
                        active_hedge = Some((h_idx, h_tok.clone()));
                        let h_manager = m.clone();
                        let h_fid = fid.to_owned();
                        let h_link = shared_link.clone();
                        let h_etag = cp.etag.clone();
                        let h_total = cp.total;
                        let h_tel = tel.cloned();
                        let h_limiter = limiter.cloned();
                        hedge_tasks.spawn(async move {
                            let res = fetch_part_buffered(
                                &h_manager,
                                &h_fid,
                                h_link,
                                h_idx,
                                chunk_size,
                                h_total,
                                h_etag,
                                h_tok,
                                h_tel.as_deref(),
                                h_limiter.as_deref(),
                            )
                            .await;
                            (h_idx, res)
                        });
                    }
                }
                continue;
            }
            next = workers.join_next(), if !workers.is_empty() => next,
            else => break,
        };
        let Some(joined) = next else {
            break;
        };
        let (worker_index, worker_res, part_elapsed) = match joined {
            Ok(tuple) => tuple,
            Err(_) => {
                if failure.is_none() {
                    failure = Some(err("SYSTEM", "下载分片任务异常退出"));
                    workers_token.cancel();
                }
                continue;
            }
        };
        in_flight.remove(&worker_index);
        if active_hedge.as_ref().is_some_and(|(hi, _)| *hi == worker_index) {
            if let Some((_, h_tok)) = active_hedge.take() {
                h_tok.cancel();
            }
        }
        let (result, hedged_win) = if let Some((h_bytes, h_done)) = pending_hedge_commits.remove(&worker_index) {
            match worker_res {
                Ok(ok) => (Ok(ok), false),
                Err(_) => {
                    if failure.is_some() || token.is_cancelled() {
                        (Err(err("ABORTED", "下载已停止")), false)
                    } else {
                        let write_file = shared_file.clone();
                        let offset = worker_index * chunk_size;
                        let written = tokio::task::spawn_blocking(move || {
                            write_exact_at(&write_file, offset, &h_bytes).map_err(io_err)
                        })
                        .await
                        .unwrap_or_else(|_| Err(err("LOCAL_IO", "写入对冲分片失败")));
                        (written.map(|()| (worker_index, h_done, 0)), true)
                    }
                }
            }
        } else {
            (worker_res, false)
        };
        match result {
            Ok((index, done, part_retries_used)) => {
                if regime != DownloadRegime::Generic
                    && limiter.is_none()
                    && throttle_window_start.elapsed() >= Duration::from_secs(5)
                {
                    let now_bytes = rate_bytes();
                    let delta = now_bytes.saturating_sub(throttle_window_bytes);
                    let win_bps = ramp_rate(delta, throttle_window_start.elapsed());
                    let active_w = workers.len().max(1);
                    if m.inner.engine.anti_throttle.observe_window_speed(
                        active_w,
                        win_bps / (active_w as u64),
                        Instant::now(),
                    ) {
                        if let Some(tel) = tel {
                            tel.mark_throttle_guard_triggered();
                        }
                    }
                    throttle_window_start = Instant::now();
                    throttle_window_bytes = now_bytes;
                }
                if !hedged_win && part_retries_used == 0 {
                    if completed_durations.len() >= 32 {
                        completed_durations.pop_front();
                    }
                    completed_durations.push_back(part_elapsed);
                }
                if let Some(ref mut rr) = regime_ramp {
                    if part_retries_used > 0 {
                        clean_streak = 0;
                        effective_parallel = rr.on_retry_or_congestion();
                        if let Some(tel) = tel {
                            tel.set_parallel(effective_parallel);
                            check_live_aimd_downshift(
                                tel,
                                &mut last_observed_live_retries,
                                tuning.aimd_retry_threshold,
                                &mut effective_parallel,
                                min_parallel,
                                &mut ramp_locked,
                                &mut recent_retries,
                                &mut clean_streak,
                            );
                            rr.current = effective_parallel;
                        }
                    } else {
                        clean_streak = clean_streak.saturating_add(1);
                        let no_new_retries = tel.is_none_or(|t| {
                            t.part_retries.load(Ordering::Relaxed) == last_observed_live_retries
                        });
                        if no_new_retries {
                            let remaining = count.saturating_sub(cp.parts.len() as u64 + 1);
                            let now_bytes = rate_bytes();
                            let elapsed = rr.window_start.elapsed();
                            if let Some(next_p) = rr.on_clean_part(
                                now_bytes,
                                elapsed,
                                remaining,
                                REGIME_RAMP_MIN_WINDOW,
                            ) {
                                effective_parallel = next_p;
                                if let Some(tel) = tel {
                                    tel.set_parallel(effective_parallel);
                                }
                            }
                        } else {
                            effective_parallel = rr.on_retry_or_congestion();
                            if let Some(tel) = tel {
                                tel.set_parallel(effective_parallel);
                            }
                        }
                    }
                } else if tuning.aimd_enabled && max_parallel > min_parallel {
                    if part_retries_used > 0 {
                        clean_streak = 0;
                        if (confirm_parallel_trial || trial_bps > 0) && !ramp_locked {
                            effective_parallel = AUTO_RAMP_INITIAL_PARALLEL.min(max_parallel);
                            if let Some(tel) = tel {
                                tel.set_parallel(effective_parallel);
                            }
                        }
                        ramp_locked = true;
                        if let Some(tel) = tel {
                            check_live_aimd_downshift(
                                tel,
                                &mut last_observed_live_retries,
                                tuning.aimd_retry_threshold,
                                &mut effective_parallel,
                                min_parallel,
                                &mut ramp_locked,
                                &mut recent_retries,
                                &mut clean_streak,
                            );
                        } else {
                            recent_retries = recent_retries.saturating_add(part_retries_used);
                            if recent_retries >= tuning.aimd_retry_threshold
                                && effective_parallel > min_parallel
                            {
                                effective_parallel = (effective_parallel / 2).max(min_parallel);
                                recent_retries = 0;
                            }
                        }
                    } else {
                        clean_streak = clean_streak.saturating_add(1);
                        if !ramp_locked && ramp_transition_parts > 0 {
                            // In-flight responses from the prior worker count can arrive
                            // in a burst. Measure after the new worker count settles.
                            ramp_transition_parts -= 1;
                            if ramp_transition_parts == 0 {
                                ramp_window_start = Instant::now();
                                ramp_window_start_bytes = rate_bytes();
                            }
                        } else if !ramp_locked && tel.is_none_or(|tel| tel.part_retries.load(Ordering::Relaxed) == retries_at_start) {
                            ramp_window_parts = ramp_window_parts.saturating_add(1);
                            let window_parts = match baseline_window_parts {
                                Some(parts) => parts,
                                None if confirm_parallel_trial || trial_bps > 0 => {
                                    effective_parallel as u32 * if compact_trial { 1 } else { 2 }
                                }
                                None => 4,
                            };
                            if confirm_parallel_trial && !compact_trial && ramp_window_parts == window_parts / 2 {
                                trial_midpoint = Some((
                                    rate_bytes().saturating_sub(ramp_window_start_bytes),
                                    ramp_window_start.elapsed(),
                                ));
                            }
                            if ramp_window_parts >= window_parts {
                                let received = rate_bytes();
                                let window_bps = sustained_rate(
                                    received.saturating_sub(ramp_window_start_bytes),
                                    ramp_window_start.elapsed(),
                                    trial_midpoint.take(),
                                );
                                let remaining = count.saturating_sub(cp.parts.len() as u64 + 1);
                                let enough_for_fast_trial = remaining >= (workers.len() + 4 + 2) as u64;
                                if ramp_prev_bps == 0 {
                                    let trial_parallel = (effective_parallel + 2).min(max_parallel);
                                    let trial_parts = if compact_trial {
                                        compact_trial_parts(effective_parallel, trial_parallel)
                                    } else {
                                        (3 * (trial_parallel + effective_parallel) + trial_parallel) as u64
                                    };
                                    let slow_baseline = window_bps < AUTO_RAMP_MIN_EXPAND_BPS
                                        || (baseline_window_parts.is_some() && initial_window_bps < AUTO_RAMP_MIN_EXPAND_BPS);
                                    let needs_confirmation = compact_trial || slow_baseline;
                                    let required_parts = if needs_confirmation {
                                        trial_parts
                                    } else {
                                        (workers.len() + 4 + 2) as u64
                                    };
                                    if baseline_window_parts.is_none() {
                                        // Connection and file startup can make the first window
                                        // slower even when extra connections add no real throughput.
                                        let baseline_parts = if slow_baseline && !compact_trial {
                                            effective_parallel as u32 * 2
                                        } else {
                                            4
                                        };
                                        if window_bps > 0 && remaining >= required_parts + u64::from(baseline_parts) {
                                            baseline_window_parts = Some(baseline_parts);
                                            initial_window_bps = window_bps;
                                        } else {
                                            ramp_locked = true;
                                        }
                                    } else if window_bps > 0 && remaining >= required_parts {
                                        confirm_parallel_trial = needs_confirmation;
                                        baseline_window_parts = None;
                                        effective_parallel = trial_parallel;
                                        ramp_transition_parts = if confirm_parallel_trial && !compact_trial {
                                            trial_parallel
                                        } else {
                                            workers.len()
                                        };
                                        // A stalled baseline can make the same connection look faster on a retry.
                                        ramp_prev_bps = initial_window_bps.max(window_bps);
                                        if let Some(tel) = tel {
                                            tel.set_parallel(effective_parallel);
                                        }
                                    } else {
                                        ramp_locked = true;
                                    }
                                } else if confirm_parallel_trial {
                                    // Recheck the baseline after the trial. A slow first window can
                                    // reflect local contention that cleared during the trial.
                                    let base = AUTO_RAMP_INITIAL_PARALLEL.min(max_parallel);
                                    let can_recheck = !compact_trial || remaining >= (workers.len() + base + 2) as u64;
                                    confirm_parallel_trial = false;
                                    if can_recheck && measured_gain(ramp_prev_bps, window_bps, 115) {
                                        effective_parallel = base;
                                        trial_bps = window_bps;
                                        ramp_transition_parts = workers.len();
                                    } else {
                                        effective_parallel = base;
                                        ramp_locked = true;
                                    }
                                    if let Some(tel) = tel {
                                        tel.set_parallel(effective_parallel);
                                    }
                                } else if trial_bps > 0 {
                                    let baseline = ramp_prev_bps.max(window_bps);
                                    if window_bps > 0 && measured_gain(baseline, trial_bps, 115) {
                                        effective_parallel = (effective_parallel + 2).min(max_parallel);
                                        if let Some(tel) = tel {
                                            tel.set_parallel(effective_parallel);
                                        }
                                    }
                                    ramp_locked = true;
                                } else if measured_gain(ramp_prev_bps, window_bps, 115) {
                                    if effective_parallel < max_parallel && enough_for_fast_trial {
                                        effective_parallel = (effective_parallel + 2).min(max_parallel);
                                        ramp_prev_bps = window_bps;
                                        ramp_transition_parts = workers.len();
                                        if let Some(tel) = tel {
                                            tel.set_parallel(effective_parallel);
                                        }
                                    } else {
                                        ramp_locked = true;
                                    }
                                } else {
                                    effective_parallel = effective_parallel.saturating_sub(2)
                                        .max(AUTO_RAMP_INITIAL_PARALLEL);
                                    if let Some(tel) = tel {
                                        tel.set_parallel(effective_parallel);
                                    }
                                    ramp_locked = true;
                                }
                                ramp_window_parts = 0;
                                ramp_window_start = Instant::now();
                                ramp_window_start_bytes = received;
                            }
                        } else if ramp_locked
                            && clean_streak >= tuning.aimd_recover_clean_parts
                        {
                            if !auto_ramp && effective_parallel < max_parallel {
                                effective_parallel += 1;
                                if let Some(tel) = tel {
                                    tel.set_parallel(effective_parallel);
                                }
                            }
                            clean_streak = 0;
                            recent_retries = recent_retries.saturating_sub(1);
                        }
                    }
                }
                complete += done.len;
                let progress = {
                    let mut live = live.lock().unwrap();
                    let received = live.complete(index, complete);
                    m.progress_with_telemetry(id, received, cp.total, tel.map(Arc::as_ref))
                };
                cp.parts.insert(index, done);
                if verification.is_none() {
                    while watermark_part < count && cp.parts.contains_key(&watermark_part) {
                        let start = watermark_part * chunk_size;
                        let len = chunk_size.min(cp.total - start);
                        if let Some(ref mut wm) = watermark_hasher {
                            wm.advance(start..start + len);
                        }
                        watermark_part += 1;
                    }
                }
                unsaved_parts += 1;
                if let Err(e) = progress {
                    if failure.is_none() {
                        failure = Some(e);
                        workers_token.cancel();
                    }
                }
            }
            Err(e) => {
                if failure.is_none() {
                    failure = Some(e);
                    workers_token.cancel();
                }
            }
        }
    }
    if let Some((_, h_tok)) = active_hedge.take() {
        h_tok.cancel();
    }
    if let Some(e) = failure {
        return Err(e);
    }
    if cp.parts.len() as u64 != count {
        return Err(err("CONTENT_MISMATCH", "下载仍有未完成分片"));
    }
    if let Some(mut wm) = watermark_hasher {
        while watermark_part < count && cp.parts.contains_key(&watermark_part) {
            let start = watermark_part * chunk_size;
            let len = chunk_size.min(cp.total - start);
            wm.advance(start..start + len);
            watermark_part += 1;
        }
        let wm_started = Instant::now();
        if let Some((md5, sha1, sha256, crc64)) = wm.finish().await? {
            if let Some(tel) = tel {
                tel.add_hash_ms(wm_started.elapsed().as_millis() as u64);
            }
            if let Some(expected_crc) = cp.expected_crc64 {
                if crc64 != expected_crc {
                    shared_link.trip_http80_to_https();
                    cp.parts.clear();
                    if !allow_http80 {
                        cp.expected_crc64 = None;
                    }
                    reset_owned_temp_for_multipart(temp, cp.total).await?;
                    let _ = store(m, id, cp);
                    return Err(err("CONTENT_MISMATCH", "下载文件 CRC64 校验不符，已重置分片并回退 HTTPS 重试"));
                }
            }
            if wm_need_md5 || wm_need_sha1 || wm_need_sha256 || wm_need_crc64 {
                return Ok(Some((md5, sha1, sha256)));
            }
        }
    }
    Ok(None)
}
fn write_buffer(
    file: Arc<std::fs::File>,
    offset: u64,
    mut buf: Vec<u8>,
) -> tokio::task::JoinHandle<Result<Vec<u8>>> {
    tokio::task::spawn_blocking(move || {
        write_exact_at(&file, offset, &buf).map_err(io_err)?;
        buf.clear();
        Ok(buf)
    })
}

async fn finish_write(job: tokio::task::JoinHandle<Result<Vec<u8>>>) -> Result<Vec<u8>> {
    job.await.map_err(|_| err("LOCAL_IO", "写入下载临时文件失败"))?
}

#[cfg(test)]
async fn download_body(
    response: reqwest::Response,
    file: Arc<std::fs::File>,
    range: Range<u64>,
    token: &CancellationToken,
    tel: Option<&RunTelemetry>,
    hash: impl FnMut(&[u8]),
    progress: impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    download_body_limited(response, file, range, token, tel, None, hash, progress).await
}

#[allow(clippy::too_many_arguments)]
async fn download_body_limited(
    response: reqwest::Response,
    file: Arc<std::fs::File>,
    range: Range<u64>,
    token: &CancellationToken,
    tel: Option<&RunTelemetry>,
    limiter: Option<&TransferRateLimiter>,
    mut hash: impl FnMut(&[u8]),
    mut progress: impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    let active_response = tel.map(RunTelemetry::download_response_started);
    let protocol = response.version();
    if let Some(tel) = tel {
        tel.set_cdn_host_class(&cdn_host_class(response.url()));
        if let Some(cache) = cdn_cache_status(response.headers()) {
            tel.record_cdn_cache(cache);
        }
    }
    let mut stream = response.bytes_stream();
    let length = range.end - range.start;
    let mut offset = range.start;
    let mut received = 0u64;
    let mut last_reported = 0u64;
    let mut last_report_at = Instant::now();
    let mut buffer = Vec::with_capacity(length.min(WRITE_BUF_CAP as u64) as usize);
    let mut pending = None;
    let mut read_wait = Duration::ZERO;
    let mut write_wait = Duration::ZERO;
    let mut hash_work = Duration::ZERO;
    let body: Result<()> = async {
        loop {
            let read_start = Instant::now();
            let chunk = cancellable(token, async {
                tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next())
                    .await
                    .map_err(|_| err("STALL_TIMEOUT", "下载连接长时间无响应，正在重连"))?
                    .transpose()
                    .map_err(net_err)
            })
            .await;
            read_wait += read_start.elapsed();
            let Some(chunk) = chunk? else {
                break;
            };
            if let Some(lim) = limiter {
                lim.acquire(chunk.len(), token).await?;
            }
            let bytes = chunk.len() as u64;
            if received == 0 && bytes > 0 {
                if let Some(tel) = tel {
                    tel.observe_download_first_byte();
                }
            }
            if bytes > length - received {
                return Err(err("CONTENT_MISMATCH", "下载响应超出请求范围"));
            }
            let hash_start = Instant::now();
            hash(&chunk);
            hash_work += hash_start.elapsed();
            received += bytes;
            if let Some(tel) = tel {
                tel.add_wire_bytes(bytes);
            }
            let mut remaining = chunk.as_ref();
            while !remaining.is_empty() {
                let take = remaining.len().min(WRITE_BUF_CAP - buffer.len());
                let (next, rest) = remaining.split_at(take);
                buffer.extend_from_slice(next);
                remaining = rest;
                if buffer.len() < WRITE_BUF_CAP {
                    continue;
                }
                // Let network polling and hashing keep going while one positional write completes.
                let next_offset = offset + buffer.len() as u64;
                let spare = if let Some(job) = pending.take() {
                    let wait_start = Instant::now();
                    let spare = finish_write(job).await;
                    write_wait += wait_start.elapsed();
                    spare?
                } else {
                    Vec::with_capacity((range.end - next_offset).min(WRITE_BUF_CAP as u64) as usize)
                };
                pending = Some(write_buffer(
                    file.clone(),
                    offset,
                    std::mem::replace(&mut buffer, spare),
                ));
                offset = next_offset;
            }
            if received - last_reported >= 256 * 1024
                || last_report_at.elapsed() >= Duration::from_millis(120)
            {
                progress(received)?;
                last_reported = received;
                last_report_at = Instant::now();
            }
        }
        if received != length {
            return Err(err("CONTENT_MISMATCH", "下载响应不完整"));
        }
        Ok(())
    }
    .await;
    drop(active_response);
    // Even a canceled or truncated response must drain its issued write before a
    // retry or cleanup can reuse the same range or path.
    let write_start = Instant::now();
    let disk: Result<()> = async {
        if let Some(job) = pending {
            finish_write(job).await?;
        }
        if body.is_ok() && !buffer.is_empty() {
            finish_write(write_buffer(file, offset, buffer)).await?;
        }
        Ok(())
    }
    .await;
    write_wait += write_start.elapsed();
    if let Some(tel) = tel {
        tel.add_download_body_metrics(protocol, read_wait, write_wait, hash_work);
    }
    body?;
    disk?;
    if received != last_reported {
        progress(received)?;
    }
    Ok(())
}
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn fetch_part_file(
    m: &TransferManager,
    fid: &str,
    shared_link: Arc<SharedLink>,
    retry_window: Option<Arc<Mutex<RetryWindow>>>,
    file: Arc<std::fs::File>,
    index: u64,
    chunk_size: u64,
    total: u64,
    etag: String,
    token: CancellationToken,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    tel: Option<&RunTelemetry>,
) -> Result<(u64, DonePart, u32)> {
    fetch_part_file_ex(
        m,
        fid,
        shared_link,
        retry_window,
        file,
        index,
        chunk_size,
        total,
        etag,
        token,
        on_progress,
        tel,
        false,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_part_file_ex(
    m: &TransferManager,
    fid: &str,
    shared_link: Arc<SharedLink>,
    retry_window: Option<Arc<Mutex<RetryWindow>>>,
    file: Arc<std::fs::File>,
    index: u64,
    chunk_size: u64,
    total: u64,
    etag: String,
    token: CancellationToken,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    tel: Option<&RunTelemetry>,
    _fast: bool,
    limiter: Option<&TransferRateLimiter>,
) -> Result<(u64, DonePart, u32)> {
    let _slot = cancellable(&token, async {
        m.inner.engine.download_slots
            .acquire()
            .await
            .map_err(|_| err("ABORTED", "下载已停止"))
    })
    .await?;
    let start = index * chunk_size;
    let length = chunk_size.min(total - start);
    let mut consecutive_412 = 0u32;
    for attempt in 0..5u32 {
        check(&token)?;
        let (mut link, mut link_gen) = shared_link.current();
        match shared_link
            .refresh_if_near_expiry(link_gen, m, fid, &token, tel)
            .await
        {
            Ok((refreshed, refreshed_gen)) => {
                link = refreshed;
                link_gen = refreshed_gen;
            }
            Err(e) if matches!(e.code.as_str(), "ABORTED" | "FAST_CHANNEL_LOST") => {
                return Err(e);
            }
            Err(_) => {}
        }
        if let Some(progress) = &on_progress {
            if attempt > 0 {
                progress(0);
            }
        }
        let mut peer_info: Option<(String, std::net::IpAddr)> = None;
        let part_started = Instant::now();
        let result = async {
            let is_fast = shared_link.is_fast();
            let allow_http = shared_link.allow_http80();
            let response = send_body_request_with_http(
                m,
                &link,
                Some((start, start + length - 1)),
                Some(&etag),
                &token,
                tel,
                is_fast,
                allow_http,
            )
            .await?;
            if let (Some(host), Some(addr)) = (response.url().host_str(), response.remote_addr()) {
                peer_info = Some((host.to_owned(), addr.ip()));
            }
            if m.inner.engine.anti_throttle.observe_qos_headers(response.headers()) {
                if let Some(tel) = tel {
                    tel.mark_throttle_guard_triggered();
                }
            }
            if response.status() == reqwest::StatusCode::PRECONDITION_FAILED {
                // Audit fix #6: distinguish real ETag version drift from CDN 412 rate limit.
                if let Some(resp_etag) = response
                    .headers()
                    .get("etag")
                    .and_then(|s| s.to_str().ok())
                    .and_then(strong_etag)
                {
                    if !etag.is_empty() && resp_etag != etag {
                        return Err(err("CONFLICT", "下载过程中云端文件已改变，未拼接不同版本"));
                    }
                }
                if let Some(tel) = tel {
                    tel.inc_http_412();
                }
            }
            if response.status().is_success() {
                validate_encoding(&response)?;
                validate_etag(&response, &etag)?;
            }
            if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                return Err(if response.status() == reqwest::StatusCode::OK {
                    err("RANGE_UNSUPPORTED", "服务器忽略 Range，切换完整下载")
                } else {
                    http_error(response.status())
                });
            }
            if content_range(
                response
                    .headers()
                    .get("content-range")
                    .and_then(|s| s.to_str().ok())
                    .unwrap_or(""),
            ) != Some((start, start + length - 1, total))
            {
                return Err(err("CONTENT_MISMATCH", "分片响应范围与请求不符"));
            }
            if let Some(cl) = response.content_length() {
                if cl != length {
                    return Err(err("CONTENT_MISMATCH", "分片 Content-Length 不符"));
                }
            }
            let mut hash = digest::Context::new(&digest::SHA256);
            download_body_limited(
                response,
                file.clone(),
                start..start + length,
                &token,
                tel,
                limiter,
                |chunk| hash.update(chunk),
                |received| {
                    if let Some(progress) = &on_progress {
                        progress(received);
                    }
                    Ok(())
                },
            )
            .await?;
            Ok((
                index,
                DonePart {
                    len: length,
                    sha256: hex::encode(hash.finish().as_ref()),
                },
                attempt,
            ))
        }
        .await;
        match result {
            Ok(v) => {
                if let Some((host, ip)) = peer_info.as_ref() {
                    m.inner
                        .engine
                        .dns_pool
                        .record_sample(host, *ip, length, part_started.elapsed());
                }
                return Ok(v);
            }
            Err(e)
                if attempt < 4
                    && [
                        "NETWORK",
                        "STALL_TIMEOUT",
                        "RATE_LIMIT",
                        "LINK_EXPIRED",
                        "CONTENT_MISMATCH",
                    ]
                    .contains(&e.code.as_str()) =>
            {
                if let Some((host, ip)) = peer_info.as_ref() {
                    if matches!(e.code.as_str(), "NETWORK" | "STALL_TIMEOUT" | "RATE_LIMIT") {
                        m.inner.engine.dns_pool.record_error(host, *ip);
                    }
                }
                if let Some(tel) = tel {
                    tel.inc_retry();
                    if e.code == "STALL_TIMEOUT" {
                        tel.inc_stall_restart();
                    }
                    if let Some(st) = e.http_status {
                        tel.set_http_status(st);
                    }
                }
                if e.code == "CONTENT_MISMATCH" && shared_link.trip_http80_to_https() {
                    // Safety guard #4: any integrity mismatch over HTTP/80 immediately trips
                    // the circuit-breaker back to HTTPS for this and all subsequent retries.
                }
                if matches!(e.http_status, Some(403 | 412)) {
                    shared_link.maybe_flush_session(m, &link, &token).await;
                }
                if e.code == "LINK_EXPIRED" {
                    let _ = shared_link
                        .refresh_if_stale(link_gen, m, fid, &token, tel)
                        .await?;
                } else {
                    let window_triggered = retry_window.as_ref().is_some_and(|w| {
                        matches!(e.code.as_str(), "NETWORK" | "TIMEOUT" | "STALL_TIMEOUT" | "RATE_LIMIT")
                            && w.lock()
                                .unwrap()
                                .record_code_and_should_switch(Instant::now(), &e.code)
                    });
                    if window_triggered || should_refresh_slow_node(&e.code, attempt) {
                        shared_link
                            .refresh_for_slow_node(link_gen, m, fid, &token, tel)
                            .await?;
                    }
                }
                if e.http_status == Some(412) {
                    consecutive_412 += 1;
                    if shared_link.is_fast() && consecutive_412 >= 3 {
                        return Err(err("FAST_CDN_412", "快传节点触发 412，切换普通通道"));
                    }
                    // Audit fix #6: on standard path, after 2 consecutive 412s probe without If-Match
                    // to detect genuine cloud file modification (ETag drift) vs CDN rate limit.
                    if !shared_link.is_fast() && consecutive_412 == 2 && !etag.is_empty() {
                        if let Ok(probe_resp) =
                            send_ex(m, &link, Some((0, 0)), None, &token, true, false).await
                        {
                            if let Some(new_etag) = probe_resp
                                .headers()
                                .get("etag")
                                .and_then(|s| s.to_str().ok())
                                .and_then(strong_etag)
                            {
                                if new_etag != etag {
                                    return Err(err(
                                        "CONFLICT",
                                        "下载过程中云端文件已改变，未拼接不同版本",
                                    ));
                                }
                            }
                        }
                    }
                } else {
                    consecutive_412 = 0;
                }
                let base_ms = if e.code == "RATE_LIMIT" {
                    800
                } else if e.code == "STALL_TIMEOUT" {
                    150
                } else {
                    400
                };
                let backoff_ms = (base_ms * (1u64 << attempt)).min(8000) + (index % 7) * 40;
                cancellable(&token, async {
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    Ok(())
                })
                .await?;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}
/// Single-shot, memory-buffered speculative hedge fetch for tail stragglers.
/// Never writes to `shared_file` directly so it cannot race with the stalled original worker;
/// the caller writes the verified bytes only after the original worker has exited.
#[allow(clippy::too_many_arguments)]
async fn fetch_part_buffered(
    m: &TransferManager,
    fid: &str,
    shared_link: Arc<SharedLink>,
    index: u64,
    chunk_size: u64,
    total: u64,
    etag: String,
    token: CancellationToken,
    tel: Option<&RunTelemetry>,
    limiter: Option<&TransferRateLimiter>,
) -> Result<(Vec<u8>, DonePart)> {
    let start = index * chunk_size;
    let length = chunk_size.min(total - start);
    if length > TAIL_HEDGE_MAX_CHUNK_BYTES {
        return Err(err("INVALID_ARG", "对冲分片大小超过上限"));
    }
    let _slot = cancellable(&token, async {
        m.inner
            .engine
            .download_slots
            .acquire()
            .await
            .map_err(|_| err("ABORTED", "对冲分片已停止"))
    })
    .await?;
    check(&token)?;
    let (mut link, link_gen) = shared_link.current();
    if let Ok((refreshed, _)) = shared_link
        .refresh_if_near_expiry(link_gen, m, fid, &token, tel)
        .await
    {
        link = refreshed;
    }
    let is_fast = shared_link.is_fast();
    let allow_http = shared_link.allow_http80();
    let started = Instant::now();
    let response = send_body_request_with_http(
        m,
        &link,
        Some((start, start + length - 1)),
        Some(&etag),
        &token,
        tel,
        is_fast,
        allow_http,
    )
    .await?;
    let peer_info = response
        .url()
        .host_str()
        .zip(response.remote_addr())
        .map(|(h, a)| (h.to_owned(), a.ip()));
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        if let Some((host, ip)) = peer_info.as_ref() {
            m.inner.engine.dns_pool.record_error(host, *ip);
        }
        return Err(http_error(response.status()));
    }
    validate_encoding(&response)?;
    validate_etag(&response, &etag)?;
    if content_range(
        response
            .headers()
            .get("content-range")
            .and_then(|s| s.to_str().ok())
            .unwrap_or(""),
    ) != Some((start, start + length - 1, total))
    {
        return Err(err("CONTENT_MISMATCH", "对冲分片响应范围与请求不符"));
    }
    if let Some(cl) = response.content_length() {
        if cl != length {
            return Err(err("CONTENT_MISMATCH", "对冲分片 Content-Length 不符"));
        }
    }
    let active_response = tel.map(RunTelemetry::download_response_started);
    let mut stream = response.bytes_stream();
    let mut buf = Vec::with_capacity(length as usize);
    let mut hash = digest::Context::new(&digest::SHA256);
    while let Some(chunk) = cancellable(&token, async {
        tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next())
            .await
            .map_err(|_| err("STALL_TIMEOUT", "对冲分片无响应"))?
            .transpose()
            .map_err(net_err)
    })
    .await?
    {
        if let Some(lim) = limiter {
            lim.acquire(chunk.len(), &token).await?;
        }
        if buf.len() as u64 + chunk.len() as u64 > length {
            return Err(err("CONTENT_MISMATCH", "对冲分片超出请求范围"));
        }
        hash.update(&chunk);
        buf.extend_from_slice(&chunk);
        if let Some(tel) = tel {
            tel.add_wire_bytes(chunk.len() as u64);
        }
    }
    drop(active_response);
    if buf.len() as u64 != length {
        if let Some((host, ip)) = peer_info.as_ref() {
            m.inner.engine.dns_pool.record_error(host, *ip);
        }
        return Err(err("CONTENT_MISMATCH", "对冲分片响应不完整"));
    }
    if let Some((host, ip)) = peer_info.as_ref() {
        m.inner
            .engine
            .dns_pool
            .record_sample(host, *ip, length, started.elapsed());
    }
    Ok((
        buf,
        DonePart {
            len: length,
            sha256: hex::encode(hash.finish().as_ref()),
        },
    ))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn fetch_part(
    m: &TransferManager,
    fid: &str,
    link: &str,
    temp: &Path,
    index: u64,
    total: u64,
    etag: String,
    token: CancellationToken,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
) -> Result<(u64, DonePart)> {
    let file = Arc::new(
        std::fs::OpenOptions::new()
            .write(true)
            .open(temp)
            .map_err(io_err)?,
    );
    let shared_link = Arc::new(SharedLink::new(link.to_string()));
    let (idx, done, _) = fetch_part_file(
        m,
        fid,
        shared_link,
        None,
        file,
        index,
        PART,
        total,
        etag,
        token,
        on_progress,
        None,
    )
    .await?;
    Ok((idx, done))
}
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn single_with_tel(
    m: &TransferManager,
    id: &str,
    fid: &str,
    link: &str,
    temp: &Path,
    cp: &mut Checkpoint,
    token: &CancellationToken,
    tel: Option<&RunTelemetry>,
    legacy_checksums: (bool, bool),
) -> Result<Option<(String, String, String)>> {
    single_with_tel_ex(m, id, fid, link, temp, cp, token, tel, legacy_checksums, false, None, None).await
}

#[allow(clippy::too_many_arguments)]
async fn single_with_tel_ex(
    m: &TransferManager,
    id: &str,
    fid: &str,
    link: &str,
    temp: &Path,
    cp: &mut Checkpoint,
    token: &CancellationToken,
    tel: Option<&RunTelemetry>,
    (need_md5, need_sha1): (bool, bool),
    fast: bool,
    fast_cfg: Option<u64>,
    limiter: Option<&Arc<TransferRateLimiter>>,
) -> Result<Option<(String, String, String)>> {
    if let Some(tel) = tel {
        tel.set_parallel(1);
    }
    let _slot = cancellable(token, async {
        m.inner.engine.download_slots
            .acquire()
            .await
            .map_err(|_| err("ABORTED", "下载已停止"))
    })
    .await?;
    let mut link = link.to_string();
    let initial_now_secs = unix_now_secs();
    let mut proactive_lead_secs = compute_proactive_lead_secs_str(&link, initial_now_secs);
    let mut last_proactive_refresh: Option<Instant> =
        is_short_ttl_url_str(&link, initial_now_secs).then(Instant::now);
    if !cp.parts.is_empty() {
        cp.parts.clear();
        store(m, id, cp)?;
    }
    let mut consecutive_412 = 0u32;
    for attempt in 0..5u32 {
        if attempt > 0 {
            m.reset_sample(id);
        }
        // Skip proactive refresh on attempt 0 (link was freshly minted in `run()`), and
        // enforce dynamic TTL lead + cooldown on subsequent retry attempts.
        if attempt > 0
            && should_single_proactively_refresh(
                &link,
                proactive_lead_secs,
                last_proactive_refresh,
                unix_now_secs(),
                Instant::now(),
            )
        {
            last_proactive_refresh = Some(Instant::now());
            if fast {
                if let Some(generation) = fast_cfg {
                    if let super::fast_transfer::FastOutcome::Ready(fl) = m
                        .inner
                        .engine
                        .fast_transfer
                        .mint_fast_download_link(m, id, generation, fid, token)
                        .await
                    {
                        if let Some(tel) = tel {
                            tel.inc_link_refresh();
                        }
                        link = fl.url;
                        proactive_lead_secs =
                            compute_proactive_lead_secs_str(&link, unix_now_secs());
                        last_proactive_refresh = Some(Instant::now());
                    }
                }
            } else {
                let share_ctx = m.task(id).ok().and_then(|t| t.share_context);
                if let Ok(meta) =
                    get_link_meta_with_switch(m, Some(id), fid, share_ctx.as_ref(), None, token)
                        .await
                {
                    if let Some(tel) = tel {
                        tel.inc_link_refresh();
                    }
                    link = meta.url;
                    proactive_lead_secs = compute_proactive_lead_secs_str(&link, unix_now_secs());
                    last_proactive_refresh = Some(Instant::now());
                }
            }
        }
        // D04: only resume single-stream partial file if prefix length & SHA-256 verify cleanly.
        let resume_offset = if !cp.etag.is_empty()
            && cp.total > 0
            && cp.single_prefix_len > 0
            && cp.single_prefix_len < cp.total
            && !cp.single_prefix_sha256.is_empty()
        {
            let verified_prefix = match open_owned_temp_sync(temp, true, true, false, false) {
                Ok(f) => {
                    let file_len = f.metadata().map(|m| m.len()).unwrap_or(0);
                    if file_len >= cp.single_prefix_len {
                        let expected_len = cp.single_prefix_len;
                        let matched = matches!(
                            hash_file_prefix_sha256(temp, expected_len).await,
                            Ok(Some(actual)) if actual.eq_ignore_ascii_case(&cp.single_prefix_sha256)
                        );
                        if matched {
                            if file_len > expected_len {
                                f.set_len(expected_len).map_err(io_err)?;
                            }
                            expected_len
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                }
                Err(_) => 0,
            };
            if verified_prefix == 0 {
                cp.single_prefix_len = 0;
                cp.single_prefix_sha256.clear();
                let _ = store(m, id, cp);
            }
            verified_prefix
        } else {
            if cp.single_prefix_len > 0 || !cp.single_prefix_sha256.is_empty() {
                cp.single_prefix_len = 0;
                cp.single_prefix_sha256.clear();
                let _ = store(m, id, cp);
            }
            0
        };
        let result = async {
            let range_req = (resume_offset > 0).then_some((resume_offset, cp.total - 1));
            let response = send_body_request_ex(
                m,
                &link,
                range_req,
                if range_req.is_some() {
                    Some(&cp.etag)
                } else {
                    None
                },
                token,
                tel,
                fast,
            )
            .await?;
            if response.status() == reqwest::StatusCode::PRECONDITION_FAILED {
                // G23: distinguish real ETag version drift from CDN 412 rate limit (matching fetch_part_file_ex).
                if let Some(resp_etag) = response
                    .headers()
                    .get("etag")
                    .and_then(|s| s.to_str().ok())
                    .and_then(strong_etag)
                {
                    if !cp.etag.is_empty() && resp_etag != cp.etag {
                        return Err(err("CONFLICT", "下载过程中云端文件已改变，未拼接不同版本"));
                    }
                }
                if let Some(tel) = tel {
                    tel.inc_http_412();
                }
                return Err(http_error(response.status()));
            }
            if range_req.is_some() && response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                validate_encoding(&response)?;
                validate_etag(&response, &cp.etag)?;
                if content_range(
                    response
                        .headers()
                        .get("content-range")
                        .and_then(|s| s.to_str().ok())
                        .unwrap_or(""),
                ) != Some((resume_offset, cp.total - 1, cp.total))
                {
                    return Err(err("CONTENT_MISMATCH", "续传响应范围与文件大小不符"));
                }
                if let Some(tel) = tel {
                    tel.set_resumed(true);
                }
                let file = Arc::new(open_owned_temp_sync(temp, false, true, false, false)?);
                let body_res = download_body_limited(
                    response,
                    file.clone(),
                    resume_offset..cp.total,
                    token,
                    tel,
                    limiter.map(Arc::as_ref),
                    |_| {},
                    |received| {
                        m.progress_with_telemetry(id, resume_offset + received, cp.total, tel)
                    },
                )
                .await;
                if let Err(e) = body_res {
                    let _ = file.sync_all();
                    drop(file);
                    if !cp.etag.is_empty() {
                        if let Ok(len) = fs::metadata(temp).await.map(|m| m.len()) {
                            if len > 0 && len < cp.total {
                                if let Ok(Some(digest_hex)) = hash_file_prefix_sha256(temp, len).await {
                                    cp.single_prefix_len = len;
                                    cp.single_prefix_sha256 = digest_hex;
                                    let _ = store(m, id, cp);
                                }
                            }
                        }
                    }
                    return Err(e);
                }
                tokio::task::spawn_blocking(move || file.sync_all().map_err(io_err))
                    .await
                    .map_err(|_| err("LOCAL_IO", "同步下载文件失败"))??;
                return Ok(None);
            }
            if response.status() != reqwest::StatusCode::OK {
                return Err(http_error(response.status()));
            }
            validate_encoding(&response)?;
            // Even when Range is ignored, do not silently accept a new entity.
            if !cp.etag.is_empty() {
                validate_etag(&response, &cp.etag)?;
            } else if let Some(strong) = response
                .headers()
                .get("etag")
                .and_then(|s| s.to_str().ok())
                .and_then(strong_etag)
            {
                if cp.etag != strong {
                    cp.etag = strong.to_string();
                    let _ = store(m, id, cp);
                }
            }
            if let Some(cl) = response.content_length() {
                if cl != cp.total {
                    return Err(err(
                        "CONTENT_MISMATCH",
                        "下载 Content-Length 与文件大小不符",
                    ));
                }
            }
            // Audit fix #4: verify RFC 1864 Content-MD5 and OSS x-oss-hash-crc64ecma headers on 200 OK.
            let header_md5 = parse_content_md5_header(response.headers());
            let header_crc64 = parse_oss_crc64_header(response.headers());
            cp.single_prefix_len = 0;
            cp.single_prefix_sha256.clear();
            let file = Arc::new(open_owned_temp_sync(temp, false, true, true, true)?);
            let mut md5 = (need_md5 || header_md5.is_some()).then(Md5::new);
            let mut sha1 = need_sha1.then(|| digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY));
            let mut crc64 = (header_crc64.is_some() || cp.expected_crc64.is_some()).then(Crc64Ecma::new);
            // Always save a strong local digest for recovering an already-written file.
            let mut sha256 = digest::Context::new(&digest::SHA256);
            let body_res = download_body_limited(
                response,
                file.clone(),
                0..cp.total,
                token,
                tel,
                limiter.map(Arc::as_ref),
                |chunk| {
                    if let Some(md5) = md5.as_mut() {
                        md5.update(chunk);
                    }
                    if let Some(sha1) = sha1.as_mut() {
                        sha1.update(chunk);
                    }
                    if let Some(c) = crc64.as_mut() {
                        c.update(chunk);
                    }
                    sha256.update(chunk);
                },
                |received| m.progress_with_telemetry(id, received, cp.total, tel),
            )
            .await;
            if let Err(e) = body_res {
                let _ = file.sync_all();
                drop(file);
                if !cp.etag.is_empty() {
                    if let Ok(len) = fs::metadata(temp).await.map(|m| m.len()) {
                        if len > 0 && len < cp.total {
                            if let Ok(Some(digest_hex)) = hash_file_prefix_sha256(temp, len).await {
                                cp.single_prefix_len = len;
                                cp.single_prefix_sha256 = digest_hex;
                                let _ = store(m, id, cp);
                            }
                        }
                    }
                }
                return Err(e);
            }
            tokio::task::spawn_blocking(move || file.sync_all().map_err(io_err))
                .await
                .map_err(|_| err("LOCAL_IO", "同步下载文件失败"))??;
            let md5_hex = md5.map(|h| format!("{:x}", h.finalize())).unwrap_or_default();
            if let Some(expected_hdr_md5) = header_md5 {
                if !expected_hdr_md5.eq_ignore_ascii_case(&md5_hex) {
                    return Err(err(
                        "CONTENT_MISMATCH",
                        "下载响应 Content-MD5 校验不符",
                    ));
                }
            }
            let actual_crc = crc64.map(Crc64Ecma::finalize);
            if let (Some(expected_crc), Some(actual_crc)) = (header_crc64, actual_crc) {
                if actual_crc != expected_crc {
                    return Err(err("CONTENT_MISMATCH", "下载响应 CRC64 校验不符"));
                }
            }
            if let (Some(expected_crc), Some(actual_crc)) = (cp.expected_crc64, actual_crc) {
                if actual_crc != expected_crc {
                    return Err(err("CONTENT_MISMATCH", "下载文件 CRC64 校验不符"));
                }
            }
            Ok(Some((
                md5_hex,
                sha1.map(|h| hex::encode(h.finish().as_ref())).unwrap_or_default(),
                hex::encode(sha256.finish().as_ref()),
            )))
        }
        .await;
        match result {
            Ok(digests) => return Ok(digests),
            Err(e)
                if attempt < 4
                    && [
                        "NETWORK",
                        "STALL_TIMEOUT",
                        "RATE_LIMIT",
                        "LINK_EXPIRED",
                        "CONTENT_MISMATCH",
                    ]
                    .contains(&e.code.as_str()) =>
            {
                if let Some(tel) = tel {
                    tel.inc_retry();
                    if e.code == "STALL_TIMEOUT" {
                        tel.inc_stall_restart();
                    }
                    if let Some(st) = e.http_status {
                        tel.set_http_status(st);
                    }
                }
                if matches!(e.http_status, Some(403 | 412)) {
                    flush_session_before_link_refresh(m, &link, token).await;
                }
                // Audit fix #2: fast single-stream refresh MUST mint a fresh fast link (or explicitly fall back).
                if fast && (e.code == "LINK_EXPIRED" || (e.code == "STALL_TIMEOUT" && attempt >= 1))
                {
                    let Some(generation) = fast_cfg else {
                        return Err(err("FAST_CHANNEL_LOST", "快传配置不可用，切换普通通道"));
                    };
                    match m.inner.engine.fast_transfer.mint_fast_download_link(m, id, generation, fid, token)
                        .await
                    {
                        super::fast_transfer::FastOutcome::Ready(fl) => {
                            if let Some(tel) = tel {
                                tel.inc_link_refresh();
                            }
                            link = fl.url;
                            let now_secs = unix_now_secs();
                            proactive_lead_secs = compute_proactive_lead_secs_str(&link, now_secs);
                            if is_short_ttl_url_str(&link, now_secs) {
                                last_proactive_refresh = Some(Instant::now());
                            }
                        }
                        super::fast_transfer::FastOutcome::Fallback(reason) => {
                            if let Some(tel) = tel { tel.set_fallback_reason(reason); }
                            return Err(err("FAST_CHANNEL_LOST", "快传链接刷新失败，切换普通通道"));
                        }
                    }
                } else if e.code == "LINK_EXPIRED" {
                    let share_ctx = m.task(id).ok().and_then(|t| t.share_context);
                    link = get_link_meta_with_switch(m, Some(id), fid, share_ctx.as_ref(), None, token)
                        .await?
                        .url;
                    let now_secs = unix_now_secs();
                    proactive_lead_secs = compute_proactive_lead_secs_str(&link, now_secs);
                    if is_short_ttl_url_str(&link, now_secs) {
                        last_proactive_refresh = Some(Instant::now());
                    }
                    if let Some(tel) = tel {
                        tel.inc_link_refresh();
                    }
                } else if e.code == "STALL_TIMEOUT" && attempt >= 1 {
                    let share_ctx = m.task(id).ok().and_then(|t| t.share_context);
                    if let Ok(fresh_meta) =
                        get_link_meta_with_switch(m, Some(id), fid, share_ctx.as_ref(), Some(&link), token)
                            .await
                    {
                        let fresh = fresh_meta.url;
                        if let Some(tel) = tel {
                            tel.inc_link_refresh();
                            let old_h = reqwest::Url::parse(&link)
                                .ok()
                                .and_then(|u| u.host_str().map(str::to_owned));
                            let new_h = reqwest::Url::parse(&fresh)
                                .ok()
                                .and_then(|u| u.host_str().map(str::to_owned));
                            if old_h.is_some() && new_h.is_some() && old_h != new_h {
                                tel.inc_cdn_node_switch();
                            }
                        }
                        link = fresh;
                        let now_secs = unix_now_secs();
                        proactive_lead_secs = compute_proactive_lead_secs_str(&link, now_secs);
                        if is_short_ttl_url_str(&link, now_secs) {
                            last_proactive_refresh = Some(Instant::now());
                        }
                    }
                }
                if e.http_status == Some(412) {
                    consecutive_412 += 1;
                    if fast && consecutive_412 >= 2 {
                        return Err(err("FAST_CDN_412", "快传单流触发 412，切换普通通道"));
                    }
                    // G23: on standard path, after 2 consecutive 412s probe without If-Match
                    // to detect genuine cloud file modification (ETag drift) vs CDN rate limit.
                    if !fast && consecutive_412 == 2 && !cp.etag.is_empty() {
                        if let Ok(probe_resp) =
                            send_ex(m, &link, Some((0, 0)), None, token, true, false).await
                        {
                            if let Some(new_etag) = probe_resp
                                .headers()
                                .get("etag")
                                .and_then(|s| s.to_str().ok())
                                .and_then(strong_etag)
                            {
                                if new_etag != cp.etag {
                                    return Err(err(
                                        "CONFLICT",
                                        "下载过程中云端文件已改变，未拼接不同版本",
                                    ));
                                }
                            }
                        }
                    }
                } else {
                    consecutive_412 = 0;
                }
                let base_ms = if e.code == "RATE_LIMIT" {
                    800
                } else if e.code == "STALL_TIMEOUT" {
                    150
                } else {
                    400
                };
                cancellable(token, async {
                    tokio::time::sleep(Duration::from_millis((base_ms * (1u64 << attempt)).min(8000))).await;
                    Ok(())
                })
                .await?;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}
#[cfg(test)]
async fn hash_range_file(
    file: &mut fs::File,
    buf: &mut [u8],
    start: u64,
    len: u64,
    token: &CancellationToken,
) -> Result<String> {
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .map_err(io_err)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut left = len;
    while left > 0 {
        check(token)?;
        let cap = (left as usize).min(buf.len());
        let n = file.read(&mut buf[..cap]).await.map_err(io_err)?;
        if n == 0 {
            return Ok(String::new());
        }
        hash.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(hex::encode(hash.finish().as_ref()))
}
#[cfg(test)]
async fn hash_range(
    path: &Path,
    start: u64,
    len: u64,
    token: &CancellationToken,
) -> Result<String> {
    let mut file = fs::File::open(path).await.map_err(io_err)?;
    let mut buf = vec![0u8; 1024 * 1024];
    hash_range_file(&mut file, &mut buf, start, len, token).await
}
#[cfg(test)]
async fn hash_file(path: &Path, token: &CancellationToken) -> Result<(String, String, String)> {
    hash_file_selected(path, true, true, true, token).await
}

async fn hash_file_selected_with_crc64(
    path: &Path,
    need_md5: bool,
    need_sha1: bool,
    need_sha256: bool,
    need_crc64: bool,
    token: &CancellationToken,
) -> Result<(String, String, String, u64)> {
    if !need_md5 && !need_sha1 && !need_sha256 && !need_crc64 {
        return Ok((String::new(), String::new(), String::new(), 0));
    }
    let path = fs_path(path);
    let tok = token.clone();
    tokio::task::spawn_blocking(move || -> Result<(String, String, String, u64)> {
        use std::io::Read;
        let mut file = std::fs::File::open(&path).map_err(io_err)?;
        let mut md5 = need_md5.then(Md5::new);
        let mut sha1 = need_sha1.then(|| digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY));
        let mut sha256 = need_sha256.then(|| digest::Context::new(&digest::SHA256));
        let mut crc64 = need_crc64.then(Crc64Ecma::new);
        let active_count = (need_md5 as u8) + (need_sha1 as u8) + (need_sha256 as u8);
        let mut buf = vec![0u8; HASH_BUF_CAP];
        loop {
            check(&tok)?;
            let n = file.read(&mut buf).map_err(io_err)?;
            if n == 0 {
                break;
            }
            let slice = &buf[..n];
            if active_count >= 2 && n >= 256 * 1024 {
                std::thread::scope(|s| -> Result<()> {
                    let h1 = md5.as_mut().map(|h| s.spawn(move || h.update(slice)));
                    let h2 = sha1.as_mut().map(|h| s.spawn(move || h.update(slice)));
                    if let Some(h) = sha256.as_mut() {
                        h.update(slice);
                    }
                    if let Some(c) = crc64.as_mut() {
                        c.update(slice);
                    }
                    let first = h1.map(|j| j.join());
                    let second = h2.map(|j| j.join());
                    if first.is_some_and(|v| v.is_err()) || second.is_some_and(|v| v.is_err()) {
                        return Err(err("LOCAL_IO", "本地摘要计算中断，文件未发布"));
                    }
                    Ok(())
                })?;
            } else {
                if let Some(h) = md5.as_mut() {
                    h.update(slice);
                }
                if let Some(h) = sha1.as_mut() {
                    h.update(slice);
                }
                if let Some(h) = sha256.as_mut() {
                    h.update(slice);
                }
                if let Some(c) = crc64.as_mut() {
                    c.update(slice);
                }
            }
        }
        Ok((
            md5.map(|h| format!("{:x}", h.finalize())).unwrap_or_default(),
            sha1.map(|h| hex::encode(h.finish().as_ref())).unwrap_or_default(),
            sha256.map(|h| hex::encode(h.finish().as_ref())).unwrap_or_default(),
            crc64.map(Crc64Ecma::finalize).unwrap_or(0),
        ))
    })
    .await
    .map_err(|_| err("LOCAL_IO", "校验下载文件失败"))?
}

async fn hash_file_selected(
    path: &Path,
    need_md5: bool,
    need_sha1: bool,
    need_sha256: bool,
    token: &CancellationToken,
) -> Result<(String, String, String)> {
    let (md5, sha1, sha256, _) =
        hash_file_selected_with_crc64(path, need_md5, need_sha1, need_sha256, false, token)
            .await?;
    Ok((md5, sha1, sha256))
}
fn validate_owned(task: &Task, cp: &Checkpoint) -> Result<()> {
    if cp.target.is_empty()
        || cp.temp != format!("{}.{}.qkdownloading", cp.target, task.id)
        || task
            .local_dir
            .as_deref()
            .is_none_or(|dir| Path::new(&cp.target).parent() != Some(Path::new(dir)))
    {
        return Err(err("CONFLICT", "下载临时文件所有权记录不符"));
    }
    Ok(())
}
fn is_hard_link_fallback_err(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::EOPNOTSUPP) || matches!(
            e.raw_os_error(),
            Some(libc::EPERM)
                | Some(libc::ENOTSUP)
                | Some(libc::EXDEV)
                | Some(libc::EINVAL)
                | Some(libc::EACCES)
                | Some(libc::EMLINK)
        )
    }
    #[cfg(windows)]
    {
        // ERROR_INVALID_FUNCTION(1), ERROR_ACCESS_DENIED(5), ERROR_NOT_SAME_DEVICE(17),
        // ERROR_NOT_SUPPORTED(50), ERROR_INVALID_PARAMETER(87), ERROR_DIRECTORY(267)
        matches!(
            e.raw_os_error(),
            Some(1) | Some(5) | Some(17) | Some(50) | Some(87) | Some(267)
        )
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}
fn is_transient_publish_err(e: &quark_core::Error) -> bool {
    e.code == "LOCAL_IO"
        && matches!(
            e.io_kind.as_deref(),
            Some("PermissionDenied" | "ResourceBusy" | "Interrupted")
        )
}

fn reserve_lock_path(target: &Path) -> PathBuf {
    fs_path(Path::new(&format!("{}.qkreserve", target.to_string_lossy())))
}

async fn publish_once(temp: &Path, target: &Path, token: &CancellationToken) -> Result<()> {
    check(token)?;
    let source_fs = fs_path(temp);
    let target_fs = fs_path(target);
    match fs::hard_link(&source_fs, &target_fs).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(err("CONFLICT", "目标文件已存在，下载没有覆盖它"))
        }
        Err(e) if is_hard_link_fallback_err(&e) => {
            let source = source_fs;
            let destination = target_fs;
            tokio::task::spawn_blocking(move || rename_no_replace(&source, &destination))
                .await
                .map_err(|_| err("LOCAL_IO", "发布下载文件失败"))?
        }
        Err(e) => Err(io_err(e)),
    }
}

async fn publish(temp: &Path, target: &Path, token: &CancellationToken) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..3u64 {
        match publish_once(temp, target, token).await {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(e) if is_transient_publish_err(&e) && attempt < 2 => {
                last_err = Some(e);
                cancellable(token, async {
                    tokio::time::sleep(Duration::from_millis(80 * (attempt + 1))).await;
                    Ok(())
                })
                .await?;
            }
            Err(e) => return Err(e),
        }
    }
    if let Some(e) = last_err {
        return Err(e);
    }
    // Target is already safely published; clean up temporary link best-effort (with short retries for Windows Defender).
    let temp_fs = fs_path(temp);
    if fs::try_exists(&temp_fs).await.unwrap_or(false) {
        for attempt in 0..3u64 {
            match fs::remove_file(&temp_fs).await {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(_) if attempt < 2 => {
                    tokio::time::sleep(Duration::from_millis(40 * (attempt + 1))).await;
                }
                Err(_) => break,
            }
        }
    }
    let _ = fs::remove_file(reserve_lock_path(target)).await;
    Ok(())
}
// The checkpoint keeps ownership of the original temporary path until publication succeeds.
async fn publish_for_task(
    manager: &TransferManager, id: &str, name: &str, temp: &Path,
    cp: &mut Checkpoint, token: &CancellationToken,
) -> Result<()> {
    let original = PathBuf::from(&cp.target);
    let target = original.as_path();
    let temp_fs = fs_path(temp);
    let target_fs = fs_path(target);
    if cp.publish_target.take().is_some() { store(manager, id, cp)?; }
    match publish(&temp_fs, &target_fs, token).await {
        Ok(()) => return Ok(()),
        Err(e) if e.code == "CONFLICT" => {}
        Err(e) => return Err(e),
    }
    let dir = target.parent().ok_or_else(|| err("LOCAL_IO", "下载目标目录无效"))?;
    loop {
        check(token)?;
        let alternate = reserve(manager, id, dir, name).await?;
        let alternate_fs = fs_path(&alternate);
        cp.publish_target = Some(alternate.to_string_lossy().into_owned());
        let outcome = match store(manager, id, cp) {
            Ok(()) => publish(&temp_fs, &alternate_fs, token).await,
            Err(e) => Err(e),
        };
        if outcome.is_err() {
            let lock = reserve_lock_path(&alternate);
            if fs::read_to_string(&lock).await.ok().as_deref() == Some(id) {
                let _ = fs::remove_file(&lock).await;
            }
        }
        match outcome {
            Ok(()) => {
                let lock = reserve_lock_path(target);
                if fs::read_to_string(&lock).await.ok().as_deref() == Some(id) {
                    let _ = fs::remove_file(&lock).await;
                }
                return manager.update(id, |task| {
                    task.local_path = Some(alternate.to_string_lossy().into_owned());
                }, true);
            }
            Err(e) if e.code == "CONFLICT" => continue,
            Err(e) => return Err(e),
        }
    }
}

pub async fn cleanup(task: &Task) -> Result<()> {
    let cp = parse_checkpoint(task)?;
    if cp.temp.is_empty() {
        return Ok(());
    }
    validate_owned(task, &cp)?;
    match fs::remove_file(fs_path(Path::new(&cp.temp))).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err(e)),
    }
    let lock = reserve_lock_path(Path::new(&cp.target));
    if fs::read_to_string(&lock).await.ok().as_deref() == Some(&task.id) {
        match fs::remove_file(&lock).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(e)),
        }
    }
    Ok(())
}

fn rename_no_replace(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let source_c = std::ffi::CString::new(source.as_os_str().as_bytes())
            .map_err(|_| err("INVALID_ARG", "文件路径包含无效字符"))?;
        let destination_c = std::ffi::CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| err("INVALID_ARG", "文件路径包含无效字符"))?;
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::renamex_np(
                source_c.as_ptr(),
                destination_c.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source_c.as_ptr(),
                libc::AT_FDCWD,
                destination_c.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        #[cfg(target_os = "android")]
        let result = {
            // Invoke SYS_renameat2 directly so we never link Bionic's API 30+ `renameat2` symbol
            // (preserving Android 8.0 / API 26 compatibility).
            const RENAME_NOREPLACE_FLAG: libc::c_uint = 1;
            unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    source_c.as_ptr(),
                    libc::AT_FDCWD,
                    destination_c.as_ptr(),
                    RENAME_NOREPLACE_FLAG,
                ) as libc::c_int
            }
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
        let result = -1;
        if result == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(err("CONFLICT", "目标文件已存在，下载没有覆盖它"));
        }
        let noreplace_unsupported = e.kind() == std::io::ErrorKind::Unsupported
            || [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL, libc::ENOSYS]
                .contains(&e.raw_os_error().unwrap_or_default());
        // Android external storage (FUSE / sdcardfs / exFAT) often rejects both `link(2)` and
        // `renameat2(RENAME_NOREPLACE)` with EINVAL/EOPNOTSUPP/ENOSYS/EPERM. Callers hold the
        // exclusive `.qkreserve` sidecar lock; verify destination does not exist before renaming.
        #[cfg(target_os = "android")]
        if noreplace_unsupported
            || matches!(e.raw_os_error(), Some(libc::EPERM | libc::EACCES))
        {
            return match std::fs::symlink_metadata(destination) {
                Ok(_) => Err(err("CONFLICT", "目标文件已存在，下载没有覆盖它")),
                Err(meta_err) if meta_err.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::rename(source, destination).map_err(io_err)
                }
                Err(meta_err) => Err(io_err(meta_err)),
            };
        }
        if noreplace_unsupported {
            return Err(err("PUBLISH_UNSUPPORTED",
                "当前文件系统不支持无覆盖保存，已校验的临时文件已保留，请选择其他下载目录"));
        }
        Err(io_err(e))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
        }
        fn win_wide(p: &Path) -> Vec<u16> {
            let s = p.to_string_lossy();
            let prefixed = if s.len() >= 240 && !s.starts_with(r"\\?\") {
                if let Some(unc) = s.strip_prefix(r"\\") {
                    format!(r"\\?\UNC\{unc}")
                } else {
                    format!(r"\\?\{s}")
                }
            } else {
                s.into_owned()
            };
            std::ffi::OsStr::new(&prefixed)
                .encode_wide()
                .chain(Some(0))
                .collect()
        }
        let source_w = win_wide(source);
        let destination_w = win_wide(destination);
        if unsafe { MoveFileExW(source_w.as_ptr(), destination_w.as_ptr(), 0) } != 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(err("CONFLICT", "目标文件已存在，下载没有覆盖它"));
        }
        Err(io_err(e))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (source, destination);
        Err(err("LOCAL_IO", "当前文件系统不支持安全发布"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_sources_do_not_confuse_link_md5_and_content_digests() {
        let x = json!({"fid":"a","download_url":"https://example.invalid/a","size":7,
            "md5":"f".repeat(32),"sha1":"e".repeat(40),"sha256":"a".repeat(64)});
        let (_, m) = parse_download_link_record(&x).unwrap();
        assert!(m.md5.is_none());
        let strong = [None, m.sha1.as_deref(), m.sha256.as_deref()];
        assert_eq!(digest_conflict(strong, ["", &"E".repeat(40), &"a".repeat(64)]), None);
        assert_eq!(digest_conflict(strong, ["", &"e".repeat(40), &"b".repeat(64)]), Some("sha256"));
        let info = file_digests(&x, "a", 7).unwrap();
        assert!(file_digests(&x, "b", 7).is_err());
        assert!(file_digests(&x, "a", 8).is_err());
        assert_eq!(digest_conflict([info.0.as_deref(),None,None], ["bad","",""]), Some("md5"));
        assert!(select_download_record(&[x.clone(), x], "a").is_err());
        let mut cp = Checkpoint { ready:true, etag:"etag".into(), ..Default::default() };
        cp.parts.insert(0, DonePart::default());
        invalidate_failed_digest(&mut cp);
        assert!(!cp.ready && cp.parts.is_empty() && cp.etag.is_empty());
    }


    #[tokio::test]
    async fn batch_cache_rejects_duplicates_and_unrequested_peers() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = crate::manager::fixture(dir.path());
        let generation = m.inner.core.session_generation();
        let token = CancellationToken::new();
        let result = try_take_or_prefetch_small_link_with(&m, "f1", generation, &token, |_| async {
            Ok(json!({"data":[
                {"fid":"f1","size":4,"download_url":"https://dl.example/one"},
                {"fid":"f1","size":4,"download_url":"https://dl.example/two"},
                {"fid":"outsider","size":4,"download_url":"https://dl.example/other"}
            ]}))
        }).await;
        assert!(result.is_none());
        assert!(take_cached_download_link(&m, generation, "outsider").is_none());
    }

    #[tokio::test]
    async fn equal_length_damage_cannot_reuse_a_ready_download_or_replace_a_target() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("proof.qkdownloading");
        let existing = dir.path().join("existing.bin");
        let token = CancellationToken::new();
        let original = vec![5u8; 2 * 1024 * 1024 + 1];
        std::fs::write(&existing, b"existing").unwrap();
        std::fs::write(&temp, &original).unwrap();
        let proof = hash_file_selected(&temp, true, true, true, &token).await.unwrap();
        let mut cp = Checkpoint { ready:true, total:original.len() as u64, md5:proof.0.clone(),
            sha1:proof.1.clone(), sha256:proof.2.clone(), ..Default::default() };
        assert!(verify_ready_file(&temp, &cp, &token).await.unwrap());
        let mut corrupt = original;
        corrupt[1024 * 1024] ^= 1;
        std::fs::write(&temp, corrupt).unwrap();
        let actual = hash_file_selected(&temp, true, true, true, &token).await.unwrap();
        for (i, expected) in [&proof.0, &proof.1, &proof.2].into_iter().enumerate() {
            let mut digests = [None; 3];
            digests[i] = Some(expected.as_str());
            assert_eq!(digest_conflict(digests, [&actual.0,&actual.1,&actual.2]), Some(["md5","sha1","sha256"][i]));
        }
        assert!(!verify_ready_file(&temp, &cp, &token).await.unwrap());
        invalidate_failed_digest(&mut cp);
        assert!(!cp.ready && cp.parts.is_empty());
        assert!(publish(&temp, &existing, &token).await.is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"existing");
    }

    #[tokio::test]
    async fn ignored_resume_range_cannot_replace_a_verified_prefix_with_a_changed_entity() {
        let dir = tempfile::tempdir().unwrap();
        let (m, id) = crate::manager::fixture(dir.path());
        let temp = dir.path().join("sample.qkdownloading");
        std::fs::write(&temp, b"ABCD").unwrap();
        let token = CancellationToken::new();
        let mut cp = Checkpoint {
            total: 8, etag: "\"old\"".into(), single_prefix_len: 4,
            single_prefix_sha256: hash_file_prefix_sha256(&temp, 4).await.unwrap().unwrap(),
            ..Default::default()
        };
        let server = Server::new(|request| {
            assert!(request.to_ascii_lowercase().contains("range: bytes=4-7"));
            response("200 OK", "ETag: \"new\"\r\n", b"WXYZ1234")
        });
        let error = single_with_tel_ex(&m, &id, "f1", &server.url, &temp, &mut cp, &token, None,
            (false,false), false, None, None).await.unwrap_err();
        assert_eq!(error.code, "CONFLICT");
        assert_eq!(std::fs::read(&temp).unwrap(), b"ABCD");
    }

    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Server {
        url: String,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Server {
        fn new(reply: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
            Self::serve(move |request, mut socket| {
                let _ = socket.write_all(&reply(request));
            })
        }

        fn serve(handler: impl Fn(&str, std::net::TcpStream) + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/fixture", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let handler = Arc::new(handler);
            let thread = std::thread::spawn(move || {
                let mut connections = Vec::new();
                while !flag.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            // macOS accept inherits O_NONBLOCK from the listener.
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_write_timeout(Some(Duration::from_secs(3)))
                                .unwrap();
                            let handler = handler.clone();
                            connections.push(std::thread::spawn(move || {
                                socket
                                    .set_read_timeout(Some(Duration::from_secs(3)))
                                    .unwrap();
                                let mut input = Vec::new();
                                let mut buf = [0; 1024];
                                while !input.ends_with(b"\r\n\r\n") && input.len() < 16384 {
                                    let n = socket.read(&mut buf).unwrap_or(0);
                                    if n == 0 {
                                        break;
                                    }
                                    input.extend_from_slice(&buf[..n]);
                                }
                                handler(&String::from_utf8_lossy(&input).to_ascii_lowercase(), socket);
                            }));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(2)),
                    }
                }
                for thread in connections {
                    thread.join().unwrap();
                }
            });
            Self {
                url,
                stop,
                thread: Some(thread),
            }
        }
    }
    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            self.thread.take().unwrap().join().unwrap();
        }
    }
    fn response(status: &str, headers: &str, bytes: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
            bytes.len()
        )
        .into_bytes();
        out.extend_from_slice(bytes);
        out
    }
    async fn prepare(dir: &Path, total: u64) -> (TransferManager, String, PathBuf, Checkpoint) {
        let (m, id) = crate::manager::fixture(dir);
        let target = dir.join("fixture.bin");
        let temp = PathBuf::from(format!("{}.{}.qkdownloading", target.display(), id));
        fs::File::create(&temp)
            .await
            .unwrap()
            .set_len(total)
            .await
            .unwrap();
        let cp = Checkpoint {
            version: CHECKPOINT_VERSION,
            chunk_size: PART,
            target: target.to_string_lossy().into_owned(),
            publish_target: None,
            temp: temp.to_string_lossy().into_owned(),
            total,
            etag: "\"fixture-v1\"".into(),
            ..Default::default()
        };
        store(&m, &id, &cp).unwrap();
        (m, id, temp, cp)
    }
    #[tokio::test]
    async fn late_filename_conflict_keeps_both_files_without_redownloading() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, id, temp, mut checkpoint) = prepare(dir.path(), 8).await;
        let original = PathBuf::from(&checkpoint.target);
        fs::write(&original, b"existing").await.unwrap();
        fs::write(&temp, b"download").await.unwrap();
        checkpoint.ready = true;
        publish_for_task(&manager, &id, "fixture.bin", &temp, &mut checkpoint, &CancellationToken::new())
            .await.unwrap();
        let published = PathBuf::from(manager.task(&id).unwrap().local_path.unwrap());
        assert_ne!(published, original);
        assert_eq!(fs::read(&original).await.unwrap(), b"existing");
        assert_eq!(fs::read(&published).await.unwrap(), b"download");
        assert!(!temp.exists());
        assert_eq!(parse_checkpoint(&manager.task(&id).unwrap()).unwrap().publish_target.as_deref(), published.to_str());
    }

    #[test]
    fn strategy_adapts_to_file_size_and_active_downloads_and_respects_manual_limits() {
        let settings = json!({"downloadParallel":16,"downloadStrategy":"auto"});
        assert_eq!(connections(&settings, PART, 1), 1);
        assert_eq!(connections(&settings, 8 * PART, 1), 4);
        assert_eq!(connections(&settings, 16 * PART + 1, 1), 24);
        assert_eq!(connections(&json!({"downloadParallel":48,"downloadStrategy":"parallel"}), 100 * PART, 4), 48);
        assert_eq!(connections(&json!({"downloadParallel":128,"downloadStrategy":"auto"}), 100 * PART, 3), 8);
        assert_eq!(connections(&json!({"downloadParallel":2}), 100 * PART, 4), 6);
        assert_eq!(choose_chunk_size(10 * PART), PART);
        assert_eq!(choose_chunk_size(64 * PART), 4 * PART);
        assert_eq!(choose_chunk_size(512 * PART), 4 * PART);
        assert_eq!(choose_chunk_size(25 * 1024 * PART), 32 * PART);
        assert!(valid_chunk_size(32 * PART));
        assert!(valid_chunk_size(64 * PART));
        assert!(valid_chunk_size(128 * PART));
        assert!(!valid_chunk_size(129 * PART));
        assert_eq!(
            cdn_host_class(&reqwest::Url::parse("https://dl-pc-sz.drive.quark.cn/file?auth_key=secret").unwrap()),
            "dl-pc-sz"
        );
        assert_eq!(
            cdn_host_class(&reqwest::Url::parse("https://bucket.oss-cn-hangzhou.aliyuncs.com/k").unwrap()),
            "aliyun-oss"
        );
        let mut hdrs = reqwest::header::HeaderMap::new();
        hdrs.insert("x-cache", "HIT TCP_MEM_HIT dirn:-2:-2".parse().unwrap());
        assert_eq!(cdn_cache_status(&hdrs), Some("HIT"));
        assert_eq!(
            connections(
                &json!({"downloadParallel":16,"downloadStrategy":"sequential"}),
                100 * PART,
                1,
            ),
            1
        );
        for invalid in ["", "W/\"v1\"", "v1", "\"bad\"quote\"", "\"bad\n\""] {
            assert_eq!(strong_etag(invalid), None);
        }
        assert_eq!(strong_etag("\"v1\""), Some("\"v1\""));
    }

    #[tokio::test]
    async fn ready_multipart_recovery_requires_matching_content_and_full_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ready.bin");
        let original = vec![0x35; PART as usize + 17];
        let mut checkpoint = Checkpoint {
            total: original.len() as u64,
            chunk_size: PART,
            ready: true,
            ..Default::default()
        };
        for (index, bytes) in original.chunks(PART as usize).enumerate() {
            checkpoint.parts.insert(index as u64, DonePart {
                len: bytes.len() as u64,
                sha256: format!("{:x}", Sha256::digest(bytes)),
            });
        }
        let token = CancellationToken::new();
        fs::write(&path, &original).await.unwrap();
        assert!(verify_ready_file(&path, &checkpoint, &token).await.unwrap());

        fs::write(&path, vec![0x6a; original.len()]).await.unwrap();
        assert!(!verify_ready_file(&path, &checkpoint, &token).await.unwrap());

        fs::write(&path, &original).await.unwrap();
        checkpoint.parts.remove(&1);
        assert!(!verify_ready_file(&path, &checkpoint, &token).await.unwrap());
        checkpoint.sha256 = format!("{:x}", Sha256::digest(&original));
        assert!(verify_ready_file(&path, &checkpoint, &token).await.unwrap());
    }
    #[tokio::test]
    #[ignore = "wall-clock paced throughput benchmark; deterministic adaptive ramp logic is verified in unit tests below"]
    async fn adaptive_download_keeps_extra_connections_only_if_they_raise_throughput() {
        for (parts, shared_limit, delay_ms) in [
            (52, true, 150), (52, false, 550), (21, true, 150), (21, false, 550), (30, true, 60),
        ] {
            let total = parts * PART;
            let shared_pacing = Arc::new(Mutex::new(None::<Instant>));
            let chunk = vec![0x5a; PART as usize];
            let step = Duration::from_millis(delay_ms) / 4;
            let pacer = shared_pacing.clone();
            let server = Server::serve(move |request, mut socket| {
                let range_line = request.lines().find_map(|line| line.strip_prefix("range: bytes=")).unwrap();
                let (first, last) = range_line.split_once('-').unwrap();
                let start = first.parse::<u64>().unwrap();
                let end = last.parse::<u64>().unwrap();
                assert_eq!(end - start + 1, PART);
                let headers = format!("HTTP/1.1 206 Partial Content\r\nConnection: close\r\n\
                    Content-Length: {PART}\r\nContent-Range: bytes {start}-{end}/{total}\r\n\
                    ETag: \"fixture-v1\"\r\n\r\n");
                socket.write_all(headers.as_bytes()).unwrap();
                let mut local_next_slot: Option<Instant> = None;
                for block in chunk.chunks(256 * 1024) {
                    // Hold the shared mutex across sleep + write_all so OS timer coalescing
                    // can never release multiple connections as a simultaneous burst, while
                    // bounding jitter compensation to step/2 so oversleeps average out cleanly.
                    let mut shared_guard = shared_limit.then(|| pacer.lock().unwrap());
                    let now = Instant::now();
                    let earliest = now.checked_sub(step / 2).unwrap_or(now);
                    let deadline = if let Some(ref mut prev_slot) = shared_guard {
                        let base = prev_slot.unwrap_or(now).max(earliest);
                        let next = base + step;
                        **prev_slot = Some(next);
                        next
                    } else {
                        let base = local_next_slot.unwrap_or(now).max(earliest);
                        let next = base + step;
                        local_next_slot = Some(next);
                        next
                    };
                    if deadline > now {
                        std::thread::sleep(deadline - now);
                    }
                    socket.write_all(block).unwrap();
                    drop(shared_guard);
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let (m, id, temp, mut cp) = prepare(dir.path(), total).await;
            m.inner.core.call("settings.set", json!({"downloadStrategy":"auto","downloadParallel":128})).await.unwrap();
            let tel = Arc::new(RunTelemetry::new(1, 1, false));
            multipart_with_tel(&m, &id, "fixture", &server.url, &temp, &mut cp, &CancellationToken::new(), Some(&tel))
                .await.unwrap();
            let expected = Sha256::digest(vec![0x5a; total as usize]);
            assert_eq!(Sha256::digest(fs::read(&temp).await.unwrap()), expected);
            let enough_parts_for_trial = parts != 21;
            let expected_parallel = if enough_parts_for_trial && !shared_limit { 6 } else { 4 };
            eprintln!("auto download: parts={parts}, shared={shared_limit}, final={}, peak={}",
                tel.to_sample("download", "done", None)["parallel"],
                tel.to_sample("download", "done", None)["downloadPeakParallel"]);
            assert_eq!(
                tel.to_sample("download", "done", None)["parallel"],
                expected_parallel,
                "{parts} parts, shared bandwidth cap: {shared_limit}"
            );
            assert_eq!(
                tel.to_sample("download", "done", None)["downloadPeakParallel"],
                if enough_parts_for_trial { 6 } else { 4 },
                "{parts} parts, shared bandwidth cap: {shared_limit}"
            );
        }
    }

    #[test]
    fn adaptive_download_rejects_one_wave_bursts_but_rewards_sustained_speed() {
        let seconds = Duration::from_secs;
        let base = 6 * PART;
        // A 52-part trial: the mean clears 15%, but one wave is still capped.
        assert!(measured_gain(base, ramp_rate(15 * PART, seconds(2)), 115));
        for first in [6, 9] {
            let rate = sustained_rate(15 * PART, seconds(2), Some((first * PART, seconds(1))));
            assert!(!measured_gain(base, rate, 115));
        }
        let stable = sustained_rate(18 * PART, seconds(2), Some((9 * PART, seconds(1))));
        assert!(measured_gain(base, stable, 115));
        assert_eq!(sustained_rate(9, seconds(1), Some((5, seconds(1)))), 0);
        assert_eq!(sustained_rate(12, seconds(2), None), 6);
        assert!(!measured_gain(0, 0, 115));
        assert!(!measured_gain(101, 116, 115));
        assert!(!measured_gain(u64::MAX, u64::MAX, 115));
    }

    #[test]
    fn adaptive_download_budgets_both_worker_counts_and_requires_a_confirmed_gain() {
        assert_eq!(compact_trial_parts(4, 6), 20);
        assert_eq!(compact_trial_parts(4, 5), 18);
        assert!(!measured_gain(10_000, 11_499, 115));
        assert!(measured_gain(10_000, 11_500, 115));
        assert!(!measured_gain(13_000, 14_000, 115));
    }

    #[tokio::test]
    async fn probe_retries_without_waiting_for_an_error_body() {
        use std::sync::atomic::AtomicUsize;

        let calls = Arc::new(AtomicUsize::new(0));
        let received = calls.clone();
        let server = Server::serve(move |_, mut socket| {
            if received.fetch_add(1, Ordering::SeqCst) == 0 {
                // The fixture sends a partial error body and leaves the socket open until
                // the retry arrives; waiting for EOF would deadlock the retry.
                socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 100000000\r\n\r\npartial").unwrap();
                let until = Instant::now() + Duration::from_secs(3);
                while received.load(Ordering::SeqCst) == 1 && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
                return;
            }
            socket.write_all(&response(
                "206 Partial Content",
                "Content-Range: bytes 0-0/8\r\nETag: \"fixture-v1\"\r\n",
                b"f",
            )).unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let (m, _, _, _) = prepare(dir.path(), 8).await;
        let tel = RunTelemetry::new(1, 1, false);
        let token = CancellationToken::new();
        let mut link = server.url.clone();
        let resp = tokio::time::timeout(
            Duration::from_secs(2),
            probe_download(&m, &mut link, &tel, &token, DOWNLOAD_PROBE_BUDGET, |_| async {
                panic!("a transient HTTP status does not require a new link")
            }),
        )
        .await.unwrap().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        drain_range_probe(resp, true, &token).await.unwrap();
        let sample = tel.to_sample("download", "done", None);
        assert_eq!(sample["partRetries"], 0);
        assert_eq!(sample["downloadProbeRetries"], 1);
        assert!(sample["probeMs"].as_u64().unwrap() >= 500);
    }

    #[test]
    fn whole_file_mismatch_forces_full_retry_without_losing_destination() {
        let mut cp = Checkpoint {
            ready: true, total: 100, temp: "temp".into(), target: "target".into(), etag: "old".into(),
            single_prefix_len: 10, single_prefix_sha256: "prefix".into(), sha256:"invalid".into(),
            ..Checkpoint::default()
        };
        cp.parts.insert(0,DonePart {len:100, sha256:"already-written".into()});
        invalidate_failed_digest(&mut cp);
        assert!(!cp.ready && cp.parts.is_empty() && cp.etag.is_empty() && cp.sha256.is_empty());
        assert_eq!(cp.single_prefix_len,0);
        assert_eq!((&*cp.temp,&*cp.target,cp.total),("temp","target",100));
    }

    #[test]
    fn strict_link_identity_and_share_probe_budget() {
        let rows = vec![json!({"fid":"other"}),json!({"fid":"wanted"})];
        assert_eq!(select_download_record(&rows, "wanted").unwrap()["fid"], "wanted");
        assert!(select_download_record(&rows[..1], "wanted").is_err());
        assert!(select_download_record(&[json!({}),json!({})], "wanted").is_err());
        assert!(select_download_record(&[json!({})], "wanted").is_ok());
        assert_eq!(SHARE_PROBE_BUDGET.total, DOWNLOAD_PROBE_BUDGET.total);
        assert!(SHARE_PROBE_BUDGET.attempt_limit(0, false) < DOWNLOAD_PROBE_BUDGET.attempt);
        assert!(SHARE_PROBE_BUDGET.attempt_limit(1, true) > DOWNLOAD_PROBE_BUDGET.attempt);
    }

    #[tokio::test]
    async fn refreshed_share_can_finish_after_initial_timeout_inside_same_budget() {
        let slow = Server::serve(|_, _| std::thread::sleep(Duration::from_millis(220)));
        let healthy = Server::new(|_| {
            std::thread::sleep(Duration::from_millis(220));
            response("206 Partial Content", "Content-Range: bytes 0-0/8\r\n", b"x")
        });
        let dir = tempfile::tempdir().unwrap();
        let (manager, _, _, _) = prepare(dir.path(), 8).await;
        let mut link = slow.url.clone();
        let tel = RunTelemetry::new(1, 1, false);
        let resp = probe_download(&manager, &mut link, &tel, &CancellationToken::new(),
            ProbeBudget { total: Duration::from_secs(3), attempt: Duration::from_millis(90),
                refresh: Duration::from_secs(1), long_retry: true },
            |_| std::future::ready(Ok(healthy.url.clone()))).await.unwrap();
        assert_eq!(resp.status().as_u16(), 206);
        assert_eq!(tel.to_sample("download", "done", None)["downloadProbeRetries"],1);
    }

    #[tokio::test]
    async fn stalled_probe_can_switch_links_and_keeps_part_retry_count_unchanged() {
        let stalled = Server::serve(|_, _socket| {
            std::thread::sleep(Duration::from_millis(450));
        });
        let healthy = Server::new(|request| {
            assert!(request.contains("range: bytes=0-0"));
            response("206 Partial Content", "Content-Range: bytes 0-0/8\r\nETag: \"fixture-v1\"\r\n", b"f")
        });
        let dir = tempfile::tempdir().unwrap();
        let (manager, _, _, _) = prepare(dir.path(), 8).await;
        let telemetry = RunTelemetry::new(1, 1, false);
        let token = CancellationToken::new();
        let mut link = stalled.url.clone();
        let response = probe_download(
            &manager, &mut link, &telemetry, &token,
            ProbeBudget { long_retry: false, total: Duration::from_secs(3), attempt: Duration::from_millis(300),
                refresh: Duration::from_millis(75) },
            |previous| {
                assert_eq!(previous.as_deref(), Some(stalled.url.as_str()));
                std::future::ready(Ok(healthy.url.clone()))
            },
        )
        .await
        .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        assert_eq!(link, healthy.url);
        let sample = telemetry.to_sample("download", "done", None);
        assert_eq!(sample["linkRefreshes"], 1);
        assert_eq!(sample["partRetries"], 0);
        assert_eq!(sample["downloadProbeRetries"], 1);
        assert!(sample["downloadProbeResponseMs"].as_u64().unwrap() >= 250);
    }

    #[tokio::test]
    async fn stalled_probe_budget_includes_link_renewal_and_can_be_canceled() {
        let stalled = Server::serve(|_, _socket| {
            std::thread::sleep(Duration::from_millis(700));
        });
        let dir = tempfile::tempdir().unwrap();
        let (manager, _, _, _) = prepare(dir.path(), 8).await;
        let budget = ProbeBudget {
            long_retry: false,
    total: Duration::from_millis(320),
            attempt: Duration::from_millis(100),
            refresh: Duration::from_secs(2),
        };
        for cancel in [false, true] {
            let token = CancellationToken::new();
            let telemetry = RunTelemetry::new(1, 1, false);
            let mut link = stalled.url.clone();
            let started = Instant::now();
            let error = probe_download(&manager, &mut link, &telemetry, &token, budget, |_| {
                if cancel {
                    token.cancel();
                }
                std::future::pending::<Result<String>>()
            })
            .await
            .unwrap_err();
            assert_eq!(error.code, if cancel { "ABORTED" } else { "PROBE_TIMEOUT" });
            assert!(started.elapsed() < Duration::from_secs(5));
            assert_eq!(telemetry.link_refreshes.load(Ordering::Relaxed), 1);
        }
    }

    #[tokio::test]
    async fn real_range_stream_uses_official_cdn_headers_and_verifies_response_etag() {
        let bytes = vec![0x5a; PART as usize + 17];
        let serve = bytes.clone();
        let server = Server::new(move |request| {
            assert!(request.contains("range: bytes=1048576-1048592\r\n"));
            assert!(!request.contains("if-match:"));
            assert!(!request.contains("if-range:"));
            assert!(!request.contains("accept-encoding:"));
            assert!(request.contains(
                "cache-control: no-store, no-cache, must-revalidate, proxy-revalidate, max-age=0\r\n"
            ));
            assert!(!request.contains("cookie:"));
            response(
                "206 Partial Content",
                "ETag: \"fixture-v1\"\r\nContent-Range: bytes 1048576-1048592/1048593\r\n",
                &serve[PART as usize..],
            )
        });
        let dir = tempfile::tempdir().unwrap();
        let (m, _, temp, _) = prepare(dir.path(), bytes.len() as u64).await;
        let token = CancellationToken::new();
        let (i, done) = fetch_part(
            &m,
            "fixture",
            &server.url,
            &temp,
            1,
            bytes.len() as u64,
            "\"fixture-v1\"".into(),
            token.clone(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(i, 1);
        assert_eq!(done.len, 17);
        assert_eq!(
            done.sha256,
            hash_range(&temp, PART, 17, &token).await.unwrap()
        );
        assert_eq!(
            &fs::read(&temp).await.unwrap()[PART as usize..],
            &bytes[PART as usize..]
        );

        // Response ETag drift is still caught locally without sending If-Match/If-Range.
        let drift_bytes = bytes[PART as usize..].to_vec();
        let drift_server = Server::new(move |_| {
            response(
                "206 Partial Content",
                "ETag: \"fixture-v2\"\r\nContent-Range: bytes 1048576-1048592/1048593\r\n",
                &drift_bytes,
            )
        });
        let drift_err = fetch_part(
            &m,
            "fixture",
            &drift_server.url,
            &temp,
            1,
            bytes.len() as u64,
            "\"fixture-v1\"".into(),
            token,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(drift_err.code, "CONFLICT");
    }
    #[tokio::test]
    async fn canceled_body_drains_queued_write_before_range_is_reused() {
        let length = 3 * WRITE_BUF_CAP + 17;
        let start = 13u64;
        let server = Server::new(move |_| response("200 OK", "", &vec![7; length]));
        let dir = tempfile::tempdir().unwrap();
        let (manager, _, temp, _) = prepare(dir.path(), start + length as u64).await;
        let file = Arc::new(std::fs::OpenOptions::new().write(true).open(&temp).unwrap());
        let token = CancellationToken::new();
        let tel = RunTelemetry::new(1, 1, false);
        let first = send(&manager, &server.url, None, None, &token, false).await.unwrap();
        let error = download_body(
            first,
            file.clone(),
            start..start + length as u64,
            &token,
            Some(&tel),
            |_| {},
            |n| {
                if n >= WRITE_BUF_CAP as u64 {
                    token.cancel();
                }
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "ABORTED");
        let partial = fs::read(&temp).await.unwrap();
        assert!(partial[..start as usize].iter().all(|&b| b == 0));
        assert!(partial[start as usize..start as usize + WRITE_BUF_CAP]
            .iter()
            .all(|&b| b == 7));
        let sample = tel.to_sample("download", "canceled", None);
        assert_eq!(sample["downloadHttpVersion"], "http/1.1");
        assert!(sample["downloadReadWaitMs"].is_number());
        assert!(sample["downloadWriteWaitMs"].is_number());
        let replacement = Server::new(move |_| response("200 OK", "", &vec![9; length]));
        let token = CancellationToken::new();
        let response = send(&manager, &replacement.url, None, None, &token, false).await.unwrap();
        download_body(
            response,
            file,
            start..start + length as u64,
            &token,
            None,
            |_| {},
            |_| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(
            &fs::read(&temp).await.unwrap()[start as usize..],
            &vec![9; length],
        );
    }
    #[tokio::test]
    async fn changed_or_missing_etag_and_wrong_range_never_publish() {
        for (headers,code) in [
            ("ETag: \"fixture-v2\"\r\nContent-Range: bytes 0-15/16\r\n","CONFLICT"),
            ("Content-Range: bytes 0-15/16\r\n","CONFLICT"),
            ("ETag: \"fixture-v1\"\r\nContent-Range: bytes 1-16/17\r\n","CONTENT_MISMATCH"),
            ("ETag: \"fixture-v1\"\r\nContent-Encoding: gzip\r\nContent-Range: bytes 0-15/16\r\n","CONTENT_MISMATCH"),
        ] {
            let server=Server::new(move |_| response("206 Partial Content",headers,&[3;16]));
            let dir=tempfile::tempdir().unwrap();
            let (m,_,temp,cp)=prepare(dir.path(),16).await;
            let e=fetch_part(&m,"fixture",&server.url,&temp,0,16,cp.etag,CancellationToken::new(),None).await.unwrap_err();
            assert_eq!(e.code,code); assert!(!Path::new(&cp.target).exists());
        }
    }
    #[tokio::test]
    async fn ignored_range_falls_back_to_complete_response_and_exclusive_publication() {
        let server = Server::new(|_| response("200 OK", "ETag: \"fixture-v1\"\r\n", &[9; 32]));
        let dir = tempfile::tempdir().unwrap();
        let (m, id, temp, mut cp) = prepare(dir.path(), 32).await;
        let token = CancellationToken::new();
        let e = fetch_part(
            &m,
            "fixture",
            &server.url,
            &temp,
            0,
            32,
            cp.etag.clone(),
            token.clone(),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(e.code, "RANGE_UNSUPPORTED");
        let digests = single_with_tel(&m, &id, "fixture", &server.url, &temp, &mut cp, &token, None, (false, false))
            .await
            .unwrap();
        assert_eq!(digests, Some((String::new(), String::new(), format!("{:x}", Sha256::digest([9; 32])))));
        assert_eq!(fs::read(&temp).await.unwrap(), vec![9; 32]);
        fs::write(&cp.target, b"original user data").await.unwrap();
        assert_eq!(
            publish(&temp, Path::new(&cp.target), &token)
                .await
                .unwrap_err()
                .code,
            "CONFLICT"
        );
        assert_eq!(fs::read(&cp.target).await.unwrap(), b"original user data");
        fs::remove_file(&cp.target).await.unwrap();
        publish(&temp, Path::new(&cp.target), &token).await.unwrap();
        assert_eq!(fs::read(&cp.target).await.unwrap(), vec![9; 32]);
        assert!(!temp.exists());
    }
    #[tokio::test]
    async fn durable_resume_skips_verified_parts_and_redownloads_corrupted_parts() {
        let bytes = Arc::new(
            (0..(2 * PART + 29))
                .map(|i| (i % 251) as u8)
                .collect::<Vec<_>>(),
        );
        let received = Arc::new(Mutex::new(Vec::new()));
        let served = bytes.clone();
        let requests = received.clone();
        let server = Server::new(move |request| {
            let range = request
                .lines()
                .find_map(|s| s.strip_prefix("range: bytes="))
                .unwrap();
            let (start, end) = range.split_once('-').unwrap();
            let start: usize = start.parse().unwrap();
            let end: usize = end.parse().unwrap();
            requests.lock().unwrap().push(start as u64 / PART);
            response(
                "206 Partial Content",
                &format!(
                    "ETag: \"fixture-v1\"\r\nContent-Range: bytes {start}-{end}/{}\r\n",
                    served.len()
                ),
                &served[start..=end],
            )
        });
        let dir = tempfile::tempdir().unwrap();
        let (m, id, temp, mut cp) = prepare(dir.path(), bytes.len() as u64).await;
        let token = CancellationToken::new();
        let (_, done) = fetch_part(
            &m,
            "fixture",
            &server.url,
            &temp,
            0,
            cp.total,
            cp.etag.clone(),
            token.clone(),
            None,
        )
        .await
        .unwrap();
        cp.parts.insert(0, done);
        store(&m, &id, &cp).unwrap();
        let reopened = TransferManager::open(m.inner.core.clone()).unwrap();
        let mut restored = parse_checkpoint(&reopened.task(&id).unwrap()).unwrap();
        multipart(
            &reopened,
            &id,
            "fixture",
            &server.url,
            &temp,
            &mut restored,
            &token,
        )
        .await
        .unwrap();
        assert_eq!(
            received.lock().unwrap().iter().filter(|i| **i == 0).count(),
            1
        );
        assert_eq!(fs::read(&temp).await.unwrap(), *bytes);
        let from_disk = TransferManager::open(reopened.inner.core.clone()).unwrap();
        let saved = parse_checkpoint(&from_disk.task(&id).unwrap()).unwrap();
        assert_eq!(saved.parts.len(), restored.parts.len());
        assert_eq!(saved.parts[&2].sha256, restored.parts[&2].sha256);
        let mut file = OpenOptions::new().write(true).open(&temp).await.unwrap();
        file.write_all(&[255; 32]).await.unwrap();
        file.sync_all().await.unwrap();
        drop(file);
        received.lock().unwrap().clear();
        // Resume with a mix of corrupt saved data, verified saved data, and a missing range.
        restored.parts.remove(&2);
        let tel = RunTelemetry::new(1, 1, false);
        multipart_with_tel(
            &reopened,
            &id,
            "fixture",
            &server.url,
            &temp,
            &mut restored,
            &token,
            Some(&tel),
        )
        .await
        .unwrap();
        let mut fetched = received.lock().unwrap().clone();
        fetched.sort_unstable();
        assert_eq!(fetched, vec![0, 2]);
        let sample = tel.to_sample("download", "done", None);
        assert_eq!(sample["downloadResumeVerifiedBytes"], PART);
        assert_eq!(sample["transferredBytes"], PART + 29);
        assert!(sample["downloadResumeVerifyMs"].is_u64());
        assert_eq!(
            hash_file(&temp, &token).await.unwrap().2,
            format!("{:x}", Sha256::digest(&*bytes))
        );
    }
    #[tokio::test]
    async fn cancelled_stream_stops_without_publishing_and_cleanup_is_owned() {
        let dir = tempfile::tempdir().unwrap();
        let (m, id, temp, cp) = prepare(dir.path(), 16).await;
        let token = CancellationToken::new();
        token.cancel();
        let e = fetch_part(
            &m,
            "fixture",
            "http://127.0.0.1:1",
            &temp,
            0,
            16,
            cp.etag.clone(),
            token,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(e.code, "ABORTED");
        assert!(temp.exists());
        let mut t = m.task(&id).unwrap();
        let mut forged = cp.clone();
        forged.temp = dir.path().join("user.txt").to_string_lossy().into_owned();
        fs::write(&forged.temp, b"keep").await.unwrap();
        t.checkpoint = serde_json::to_value(forged.clone()).unwrap();
        assert_eq!(cleanup(&t).await.unwrap_err().code, "CONFLICT");
        assert_eq!(fs::read(&forged.temp).await.unwrap(), b"keep");
        cleanup(&m.task(&id).unwrap()).await.unwrap();
        assert!(!temp.exists());
    }
    #[test]
    fn fit_name_for_dir_keeps_deep_nested_paths_within_windows_budget() {
        let deep = PathBuf::from("C:\\Users\\Administrator\\Downloads\\项目资料\\2026年度汇总\\子目录A\\更深一级目录\\第二层子目录");
        let long_name = format!("{}.xlsx", "非常长的季度财务报表文件名测试".repeat(6));
        let fitted = fit_name_for_dir(&deep, &long_name);
        assert!(fitted.ends_with(".xlsx"), "extension must be preserved: {fitted}");
        assert!(fitted.len() < long_name.len(), "long filename must be trimmed");
        assert!(deep.to_string_lossy().len() + fitted.len() + 62 <= 250 || fitted.len() <= 24);
        assert_eq!(fit_name_for_dir(Path::new("/tmp"), "normal.txt"), "normal.txt");
    }

    #[test]
    fn normal_tier_caps_excessive_sockets_and_slow_node_triggers_on_repeated_network_errors() {
        let parallel_32 = json!({"downloadParallel":32,"downloadStrategy":"parallel"});
        assert_eq!(effective_max_parallel(&parallel_32, 100 * PART, 6, "NORMAL"), 2);
        assert_eq!(effective_max_parallel(&parallel_32, 100 * PART, 1, "NORMAL"), 8);
        assert_eq!(
            effective_max_parallel(&json!({"downloadParallel":16,"downloadStrategy":"sequential"}), 100 * PART, 1, "NORMAL"),
            1
        );
        assert_eq!(effective_max_parallel(&parallel_32, 100 * PART, 6, "SUPER_VIP"), 32);
        assert_eq!(effective_max_parallel(&parallel_32, 100 * PART, 6, "UNKNOWN"), 32);

        assert!(!should_refresh_slow_node("STALL_TIMEOUT", 0));
        assert!(should_refresh_slow_node("STALL_TIMEOUT", 1));
        assert!(!should_refresh_slow_node("NETWORK", 0));
        assert!(!should_refresh_slow_node("NETWORK", 1));
        assert!(should_refresh_slow_node("NETWORK", 2));
        assert!(should_refresh_slow_node("RATE_LIMIT", 2));
        assert!(!should_refresh_slow_node("CONTENT_MISMATCH", 3));
    }

    #[test]
    fn retry_window_triggers_node_switch_across_concurrent_parts() {
        let mut w = RetryWindow::new(Duration::from_secs(15), 4);
        let t0 = Instant::now();
        assert!(!w.record_and_should_switch(t0));
        assert!(!w.record_and_should_switch(t0 + Duration::from_secs(2)));
        assert!(!w.record_and_should_switch(t0 + Duration::from_secs(5)));
        assert!(w.record_and_should_switch(t0 + Duration::from_secs(10)));
        // Clears after trigger so next retry doesn't immediately re-trigger.
        assert!(!w.record_and_should_switch(t0 + Duration::from_secs(11)));
        // Window evicts aged entries > 15s.
        assert!(!w.record_and_should_switch(t0 + Duration::from_secs(30)));
        assert!(!w.record_and_should_switch(t0 + Duration::from_secs(31)));
        assert!(!w.record_and_should_switch(t0 + Duration::from_secs(32)));
        assert!(w.record_and_should_switch(t0 + Duration::from_secs(33)));
    }

    #[test]
    fn share_download_payload_includes_share_tokens_only_with_context() {
        let regular = build_download_payload("f1", None, None);
        assert_eq!(regular["fids"], json!(["f1"]));
        assert_eq!(regular["support_error_code"], json!(["41060"]));
        assert_eq!(regular["dns_sw"], json!("open"));
        assert!(regular.get("old_dl_url").is_none());
        assert!(regular.get("pwd_id").is_none());
        assert!(regular.get("stoken").is_none());
        assert!(regular.get("fids_token").is_none());

        let sc = ShareDownloadContext {
            pwd_id: "p123".into(),
            stoken: "st999".into(),
            share_fid_token: "ft888".into(),
            passcode: Some("abcd".into()),
        };
        let shared = build_download_payload("f2", Some(&sc), Some("https://old.example/file"));
        assert_eq!(shared["fids"], json!(["f2"]));
        assert_eq!(shared["pwd_id"], json!("p123"));
        assert_eq!(shared["stoken"], json!("st999"));
        assert_eq!(shared["fids_token"], json!(["ft888"]));
        assert_eq!(shared["dns_sw"], json!("open"));
        assert_eq!(shared["old_dl_url"], json!("https://old.example/file"));
    }

    #[test]
    fn normal_tier_caps_large_download_chunk_size_at_4_mib() {
        let tuning = super::super::EngineTuning::default();
        assert_eq!(tuning.choose_chunk_size_for_tier(5 * 1024 * PART, "SUPER_VIP"), 16 * PART);
        assert_eq!(tuning.choose_chunk_size_for_tier(25 * 1024 * PART, "SUPER_VIP"), 32 * PART);
        assert_eq!(tuning.choose_chunk_size_for_tier(5 * 1024 * PART, "NORMAL"), 4 * PART);
        assert_eq!(tuning.choose_chunk_size_for_tier(25 * 1024 * PART, "NORMAL"), 4 * PART);
        assert_eq!(tuning.choose_chunk_size_for_tier(10 * PART, "NORMAL"), PART);
    }

    #[test]
    fn retry_window_triggers_on_cumulative_stalls_across_long_window() {
        let mut w = RetryWindow::new(Duration::from_secs(15), 4);
        let t0 = Instant::now();
        assert!(!w.record_code_and_should_switch(t0, "STALL_TIMEOUT"));
        assert!(!w.record_code_and_should_switch(t0 + Duration::from_secs(60), "STALL_TIMEOUT"));
        // Even spread far beyond 15s, every 3rd cumulative stall triggers a switch.
        assert!(w.record_code_and_should_switch(t0 + Duration::from_secs(120), "STALL_TIMEOUT"));
        assert!(!w.record_code_and_should_switch(t0 + Duration::from_secs(180), "STALL_TIMEOUT"));
    }

    #[tokio::test]
    async fn zero_byte_download_publishes_locally_without_link_or_cdn_request() {
        let dir = tempfile::tempdir().unwrap();
        let dl_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&dl_dir).unwrap();
        let core = quark_core::Core::open_no_proxy(dir.path().join("profile")).unwrap();
        core.replace_cookies(json!([{"name":"fixture","value":"synthetic","domain":"quark.cn"}]))
            .unwrap();
        let m = TransferManager::open(core).unwrap();
        m.disable_scheduler_for_test();
        let ids = m
            .call(
                "transfer.download",
                json!({
                    "fids": ["zero-fid"],
                    "names": ["empty.txt"],
                    "sizes": [0],
                    "sizeKnowns": [true],
                    "localDir": dl_dir.to_string_lossy(),
                }),
            )
            .await
            .unwrap();
        let id = ids[0].as_str().unwrap().to_owned();
        let tel = Arc::new(RunTelemetry::new(1, 2, false));
        run(&m, &id, &CancellationToken::new(), &tel).await.unwrap();
        let out = dl_dir.join("empty.txt");
        assert!(out.exists(), "0-byte target file must be published locally");
        assert_eq!(std::fs::metadata(&out).unwrap().len(), 0);
        let sample = tel.to_sample("download", "done", None);
        assert_eq!(sample["strategy"], "single_zero");
        assert_eq!(sample["linkMs"], 0);
    }

    #[tokio::test]
    async fn batch_small_download_prefetch_coalesces_fids_and_caches_peers() {
        use std::sync::atomic::AtomicUsize;

        let dir = tempfile::tempdir().unwrap();
        let dl_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&dl_dir).unwrap();
        let batch_calls = Arc::new(AtomicUsize::new(0));
        let core = quark_core::Core::open_no_proxy(dir.path().join("profile")).unwrap();
        core.replace_cookies(json!([{"name":"fixture","value":"synthetic","domain":"quark.cn"}]))
            .unwrap();
        let generation = core.session_generation();
        let m = TransferManager::open(core).unwrap();
        m.disable_scheduler_for_test();
        let _ids = m
            .call(
                "transfer.download",
                json!({
                    "fids": ["f1", "f2"],
                    "names": ["a.txt", "b.txt"],
                    "sizes": [5, 6],
                    "localDir": dl_dir.to_string_lossy(),
                }),
            )
            .await
            .unwrap();
        let token = CancellationToken::new();
        let calls1 = batch_calls.clone();
        let m1 = try_take_or_prefetch_small_link_with(&m, "f1", generation, &token, |payload| async move {
            calls1.fetch_add(1, Ordering::SeqCst);
            assert_eq!(payload["fids"], json!(["f1", "f2"]));
            assert_eq!(payload["dns_sw"], json!("open"));
            Ok(json!({
                "data": [
                    {"fid": "f1", "file_name": "a.txt", "size": 5, "download_url": "https://dl.example/f1"},
                    {"fid": "f2", "file_name": "b.txt", "size": 6, "download_url": "https://dl.example/f2"},
                ]
            }))
        })
        .await
        .expect("f1 link returned directly");
        assert_eq!(m1.url, "https://dl.example/f1");
        assert_eq!(m1.size, Some(5));

        let calls2 = batch_calls.clone();
        let m2 = try_take_or_prefetch_small_link_with(&m, "f2", generation, &token, |_payload| async move {
            calls2.fetch_add(1, Ordering::SeqCst);
            unreachable!("f2 must hit prefetched cache without a second API call");
        })
        .await
        .expect("f2 served from prefetched cache");
        assert_eq!(m2.url, "https://dl.example/f2");
        assert_eq!(m2.size, Some(6));
        assert_eq!(batch_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fast_plan_uses_fine_closed_ranges_and_adaptive_concurrency() {
        let tuning = super::super::EngineTuning::default();
        assert!(valid_chunk_size(128 * PART));
        assert!(!valid_chunk_size(129 * PART));

        // <= 8 MiB -> single direct stream
        assert_eq!(fast_plan(5 * PART, &tuning), (true, PART, 1));
        assert_eq!(fast_plan(8 * PART, &tuning), (true, PART, 1));
        // > 8 MiB -> DriveFastTransfer chunks (< 384 MiB cliff) capped at safe fast-transfer lanes (12)
        let (single_50, chunk_50, lanes_50) = fast_plan(50 * PART, &tuning);
        assert!(!single_50);
        assert_eq!(chunk_50, 4 * PART);
        assert_eq!(lanes_50, 12);
        let (single_600, chunk_600, lanes_600) = fast_plan(600 * PART, &tuning);
        assert!(!single_600);
        assert_eq!(chunk_600, 8 * PART);
        assert_eq!(lanes_600, 12);
    }

    #[test]
    fn http_412_is_retryable_rate_limit_and_download_md5_is_ignored() {
        let e = http_error(reqwest::StatusCode::PRECONDITION_FAILED);
        assert_eq!(e.code, "RATE_LIMIT");
        assert_eq!(e.http_status, Some(412));
        assert!(retryable_probe_status(reqwest::StatusCode::PRECONDITION_FAILED));

        let (_, meta) = parse_download_link_record(&json!({
            "fid": "f1",
            "download_url": "https://dl.example/f1",
            "size": 123,
            "md5": "0123456789abcdef0123456789abcdef",
            "sha1": "0123456789abcdef0123456789abcdef01234567",
        }))
        .unwrap();
        assert!(meta.md5.is_none());
        assert!(meta.sha1.is_some());
    }

    #[test]
    fn fit_name_for_dir_strips_windows_trailing_dots_and_guards_reserved_names() {
        let dir = Path::new("/tmp/dl");
        assert_eq!(fit_name_for_dir(dir, "report. "), "report");
        assert_eq!(fit_name_for_dir(dir, "CON"), "_CON");
        assert_eq!(fit_name_for_dir(dir, "NUL.txt"), "_NUL.txt");
    }

    #[test]
    fn parse_content_md5_and_reconcile_etag_behave_strictly() {
        let mut hdrs = reqwest::header::HeaderMap::new();
        // MD5("hello") = 5d41402abc4b2a76b9719d911017c592 -> Base64 "XUFAKrxLKna5cZ2REBfFkg=="
        hdrs.insert("content-md5", "XUFAKrxLKna5cZ2REBfFkg==".parse().unwrap());
        assert_eq!(
            parse_content_md5_header(&hdrs).as_deref(),
            Some("5d41402abc4b2a76b9719d911017c592")
        );
        hdrs.insert("content-md5", "not-valid-md5".parse().unwrap());
        assert!(parse_content_md5_header(&hdrs).is_none());

        let mut cp = Checkpoint {
            etag: "\"etag-v1\"".into(),
            ..Default::default()
        };
        cp.parts.insert(0, DonePart { len: 1024, sha256: "abc".into() });
        // Same strong ETag -> preserves verified parts
        reconcile_probe_etag(&mut cp, "\"etag-v1\"");
        assert_eq!(cp.parts.len(), 1);
        // Different strong ETag -> clears stale parts
        reconcile_probe_etag(&mut cp, "\"etag-v2\"");
        assert!(cp.parts.is_empty());
        assert_eq!(cp.etag, "\"etag-v2\"");
    }

    #[cfg(unix)]
    #[test]
    fn open_owned_temp_rejects_symlink_with_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.txt");
        std::fs::write(&target, b"secret").unwrap();
        let link = dir.path().join("evil.qkdownloading");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = open_owned_temp_sync(&link, false, true, true, false).unwrap_err();
        assert_eq!(err.code, "CONFLICT");
    }

    #[tokio::test]
    async fn single_stream_resumes_partial_temp_via_206_without_truncating() {
        let dir = tempfile::tempdir().unwrap();
        let (m, id) = crate::manager::fixture(dir.path());
        let temp = dir.path().join("resume.qkdownloading");
        // Simulate 4 bytes already downloaded before interruption with verified prefix digest (D04)
        std::fs::write(&temp, b"ABCD").unwrap();
        let prefix_sha = hash_file_prefix_sha256(&temp, 4).await.unwrap().unwrap();
        let mut cp = Checkpoint {
            total: 8,
            etag: "\"etag-resume\"".into(),
            single_prefix_len: 4,
            single_prefix_sha256: prefix_sha,
            target: dir.path().join("resume.bin").to_string_lossy().into_owned(),
            temp: temp.to_string_lossy().into_owned(),
            ..Default::default()
        };

        let server = Server::new(|req| {
            if req.contains("range: bytes=4-7") || req.contains("Range: bytes=4-7") {
                response(
                    "206 Partial Content",
                    "ETag: \"etag-resume\"\r\nContent-Range: bytes 4-7/8\r\n",
                    b"EFGH",
                )
            } else {
                response("200 OK", "ETag: \"etag-resume\"\r\n", b"ABCDEFGH")
            }
        });
        let token = CancellationToken::new();
        let inline = single_with_tel_ex(
            &m,
            &id,
            "fid-r",
            &server.url,
            &temp,
            &mut cp,
            &token,
            None,
            (false, false),
            false,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(inline.is_none(), "resumed stream delegates full-file hash to verify_and_publish");
        assert_eq!(std::fs::read(&temp).unwrap(), b"ABCDEFGH");
    }

    #[tokio::test]
    async fn single_stream_rejects_mismatched_prefix_and_restarts_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let (m, id) = crate::manager::fixture(dir.path());
        let temp = dir.path().join("corrupt.qkdownloading");
        std::fs::write(&temp, b"BAD!").unwrap();
        let good_sha = hex::encode(digest::digest(&digest::SHA256, b"ABCD").as_ref());
        let mut cp = Checkpoint {
            total: 8,
            etag: "\"etag-resume\"".into(),
            single_prefix_len: 4,
            single_prefix_sha256: good_sha,
            target: dir.path().join("corrupt.bin").to_string_lossy().into_owned(),
            temp: temp.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let server = Server::new(|req| {
            if req.contains("range: bytes=4-7") || req.contains("Range: bytes=4-7") {
                response(
                    "206 Partial Content",
                    "ETag: \"etag-resume\"\r\nContent-Range: bytes 4-7/8\r\n",
                    b"EFGH",
                )
            } else {
                response("200 OK", "ETag: \"etag-resume\"\r\n", b"ABCDEFGH")
            }
        });
        let token = CancellationToken::new();
        let inline = single_with_tel_ex(
            &m,
            &id,
            "fid-r2",
            &server.url,
            &temp,
            &mut cp,
            &token,
            None,
            (false, false),
            false,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(inline.is_some(), "corrupt prefix must restart cleanly via full 200 GET");
        assert_eq!(std::fs::read(&temp).unwrap(), b"ABCDEFGH");
    }

    #[tokio::test]
    async fn prepare_multipart_does_not_zero_extend_non_range_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let (m, id) = crate::manager::fixture(dir.path());
        let temp = dir.path().join("norange.qkdownloading");
        std::fs::write(&temp, b"ABCD").unwrap();
        let mut cp = Checkpoint {
            total: 8,
            target: dir.path().join("norange.bin").to_string_lossy().into_owned(),
            temp: temp.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let server = Server::new(|_| response("200 OK", "ETag: \"e1\"\r\n", b"ABCDEFGH"));
        let tel = RunTelemetry::new(1, 2, false);
        let mut link = server.url.clone();
        let mut active_fast = false;
        let token = CancellationToken::new();
        let range = prepare_multipart_temp(
            &m, &id, "fid-nr", &mut link, &temp, &mut cp, 8, &mut active_fast, &tel, &token,
        ).await.unwrap();
        assert!(!range);
        assert_eq!(std::fs::metadata(&temp).unwrap().len(), 4);
    }

    #[test]
    fn engine_tuning_clamps_ft_max_lanes_within_safe_bounds() {
        let mut profile = quark_core::tuning::TuningProfile::default();
        profile
            .engine_overrides
            .insert("ftMaxLanes".into(), json!(128));
        let t = super::super::EngineTuning::from_profile(&profile);
        assert_eq!(t.ft_max_lanes, 32);
        profile
            .engine_overrides
            .insert("ftMaxLanes".into(), json!(0));
        let t_min = super::super::EngineTuning::from_profile(&profile);
        assert_eq!(t_min.ft_max_lanes, 1);
    }

    #[test]
    fn inspect_download_regime_classifies_all_five_cdn_regimes() {
        assert_eq!(
            inspect_download_regime("https://pds-sz.pds.quark.cn/file?tl=503316480"),
            DownloadRegime::PdsOrigin
        );
        assert_eq!(
            inspect_download_regime("https://bucket.oss-cn-shenzhen.aliyuncs.com/obj"),
            DownloadRegime::PdsOrigin
        );
        // True uncapped SVIP: tier=8 (not 9), nom=51200, active_cap=0, no dfi=479/480
        assert_eq!(
            inspect_download_regime(
                "https://dl-pc-sz.drive.quark.cn/f?token=1-uid-8-1-51200-fid-0-0-0-0-1700000000-sig"
            ),
            DownloadRegime::DriveUncapped
        );
        // Free fast-transfer: tier=9, nom=5120, cap=0, dfi=480 -> MUST NOT be DriveUncapped (48w bug fix!)
        assert_eq!(
            inspect_download_regime(
                "https://dl-c-sz-u.drive.quark.cn/f?dfi=480&token=1-uid-9-1-5120-fid-0-0-0-0-1700000000-sig"
            ),
            DownloadRegime::DriveFastTransfer
        );
        assert_eq!(
            inspect_download_regime("https://dl-pc-sz.drive.quark.cn/f?dfi=479"),
            DownloadRegime::DriveFastTransfer
        );
        // Account-capped SVIP / NORMAL
        assert_eq!(
            inspect_download_regime(
                "https://dl-pc-sz.drive.quark.cn/f?token=1-uid-3-1-51200-fid-7680-0-0-0-1700000000-sig"
            ),
            DownloadRegime::DriveCapped(7680)
        );
        assert_eq!(
            inspect_download_regime(
                "https://dl-pc-sz.drive.quark.cn/f?token=1-uid-0-1-400-fid-400-0-0-0-1700000000-sig"
            ),
            DownloadRegime::DriveCapped(400)
        );
        assert_eq!(
            inspect_download_regime("http://127.0.0.1:9999/fixture"),
            DownloadRegime::Generic
        );
    }

    #[test]
    fn regime_chunking_and_parallel_plan_avoid_384m_cliff_and_throttle_traps() {
        let tuning = super::super::EngineTuning::default();
        let auto = json!({"downloadStrategy": "auto", "downloadParallel": 64});
        let manual64 = json!({"downloadStrategy": "parallel", "downloadParallel": 64});

        // Every regime chunk stays far below the ~384 MiB CDN cliff.
        for total in [64 * PART, 608 * PART, 1620 * PART, 30 * 1024 * PART] {
            for regime in [
                DownloadRegime::DriveUncapped,
                DownloadRegime::DriveFastTransfer,
                DownloadRegime::PdsOrigin,
                DownloadRegime::DriveCapped(7680),
            ] {
                let chunk = choose_chunk_size_for_regime(total, "EXP_SVIP", regime, &tuning);
                assert!(chunk <= 32 * PART, "chunk {chunk} too large for {regime:?}");
            }
        }
        // PDS >= 32 MiB uses 8 MiB half-step sweet spot
        assert_eq!(
            choose_chunk_size_for_regime(64 * PART, "NORMAL", DownloadRegime::PdsOrigin, &tuning),
            8 * PART
        );

        // DriveUncapped: 8 -> 48 budget (48 gated behind 32w >= 40 MiB/s)
        assert_eq!(
            regime_parallel_plan(&auto, 608 * PART, 152, 1, "EXP_SVIP", DownloadRegime::DriveUncapped),
            (8, 48, true)
        );
        // DriveFastTransfer: strictly capped at 6..=12 (even under manual 64!)
        assert_eq!(
            regime_parallel_plan(&auto, 608 * PART, 76, 1, "NORMAL", DownloadRegime::DriveFastTransfer),
            (6, 12, true)
        );
        assert_eq!(
            regime_parallel_plan(&manual64, 608 * PART, 76, 1, "NORMAL", DownloadRegime::DriveFastTransfer),
            (12, 12, false)
        );
        // PdsOrigin: auto 4..=10; manual capped at 16
        assert_eq!(
            regime_parallel_plan(&auto, 608 * PART, 76, 1, "EXP_SVIP", DownloadRegime::PdsOrigin),
            (4, 10, true)
        );
        assert_eq!(
            regime_parallel_plan(&manual64, 608 * PART, 76, 1, "EXP_SVIP", DownloadRegime::PdsOrigin),
            (16, 16, false)
        );
        // DriveCapped(7680): conservative 6..=10 lanes
        assert_eq!(
            regime_parallel_plan(&auto, 608 * PART, 76, 1, "EXP_SVIP", DownloadRegime::DriveCapped(7680)),
            (6, 10, true)
        );
        assert_eq!(
            regime_parallel_plan(&auto, 608 * PART, 76, 1, "NORMAL", DownloadRegime::DriveCapped(400)),
            (4, 6, true)
        );
    }

    #[test]
    fn regime_ramp_steps_cleanly_gates_48w_and_steps_back_at_congestion_knee() {
        let min_win = Duration::from_millis(2500);
        let mut ramp = RegimeRampState::new(DownloadRegime::DriveUncapped, 8, 48, 2, 0);
        // Baseline window at 8 lanes: 12 MiB in 3s = 4 MiB/s -> steps to 16
        for _ in 0..3 {
            assert_eq!(ramp.on_clean_part(4 * PART, Duration::from_secs(3), 100, min_win), None);
        }
        assert_eq!(
            ramp.on_clean_part(12 * PART, Duration::from_secs(3), 100, min_win),
            Some(16)
        );
        // Drain 4 transition parts
        for _ in 0..4 {
            assert_eq!(ramp.on_clean_part(20 * PART, Duration::from_secs(1), 96, min_win), None);
        }
        // 16 lanes yields 24 MiB in 3s = 8 MiB/s (2x gain >= +12%) -> steps to 24
        for _ in 0..7 {
            assert_eq!(ramp.on_clean_part(30 * PART, Duration::from_secs(1), 90, min_win), None);
        }
        assert_eq!(
            ramp.on_clean_part(44 * PART, Duration::from_secs(3), 80, min_win),
            Some(24)
        );
        // Drain 4 transition parts
        for _ in 0..4 {
            assert_eq!(ramp.on_clean_part(52 * PART, Duration::from_secs(1), 76, min_win), None);
        }
        // 24 lanes plateaus at 23 MiB in 3s = 7.67 MiB/s (< 1.05x) -> steps back to 16 and locks
        for _ in 0..7 {
            assert_eq!(ramp.on_clean_part(60 * PART, Duration::from_secs(1), 70, min_win), None);
        }
        assert_eq!(
            ramp.on_clean_part(75 * PART, Duration::from_secs(3), 60, min_win),
            Some(16)
        );
        assert!(ramp.locked);

        // 32w below 40 MiB/s does NOT probe 48w; 32w >= 40 MiB/s with >= 1.2x gain unlocks 48w.
        let mut ramp32 = RegimeRampState::new(DownloadRegime::DriveUncapped, 32, 48, 2, 0);
        ramp32.prev_bps = 30 * PART;
        assert_eq!(ramp32.next_step(38 * PART), None);
        assert_eq!(ramp32.next_step(42 * PART), Some(48));

        // Retry/congestion immediately halves and locks
        let mut congested = RegimeRampState::new(DownloadRegime::DriveUncapped, 16, 48, 2, 0);
        assert_eq!(congested.on_retry_or_congestion(), 8);
        assert!(congested.locked);
    }

    #[test]
    fn anti_throttle_guard_triggers_on_qos_spike_or_synchronized_collapse() {
        let guard = super::super::AntiThrottleGuard::new();
        let t0 = Instant::now();
        assert!(!guard.is_throttled_at(t0));
        // Normal PDS QoS delay (~2590ms) must NOT trigger guard
        assert!(!guard.observe_qos_delay_ms(2590, t0));
        assert!(!guard.is_throttled_at(t0));
        // Tier-3 QoS spike (31088ms >= 5000ms) immediately enters 300s cooldown
        assert!(guard.observe_qos_delay_ms(31_088, t0));
        assert!(guard.is_throttled_at(t0 + Duration::from_secs(299)));
        assert!(!guard.is_throttled_at(t0 + Duration::from_secs(301)));

        // Synchronized low speed across >= 4 workers for 2 consecutive windows triggers cooldown
        let guard2 = super::super::AntiThrottleGuard::new();
        assert!(!guard2.observe_window_speed(4, 90 * 1024, t0));
        assert!(!guard2.is_throttled_at(t0));
        assert!(guard2.observe_window_speed(4, 80 * 1024, t0 + Duration::from_secs(5)));
        assert!(guard2.is_throttled_at(t0 + Duration::from_secs(60)));
    }

    #[test]
    fn tail_hedge_candidate_triggers_only_past_p50_and_6s_floor_and_never_repeats() {
        let now = Instant::now();
        let mut samples = VecDeque::from([
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(4),
        ]);
        let p50 = median_duration(&samples).unwrap();
        assert_eq!(p50, Duration::from_secs(2));
        // 2.5 * p50 = 5s, floored by min_elapsed = 6s.
        let mut in_flight = HashMap::new();
        in_flight.insert(
            10,
            InFlightPart {
                started_at: now - Duration::from_secs(5),
                cancel: CancellationToken::new(),
            },
        );
        let mut hedged = HashSet::new();
        assert_eq!(
            pick_tail_hedge_candidate(&in_flight, &hedged, p50, TAIL_HEDGE_MIN_ELAPSED, now),
            None
        );
        in_flight.insert(
            11,
            InFlightPart {
                started_at: now - Duration::from_secs(7),
                cancel: CancellationToken::new(),
            },
        );
        assert_eq!(
            pick_tail_hedge_candidate(&in_flight, &hedged, p50, TAIL_HEDGE_MIN_ELAPSED, now),
            Some(11)
        );
        hedged.insert(11);
        assert_eq!(
            pick_tail_hedge_candidate(&in_flight, &hedged, p50, TAIL_HEDGE_MIN_ELAPSED, now),
            None
        );
        // When p50 = 4s, threshold scales to 2.5 * 4s = 10s > 6s floor.
        samples = VecDeque::from([Duration::from_secs(4); 4]);
        let p50_slow = median_duration(&samples).unwrap();
        in_flight.insert(
            12,
            InFlightPart {
                started_at: now - Duration::from_secs(8),
                cancel: CancellationToken::new(),
            },
        );
        assert_eq!(
            pick_tail_hedge_candidate(&in_flight, &hedged, p50_slow, TAIL_HEDGE_MIN_ELAPSED, now),
            None
        );
    }

    #[tokio::test]
    async fn fetch_part_buffered_validates_etag_range_and_returns_verified_payload() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = crate::manager::fixture(dir.path());
        let payload = vec![0x42u8; PART as usize];
        let total = 2 * PART;
        let payload_copy = payload.clone();
        let server = Server::new(move |_| {
            response(
                "206 Partial Content",
                &format!(
                    "ETag: \"hedge-v1\"\r\nContent-Range: bytes {}-{}/{}\r\n",
                    PART,
                    total - 1,
                    total
                ),
                &payload_copy,
            )
        });
        let shared_link = Arc::new(SharedLink::new(server.url.clone()));
        let token = CancellationToken::new();
        let (bytes, done) = fetch_part_buffered(
            &m,
            "fixture",
            shared_link,
            1,
            PART,
            total,
            "\"hedge-v1\"".into(),
            token,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(bytes, payload);
        assert_eq!(done.len, PART);
        assert_eq!(done.sha256, format!("{:x}", Sha256::digest(&payload)));
    }

    #[tokio::test]
    async fn download_body_limited_enforces_rate_limiter() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("limited.qkdownloading");
        let file = Arc::new(open_owned_temp_sync(&temp, false, true, true, true).unwrap());
        let payload = vec![b'x'; 24 * 1024];
        let payload_copy = payload.clone();
        let server = Server::new(move |_| response("200 OK", "", &payload_copy));
        let resp = reqwest::get(&server.url).await.unwrap();
        let limiter = TransferRateLimiter::new(16 * 1024).unwrap();
        let token = CancellationToken::new();
        let started = Instant::now();
        download_body_limited(
            resp,
            file,
            0..payload.len() as u64,
            &token,
            None,
            Some(limiter.as_ref()),
            |_| {},
            |_| Ok(()),
        )
        .await
        .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(250), "limiter should throttle excess burst");
        assert_eq!(std::fs::read(&temp).unwrap(), payload);
    }

    #[test]
    fn crc64_ecma182_matches_aliyun_oss_standard_vector() {
        let mut crc = Crc64Ecma::new();
        crc.update(b"123456789");
        assert_eq!(crc.finalize(), 0x995d_c9bb_df19_39fa);

        let mut hdrs = reqwest::header::HeaderMap::new();
        hdrs.insert("x-oss-hash-crc64ecma", "11051210869376104954".parse().unwrap());
        assert_eq!(parse_oss_crc64_header(&hdrs), Some(0x995d_c9bb_df19_39fa));
        hdrs.insert("x-oss-hash-crc64ecma", "not-a-number".parse().unwrap());
        assert_eq!(parse_oss_crc64_header(&hdrs), None);
    }

    #[tokio::test]
    async fn watermark_hasher_computes_exact_digests_and_crc64_incrementally() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("wm.qkdownloading");
        let payload: Vec<u8> = (0..(3 * PART as usize + 123))
            .map(|i| ((i * 31 + 7) % 251) as u8)
            .collect();
        fs::write(&temp, &payload).await.unwrap();
        let total = payload.len() as u64;
        let mut wm = WatermarkHasher::spawn(
            &temp,
            total,
            true,
            true,
            true,
            true,
            CancellationToken::new(),
        )
        .unwrap();
        wm.advance(0..PART);
        wm.advance(PART..2 * PART);
        wm.advance(2 * PART..total);
        let (md5, sha1, sha256, crc64) = wm.finish().await.unwrap().unwrap();
        assert_eq!(md5, format!("{:x}", Md5::digest(&payload)));
        assert_eq!(
            sha1,
            hex::encode(digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &payload).as_ref())
        );
        assert_eq!(sha256, format!("{:x}", Sha256::digest(&payload)));
        let mut ref_crc = Crc64Ecma::new();
        ref_crc.update(&payload);
        assert_eq!(crc64, ref_crc.finalize());
    }

    #[test]
    fn preallocate_temp_file_preserves_exact_size_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("prealloc.qkdownloading");
        let file = open_owned_temp_sync(&p, true, true, true, true).unwrap();
        let size = 4 * PART;
        file.set_len(size).unwrap();
        preallocate_file_sync(&file, size);
        assert_eq!(file.metadata().unwrap().len(), size);
    }

    #[tokio::test]
    async fn probe_and_seed_first_part_skips_zero_byte_probe_and_commits_part_zero() {
        let dir = tempfile::tempdir().unwrap();
        let total = 2 * PART;
        let (m, id, temp, mut cp) = prepare(dir.path(), total).await;
        cp.etag.clear();
        cp.parts.clear();
        let part0 = vec![0x7b; PART as usize];
        let mut ref_crc = Crc64Ecma::new();
        ref_crc.update(&part0);
        ref_crc.update(&part0);
        let full_crc = ref_crc.finalize();
        let part0_copy = part0.clone();
        let server = Server::new(move |req| {
            assert!(
                req.to_ascii_lowercase()
                    .contains(&format!("range: bytes=0-{}", PART - 1)),
                "expected direct part-0 range instead of bytes=0-0 probe: {req}"
            );
            response(
                "206 Partial Content",
                &format!(
                    "ETag: \"seed-v1\"\r\nContent-Range: bytes 0-{}/{}\r\nx-oss-hash-crc64ecma: {}\r\n",
                    PART - 1,
                    total,
                    full_crc
                ),
                &part0_copy,
            )
        });
        let tel = RunTelemetry::new(1, 1, false);
        let seeded = probe_and_seed_first_part(
            &m,
            &id,
            &server.url,
            &temp,
            &mut cp,
            total,
            &tel,
            &CancellationToken::new(),
            true,
            false,
            None,
        )
        .await
        .unwrap();
        assert!(seeded);
        assert_eq!(cp.etag, "\"seed-v1\"");
        assert_eq!(cp.expected_crc64, Some(full_crc));
        assert_eq!(cp.parts.get(&0).map(|p| p.len), Some(PART));
        assert_eq!(
            cp.parts.get(&0).map(|p| p.sha256.as_str()),
            Some(format!("{:x}", Sha256::digest(&part0)).as_str())
        );
    }

    #[test]
    fn should_seed_first_part_allows_fresh_multipart_including_fast_and_share() {
        let fresh = Checkpoint {
            chunk_size: 4 * PART,
            ..Default::default()
        };
        assert!(should_seed_first_part(&fresh, 10 * PART));
        assert!(!should_seed_first_part(&fresh, 4 * PART));

        let with_etag = Checkpoint {
            chunk_size: 4 * PART,
            etag: "\"v1\"".into(),
            ..Default::default()
        };
        assert!(!should_seed_first_part(&with_etag, 10 * PART));

        let mut with_part = Checkpoint {
            chunk_size: 4 * PART,
            ..Default::default()
        };
        with_part.parts.insert(0, DonePart { len: 4 * PART, sha256: "abc".into() });
        assert!(!should_seed_first_part(&with_part, 10 * PART));
    }

    #[test]
    fn url_near_expiry_detects_auth_key_and_expires_within_30_minutes() {
        let now = 1_760_000_000_u64;
        // auth_key hyphenated format: 1800s left -> near expiry; 1801s left -> still fresh.
        let near_ak = reqwest::Url::parse(&format!(
            "https://dl-pc-sz.pds.quark.cn/file?auth_key={}-0-0-deadbeef",
            now + 1800
        ))
        .unwrap();
        let fresh_ak = reqwest::Url::parse(&format!(
            "https://dl-pc-sz.pds.quark.cn/file?auth_key={}-0-0-deadbeef",
            now + 1801
        ))
        .unwrap();
        assert!(url_near_expiry(&near_ak, now));
        assert!(!url_near_expiry(&fresh_ak, now));

        // Plain unix timestamp auth_key and OSS Expires param.
        let plain_ak = reqwest::Url::parse(&format!(
            "https://dl-pc-sz.pds.quark.cn/file?auth_key={}",
            now + 600
        ))
        .unwrap();
        let near_exp = reqwest::Url::parse(&format!(
            "https://dl-pc-sz.pds.quark.cn/file?Expires={}&Signature=abc",
            now + 1799
        ))
        .unwrap();
        let fresh_exp = reqwest::Url::parse(&format!(
            "https://dl-pc-sz.pds.quark.cn/file?Expires={}&Signature=abc",
            now + 3600
        ))
        .unwrap();
        assert!(url_near_expiry(&plain_ak, now));
        assert!(url_near_expiry(&near_exp, now));
        assert!(!url_near_expiry(&fresh_exp, now));

        // Small non-timestamp values and unrelated query params must NOT trigger refresh.
        for safe in [
            "https://dl-pc-sz.pds.quark.cn/file?auth_key=12345-0-0-sig",
            "https://dl-pc-sz.pds.quark.cn/file?Expires=99999",
            "https://dl-pc-sz.pds.quark.cn/file?auth_key=1600000000-0-0-sig",
            "https://dl-pc-sz.pds.quark.cn/file?dfi=480",
        ] {
            let u = reqwest::Url::parse(safe).unwrap();
            assert!(!url_near_expiry(&u, now), "unexpected expiry trigger for {safe}");
        }
    }

    #[test]
    fn empty_cookie_header_is_guarded_when_host_has_no_matching_cookies() {
        let dir = tempfile::tempdir().unwrap();
        let core = quark_core::Core::open_no_proxy(dir.path().join("profile")).unwrap();
        // Cookie scoped to drive-pc.quark.cn only; dl-pc.pds.quark.cn has no matching cookie.
        core.replace_cookies(json!([{
            "name": "__pus",
            "value": "tok",
            "domain": "drive-pc.quark.cn",
            "path": "/"
        }]))
        .unwrap();
        let pds = reqwest::Url::parse("https://dl-pc.pds.quark.cn/obj?auth_key=1").unwrap();
        assert!(permitted_cookie_host(&pds));
        assert!(core.cookie_header_for_url(&pds).is_empty());
    }

    #[test]
    fn shared_link_http80_circuit_breaker_trips_once_and_locks_to_https() {
        let sl = SharedLink::for_task_ex(
            "https://dl-pc-sz.pds.quark.cn/file?auth=1".into(),
            "t1",
            false,
            None,
            true,
        );
        assert!(sl.allow_http80());
        assert!(sl.trip_http80_to_https());
        assert!(!sl.allow_http80());
        assert!(!sl.trip_http80_to_https());
    }

    #[test]
    fn compute_proactive_lead_handles_normal_short_ttl_and_clock_skew() {
        let now = 1_760_000_000_u64;
        let url_with_exp = |exp: u64| {
            reqwest::Url::parse(&format!(
                "https://dl-pc-sz.pds.quark.cn/file?auth_key={exp}-0-0-sig"
            ))
            .unwrap()
        };

        // Normal 2h TTL -> full 30-minute lead.
        assert_eq!(
            compute_proactive_lead_secs(&url_with_exp(now + 7200), now),
            Some(PROACTIVE_URL_REFRESH_LEAD_SECS)
        );
        assert_eq!(
            compute_proactive_lead_secs(&url_with_exp(now + 1801), now),
            Some(PROACTIVE_URL_REFRESH_LEAD_SECS)
        );

        // Short TTL <= 30m -> scaled to (ttl / 3).clamp(30, 1800).
        assert_eq!(
            compute_proactive_lead_secs(&url_with_exp(now + 1800), now),
            Some(600)
        );
        assert_eq!(
            compute_proactive_lead_secs(&url_with_exp(now + 1200), now),
            Some(400)
        );
        assert_eq!(
            compute_proactive_lead_secs(&url_with_exp(now + 90), now),
            Some(30)
        );
        assert_eq!(
            compute_proactive_lead_secs(&url_with_exp(now + 61), now),
            Some(30)
        );

        // Ultra-short TTL or local clock skew ahead of server (ttl <= 60s) -> disabled (None).
        assert_eq!(compute_proactive_lead_secs(&url_with_exp(now + 60), now), None);
        assert_eq!(compute_proactive_lead_secs(&url_with_exp(now + 15), now), None);
        assert_eq!(
            compute_proactive_lead_secs(&url_with_exp(now - 300), now),
            None
        );

        // URL without a valid expiry parameter -> disabled (None).
        let no_exp = reqwest::Url::parse("https://dl-pc-sz.pds.quark.cn/file?dfi=480").unwrap();
        assert_eq!(compute_proactive_lead_secs(&no_exp, now), None);
    }

    #[tokio::test]
    async fn shared_link_proactive_refresh_triggers_at_30m_and_blocks_short_ttl_storms() {
        let t0 = 1_760_000_000_u64;
        let inst0 = Instant::now();
        let make_url = |exp: u64, tag: &str| {
            format!("https://dl-pc-sz.pds.quark.cn/file?auth_key={exp}-0-0-{tag}")
        };

        // (a) Normal 2h URL: no proactive refresh at 1801s left; refreshes once at <= 1800s left.
        let sl_2h = SharedLink::new_at(make_url(t0 + 7200, "v0"), t0, inst0);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (u, g) = sl_2h
            .refresh_if_near_expiry_with(0, t0 + 5399, inst0 + Duration::from_secs(5399), None, || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(make_url(t0 + 5399 + 7200, "unexpected"))
                }
            })
            .await
            .unwrap();
        assert_eq!(g, 0);
        assert!(u.ends_with("-v0"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let (u, g) = sl_2h
            .refresh_if_near_expiry_with(0, t0 + 5400, inst0 + Duration::from_secs(5400), None, || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(make_url(t0 + 5400 + 7200, "v1"))
                }
            })
            .await
            .unwrap();
        assert_eq!(g, 1);
        assert!(u.ends_with("-v1"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // (b) Short-TTL URL (exp = t0 + 1200): adaptive lead = 400s + 60s cooldown prevent storms.
        let sl_short = Arc::new(SharedLink::new_at(make_url(t0 + 1200, "s0"), t0, inst0));
        let short_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for offset in [0u64, 5, 30, 59, 61, 799] {
            let (u, g) = sl_short
                .refresh_if_near_expiry_with(
                    0,
                    t0 + offset,
                    inst0 + Duration::from_secs(offset),
                    None,
                    || {
                        let short_calls = short_calls.clone();
                        async move {
                            short_calls.fetch_add(1, Ordering::SeqCst);
                            Ok(make_url(t0 + offset + 1200, "bad"))
                        }
                    },
                )
                .await
                .unwrap();
            assert_eq!(g, 0, "short-TTL link refreshed prematurely at +{offset}s");
            assert!(u.ends_with("-s0"));
        }
        assert_eq!(short_calls.load(Ordering::SeqCst), 0);

        // At +800s (400s remaining <= 400s lead, cooldown elapsed), concurrent workers trigger
        // exactly 1 refresh.
        let t_refresh = t0 + 800;
        let inst_refresh = inst0 + Duration::from_secs(800);
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..4 {
            let sl = sl_short.clone();
            let c = short_calls.clone();
            let fresh_url = make_url(t_refresh + 90, "s1");
            set.spawn(async move {
                sl.refresh_if_near_expiry_with(0, t_refresh, inst_refresh, None, || async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(fresh_url)
                })
                .await
                .unwrap()
            });
        }
        while let Some(res) = set.join_next().await {
            let (u, g) = res.unwrap();
            assert_eq!(g, 1);
            assert!(u.ends_with("-s1"));
        }
        assert_eq!(short_calls.load(Ordering::SeqCst), 1);

        // Within 60s cooldown, even if wall clock puts the new URL inside its lead window,
        // repeated proactive refreshes are suppressed.
        let (u2, g2) = sl_short
            .refresh_if_near_expiry_with(
                1,
                t_refresh + 80,
                inst_refresh + Duration::from_secs(30),
                None,
                || {
                    let short_calls = short_calls.clone();
                    async move {
                        short_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(make_url(t_refresh + 1200, "storm"))
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(g2, 1);
        assert!(u2.ends_with("-s1"));
        assert_eq!(short_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn single_stream_proactive_refresh_guard_enforces_cooldown_and_clock_skew() {
        let t0 = 1_760_000_000_u64;
        let inst0 = Instant::now();
        let short_url = format!("https://dl-pc-sz.pds.quark.cn/file?auth_key={}-0-0-sig", t0 + 1200);
        let lead = compute_proactive_lead_secs_str(&short_url, t0);
        assert_eq!(lead, Some(400));

        // Not near adaptive lead yet.
        assert!(!should_single_proactively_refresh(
            &short_url,
            lead,
            None,
            t0 + 799,
            inst0 + Duration::from_secs(799),
        ));
        // Near adaptive lead, but within 60s cooldown -> blocked.
        assert!(!should_single_proactively_refresh(
            &short_url,
            lead,
            Some(inst0),
            t0 + 800,
            inst0 + Duration::from_secs(59),
        ));
        // Near adaptive lead and cooldown elapsed -> allowed.
        assert!(should_single_proactively_refresh(
            &short_url,
            lead,
            Some(inst0),
            t0 + 800,
            inst0 + Duration::from_secs(60),
        ));
        // Clock skew / disabled lead -> never allowed.
        assert!(!should_single_proactively_refresh(
            &short_url,
            None,
            None,
            t0 + 1199,
            inst0 + Duration::from_secs(1199),
        ));
    }

    #[tokio::test]
    async fn shared_link_maybe_flush_session_serializes_concurrent_workers_until_flush_finishes() {
        let sl = Arc::new(SharedLink::new(
            "https://dl-pc-sz.pds.quark.cn/file?auth=1".into(),
        ));
        let token = CancellationToken::new();
        let flush_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let flush_completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flush_started = Arc::new(tokio::sync::Notify::new());

        let sl1 = sl.clone();
        let tok1 = token.clone();
        let count1 = flush_count.clone();
        let done1 = flush_completed.clone();
        let started1 = flush_started.clone();
        let worker1 = tokio::spawn(async move {
            sl1.maybe_flush_session_with(&tok1, || async move {
                count1.fetch_add(1, Ordering::SeqCst);
                started1.notify_one();
                tokio::time::sleep(Duration::from_millis(60)).await;
                done1.store(true, Ordering::SeqCst);
            })
            .await;
        });

        // Wait until Worker 1 is actively inside the async flush before launching Worker 2.
        flush_started.notified().await;

        let sl2 = sl.clone();
        let tok2 = token.clone();
        let count2 = flush_count.clone();
        let done2 = flush_completed.clone();
        let worker2 = tokio::spawn(async move {
            sl2.maybe_flush_session_with(&tok2, || async move {
                count2.fetch_add(1, Ordering::SeqCst);
            })
            .await;
            // Worker 2 must NOT return before Worker 1's cookie flush has actually completed.
            assert!(
                done2.load(Ordering::SeqCst),
                "worker 2 bypassed in-flight session flush"
            );
        });

        worker1.await.unwrap();
        worker2.await.unwrap();
        assert_eq!(flush_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn t4_zero_byte_download_publishes_locally_across_all_strategies_and_guards_unknown_or_share() {
        assert!(should_publish_confirmed_zero_byte_locally(false, false, true, false, 0));
        assert!(should_publish_confirmed_zero_byte_locally(false, false, false, true, 0));
        assert!(!should_publish_confirmed_zero_byte_locally(false, false, false, false, 0));
        assert!(!should_publish_confirmed_zero_byte_locally(true, false, true, false, 0));
        assert!(!should_publish_confirmed_zero_byte_locally(false, true, true, false, 0));
        assert!(!should_publish_confirmed_zero_byte_locally(false, false, true, false, 1));

        let dir = tempfile::tempdir().unwrap();
        let core = quark_core::Core::open_no_proxy(dir.path().join("profile")).unwrap();
        core.replace_cookies(json!([{"name":"fixture","value":"synthetic","domain":"quark.cn"}]))
            .unwrap();
        let m = TransferManager::open(core.clone()).unwrap();
        m.disable_scheduler_for_test();

        for mode in ["auto", "sequential", "parallel"] {
            core.set_settings(json!({ "downloadStrategy": mode })).unwrap();
            assert_eq!(core.settings()["downloadStrategy"], mode);
            let dl_dir = dir.path().join(mode);
            std::fs::create_dir_all(&dl_dir).unwrap();
            // Pre-populate a colliding file on parallel mode to ensure conflict resolution is preserved.
            if mode == "parallel" {
                std::fs::write(dl_dir.join("empty.txt"), b"existing").unwrap();
            }
            let ids = m
                .call(
                    "transfer.download",
                    json!({
                        "fids": [format!("zero-{mode}")],
                        "names": ["empty.txt"],
                        "sizes": [0],
                        "sizeKnowns": [true],
                        "localDir": dl_dir.to_string_lossy(),
                    }),
                )
                .await
                .unwrap();
            let id = ids[0].as_str().unwrap().to_owned();
            let tel = Arc::new(RunTelemetry::new(1, 2, false));
            run(&m, &id, &CancellationToken::new(), &tel).await.unwrap();
            let task = m.task(&id).unwrap();
            let saved = PathBuf::from(task.local_path.expect("published local_path must be set"));
            assert!(saved.exists(), "mode={mode} must publish empty file locally");
            assert_eq!(std::fs::metadata(&saved).unwrap().len(), 0);
            if mode == "parallel" {
                assert_ne!(saved, dl_dir.join("empty.txt"));
                assert_eq!(std::fs::read(dl_dir.join("empty.txt")).unwrap(), b"existing");
            }
            let sample = tel.to_sample("download", "done", None);
            assert_eq!(sample["strategy"], "single_zero");
            assert_eq!(sample["linkMs"], 0);
        }
    }
}
