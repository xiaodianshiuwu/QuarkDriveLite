use crate::{session, Core, Result};
use serde_json::Value;

/// Decides whether a free-tier download is large enough to justify offering a 30s speed coupon.
pub fn worth_consuming_coupon(size_bytes: u64, member_tier: &str) -> bool {
    member_tier == "NORMAL" && size_bytes >= 50 * 1024 * 1024
}

/// Lightweight background scheduler that refreshes session cookies before critical expiry.
pub struct KeepaliveScheduler {
    last_attempt_ms: std::sync::atomic::AtomicI64,
    last_success_ms: std::sync::atomic::AtomicI64,
    last_refreshed_ms: std::sync::atomic::AtomicI64,
    last_generation: std::sync::atomic::AtomicU64,
}

impl Default for KeepaliveScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl KeepaliveScheduler {
    const NORMAL_INTERVAL_MS: i64 = 4 * 60 * 60 * 1000;
    const EXPIRY_LEAD_MS: i64 = 24 * 60 * 60 * 1000;
    const RETRY_COOLDOWN_MS: i64 = 5 * 60 * 1000;
    const UNREFRESHED_COOLDOWN_MS: i64 = 30 * 60 * 1000;

    pub fn new() -> Self {
        Self {
            last_attempt_ms: std::sync::atomic::AtomicI64::new(0),
            last_success_ms: std::sync::atomic::AtomicI64::new(0),
            last_refreshed_ms: std::sync::atomic::AtomicI64::new(0),
            last_generation: std::sync::atomic::AtomicU64::new(u64::MAX),
        }
    }

    pub fn reset_for_generation(&self, generation: u64) {
        use std::sync::atomic::Ordering;
        if self.last_generation.swap(generation, Ordering::AcqRel) != generation {
            self.last_attempt_ms.store(0, Ordering::Release);
            self.last_success_ms.store(0, Ordering::Release);
            self.last_refreshed_ms.store(0, Ordering::Release);
        }
    }

    pub fn should_run(&self, now_ms: i64, earliest_expiry_ms: Option<i64>) -> bool {
        use std::sync::atomic::Ordering;
        let last_attempt = self.last_attempt_ms.load(Ordering::Acquire);
        if last_attempt > 0 && now_ms.saturating_sub(last_attempt) < Self::RETRY_COOLDOWN_MS {
            return false;
        }
        if let Some(exp) = earliest_expiry_ms {
            if exp.saturating_sub(now_ms) <= Self::EXPIRY_LEAD_MS {
                let last_ok = self.last_success_ms.load(Ordering::Acquire);
                // Even if the server rotated a cookie (`refreshed == true`), if the
                // earliest critical expiry is still within EXPIRY_LEAD_MS, wait the
                // 30-minute cooldown instead of polling every 5 minutes indefinitely.
                if last_ok > 0 && now_ms.saturating_sub(last_ok) < Self::UNREFRESHED_COOLDOWN_MS {
                    return false;
                }
                return true;
            }
        }
        let last_ok = self.last_success_ms.load(Ordering::Acquire);
        last_ok == 0 || now_ms.saturating_sub(last_ok) >= Self::NORMAL_INTERVAL_MS
    }

    pub async fn tick(&self, core: &Core) -> Option<Result<Value>> {
        use std::sync::atomic::Ordering;
        let (generation, account_key, _, _) = core.session_snapshot();
        account_key?;
        self.reset_for_generation(generation);
        let now = session::now_ms();
        let earliest = core.earliest_critical_cookie_expiry_ms();
        if !self.should_run(now, earliest) {
            return None;
        }
        self.last_attempt_ms.store(now, Ordering::Release);
        let res = core.flush_session_keepalive().await;
        if core.session_generation() == generation {
            if let Ok(ref v) = res {
                if v["ok"] == true {
                    let done_at = session::now_ms();
                    self.last_success_ms.store(done_at, Ordering::Release);
                    if v["refreshed"] == true {
                        self.last_refreshed_ms.store(done_at, Ordering::Release);
                    }
                }
            }
        }
        Some(res)
    }
}


pub(crate) fn critical_cookie_snapshot(doc: &Value) -> Vec<(String, String, Option<i64>)> {
    let mut items: Vec<(String, String, Option<i64>)> = doc["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let name = c["name"].as_str()?;
            if !matches!(name, "__pus" | "__kp" | "__kps" | "__uid" | "__puus") {
                return None;
            }
            let val = c["value"].as_str().unwrap_or("");
            Some((name.to_owned(), val.to_owned(), c["expires"].as_i64()))
        })
        .collect();
    items.sort();
    items
}

