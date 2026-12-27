//! Open-source high-speed transfer engine for Quark Drive Lite (AGPL-3.0-only).

pub(crate) mod dns_pool;
pub(crate) mod download;
pub(crate) mod fast_transfer;
pub(crate) mod oss_protocol;
pub(crate) mod sha1_state;
pub(crate) mod upload;

use crate::manager::{Result, RunTelemetry, Task, TransferManager};
use quark_core::{tuning::TuningProfile, Core, Error, USER_AGENT};
use reqwest::{redirect::Policy, Client};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const MIB: u64 = 1024 * 1024;
pub(crate) const UPLOAD_BASELINE_CACHE_TTL: Duration = Duration::from_secs(15);
const UPLOAD_BASELINE_CACHE_CAP: usize = 64;
pub(crate) const DOWNLOAD_LINK_CACHE_TTL: Duration = Duration::from_secs(30);
pub(crate) const DOWNLOAD_LINK_CACHE_CAP: usize = 256;

#[derive(Clone, Debug)]
pub(crate) struct CachedDownloadLink {
    pub(crate) fetched_at: Instant,
    pub(crate) url: String,
    pub(crate) name: Option<String>,
    pub(crate) size: Option<u64>,
    pub(crate) md5: Option<String>,
    pub(crate) sha1: Option<String>,
    pub(crate) sha256: Option<String>,
}

pub(crate) const ENGINE_KIND: &str = "open-source";

pub(crate) struct UploadDirBaselineEntry {
    pub(crate) fetched_at: Instant,
    pub(crate) by_name: HashMap<String, Vec<Value>>,
    pub(crate) claimed: HashSet<String>,
}

pub(crate) struct UploadDirBaselineBucket {
    pub(crate) lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) entry: tokio::sync::Mutex<Option<UploadDirBaselineEntry>>,
}

const THROTTLE_COOLDOWN: Duration = Duration::from_secs(300);
const THROTTLE_QOS_DELAY_THRESHOLD_MS: u64 = 5000;
const THROTTLE_LOW_SPEED_PER_WORKER_BPS: u64 = 150 * 1024;

#[derive(Default)]
struct AntiThrottleInner {
    cooldown_until: Option<Instant>,
    low_speed_windows: u32,
}

/// Process-wide Tier-3 dynamic anti-throttle guard.
/// Detects OSS QoS penalty spikes (`x-oss-qos-delay-time >= 5000ms`) or synchronized
/// multi-worker collapse (`>= 4` workers averaging `< 150 KiB/s` for 2 consecutive windows),
/// entering the empirically measured 300s recovery cooldown.
pub(crate) struct AntiThrottleGuard {
    inner: std::sync::Mutex<AntiThrottleInner>,
}

impl AntiThrottleGuard {
    pub(crate) fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(AntiThrottleInner::default()),
        }
    }

    pub(crate) fn is_throttled(&self) -> bool {
        self.is_throttled_at(Instant::now())
    }

    pub(crate) fn is_throttled_at(&self, now: Instant) -> bool {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.cooldown_until.is_some_and(|until| until > now)
    }

    pub(crate) fn observe_qos_headers(&self, headers: &reqwest::header::HeaderMap) -> bool {
        let Some(ms) = headers
            .get("x-oss-qos-delay-time")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
        else {
            return false;
        };
        self.observe_qos_delay_ms(ms, Instant::now())
    }

    pub(crate) fn observe_qos_delay_ms(&self, delay_ms: u64, now: Instant) -> bool {
        if delay_ms >= THROTTLE_QOS_DELAY_THRESHOLD_MS {
            let mut g = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.cooldown_until = Some(now + THROTTLE_COOLDOWN);
            g.low_speed_windows = 0;
            return true;
        }
        false
    }

    pub(crate) fn observe_window_speed(
        &self,
        active_workers: usize,
        avg_worker_bps: u64,
        now: Instant,
    ) -> bool {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active_workers >= 4 && avg_worker_bps > 0 && avg_worker_bps < THROTTLE_LOW_SPEED_PER_WORKER_BPS {
            g.low_speed_windows = g.low_speed_windows.saturating_add(1);
            if g.low_speed_windows >= 2 {
                g.cooldown_until = Some(now + THROTTLE_COOLDOWN);
                g.low_speed_windows = 0;
                return true;
            }
        } else {
            g.low_speed_windows = 0;
        }
        false
    }
}

