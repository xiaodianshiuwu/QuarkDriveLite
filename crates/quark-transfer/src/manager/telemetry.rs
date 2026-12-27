use super::{cancellable, check, now, Result};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering},
    Arc, Mutex,
};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

pub(crate) struct TransferRateLimiter {
    bps: u64,
    state: AsyncMutex<(std::time::Instant, f64)>,
}

impl TransferRateLimiter {
    pub(crate) fn new(bps: u64) -> Option<Arc<Self>> {
        (bps > 0).then(|| {
            Arc::new(Self {
                bps,
                state: AsyncMutex::new((std::time::Instant::now(), bps as f64)),
            })
        })
    }

    pub(crate) async fn acquire(&self, bytes: usize, token: &CancellationToken) -> Result<()> {
        if bytes == 0 || self.bps == 0 {
            return Ok(());
        }
        let mut remaining = bytes as f64;
        let max_burst = (self.bps as f64).max(1.0);
        while remaining > 0.0 {
            check(token)?;
            let step = remaining.min(max_burst);
            let wait = {
                let mut state = self.state.lock().await;
                let now = std::time::Instant::now();
                let elapsed = now.saturating_duration_since(state.0).as_secs_f64();
                state.0 = now;
                state.1 = (state.1 + elapsed * (self.bps as f64)).min(max_burst);
                if state.1 >= step {
                    state.1 -= step;
                    remaining -= step;
                    None
                } else {
                    let deficit = (step - state.1).max(1.0);
                    Some(std::time::Duration::from_secs_f64(
                        (deficit / (self.bps as f64)).clamp(0.005, 1.0),
                    ))
                }
            };
            if let Some(delay) = wait {
                cancellable(token, async {
                    tokio::time::sleep(delay).await;
                    Ok(())
                })
                .await?;
            }
        }
        Ok(())
    }
}

pub(crate) struct RunTelemetry {
    pub started_at: std::time::Instant,
    pub transferred_bytes: AtomicU64,
    pub peak_bps: AtomicU64,
    pub link_ms: AtomicU64,
    pub probe_ms: AtomicU64,
    download_probe_attempts: AtomicU64,
    download_probe_response_us: AtomicU64,
    pub transfer_ms: AtomicU64,
    download_protocols: AtomicU64,
    download_read_wait_us: AtomicU64,
    download_write_wait_us: AtomicU64,
    download_hash_work_us: AtomicU64,
    download_active_responses: AtomicU64,
    download_peak_responses: AtomicU64,
    download_response_us: AtomicU64,
    download_requests: AtomicU64,
    download_header_wait_us: AtomicU64,
    download_checkpoint_us: AtomicU64,
    download_resume_verify_ms: AtomicU64,
    download_resume_verified_bytes: AtomicU64,
    download_reserve_us: AtomicU64,
    download_first_byte_us: AtomicU64,
    peak_parallel: AtomicU64,
    upload_source_check_us: AtomicU64,
    upload_baseline_ms: AtomicU64,
    queue_depth: AtomicU64,
    queue_wait_ms: AtomicU64,
    queue_persist_us: AtomicU64,
    queue_persisted: AtomicU64,
    cdn_cache_flags: AtomicU64,
    stall_restarts: AtomicU64,
    cdn_node_switches: AtomicU64,
    upload_part_read_us: AtomicU64,
    upload_part_auth_us: AtomicU64,
    upload_put_us: AtomicU64,
    upload_put_requests: AtomicU64,
    upload_checkpoint_us: AtomicU64,
    upload_baseline_cache: AtomicU8,
    upload_recovery_retries: AtomicU32,
    pub hash_ms: AtomicU64,
    pub publish_ms: AtomicU64,
    pub chunk_size: AtomicU64,
    pub parallel: AtomicU64,
    pub min_parallel: AtomicU64,
    pub aimd_downshifts: AtomicU64,
    pub size_bytes: AtomicU64,
    pub part_retries: AtomicU64,
    pub link_refreshes: AtomicU64,
    pub http_status: AtomicU64,
    pub rapid_upload: AtomicBool,
    pub resumed: AtomicBool,
    pub rate_limited: bool,
    pub concurrency: u16,
    pub attempts: u32,
    pub meta: Mutex<(&'static str, &'static str)>,
    pub member_tier: Mutex<String>,
    pub cdn_host_class: Mutex<Option<String>>,
    pub io_kind: Mutex<Option<String>>,
    pub os_errno: Mutex<Option<i32>>,
    pub(super) upstream_biz_code: Mutex<Option<i64>>,
    download_channel: Mutex<Option<&'static str>>,
    delivery_dfi: Mutex<Option<String>>,
    fallback_reason: Mutex<Option<String>>,
    token_ms: AtomicU64,
    http_412_count: AtomicU64,
    fast_ramp_hit: AtomicBool,
    throttle_guard_triggered: AtomicBool,
    coupon_used: AtomicBool,
    coupon_ratio_milli: AtomicU64,
}

pub(crate) struct ActiveDownloadResponse<'a> {
    active: &'a AtomicU64,
    response_us: &'a AtomicU64,
    started: std::time::Instant,
}

impl Drop for ActiveDownloadResponse<'_> {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
        self.response_us
            .fetch_add(self.started.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

impl RunTelemetry {
    pub(crate) fn new(attempts: u32, concurrency: u16, rate_limited: bool) -> Arc<Self> {
        Arc::new(Self {
            started_at: std::time::Instant::now(),
            transferred_bytes: AtomicU64::new(0),
            peak_bps: AtomicU64::new(0),
            link_ms: AtomicU64::new(0),
            probe_ms: AtomicU64::new(0),
            download_probe_attempts: AtomicU64::new(0),
            download_probe_response_us: AtomicU64::new(0),
            transfer_ms: AtomicU64::new(0),
            download_protocols: AtomicU64::new(0),
            download_read_wait_us: AtomicU64::new(0),
            download_write_wait_us: AtomicU64::new(0),
            download_hash_work_us: AtomicU64::new(0),
            download_active_responses: AtomicU64::new(0),
            download_peak_responses: AtomicU64::new(0),
            download_response_us: AtomicU64::new(0),
            download_requests: AtomicU64::new(0),
            download_header_wait_us: AtomicU64::new(0),
            download_checkpoint_us: AtomicU64::new(0),
            download_resume_verify_ms: AtomicU64::new(u64::MAX),
            download_resume_verified_bytes: AtomicU64::new(0),
            download_reserve_us: AtomicU64::new(0),
            download_first_byte_us: AtomicU64::new(u64::MAX),
            peak_parallel: AtomicU64::new(1),
            upload_source_check_us: AtomicU64::new(0),
            upload_baseline_ms: AtomicU64::new(u64::MAX),
            queue_depth: AtomicU64::new(0),
            queue_wait_ms: AtomicU64::new(0),
            queue_persist_us: AtomicU64::new(0),
            queue_persisted: AtomicU64::new(0),
            cdn_cache_flags: AtomicU64::new(0),
            stall_restarts: AtomicU64::new(0),
            cdn_node_switches: AtomicU64::new(0),
            upload_part_read_us: AtomicU64::new(0),
            upload_part_auth_us: AtomicU64::new(0),
            upload_put_us: AtomicU64::new(0),
            upload_put_requests: AtomicU64::new(0),
            upload_checkpoint_us: AtomicU64::new(0),
            upload_baseline_cache: AtomicU8::new(0),
            upload_recovery_retries: AtomicU32::new(0),
            hash_ms: AtomicU64::new(0),
            publish_ms: AtomicU64::new(0),
            chunk_size: AtomicU64::new(0),
            parallel: AtomicU64::new(1),
            min_parallel: AtomicU64::new(0),
            aimd_downshifts: AtomicU64::new(0),
            size_bytes: AtomicU64::new(0),
            part_retries: AtomicU64::new(0),
            link_refreshes: AtomicU64::new(0),
            http_status: AtomicU64::new(0),
            rapid_upload: AtomicBool::new(false),
            resumed: AtomicBool::new(false),
            rate_limited,
            concurrency,
            attempts,
            meta: Mutex::new(("unknown", "init")),
            member_tier: Mutex::new("UNKNOWN".into()),
            cdn_host_class: Mutex::new(None),
            io_kind: Mutex::new(None),
            os_errno: Mutex::new(None),
            upstream_biz_code: Mutex::new(None),
            download_channel: Mutex::new(None),
            delivery_dfi: Mutex::new(None),
            fallback_reason: Mutex::new(None),
            token_ms: AtomicU64::new(0),
            http_412_count: AtomicU64::new(0),
            fast_ramp_hit: AtomicBool::new(false),
            throttle_guard_triggered: AtomicBool::new(false),
            coupon_used: AtomicBool::new(false),
            coupon_ratio_milli: AtomicU64::new(0),
        })
    }
    pub(crate) fn set_download_channel(&self, channel: &'static str) {
        if let Ok(mut g) = self.download_channel.lock() {
            *g = Some(channel);
        }
    }
    pub(crate) fn set_delivery_dfi(&self, dfi: &str) {
        if dfi.is_empty() {
            return;
        }
        if let Ok(mut g) = self.delivery_dfi.lock() {
            *g = Some(dfi.to_string());
        }
    }
    pub(crate) fn set_fallback_reason(&self, reason: &str) {
        if reason.is_empty() {
            return;
        }
        if let Ok(mut g) = self.fallback_reason.lock() {
            *g = Some(reason.to_string());
        }
    }
    pub(crate) fn set_token_ms(&self, ms: u64) {
        self.token_ms.store(ms, Ordering::Relaxed);
    }
    pub(crate) fn inc_http_412(&self) {
        self.http_412_count.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn set_fast_ramp_hit(&self, hit: bool) {
        self.fast_ramp_hit.store(hit, Ordering::Relaxed);
    }
    pub(crate) fn mark_throttle_guard_triggered(&self) {
        self.throttle_guard_triggered.store(true, Ordering::Relaxed);
    }
    #[cfg(test)]
    pub(crate) fn mark_fast_ramp_hit(&self) {
        self.set_fast_ramp_hit(true);
    }
    pub(crate) fn set_coupon_used(&self, used: bool, ratio: Option<f64>) {
        self.coupon_used.store(used, Ordering::Relaxed);
        if let Some(r) = ratio.filter(|v| v.is_finite() && *v > 0.0) {
            self.coupon_ratio_milli
                .store((r * 1000.0).round() as u64, Ordering::Relaxed);
        } else if !used {
            self.coupon_ratio_milli.store(0, Ordering::Relaxed);
        }
    }
    pub(crate) fn set_member_tier(&self, tier: &str) {
        if let Ok(mut g) = self.member_tier.lock() {
            *g = tier.to_string();
        }
    }
    pub(crate) fn set_cdn_host_class(&self, host_class: &str) {
        if host_class.is_empty() {
            return;
        }
        if let Ok(mut g) = self.cdn_host_class.lock() {
            *g = Some(host_class.to_string());
        }
    }
    pub(crate) fn record_cdn_cache(&self, status: &str) {
        let bit = match status {
            "HIT" => 1,
            "MISS" => 2,
            "BYPASS" => 4,
            _ => 0,
        };
        if bit != 0 {
            self.cdn_cache_flags.fetch_or(bit, Ordering::Relaxed);
        }
    }
    pub(crate) fn inc_stall_restart(&self) {
        self.stall_restarts.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn inc_cdn_node_switch(&self) {
        self.cdn_node_switches.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn set_io_kind(&self, kind: &str) {
        if let Ok(mut g) = self.io_kind.lock() {
            *g = Some(kind.to_string());
        }
    }
    pub(crate) fn set_os_errno(&self, errno: i32) {
        if let Ok(mut g) = self.os_errno.lock() {
            *g = Some(errno);
        }
    }
    pub(crate) fn add_link_ms(&self, ms: u64) {
        self.link_ms.fetch_add(ms, Ordering::Relaxed);
    }
    pub(crate) fn add_probe_ms(&self, ms: u64) {
        self.probe_ms.fetch_add(ms, Ordering::Relaxed);
    }
    pub(crate) fn record_download_probe_request(&self, elapsed: std::time::Duration) {
        self.download_probe_attempts.fetch_add(1, Ordering::Relaxed);
        self.download_probe_response_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
        self.add_probe_ms(elapsed.as_millis() as u64);
    }
    pub(crate) fn add_transfer_ms(&self, ms: u64) {
        self.transfer_ms.fetch_add(ms, Ordering::Relaxed);
    }
    pub(crate) fn download_response_started(&self) -> ActiveDownloadResponse<'_> {
        let opened = self.download_active_responses.fetch_add(1, Ordering::Relaxed) + 1;
        self.download_peak_responses.fetch_max(opened, Ordering::Relaxed);
        ActiveDownloadResponse {
            active: &self.download_active_responses,
            response_us: &self.download_response_us,
            started: std::time::Instant::now(),
        }
    }
    pub(crate) fn add_download_request_time(&self, elapsed: std::time::Duration) {
        self.download_requests.fetch_add(1, Ordering::Relaxed);
        self.download_header_wait_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn add_download_checkpoint_time(&self, elapsed: std::time::Duration) {
        self.download_checkpoint_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn record_download_resume_verification(&self, ms: u64, verified_bytes: u64) {
        self.download_resume_verify_ms.store(ms, Ordering::Relaxed);
        self.download_resume_verified_bytes.store(verified_bytes, Ordering::Relaxed);
    }
    pub(crate) fn add_download_reserve_time(&self, elapsed: std::time::Duration) {
        self.download_reserve_us.fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn observe_download_first_byte(&self) {
        self.download_first_byte_us.fetch_min(self.started_at.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn add_upload_source_check_time(&self, elapsed: std::time::Duration) {
        self.upload_source_check_us.fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn record_upload_baseline_time(&self, elapsed: std::time::Duration) {
        self.upload_baseline_ms.store(elapsed.as_millis() as u64, Ordering::Relaxed);
    }
    pub(super) fn record_queue_dispatch(&self, depth: usize, wait_ms: u64) {
        self.queue_depth.store(depth as u64, Ordering::Relaxed);
        self.queue_wait_ms.store(wait_ms, Ordering::Relaxed);
    }
    pub(super) fn record_queue_persistence(&self, elapsed: std::time::Duration, persisted: bool) {
        self.queue_persist_us.store(elapsed.as_micros() as u64, Ordering::Relaxed);
        self.queue_persisted.store(if persisted { 1 } else { 2 }, Ordering::Relaxed);
    }
    pub(crate) fn add_upload_part_read_time(&self, elapsed: std::time::Duration) {
        self.upload_part_read_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn add_upload_part_auth_time(&self, elapsed: std::time::Duration) {
        self.upload_part_auth_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn add_upload_put_time(&self, elapsed: std::time::Duration) {
        self.upload_put_requests.fetch_add(1, Ordering::Relaxed);
        self.upload_put_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn add_upload_checkpoint_time(&self, elapsed: std::time::Duration) {
        self.upload_checkpoint_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
    pub(crate) fn set_upload_baseline_cache(&self, mode: u8) {
        self.upload_baseline_cache.store(mode, Ordering::Relaxed);
    }
    pub(crate) fn inc_upload_recovery_retries(&self) {
        self.upload_recovery_retries.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn add_download_body_metrics(
        &self,
        version: reqwest::Version,
        read_wait: std::time::Duration,
        write_wait: std::time::Duration,
        hash_work: std::time::Duration,
    ) {
        let flag = match version {
            reqwest::Version::HTTP_10 => 1,
            reqwest::Version::HTTP_11 => 2,
            reqwest::Version::HTTP_2 => 4,
            reqwest::Version::HTTP_3 => 8,
            _ => 16,
        };
        self.download_protocols.fetch_or(flag, Ordering::Relaxed);
        for (counter, elapsed) in [
            (&self.download_read_wait_us, read_wait),
            (&self.download_write_wait_us, write_wait),
            (&self.download_hash_work_us, hash_work),
        ] {
            counter.fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
        }
    }
    pub(crate) fn add_publish_ms(&self, ms: u64) {
        self.publish_ms.fetch_add(ms, Ordering::Relaxed);
    }
    pub(crate) fn record_aimd_downshift(&self, next_parallel: usize) {
        self.aimd_downshifts.fetch_add(1, Ordering::Relaxed);
        let next = next_parallel as u64;
        let prev = self.min_parallel.load(Ordering::Relaxed);
        if prev == 0 || next < prev {
            self.min_parallel.store(next, Ordering::Relaxed);
        }
    }
    pub(crate) fn set_strategy(&self, s: &'static str) {
        if let Ok(mut m) = self.meta.lock() {
            m.0 = s;
        }
    }
    pub(crate) fn set_stage(&self, s: &'static str) {
        if let Ok(mut m) = self.meta.lock() {
            m.1 = s;
        }
    }
    pub(crate) fn set_size(&self, n: u64) {
        self.size_bytes.store(n, Ordering::Relaxed);
    }
    pub(crate) fn set_chunk_size(&self, n: u64) {
        self.chunk_size.store(n, Ordering::Relaxed);
    }
    pub(crate) fn set_parallel(&self, n: usize) {
        self.parallel.store(n as u64, Ordering::Relaxed);
        self.peak_parallel.fetch_max(n as u64, Ordering::Relaxed);
    }
    pub(crate) fn set_resumed(&self, v: bool) {
        self.resumed.store(v, Ordering::Relaxed);
    }
    pub(crate) fn set_rapid(&self, v: bool) {
        self.rapid_upload.store(v, Ordering::Relaxed);
    }
    pub(crate) fn add_hash_ms(&self, ms: u64) {
        self.hash_ms.fetch_add(ms, Ordering::Relaxed);
    }
    pub(crate) fn inc_retry(&self) {
        self.part_retries.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn inc_link_refresh(&self) {
        self.link_refreshes.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn set_http_status(&self, status: u16) {
        self.http_status.store(status as u64, Ordering::Relaxed);
    }
    pub(crate) fn add_wire_bytes(&self, n: u64) {
        if n > 0 {
            self.transferred_bytes.fetch_add(n, Ordering::Relaxed);
        }
    }
    pub(crate) fn update_peak_bps(&self, bps: u64) {
        if bps > 0 {
            self.peak_bps.fetch_max(bps, Ordering::Relaxed);
        }
    }
    pub(crate) fn to_sample(
        &self,
        kind: &str,
        outcome: &str,
        error_code: Option<&str>,
    ) -> Value {
        let dur_ms = self.started_at.elapsed().as_millis().max(1) as u64;
        let transferred = self.transferred_bytes.load(Ordering::Relaxed);
        let size = self.size_bytes.load(Ordering::Relaxed);
        let avg_bps = if transferred > 0 {
            transferred.saturating_mul(1000) / dur_ms
        } else {
            0
        };
        let peak_bps = self.peak_bps.load(Ordering::Relaxed).max(avg_bps);
        let (strategy, stage) = self.meta.lock().map(|m| *m).unwrap_or(("unknown", "unknown"));
        let io_kind = self.io_kind.lock().ok().and_then(|g| g.clone());
        let os_errno = self.os_errno.lock().ok().and_then(|g| *g);
        let biz_code = self.upstream_biz_code.lock().ok().and_then(|g| *g);
        let http = self.http_status.load(Ordering::Relaxed);
        let init_parallel = self.parallel.load(Ordering::Relaxed);
        let min_p = self.min_parallel.load(Ordering::Relaxed);
        let download_protocol = match self.download_protocols.load(Ordering::Relaxed) {
            0 => None,
            1 => Some("http/1.0"),
            2 => Some("http/1.1"),
            4 => Some("h2"),
            8 => Some("h3"),
            16 => Some("other"),
            _ => Some("mixed"),
        };
        let requests = self.download_requests.load(Ordering::Relaxed);
        let put_requests = self.upload_put_requests.load(Ordering::Relaxed);
        let member_tier = self
            .member_tier
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "UNKNOWN".into());
        let cdn_host_class = self.cdn_host_class.lock().ok().and_then(|g| g.clone());
        let cdn_cache_status = (kind == "download").then(|| match self.cdn_cache_flags.load(Ordering::Relaxed) {
            0 => "UNREPORTED",
            1 => "HIT",
            2 => "MISS",
            4 => "BYPASS",
            _ => "MIXED",
        });
        let download_channel = self.download_channel.lock().ok().and_then(|g| *g);
        let delivery_dfi = self.delivery_dfi.lock().ok().and_then(|g| g.clone());
        let fallback_reason = self.fallback_reason.lock().ok().and_then(|g| g.clone());
        let token_ms = self.token_ms.load(Ordering::Relaxed);
        let http_412_count = self.http_412_count.load(Ordering::Relaxed);
        let fast_ramp_hit = self.fast_ramp_hit.load(Ordering::Relaxed);
        let throttle_guard_triggered = self.throttle_guard_triggered.load(Ordering::Relaxed);
        let coupon_used = self.coupon_used.load(Ordering::Relaxed);
        let coupon_ratio_milli = self.coupon_ratio_milli.load(Ordering::Relaxed);
        let diag_extra = json!({
            "memberTier": member_tier,
            "cdnHostClass": (kind == "download").then_some(cdn_host_class).flatten(),
            "cdnCacheStatus": cdn_cache_status,
            "stallRestarts": (kind == "download").then(|| self.stall_restarts.load(Ordering::Relaxed)),
            "cdnNodeSwitches": (kind == "download").then(|| self.cdn_node_switches.load(Ordering::Relaxed)),
            "downloadChannel": (kind == "download").then_some(download_channel).flatten(),
            "deliveryDfi": (kind == "download").then_some(delivery_dfi).flatten(),
            "fallbackReason": (kind == "download").then_some(fallback_reason).flatten(),
            "tokenMs": (kind == "download" && token_ms > 0).then_some(token_ms),
            "http412Count": (kind == "download").then_some(http_412_count),
            "fastRampHit": (kind == "download" && download_channel == Some("fast")).then_some(fast_ramp_hit),
            "throttleGuardTriggered": (kind == "download" && throttle_guard_triggered).then_some(true),
            "couponUsed": (kind == "download").then_some(coupon_used),
            "couponRatio": (kind == "download" && coupon_ratio_milli > 0)
                .then(|| (coupon_ratio_milli as f64) / 1000.0),
        });
        let first_byte = self.download_first_byte_us.load(Ordering::Relaxed);
        let probe_attempts = self.download_probe_attempts.load(Ordering::Relaxed);
        let resume_verify_ms = self.download_resume_verify_ms.load(Ordering::Relaxed);
        let persisted = self.queue_persisted.load(Ordering::Relaxed);
        let upload_baseline_ms = self.upload_baseline_ms.load(Ordering::Relaxed);
        let timing = json!({
            "downloadHttpVersion": download_protocol,
            "downloadReadWaitMs": download_protocol.map(|_| self.download_read_wait_us.load(Ordering::Relaxed) / 1000),
            "downloadWriteWaitMs": download_protocol.map(|_| self.download_write_wait_us.load(Ordering::Relaxed) / 1000),
            "downloadHashWorkMs": download_protocol.map(|_| self.download_hash_work_us.load(Ordering::Relaxed) / 1000),
            "downloadPeakResponses": download_protocol.map(|_| self.download_peak_responses.load(Ordering::Relaxed)),
            "downloadResponseWorkerMs": download_protocol.map(|_| self.download_response_us.load(Ordering::Relaxed) / 1000),
            "downloadRequests": (requests > 0).then_some(requests),
            "downloadHeaderWaitMs": (requests > 0).then(|| self.download_header_wait_us.load(Ordering::Relaxed) / 1000),
            "downloadProbeRetries": (probe_attempts > 0).then(|| probe_attempts - 1),
            "downloadProbeResponseMs": (probe_attempts > 0)
                .then(|| self.download_probe_response_us.load(Ordering::Relaxed) / 1000),
            "downloadCheckpointMs": download_protocol.map(|_| self.download_checkpoint_us.load(Ordering::Relaxed) / 1000),
            "downloadResumeVerifyMs": (resume_verify_ms != u64::MAX).then_some(resume_verify_ms),
            "downloadResumeVerifiedBytes": (resume_verify_ms != u64::MAX)
                .then(|| self.download_resume_verified_bytes.load(Ordering::Relaxed)),
            "downloadReserveMs": (kind == "download").then(|| self.download_reserve_us.load(Ordering::Relaxed) / 1000),
            "downloadFirstByteMs": (first_byte != u64::MAX).then_some(first_byte / 1000),
            "downloadPeakParallel": (kind == "download").then(|| self.peak_parallel.load(Ordering::Relaxed)),
            "queueDepth": self.queue_depth.load(Ordering::Relaxed),
            "queueWaitMs": self.queue_wait_ms.load(Ordering::Relaxed),
            "queuePersistMs": (persisted > 0).then(|| self.queue_persist_us.load(Ordering::Relaxed) / 1000),
            "queuePersisted": (persisted > 0).then_some(persisted == 1),
            "uploadSourceCheckMs": (kind == "upload").then(|| self.upload_source_check_us.load(Ordering::Relaxed) / 1000),
            "uploadBaselineMs": (upload_baseline_ms != u64::MAX).then_some(upload_baseline_ms),
            "uploadPartReadMs": (kind == "upload").then(|| self.upload_part_read_us.load(Ordering::Relaxed) / 1000),
            "uploadPartAuthMs": (kind == "upload").then(|| self.upload_part_auth_us.load(Ordering::Relaxed) / 1000),
            "uploadPutMs": (kind == "upload").then(|| self.upload_put_us.load(Ordering::Relaxed) / 1000),
            "uploadPutRequests": (kind == "upload").then_some(put_requests),
            "uploadCheckpointMs": (kind == "upload").then(|| self.upload_checkpoint_us.load(Ordering::Relaxed) / 1000),
            "uploadBaselineCache": (kind == "upload").then(|| self.upload_baseline_cache.load(Ordering::Relaxed)),
            "uploadRecoveryRetries": (kind == "upload").then(|| self.upload_recovery_retries.load(Ordering::Relaxed)),
        });
        let mut sample = json!({
            "ts": now() as i64,
            "kind": kind,
            "outcome": outcome,
            "sizeBytes": size,
            "transferredBytes": transferred,
            "durationMs": dur_ms,
            "linkMs": self.link_ms.load(Ordering::Relaxed),
            "probeMs": self.probe_ms.load(Ordering::Relaxed),
            "transferMs": self.transfer_ms.load(Ordering::Relaxed),
            "hashMs": self.hash_ms.load(Ordering::Relaxed),
            "publishMs": self.publish_ms.load(Ordering::Relaxed),
            "avgBps": avg_bps,
            "peakBps": peak_bps,
            "chunkSize": self.chunk_size.load(Ordering::Relaxed),
            "parallel": init_parallel,
            "minParallel": if min_p > 0 { min_p } else { init_parallel },
            "aimdDownshifts": self.aimd_downshifts.load(Ordering::Relaxed),
            "concurrency": self.concurrency,
            "strategy": strategy,
            "attempts": self.attempts,
            "partRetries": self.part_retries.load(Ordering::Relaxed),
            "linkRefreshes": self.link_refreshes.load(Ordering::Relaxed),
            "rapidUpload": self.rapid_upload.load(Ordering::Relaxed),
            "resumed": self.resumed.load(Ordering::Relaxed),
            "rateLimited": self.rate_limited,
            "errorCode": error_code,
            "bizCode": biz_code,
            "httpStatus": if (100..=599).contains(&http) { Some(http) } else { None },
            "stage": stage,
            "ioKind": io_kind,
            "osErrno": os_errno,
        });
        if let (Value::Object(sample), Value::Object(timing)) = (&mut sample, timing) {
            sample.extend(timing);
        }
        if let (Value::Object(sample), Value::Object(extra)) = (&mut sample, diag_extra) {
            sample.extend(extra);
        }
        sample
    }
}