pub(crate) struct EngineState {
    pub(crate) download_slots: Semaphore,
    pub(crate) upload_buffers: Semaphore,
    pub(crate) download_client: Client,
    pub(crate) download_h2_client: Client,
    pub(crate) upload_client: Client,
    pub(crate) dns_pool: Arc<dns_pool::EdgeDnsPool>,
    pub(crate) anti_throttle: AntiThrottleGuard,
    pub(crate) capped_large_downloads: std::sync::Mutex<HashSet<String>>,
    pub(crate) upload_baselines:
        tokio::sync::Mutex<HashMap<(u64, String), Arc<UploadDirBaselineBucket>>>,
    pub(crate) download_link_cache: std::sync::Mutex<HashMap<(u64, String), CachedDownloadLink>>,
    pub(crate) download_batch_lock: tokio::sync::Mutex<()>,
    pub(crate) fast_transfer: fast_transfer::FastTransferSession,
}

impl EngineState {
    pub(crate) fn new(core: &Core) -> Result<Self> {
        let dns_pool = dns_pool::EdgeDnsPool::new();
        let shared_dns = Arc::new(dns_pool::SharedEdgeDnsPool(dns_pool.clone()));
        // Dedicated HTTP/1.1 client for multi-TCP range downloads (`DriveUncapped`,
        // `DriveFastTransfer`, `PdsOrigin`) so concurrent workers keep independent TCP windows.
        let mut dl_builder = Client::builder()
            .user_agent(USER_AGENT)
            .http1_only()
            .dns_resolver(shared_dns.clone())
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .retry(reqwest::retry::never())
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(128);
        // Dedicated HTTP/2 multiplexed client with enlarged 4 MiB stream / 16 MiB connection
        // windows for `DriveCapped` and small direct `drive.quark.cn` files (-87.5% handshakes).
        let mut dl_h2_builder = Client::builder()
            .user_agent(USER_AGENT)
            .dns_resolver(shared_dns.clone())
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .retry(reqwest::retry::never())
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http2_adaptive_window(true)
            .http2_initial_stream_window_size(4 * 1024 * 1024)
            .http2_initial_connection_window_size(16 * 1024 * 1024)
            .http2_keep_alive_interval(Some(Duration::from_secs(20)))
            .http2_keep_alive_while_idle(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(32);
        let mut ul_builder = Client::builder()
            .user_agent(USER_AGENT)
            .http1_only()
            .dns_resolver(shared_dns)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .retry(reqwest::retry::never())
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(32);
        if core.is_no_proxy() {
            dl_builder = dl_builder.no_proxy();
            dl_h2_builder = dl_h2_builder.no_proxy();
            ul_builder = ul_builder.no_proxy();
        }
        let download_client = dl_builder
            .build()
            .map_err(|_| Error::new("NETWORK", "下载网络客户端初始化失败"))?;
        let download_h2_client = dl_h2_builder
            .build()
            .map_err(|_| Error::new("NETWORK", "HTTP/2 下载网络客户端初始化失败"))?;
        let upload_client = ul_builder
            .build()
            .map_err(|_| Error::new("NETWORK", "上传网络客户端初始化失败"))?;
        Ok(Self {
            download_slots: Semaphore::new(128),
            upload_buffers: Semaphore::new(512 * 1024),
            download_client,
            download_h2_client,
            upload_client,
            dns_pool,
            anti_throttle: AntiThrottleGuard::new(),
            capped_large_downloads: std::sync::Mutex::new(HashSet::new()),
            upload_baselines: tokio::sync::Mutex::new(HashMap::new()),
            download_link_cache: std::sync::Mutex::new(HashMap::new()),
            download_batch_lock: tokio::sync::Mutex::new(()),
            fast_transfer: fast_transfer::FastTransferSession::new(),
        })
    }

    pub(crate) fn download_client_for(
        &self,
        regime: download::DownloadRegime,
        is_small_direct: bool,
        host: &str,
    ) -> &Client {
        let is_drive_host = host.eq_ignore_ascii_case("drive.quark.cn")
            || host.to_ascii_lowercase().ends_with(".drive.quark.cn");
        if matches!(regime, download::DownloadRegime::DriveCapped(_))
            || (is_small_direct && is_drive_host)
        {
            &self.download_h2_client
        } else {
            &self.download_client
        }
    }

    pub(crate) fn set_capped_large_download(&self, task_id: &str, capped: bool) {
        let mut g = self
            .capped_large_downloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if capped {
            g.insert(task_id.to_owned());
        } else {
            g.remove(task_id);
        }
    }

    pub(crate) fn has_capped_large_download(&self) -> bool {
        !self
            .capped_large_downloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    pub(crate) async fn upload_baseline_bucket(
        &self,
        generation: u64,
        parent: &str,
    ) -> Arc<UploadDirBaselineBucket> {
        let mut map = self.upload_baselines.lock().await;
        if map.len() >= UPLOAD_BASELINE_CACHE_CAP && !map.contains_key(&(generation, parent.to_owned())) {
            map.retain(|(g, _), _| *g == generation);
            if map.len() >= UPLOAD_BASELINE_CACHE_CAP {
                map.clear();
            }
        }
        map.entry((generation, parent.to_owned()))
            .or_insert_with(|| {
                Arc::new(UploadDirBaselineBucket {
                    lock: Arc::new(tokio::sync::Mutex::new(())),
                    entry: tokio::sync::Mutex::new(None),
                })
            })
            .clone()
    }
}

/// Combines verified bytes with any in-flight bytes through part retries.
struct LiveProgress {
    completed: u64,
    active_bytes: u64,
    active: BTreeMap<u64, u64>,
}

impl LiveProgress {
    fn new(completed: u64) -> Self {
        Self { completed, active_bytes: 0, active: BTreeMap::new() }
    }

    fn record(&mut self, part: u64, bytes: u64) -> u64 {
        let previous = self.active.insert(part, bytes).unwrap_or(0);
        self.active_bytes = self.active_bytes - previous + bytes;
        self.received()
    }

    fn complete(&mut self, part: u64, completed: u64) -> u64 {
        self.active_bytes -= self.active.remove(&part).unwrap_or(0);
        self.completed = completed;
        self.received()
    }

    fn received(&self) -> u64 {
        self.completed + self.active_bytes
    }
}

#[cfg(test)]
#[test]
fn live_progress_handles_resume_retry_and_out_of_order_completion() {
    let mut progress = LiveProgress::new(100);
    assert_eq!(progress.record(5, 30), 130);
    assert_eq!(progress.record(6, 12), 142);
    assert_eq!(progress.record(5, 0), 112);
    assert_eq!(progress.complete(6, 120), 120);
    assert_eq!(progress.record(5, 60), 180);
    assert_eq!(progress.complete(5, 180), 180);
}

/// Transfer engine tuning thresholds & dynamic concurrency parameters.
#[derive(Clone, Debug)]
pub(crate) struct EngineTuning {
    pub(crate) small_file_direct_max_bytes: u64,
    pub(crate) chunk_size_gt_20g_mb: u64,
    pub(crate) chunk_size_gt_2g_mb: u64,
    pub(crate) chunk_size_gt_512m_mb: u64,
    pub(crate) chunk_size_gt_128m_mb: u64,
    pub(crate) chunk_size_gt_32m_mb: u64,
    pub(crate) chunk_size_default_mb: u64,
    pub(crate) aimd_enabled: bool,
    pub(crate) aimd_retry_threshold: u32,
    pub(crate) aimd_min_parallel: usize,
    pub(crate) aimd_recover_clean_parts: u32,
    pub(crate) ft_enabled: bool,
    pub(crate) ft_max_lanes: usize,
    pub(crate) ft_chunk_mib: u64,
    pub(crate) ft_single_max_mib: u64,
}

impl Default for EngineTuning {
    fn default() -> Self {
        Self {
            small_file_direct_max_bytes: 8 * MIB,
            chunk_size_gt_20g_mb: 32,
            chunk_size_gt_2g_mb: 16,
            chunk_size_gt_512m_mb: 8,
            chunk_size_gt_128m_mb: 4,
            chunk_size_gt_32m_mb: 4,
            chunk_size_default_mb: 1,
            aimd_enabled: true,
            aimd_retry_threshold: 2,
            aimd_min_parallel: 2,
            aimd_recover_clean_parts: 8,
            ft_enabled: true,
            ft_max_lanes: 12,
            ft_chunk_mib: 8,
            ft_single_max_mib: 8,
        }
    }
}

impl EngineTuning {
    pub(crate) fn from_profile(profile: &TuningProfile) -> Self {
        let mut t = Self::default();
        let o = &profile.engine_overrides;
        if let Some(v) = o.get("smallFileDirectMaxBytes").and_then(|v| v.as_u64()) {
            t.small_file_direct_max_bytes = v.min(32 * MIB);
        }
        if let Some(v) = o.get("chunkSizeGt20gMb").and_then(|v| v.as_u64()) {
            t.chunk_size_gt_20g_mb = v.clamp(1, 64);
        }
        if let Some(v) = o.get("chunkSizeGt2gMb").and_then(|v| v.as_u64()) {
            t.chunk_size_gt_2g_mb = v.clamp(1, 32);
        }
        if let Some(v) = o.get("chunkSizeGt512mMb").and_then(|v| v.as_u64()) {
            t.chunk_size_gt_512m_mb = v.clamp(1, 16);
        }
        if let Some(v) = o.get("chunkSizeGt128mMb").and_then(|v| v.as_u64()) {
            t.chunk_size_gt_128m_mb = v.clamp(1, 16);
        }
        if let Some(v) = o.get("chunkSizeGt32mMb").and_then(|v| v.as_u64()) {
            t.chunk_size_gt_32m_mb = v.clamp(1, 8);
        }
        if let Some(v) = o.get("chunkSizeDefaultMb").and_then(|v| v.as_u64()) {
            t.chunk_size_default_mb = v.clamp(1, 4);
        }
        if let Some(v) = o.get("aimdEnabled").and_then(|v| v.as_bool()) {
            t.aimd_enabled = v;
        }
        if let Some(v) = o.get("aimdRetryThreshold").and_then(|v| v.as_u64()) {
            t.aimd_retry_threshold = (v as u32).clamp(1, 10);
        }
        if let Some(v) = o.get("aimdMinParallel").and_then(|v| v.as_u64()) {
            t.aimd_min_parallel = (v as usize).clamp(1, 8);
        }
        if let Some(v) = o.get("aimdRecoverCleanParts").and_then(|v| v.as_u64()) {
            t.aimd_recover_clean_parts = (v as u32).clamp(3, 32);
        }
        if let Some(v) = o.get("ftEnabled").and_then(|v| v.as_bool()) {
            t.ft_enabled = v;
        }
        if let Some(v) = o.get("ftMaxLanes").and_then(|v| v.as_u64()) {
            t.ft_max_lanes = (v as usize).clamp(1, 32);
        }
        if let Some(v) = o.get("ftChunkMib").and_then(|v| v.as_u64()) {
            t.ft_chunk_mib = v.clamp(1, 64);
        }
        if let Some(v) = o.get("ftSingleMaxMib").and_then(|v| v.as_u64()) {
            t.ft_single_max_mib = v.clamp(1, 32);
        }
        t
    }

    pub(crate) fn choose_chunk_size(&self, total: u64) -> u64 {
        let mb = if total > 20 * 1024 * MIB {
            self.chunk_size_gt_20g_mb
        } else if total > 2048 * MIB {
            self.chunk_size_gt_2g_mb
        } else if total > 512 * MIB {
            self.chunk_size_gt_512m_mb
        } else if total > 128 * MIB {
            self.chunk_size_gt_128m_mb
        } else if total > 32 * MIB {
            self.chunk_size_gt_32m_mb
        } else {
            self.chunk_size_default_mb
        };
        mb.clamp(1, 64) * MIB
    }

    pub(crate) fn choose_chunk_size_for_tier(&self, total: u64, member_tier: &str) -> u64 {
        let base = self.choose_chunk_size(total);
        if member_tier.eq_ignore_ascii_case("NORMAL") {
            base.min(4 * MIB)
        } else {
            base
        }
    }
}

pub(crate) async fn run_download(
    manager: &TransferManager,
    id: &str,
    token: &CancellationToken,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    download::run(manager, id, token, tel).await
}

pub(crate) async fn run_upload(
    manager: &TransferManager,
    id: &str,
    token: &CancellationToken,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    upload::run(manager, id, token, tel).await
}

pub(crate) async fn cleanup_download(task: &Task) -> Result<()> {
    download::cleanup(task).await
}
