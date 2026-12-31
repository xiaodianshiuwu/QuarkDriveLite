mod telemetry;
mod upload_plan;
#[allow(unused_imports)]
pub(crate) use telemetry::{ActiveDownloadResponse, RunTelemetry, TransferRateLimiter};
use upload_plan::{ensure_cloud_upload_dirs, expand_upload_sources_with_options, UploadItem};
#[cfg(test)]
use upload_plan::expand_upload_sources;

pub(crate) use quark_core::Result;
use quark_core::{Core, Error};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub(crate) fn err(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, message.into())
}
pub(crate) fn io_kind_label(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    #[cfg(unix)]
    if let Some(raw) = e.raw_os_error() {
        match raw {
            libc::EXDEV => return "CrossesDevices",
            libc::ENOSPC => return "StorageFull",
            libc::EBUSY | libc::ETXTBSY => return "ResourceBusy",
            libc::ENAMETOOLONG => return "InvalidFilename",
            libc::EROFS => return "ReadOnlyFilesystem",
            _ => {}
        }
    }
    #[cfg(windows)]
    if let Some(raw) = e.raw_os_error() {
        match raw {
            17 => return "CrossesDevices",
            39 | 112 => return "StorageFull",
            32 | 33 => return "ResourceBusy",
            123 | 206 => return "InvalidFilename",
            19 => return "ReadOnlyFilesystem",
            _ => {}
        }
    }
    match e.kind() {
        ErrorKind::NotFound => "NotFound",
        ErrorKind::PermissionDenied => "PermissionDenied",
        ErrorKind::AlreadyExists => "AlreadyExists",
        ErrorKind::TimedOut => "TimedOut",
        ErrorKind::Interrupted => "Interrupted",
        ErrorKind::WriteZero => "WriteZero",
        ErrorKind::Unsupported => "Unsupported",
        ErrorKind::InvalidInput | ErrorKind::InvalidData => "InvalidInput",
        _ => "Other",
    }
}

pub(crate) fn io_err(e: std::io::Error) -> Error {
    let raw_errno = e.raw_os_error();
    let kind = io_kind_label(&e);
    let msg = match kind {
        "StorageFull" => "本地磁盘空间不足，请清理空间后重试",
        "PermissionDenied" => "本地目录无写入权限，请更换保存目录或检查权限",
        "CrossesDevices" => "跨文件系统发布失败，请检查目标目录挂载状态",
        "ResourceBusy" => "目标文件正被其他程序占用，请稍后重试",
        "InvalidFilename" => "本地路径或文件名过长/非法，请缩短保存目录层级",
        "ReadOnlyFilesystem" => "目标磁盘处于只读状态，请更换保存目录",
        _ => "本地文件访问失败，请检查目录权限和磁盘空间",
    };
    let mut out = err("LOCAL_IO", msg).with_io_kind(kind);
    if let Some(code) = raw_errno {
        out = out.with_os_errno(code);
    }
    out
}
pub(crate) fn net_err(_: reqwest::Error) -> Error {
    err("NETWORK", "网络传输失败，请检查连接后重试")
}
pub(crate) fn check(token: &CancellationToken) -> Result<()> {
    if token.is_cancelled() {
        Err(err("ABORTED", "操作已停止"))
    } else {
        Ok(())
    }
}
pub(crate) async fn cancellable<T>(
    token: &CancellationToken,
    f: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! { biased; _ = token.cancelled() => Err(err("ABORTED", "操作已停止")), result = f => result }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShareDownloadContext {
    pub pwd_id: String,
    pub stoken: String,
    pub share_fid_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passcode: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Task {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub(crate) size_known: bool,
    pub transferred: u64,
    pub status: String,
    pub attempts: u32,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdir_fid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default)]
    pub speed: u64,
    #[serde(default = "unknown_eta")]
    pub eta: i64,
    #[serde(default)]
    pub checkpoint: Value,
    #[serde(default)]
    pub account_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_uid: Option<String>,
    #[serde(default)]
    pub rate_limit_bps: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_context: Option<ShareDownloadContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_pwd_id: Option<String>,
    #[serde(default)]
    pub was_share: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// None for standard/legacy tasks. "new" can be claimed exactly once,
    /// "pending" may already have been sent. A receipt allows link renewal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) self_delivery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cloud_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) download_rel_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) download_rel_sources: Option<Vec<String>>,
    #[serde(skip)]
    pub sample: Option<(std::time::Instant, u64)>,
    #[serde(skip)]
    view_revision: u64,
    #[serde(skip)]
    persistence_warning: bool,
}
fn unknown_eta() -> i64 {
    -1
}
struct Active {
    token: CancellationToken,
    done: Arc<Notify>,
    kind: String,
    is_large_upload: bool,
    is_large_download: bool,
    tel: Arc<RunTelemetry>,
}
#[derive(Clone, Default)]
struct UploadPrepState {
    prep_id: u64,
    active: bool,
    phase: &'static str,
    done_dirs: usize,
    total_dirs: usize,
    total_files: usize,
}
struct UploadPrepGuard {
    inner: Arc<Inner>,
    prep_id: u64,
}
impl Drop for UploadPrepGuard {
    fn drop(&mut self) {
        if let Ok(mut prep) = self.inner.upload_prep.lock() {
            if prep.prep_id == self.prep_id {
                *prep = UploadPrepState::default();
            }
        }
    }
}

fn task_matches_account(t: &Task, current_key: Option<&str>, current_uid: Option<&str>) -> bool {
    let Some(cur_key) = current_key else {
        return false;
    };
    t.account_key.as_deref() == Some(cur_key)
        || (current_uid.is_some() && t.account_uid.as_deref() == current_uid)
}

struct WorkerCleanupGuard {
    manager: TransferManager,
    id: String,
    done: Arc<Notify>,
}

impl Drop for WorkerCleanupGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.manager.inner.active.lock() {
            active.remove(&self.id);
        }
        self.done.notify_waiters();
        self.manager.notify_scheduler();
    }
}
type TelemetryObserver = Arc<dyn Fn(Value) + Send + Sync>;

type DownloadRelBatchItem = (PathBuf, Vec<(String, Option<String>)>);

#[derive(Default)]
struct DownloadDirMap {
    /// parent_path_key -> (source_id -> resolved_segment)
    by_source: HashMap<String, HashMap<String, String>>,
    /// parent_path_key -> (target_collision_key -> source_id)
    by_target: HashMap<String, HashMap<String, String>>,
}

impl DownloadDirMap {
    fn normalize_parent_key(path: &Path) -> String {
        use unicode_normalization::UnicodeNormalization;
        let raw: String = path.to_string_lossy().nfc().collect();
        let trimmed = raw.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() {
            raw.to_lowercase()
        } else {
            trimmed.to_lowercase()
        }
    }

    fn make_source_id(raw: &str, dir_fid: Option<&str>) -> String {
        match dir_fid.map(str::trim).filter(|s| !s.is_empty()) {
            Some(fid) => format!("fid:{fid}\0{raw}"),
            None => format!("raw:{raw}"),
        }
    }

    fn seed_from_tasks(&mut self, tasks: &[Task]) {
        for task in tasks {
            if task.kind != "download" {
                continue;
            }
            let (Some(base), Some(sources), Some(local_dir)) = (
                task.download_rel_base.as_deref(),
                task.download_rel_sources.as_ref(),
                task.local_dir.as_deref(),
            ) else {
                continue;
            };
            let base_path = Path::new(base);
            let Ok(rel) = Path::new(local_dir).strip_prefix(base_path) else {
                continue;
            };
            let resolved_segs: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            if resolved_segs.len() != sources.len() {
                continue;
            }
            let mut parent = base_path.to_path_buf();
            for (source_id, resolved_seg) in sources.iter().zip(resolved_segs) {
                let pkey = Self::normalize_parent_key(&parent);
                let tkey = crate::protocol::dir_collision_key(&resolved_seg);
                self.by_source
                    .entry(pkey.clone())
                    .or_default()
                    .entry(source_id.clone())
                    .or_insert_with(|| resolved_seg.clone());
                self.by_target
                    .entry(pkey)
                    .or_default()
                    .entry(tkey)
                    .or_insert_with(|| source_id.clone());
                parent.push(&resolved_seg);
            }
        }
    }

    /// Resolve relative cloud directories for a batch of download items, ensuring:
    /// 1. Distinct cloud dirs whose sanitized/truncated/case-folded names collide always get
    ///    deterministic distinct local directory names.
    /// 2. The same cloud dir across pages, batches, or restarts always maps to the same local dir.
    fn resolve_batch(
        &mut self,
        items: &[DownloadRelBatchItem],
    ) -> Result<Vec<(PathBuf, Vec<String>)>> {
        let mut current_paths: Vec<PathBuf> = items.iter().map(|(base, _)| base.clone()).collect();
        let mut source_ids_per_item: Vec<Vec<String>> = items
            .iter()
            .map(|(_, segs)| {
                segs.iter()
                    .map(|(raw, fid)| Self::make_source_id(raw, fid.as_deref()))
                    .collect()
            })
            .collect();
        let max_depth = items.iter().map(|(_, segs)| segs.len()).max().unwrap_or(0);

        #[allow(clippy::needless_range_loop)]
        for depth in 0..max_depth {
            // Group item indices by normalized parent path at this depth.
            let mut by_parent: HashMap<String, Vec<usize>> = HashMap::new();
            for (idx, (_, segs)) in items.iter().enumerate() {
                if depth < segs.len() {
                    let pkey = Self::normalize_parent_key(&current_paths[idx]);
                    by_parent.entry(pkey).or_default().push(idx);
                }
            }
            for (pkey, indices) in by_parent {
                // Deduplicate distinct source_ids at this (parent, depth) in deterministic order.
                let mut unique_sources: std::collections::BTreeMap<String, String> =
                    std::collections::BTreeMap::new();
                for &idx in &indices {
                    let sid = &source_ids_per_item[idx][depth];
                    let raw = &items[idx].1[depth].0;
                    unique_sources.entry(sid.clone()).or_insert_with(|| raw.clone());
                }
                let mut group_counts: HashMap<String, usize> = HashMap::new();
                let mut exact_counts: HashMap<String, usize> = HashMap::new();
                let mut exact_reserved: HashSet<String> = HashSet::new();
                for raw in unique_sources.values() {
                    let def = crate::protocol::safe_dir_segment(raw);
                    let dkey = crate::protocol::dir_collision_key(&def);
                    *group_counts.entry(dkey.clone()).or_insert(0) += 1;
                    if raw == &def {
                        *exact_counts.entry(dkey.clone()).or_insert(0) += 1;
                        exact_reserved.insert(dkey);
                    }
                }

                let mut chosen_for_source: HashMap<String, String> = HashMap::new();
                for (sid, raw) in &unique_sources {
                    if let Some(existing) = self
                        .by_source
                        .get(&pkey)
                        .and_then(|m| m.get(sid))
                        .cloned()
                    {
                        chosen_for_source.insert(sid.clone(), existing);
                        continue;
                    }
                    let def = crate::protocol::safe_dir_segment(raw);
                    let dkey = crate::protocol::dir_collision_key(&def);
                    let target_taken_by_other = self
                        .by_target
                        .get(&pkey)
                        .and_then(|m| m.get(&dkey))
                        .is_some_and(|owner| owner != sid);
                    let batch_collides = group_counts.get(&dkey).copied().unwrap_or(0) > 1;
                    let is_exact = raw == &def;
                    let single_exact_in_batch = exact_counts.get(&dkey).copied().unwrap_or(0) == 1;
                    let multi_exact_in_batch = exact_counts.get(&dkey).copied().unwrap_or(0) > 1;
                    // Keep clean default name if:
                    // - unclaimed in by_target, AND
                    // - either no collision in this batch, OR this is the unique unmodified sibling,
                    //   OR multiple unmodified siblings collide (e.g. "Docs" vs "docs") and this is
                    //   the first in deterministic BTreeMap order (target_taken_by_other is false).
                    let can_keep_default = !target_taken_by_other
                        && (!batch_collides
                            || (is_exact && (single_exact_in_batch || multi_exact_in_batch)));
                    let chosen = if can_keep_default {
                        def
                    } else {
                        let mut attempt = 0usize;
                        loop {
                            let cand = crate::protocol::disambiguate_dir_segment(raw, sid, attempt);
                            let ckey = crate::protocol::dir_collision_key(&cand);
                            let taken = self
                                .by_target
                                .get(&pkey)
                                .and_then(|m| m.get(&ckey))
                                .is_some_and(|owner| owner != sid);
                            let hits_other_exact =
                                exact_reserved.contains(&ckey) && !(is_exact && ckey == dkey);
                            if !taken && !hits_other_exact {
                                break cand;
                            }
                            attempt += 1;
                        }
                    };
                    let chosen_key = crate::protocol::dir_collision_key(&chosen);
                    self.by_source
                        .entry(pkey.clone())
                        .or_default()
                        .insert(sid.clone(), chosen.clone());
                    self.by_target
                        .entry(pkey.clone())
                        .or_default()
                        .insert(chosen_key, sid.clone());
                    chosen_for_source.insert(sid.clone(), chosen);
                }

                for idx in indices {
                    let sid = &source_ids_per_item[idx][depth];
                    let seg = chosen_for_source
                        .get(sid)
                        .expect("resolved segment for source");
                    current_paths[idx].push(seg);
                    if !current_paths[idx].starts_with(&items[idx].0) {
                        return Err(err("INVALID_ARG", "下载子目录路径无效"));
                    }
                }
            }
        }

        // Trim empty source_ids lists cleanly.
        for sids in &mut source_ids_per_item {
            sids.shrink_to_fit();
        }
        Ok(current_paths
            .into_iter()
            .zip(source_ids_per_item)
            .collect())
    }
}

pub(crate) struct Inner {
    pub core: Core,
    tasks: Mutex<Vec<Task>>,
    active: Mutex<HashMap<String, Active>>,
    controls: AsyncMutex<()>,
    disk: Mutex<()>,
    path: PathBuf,
    checkpoint_dir: PathBuf,
    persist_seq: AtomicU64,
    persisted_seq: AtomicU64,
    pending_sidecar_cleanups: Mutex<Vec<(u64, String)>>,
    fresh_upload_dirs: Mutex<HashMap<(u64, String), HashSet<String>>>,
    download_dir_map: Mutex<DownloadDirMap>,
    next_prep_id: AtomicU64,
    upload_prep: Mutex<UploadPrepState>,
    started: AtomicBool,
    flusher_started: AtomicBool,
    wake: Arc<Notify>,
    flush_notify: Arc<Notify>,
    changed: Arc<Notify>,
    revision: AtomicU64,
    reset_revision: AtomicU64,
    last_progress_notify: AtomicU64,
    observer: Mutex<Option<TelemetryObserver>>,
    #[allow(dead_code)]
    pub(crate) engine: crate::engine::EngineState,
}
#[derive(Clone)]
pub struct TransferManager {
    pub(crate) inner: Arc<Inner>,
    expected_generation: Option<u64>,
}

pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    use std::io::{BufWriter, Write};
    let parent = path
        .parent()
        .ok_or_else(|| err("INVALID_ARG", "无效的存储目录"))?;
    std::fs::create_dir_all(parent).map_err(io_err)?;
    let temporary = parent.join(format!(".qk-{}.tmp", Uuid::new_v4()));
    let write = (|| {
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut writer = BufWriter::with_capacity(64 * 1024, opts.open(&temporary).map_err(io_err)?);
            serde_json::to_writer(&mut writer, value).map_err(|error| {
                error.io_error_kind().map_or_else(
                    || err("LOCAL_IO", "任务进度序列化失败"),
                    |kind| io_err(std::io::Error::new(kind, error.to_string())),
                )
            })?;
            writer.flush().map_err(io_err)?;
            writer.get_ref().sync_all().map_err(io_err)?;
            // The writer and file must close before the Windows rename.
        }
        let mut last_err = None;
        for attempt in 0..5u64 {
            match std::fs::rename(&temporary, path) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    #[cfg(windows)]
                    let retryable = e.kind() == std::io::ErrorKind::PermissionDenied
                        || matches!(e.raw_os_error(), Some(5 | 32));
                    #[cfg(not(windows))]
                    let retryable = false;
                    if retryable && attempt < 4 {
                        last_err = Some(e);
                        std::thread::sleep(std::time::Duration::from_millis(15 * (attempt + 1)));
                        continue;
                    }
                    last_err = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = last_err {
            return Err(io_err(e));
        }
        #[cfg(unix)]
        if let Err(e) = std::fs::File::open(parent).and_then(|d| d.sync_all()) {
            let ignorable = matches!(
                e.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
            ) || matches!(e.raw_os_error(), Some(1 | 9 | 22 | 45 | 95 | 102));
            if !ignorable {
                return Err(io_err(e));
            }
        }
        Ok(())
    })();
    if write.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    write
}

const MAX_UPLOAD_DIR_DEPTH: usize = 64;
const CLOUD_DIR_PREP_CONCURRENCY: usize = 6;
const SMALL_UPLOAD_CONCURRENCY_THRESHOLD_BYTES: u64 = 256 * 1024;
pub(crate) const SMALL_DOWNLOAD_CONCURRENCY_THRESHOLD_BYTES: u64 = 2 * 1024 * 1024;

fn small_upload_concurrency_limit(base_limit: usize) -> usize {
    if base_limit >= 2 {
        base_limit.max(base_limit.saturating_mul(3).min(16))
    } else {
        1
    }
}

fn small_download_concurrency_limit(base_limit: usize) -> usize {
    if base_limit >= 2 {
        base_limit.max(base_limit.saturating_mul(3).min(8))
    } else {
        1
    }
}

fn flush_coalesce_delay_ms(task_count: usize) -> u64 {
    if task_count >= 20_000 {
        4_000
    } else if task_count >= 5_000 {
        2_000
    } else if task_count >= 1_000 {
        800
    } else {
        300
    }
}

fn safe_sidecar_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Strip heavy multipart/baseline state once an upload completes while keeping
/// the stamp fields needed by `attributable_upload()`.
fn compact_completed_checkpoint(kind: &str, checkpoint: &Value) -> Value {
    if kind != "upload" {
        return json!({});
    }
    let Some(obj) = checkpoint.as_object() else {
        return json!({});
    };
    let mut compact = serde_json::Map::new();
    for key in ["size", "modified", "identity"] {
        if let Some(val) = obj.get(key) {
            if !val.is_null() {
                compact.insert(key.to_owned(), val.clone());
            }
        }
    }
    Value::Object(compact)
}

fn compute_transfer_summary(tasks: &[Task]) -> Value {
    let (mut running, mut pending, mut paused, mut failed, mut finished) =
        (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
    let (mut down_speed, mut up_speed) = (0_u64, 0_u64);
    for t in tasks {
        match t.status.as_str() {
            "running" => {
                running += 1;
                if t.speed > 0 {
                    if t.kind == "upload" {
                        up_speed = up_speed.saturating_add(t.speed);
                    } else {
                        down_speed = down_speed.saturating_add(t.speed);
                    }
                }
            }
            "pending" => pending += 1,
            "paused" => paused += 1,
            "error" => failed += 1,
            "done" | "canceled" => finished += 1,
            _ => {}
        }
    }
    json!({
        "total": tasks.len(),
        "active": running + pending,
        "running": running,
        "pending": pending,
        "paused": paused,
        "failed": failed,
        "finished": finished,
        "downSpeed": down_speed,
        "upSpeed": up_speed,
    })
}

fn resolve_profile_relative_path(profile_dir: &Path, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if !p.is_absolute() {
        return Some(profile_dir.join(p).to_string_lossy().into_owned());
    }
    None
}

fn find_migrated_profile_download_subpath(profile_dir: &Path, old_path: &Path) -> Option<PathBuf> {
    if old_path.starts_with(profile_dir) || old_path.exists() {
        return None;
    }
    let comps: Vec<_> = old_path.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        if let std::path::Component::Normal(name) = comp {
            if name.to_string_lossy().eq_ignore_ascii_case("downloads") {
                let mut candidate = profile_dir.to_path_buf();
                for tail in &comps[idx..] {
                    candidate.push(tail.as_os_str());
                }
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// X06: Gracefully resolve profile-relative or migrated download/checkpoint/temp paths when
/// opening `TransferManager` after a profile directory migration. Never modifies existing
/// external user paths or upload source paths.
fn reconcile_migrated_task_paths(
    profile_dir: &Path,
    t: &mut Task,
    checkpoint_dir: &Path,
    had_sidecar: bool,
) -> bool {
    if t.kind != "download" {
        return false;
    }
    let mut changed = false;
    let mut cp_changed = false;

    // 1. Resolve any profile-relative paths against the active `profile_dir`.
    if let Some(ld) = t.local_dir.as_deref() {
        if let Some(resolved) = resolve_profile_relative_path(profile_dir, ld) {
            t.local_dir = Some(resolved);
            changed = true;
        }
    }
    if let Some(lp) = t.local_path.as_deref() {
        if let Some(resolved) = resolve_profile_relative_path(profile_dir, lp) {
            t.local_path = Some(resolved);
            changed = true;
        }
    }
    if let Some(rb) = t.download_rel_base.as_deref() {
        if let Some(resolved) = resolve_profile_relative_path(profile_dir, rb) {
            t.download_rel_base = Some(resolved);
            changed = true;
        }
    }
    if let Some(obj) = t.checkpoint.as_object_mut() {
        for key in ["target", "temp", "publish_target"] {
            if let Some(val) = obj.get(key).and_then(Value::as_str).map(str::to_owned) {
                if let Some(resolved) = resolve_profile_relative_path(profile_dir, &val) {
                    obj.insert(key.into(), json!(resolved));
                    changed = true;
                    cp_changed = true;
                }
            }
        }
    }

    // 2. Relocate missing download paths whose migrated copy exists under `profile_dir/downloads/...`.
    if let Some(lp) = t.local_path.as_deref() {
        let lp_path = Path::new(lp);
        if let Some(migrated) = find_migrated_profile_download_subpath(profile_dir, lp_path) {
            let valid = migrated
                .metadata()
                .map(|m| m.is_file() && (t.status != "done" || !t.size_known || m.len() == t.size))
                .unwrap_or(false);
            if valid {
                if let Some(parent) = migrated.parent() {
                    t.local_dir = Some(parent.to_string_lossy().into_owned());
                }
                t.local_path = Some(migrated.to_string_lossy().into_owned());
                changed = true;
            }
        }
    }
    if let Some(ld) = t.local_dir.as_deref() {
        if let Some(migrated) = find_migrated_profile_download_subpath(profile_dir, Path::new(ld)) {
            if migrated.is_dir() {
                t.local_dir = Some(migrated.to_string_lossy().into_owned());
                changed = true;
            }
        }
    }
    if let Some(rb) = t.download_rel_base.as_deref() {
        if let Some(migrated) = find_migrated_profile_download_subpath(profile_dir, Path::new(rb)) {
            if migrated.is_dir() {
                t.download_rel_base = Some(migrated.to_string_lossy().into_owned());
                changed = true;
            }
        }
    }

    // 3. Reconcile checkpoint `target` / `temp` / `publish_target` against migrated temp files
    //    and `t.local_dir` so sidecar checkpoints remain owned (`validate_owned`) across migration.
    let old_temp = t
        .checkpoint
        .get("temp")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref temp_str) = old_temp {
        if let Some(migrated_temp) =
            find_migrated_profile_download_subpath(profile_dir, Path::new(temp_str))
        {
            if migrated_temp.is_file() {
                if let Some(parent) = migrated_temp.parent() {
                    let parent_str = parent.to_string_lossy().into_owned();
                    if t.local_dir.as_deref() != Some(parent_str.as_str()) {
                        t.local_dir = Some(parent_str);
                        changed = true;
                    }
                }
            }
        }
    }
    if let Some(dir_str) = t.local_dir.clone() {
        let dir_path = Path::new(&dir_str);
        if let Some(obj) = t.checkpoint.as_object_mut() {
            let old_target = obj
                .get("target")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(old_target_str) = old_target {
                let old_target_path = Path::new(&old_target_str);
                if old_target_path.parent() != Some(dir_path) {
                    if let Some(fname) = old_target_path.file_name() {
                        let new_target = dir_path.join(fname);
                        let new_temp = format!(
                            "{}.{}.qkdownloading",
                            new_target.to_string_lossy(),
                            t.id
                        );
                        let old_missing = !old_target_path.exists()
                            && old_temp
                                .as_deref()
                                .is_none_or(|p| !Path::new(p).exists());
                        let new_exists =
                            Path::new(&new_temp).exists() || new_target.exists();
                        if old_missing || new_exists || dir_path.starts_with(profile_dir) {
                            obj.insert(
                                "target".into(),
                                json!(new_target.to_string_lossy().into_owned()),
                            );
                            obj.insert("temp".into(), json!(new_temp));
                            if let Some(pub_target) = obj
                                .get("publish_target")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                            {
                                if let Some(pfname) = Path::new(&pub_target).file_name() {
                                    obj.insert(
                                        "publish_target".into(),
                                        json!(dir_path.join(pfname).to_string_lossy().into_owned()),
                                    );
                                }
                            }
                            changed = true;
                            cp_changed = true;
                        }
                    }
                }
            }
        }
    }

    if cp_changed && had_sidecar && safe_sidecar_id(&t.id) {
        let sidecar = checkpoint_dir.join(format!("{}.json", t.id));
        let _ = atomic_json(&sidecar, &t.checkpoint);
    }
    changed
}

impl TransferManager {
    pub fn open(core: Core) -> Result<Self> {
        let profile_dir = core.profile_dir().to_path_buf();
        let path = profile_dir.join("transfer-tasks.json");
        let checkpoint_dir = profile_dir.join("transfer-checkpoints");
        let (mut tasks, mut changed): (Vec<Task>, bool) = match std::fs::read(&path) {
            Ok(bytes) => (serde_json::from_slice(&bytes)
                .map_err(|_| err("LOCAL_IO", "任务记录损坏，原文件已保留"))?, false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), true),
            Err(e) => return Err(io_err(e)),
        };
        let current_key = core.account_key();
        let current_uid = core.account_user_id();
        let open_ts = now();
        let mut resumable_ids = HashSet::new();
        for t in &mut tasks {
            if t.share_context.is_some() && !t.was_share {
                t.was_share = true;
                changed = true;
            }
            if t.share_pwd_id.is_none() {
                if let Some(sc) = t.share_context.as_ref() {
                    t.share_pwd_id = Some(sc.pwd_id.clone());
                    changed = true;
                }
            }
            if t.kind == "download" && t.status != "done" && t.size == 0 && t.size_known {
                t.size_known = false;
                changed = true;
            }
            if t.share_context.is_some() {
                let stale_or_other_account = open_ts.saturating_sub(t.updated_at) > 86_400_000
                    || !task_matches_account(t, current_key.as_deref(), current_uid.as_deref());
                if matches!(t.status.as_str(), "done" | "canceled") || stale_or_other_account {
                    t.share_context = None;
                    changed = true;
                }
            }
            let mut had_sidecar = false;
            if !matches!(t.status.as_str(), "done" | "canceled") && safe_sidecar_id(&t.id) {
                let sidecar = checkpoint_dir.join(format!("{}.json", t.id));
                if let Ok(bytes) = std::fs::read(&sidecar) {
                    if let Ok(cp) = serde_json::from_slice::<Value>(&bytes) {
                        if !cp.is_null() {
                            t.checkpoint = cp;
                            had_sidecar = true;
                        }
                    }
                }
                resumable_ids.insert(t.id.clone());
            }
            if reconcile_migrated_task_paths(&profile_dir, t, &checkpoint_dir, had_sidecar) {
                changed = true;
            }
            if t.status == "running" || t.status == "pending" {
                t.status = "paused".into();
                t.error = Some("应用曾中断，可继续任务".into());
                changed = true;
            }
            // Sent rates are ephemeral. Keep a valid saved queue on disk as-is
            // when only the in-memory display needs clearing.
            t.speed = 0;
            t.eta = -1;
        }
        let mut download_dir_map = DownloadDirMap::default();
        download_dir_map.seed_from_tasks(&tasks);
        if let Ok(entries) = std::fs::read_dir(&checkpoint_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("json") {
                    let keep = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|stem| resumable_ids.contains(stem));
                    if !keep {
                        let _ = std::fs::remove_file(p);
                    }
                }
            }
        }
        let engine = crate::engine::EngineState::new(&core)?;
        let initial_seq = u64::from(changed);
        let result = Self {
            expected_generation: None,
            inner: Arc::new(Inner {
                core,
                tasks: Mutex::new(tasks),
                active: Mutex::new(HashMap::new()),
                controls: AsyncMutex::new(()),
                disk: Mutex::new(()),
                path,
                checkpoint_dir,
                persist_seq: AtomicU64::new(initial_seq),
                persisted_seq: AtomicU64::new(0),
                pending_sidecar_cleanups: Mutex::new(Vec::new()),
                fresh_upload_dirs: Mutex::new(HashMap::new()),
                download_dir_map: Mutex::new(download_dir_map),
                next_prep_id: AtomicU64::new(0),
                upload_prep: Mutex::new(UploadPrepState::default()),
                started: AtomicBool::new(false),
                flusher_started: AtomicBool::new(false),
                wake: Arc::new(Notify::new()),
                flush_notify: Arc::new(Notify::new()),
                changed: Arc::new(Notify::new()),
                revision: AtomicU64::new(1),
                reset_revision: AtomicU64::new(1),
                last_progress_notify: AtomicU64::new(0),
                observer: Mutex::new(None),
                engine,
            }),
        };
        if changed {
            result.persist()?;
        }
        Ok(result)
    }
    fn mark_dirty(&self) -> u64 {
        self.inner.persist_seq.fetch_add(1, Ordering::AcqRel) + 1
    }
    fn mark_persisted(&self, seq: u64) {
        self.inner.persisted_seq.fetch_max(seq, Ordering::Release);
    }
    fn checkpoint_sidecar_path(&self, id: &str) -> Option<PathBuf> {
        safe_sidecar_id(id).then(|| self.inner.checkpoint_dir.join(format!("{id}.json")))
    }
    fn write_checkpoint_sidecar(&self, id: &str, checkpoint: &Value) -> Result<()> {
        if checkpoint.is_null()
            || checkpoint
                .as_object()
                .is_some_and(serde_json::Map::is_empty)
        {
            self.remove_checkpoint_sidecar(id);
            return Ok(());
        }
        let Some(path) = self.checkpoint_sidecar_path(id) else {
            return Ok(());
        };
        atomic_json(&path, checkpoint)
    }
    pub(crate) fn remove_checkpoint_sidecar(&self, id: &str) {
        if let Some(path) = self.checkpoint_sidecar_path(id) {
            let _ = std::fs::remove_file(path);
        }
    }
    pub(crate) fn register_fresh_upload_dirs(&self, generation: u64, dirs: &HashSet<String>) {
        if dirs.is_empty() {
            return;
        }
        if let Ok(mut map) = self.inner.fresh_upload_dirs.lock() {
            map.retain(|(gen, _), _| *gen == generation);
            for fid in dirs {
                map.entry((generation, fid.clone())).or_default();
            }
        }
    }
    #[allow(dead_code)]
    pub(crate) fn claim_fresh_upload_baseline(
        &self,
        generation: u64,
        parent: &str,
        normalized_name: &str,
    ) -> bool {
        let Ok(mut map) = self.inner.fresh_upload_dirs.lock() else {
            return false;
        };
        let Some(claimed) = map.get_mut(&(generation, parent.to_owned())) else {
            return false;
        };
        claimed.insert(normalized_name.to_owned())
    }
    fn begin_upload_prep(&self) -> UploadPrepGuard {
        let prep_id = self.inner.next_prep_id.fetch_add(1, Ordering::AcqRel) + 1;
        UploadPrepGuard {
            inner: self.inner.clone(),
            prep_id,
        }
    }
    fn set_upload_prep(
        &self,
        prep_id: u64,
        active: bool,
        phase: &'static str,
        done_dirs: usize,
        total_dirs: usize,
        total_files: usize,
    ) {
        if let Ok(mut prep) = self.inner.upload_prep.lock() {
            if prep.prep_id <= prep_id {
                *prep = UploadPrepState {
                    prep_id,
                    active,
                    phase,
                    done_dirs,
                    total_dirs,
                    total_files,
                };
            }
        }
    }
    pub fn mark_active_downloads_coupon(&self, task_id: Option<&str>, ratio: f64) {
        if !ratio.is_finite() || ratio <= 0.0 {
            return;
        }
        let active = self.inner.active.lock().unwrap();
        for (id, worker) in active.iter() {
            if worker.kind == "download" && task_id.is_none_or(|tid| tid == id) {
                worker.tel.set_coupon_used(true, Some(ratio));
            }
        }
    }
    pub(crate) fn task_belongs_to_current_account(&self, task: &Task) -> bool {
        let key = self.inner.core.account_key();
        let uid = self.inner.core.account_user_id();
        task_matches_account(task, key.as_deref(), uid.as_deref())
    }
    pub fn engine_kind(&self) -> &'static str {
        crate::engine::ENGINE_KIND
    }
    pub fn set_observer(&self, observer: Arc<dyn Fn(Value) + Send + Sync>) {
        if let Ok(mut guard) = self.inner.observer.lock() {
            *guard = Some(observer);
        }
    }
    pub(crate) fn active_large_download_count(&self) -> usize {
        self.inner
            .active
            .lock()
            .unwrap()
            .values()
            .filter(|a| a.kind == "download" && a.is_large_download)
            .count()
            .max(1)
    }
    pub(crate) fn set_capped_large_download(&self, task_id: &str, capped: bool) {
        self.inner.engine.set_capped_large_download(task_id, capped);
    }
    #[allow(dead_code)]
    pub(crate) fn small_regular_download_fids(&self, exclude_fid: &str, limit: usize) -> Vec<String> {
        if limit == 0 {
            return Vec::new();
        }
        let account = self.inner.core.account_key();
        let account_uid = self.inner.core.account_user_id();
        let tasks = self.inner.tasks.lock().unwrap();
        let mut seen = HashSet::with_capacity(limit + 1);
        seen.insert(exclude_fid.to_owned());
        let mut out = Vec::with_capacity(limit);
        let is_eligible = |t: &Task| {
            t.kind == "download"
                && t.share_context.is_none()
                && task_matches_account(t, account.as_deref(), account_uid.as_deref())
                && t.size_known
                && t.size > 0
                && t.size <= SMALL_DOWNLOAD_CONCURRENCY_THRESHOLD_BYTES
                && t.checkpoint.as_object().is_none_or(|m| m.is_empty())
        };
        // Prioritize already-dispatched peers waiting on the batch lock, then pending head items.
        for status_target in ["running", "pending"] {
            for t in tasks.iter().filter(|t| t.status == status_target && is_eligible(t)) {
                if let Some(fid) = t.fid.as_deref().filter(|s| !s.is_empty()) {
                    if seen.insert(fid.to_owned()) {
                        out.push(fid.to_owned());
                        if out.len() >= limit {
                            return out;
                        }
                    }
                }
            }
        }
        out
    }
    pub(crate) fn emit_telemetry(&self, sample: Value) {
        let cb = self.inner.observer.lock().ok().and_then(|g| g.clone());
        if let Some(cb) = cb {
            cb(sample);
        }
    }
    pub(crate) fn is_local_path_reserved(
        &self,
        exclude_id: &str,
        normalized_key: &str,
        key_fn: impl Fn(&str) -> String,
    ) -> bool {
        self.inner
            .tasks
            .lock()
            .unwrap()
            .iter()
            .any(|t| {
                t.id != exclude_id
                    && t.local_path
                        .as_deref()
                        .is_some_and(|p| key_fn(p) == normalized_key)
            })
    }
    fn has_pending_or_active_work(&self) -> bool {
        let active_any = !self.inner.active.lock().unwrap().is_empty();
        if active_any {
            return true;
        }
        self.inner
            .tasks
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.status == "pending")
    }
    fn drain_flushed_sidecars(&self) {
        let flushed_seq = self.inner.persisted_seq.load(Ordering::Acquire);
        let to_clean = {
            let mut pending = self.inner.pending_sidecar_cleanups.lock().unwrap();
            if pending.is_empty() {
                return;
            }
            let mut ready = Vec::new();
            let mut keep = Vec::new();
            for (seq, id) in pending.drain(..) {
                if seq <= flushed_seq {
                    ready.push(id);
                } else {
                    keep.push((seq, id));
                }
            }
            *pending = keep;
            ready
        };
        for id in to_clean {
            self.remove_checkpoint_sidecar(&id);
        }
    }
    fn flush_dirty_sync(&self) -> Result<()> {
        self.persist_group(false)?;
        self.drain_flushed_sidecars();
        Ok(())
    }
    pub async fn flush_pending(&self) -> Result<()> {
        let mgr = self.clone();
        tokio::task::spawn_blocking(move || mgr.flush_dirty_sync())
            .await
            .map_err(|_| err("LOCAL_IO", "无法刷盘任务队列"))?
    }
    fn start_flusher(&self) {
        if self.inner.flusher_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let notify = inner.flush_notify.clone();
                let notified = notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if inner.persist_seq.load(Ordering::Acquire)
                    <= inner.persisted_seq.load(Ordering::Acquire)
                {
                    drop(inner);
                    notified.await;
                    continue;
                }
                let manager = Self {
                    inner,
                    expected_generation: None,
                };
                if manager.has_pending_or_active_work() {
                    let task_count = manager.inner.tasks.lock().unwrap().len();
                    tokio::time::sleep(std::time::Duration::from_millis(flush_coalesce_delay_ms(
                        task_count,
                    )))
                    .await;
                }
                let flush_mgr = manager.clone();
                if !matches!(
                    tokio::task::spawn_blocking(move || flush_mgr.flush_dirty_sync()).await,
                    Ok(Ok(()))
                ) {
                    // A full or read-only disk leaves the queue dirty. Retry without
                    // spinning on an atomic rename that cannot yet succeed.
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        });
    }
    #[cfg(test)]
    pub(crate) fn disable_scheduler_for_test(&self) {
        self.inner.started.store(true, Ordering::SeqCst);
    }
    fn start_scheduler(&self) {
        self.start_flusher();
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            let mut wait_first = true;
            loop {
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let wake = inner.wake.clone();
                let notified = wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if wait_first {
                    wait_first = false;
                    drop(inner);
                    notified.await;
                    continue;
                }
                let manager = Self {
                    inner,
                    expected_generation: None,
                };
                manager.pump();
                drop(manager);
                notified.await;
            }
        });
    }
    pub fn notify_scheduler(&self) {
        self.inner.wake.notify_one();
    }
    pub fn notify_change(&self) {
        {
            let _tasks = self.inner.tasks.lock().unwrap();
            self.reset_view();
        }
        self.inner.changed.notify_waiters();
    }
    // Called with the tasks mutex held, so a revision and its contents are read together.
    fn next_revision(&self) -> u64 {
        self.inner.revision.fetch_add(1, Ordering::AcqRel) + 1
    }
    fn reset_view(&self) {
        self.inner.reset_revision.store(self.next_revision(), Ordering::Release);
    }
    pub fn revision(&self) -> u64 {
        self.inner.revision.load(Ordering::Acquire)
    }
    pub async fn wait_change(&self, seen: u64) -> u64 {
        loop {
            let notified = self.inner.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let current = self.revision();
            if current != seen {
                return current;
            }
            notified.await;
        }
    }
    pub(crate) fn bound_generation(&self) -> Result<u64> {
        let generation = self
            .expected_generation
            .unwrap_or_else(|| self.inner.core.session_generation());
        self.inner.core.ensure_session(generation)?;
        Ok(generation)
    }
    pub(crate) fn check_session(&self) -> Result<()> {
        self.bound_generation().map(|_| ())
    }
    pub fn snapshot(&self) -> Value {
        let key = self.inner.core.account_key();
        let uid = self.inner.core.account_user_id();
        let tasks = self.inner.tasks.lock().unwrap();
        Value::Array(
            tasks
                .iter()
                .map(|t| public_task(t, task_matches_account(t, key.as_deref(), uid.as_deref())))
                .collect(),
        )
    }

    pub fn snapshot_since(&self, after: Option<u64>) -> Value {
        let key = self.inner.core.account_key();
        let uid = self.inner.core.account_user_id();
        let tasks = self.inner.tasks.lock().unwrap();
        let revision = self.revision();
        if after == Some(revision) {
            return json!({ "revision": revision });
        }
        let summary = compute_transfer_summary(&tasks);
        let reset = self.inner.reset_revision.load(Ordering::Acquire);
        let full = after.is_none_or(|after| after < reset || after > revision);
        let tasks: Vec<_> = tasks
            .iter()
            .filter(|task| full || task.view_revision > after.unwrap_or_default())
            .map(|t| public_task(t, task_matches_account(t, key.as_deref(), uid.as_deref())))
            .collect();
        json!({ "revision": revision, "full": full, "summary": summary, "tasks": tasks })
    }

    pub fn activity(&self) -> Value {
        let tasks = self.inner.tasks.lock().unwrap();
        let (mut running, mut pending, mut done) = (0_u64, 0_u64, 0_u64);
        let (mut total, mut transferred, mut down, mut up) = (0_u64, 0_u64, 0_u64, 0_u64);
        for task in tasks.iter() {
            match task.status.as_str() {
                "running" => {
                    running += 1;
                    if task.kind == "upload" {
                        up = up.saturating_add(task.speed);
                    } else {
                        down = down.saturating_add(task.speed);
                    }
                }
                "pending" => pending += 1,
                "done" => {
                    done += 1;
                    continue;
                }
                _ => continue,
            }
            total = total.saturating_add(task.size);
            transferred = transferred.saturating_add(task.transferred);
        }
        drop(tasks);
        let prep = self
            .inner
            .upload_prep
            .lock()
            .map(|p| p.clone())
            .unwrap_or_default();
        json!({
            "running": running,
            "pending": pending,
            "done": done,
            "total": total,
            "transferred": transferred,
            "downloadSpeed": down,
            "uploadSpeed": up,
            "uploadPrep": {
                "active": prep.active,
                "phase": prep.phase,
                "doneDirs": prep.done_dirs,
                "totalDirs": prep.total_dirs,
                "totalFiles": prep.total_files,
            }
        })
    }

    /// Single-task snapshots avoid serializing the entire GUI queue for every backup poll.
    pub fn task_status(&self, id: &str) -> Result<Value> {
        let t = self.task(id)?;
        let account_match = self.task_belongs_to_current_account(&t);
        Ok(public_task(&t, account_match))
    }
    pub fn completed_download_path(&self, id: &str) -> Result<PathBuf> {
        let task = self.task(id)?;
        if !self.task_belongs_to_current_account(&task)
            || task.kind != "download"
            || task.status != "done"
        {
            return Err(err("NOT_FOUND", "下载文件不可用"));
        }
        task.local_path.map(PathBuf::from).ok_or_else(|| err("NOT_FOUND", "下载文件不可用"))
    }
    /// All local upload source paths still referenced by tasks in the queue (W02 GC guard).
    pub fn referenced_upload_paths(&self) -> HashSet<PathBuf> {
        let tasks = self.inner.tasks.lock().unwrap();
        tasks
            .iter()
            // Completed Web uploads no longer need the staged source. Retain
            // paused, failed and canceled tasks because they support retry.
            .filter(|t| t.kind == "upload" && t.status != "done")
            .filter_map(|t| t.local_path.as_deref())
            .map(PathBuf::from)
            .collect()
    }
    pub fn resumable_upload(&self, path: &str, parent: &str) -> Option<String> {
        let account = self.inner.core.account_key();
        let account_uid = self.inner.core.account_user_id();
        let current = current_file_stamp(path);
        let (found, stale_ids) = {
            let _disk = self.inner.disk.lock().unwrap();
            let active = self.inner.active.lock().unwrap();
            let mut tasks = self.inner.tasks.lock().unwrap();
            let mut found = None;
            let mut stale_ids = Vec::new();
            for t in tasks.iter() {
                if !(t.kind == "upload"
                    && t.local_path.as_deref() == Some(path)
                    && t.pdir_fid.as_deref() == Some(parent)
                    && task_matches_account(t, account.as_deref(), account_uid.as_deref())
                    && matches!(t.status.as_str(), "paused" | "error"))
                {
                    continue;
                }
                if is_upload_checkpoint_fresh(t, current.as_ref()) {
                    if found.is_none() {
                        found = Some(t.id.clone());
                    }
                } else if !active.contains_key(&t.id) {
                    stale_ids.push(t.id.clone());
                }
            }
            if !stale_ids.is_empty() {
                let candidate: Vec<Task> = tasks
                    .iter()
                    .filter(|t| !stale_ids.contains(&t.id))
                    .cloned()
                    .collect();
                let seq = self.mark_dirty();
                if atomic_json(&self.inner.path, &candidate).is_ok() {
                    *tasks = candidate;
                    self.mark_persisted(seq);
                    self.reset_view();
                } else {
                    stale_ids.clear();
                }
            }
            (found, stale_ids)
        };
        if !stale_ids.is_empty() {
            for id in &stale_ids {
                self.remove_checkpoint_sidecar(id);
            }
            self.inner.changed.notify_waiters();
        }
        found
    }
    pub fn attributable_upload(&self, path: &str, parent: &str, fid: &str) -> Option<String> {
        let (size, modified, identity) = current_file_stamp(path)?;
        let account = self.inner.core.account_key();
        let account_uid = self.inner.core.account_user_id();
        self.inner
            .tasks
            .lock()
            .unwrap()
            .iter()
            .find(|t| {
                t.kind == "upload"
                    && t.local_path.as_deref() == Some(path)
                    && t.pdir_fid.as_deref() == Some(parent)
                    && t.fid.as_deref() == Some(fid)
                    && task_matches_account(t, account.as_deref(), account_uid.as_deref())
                    && t.checkpoint["size"].as_u64() == Some(size)
                    && checkpoint_u128(&t.checkpoint["modified"]) == Some(modified)
                    && t.checkpoint
                        .get("identity")
                        .and_then(Value::as_str)
                        .is_none_or(|saved| identity.as_deref() == Some(saved))
                    && matches!(t.status.as_str(), "done" | "paused" | "error")
            })
            .map(|t| t.id.clone())
    }
    pub fn active_uploads(&self, paths: &[String]) -> Vec<Value> {
        self.inner.tasks.lock().unwrap().iter().filter(|t|t.kind=="upload" && matches!(t.status.as_str(),"pending"|"running") && t.local_path.as_ref().is_some_and(|p|paths.contains(p))).map(|t|serde_json::json!({"name":t.name,"size":t.size,"transferred":t.transferred,"speed":t.speed})).collect()
    }
    pub(crate) fn task(&self, id: &str) -> Result<Task> {
        self.inner
            .tasks
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .ok_or_else(|| err("NOT_FOUND", "任务不存在"))
    }
    fn update_returning_seq(&self, id: &str, f: impl FnOnce(&mut Task)) -> Result<u64> {
        {
            let mut tasks = self.inner.tasks.lock().unwrap();
            let t = tasks
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or_else(|| err("NOT_FOUND", "任务不存在"))?;
            f(t);
            t.updated_at = now();
            t.view_revision = self.next_revision();
        }
        let seq = self.mark_dirty();
        self.inner.changed.notify_waiters();
        Ok(seq)
    }
    pub(crate) fn update(&self, id: &str, f: impl FnOnce(&mut Task), persist: bool) -> Result<()> {
        let seq = self.update_returning_seq(id, f)?;
        if persist {
            self.persist_group_at(seq)
        } else {
            Ok(())
        }
    }
    fn append_and_persist_tasks_inner(&self, additions: &mut Vec<Task>, notify: bool) -> Result<()> {
        if additions.is_empty() {
            return Ok(());
        }
        let _disk = self.inner.disk.lock().unwrap();
        let mut tasks = self.inner.tasks.lock().unwrap();
        let previous_len = tasks.len();
        tasks.append(additions);
        let seq = self.mark_dirty();
        if let Err(error) = atomic_json(&self.inner.path, &*tasks) {
            tasks.truncate(previous_len);
            return Err(error);
        }
        self.mark_persisted(seq);
        let revision = self.next_revision();
        for task in &mut tasks[previous_len..] {
            task.view_revision = revision;
        }
        self.inner.changed.notify_waiters();
        if notify {
            self.notify_scheduler();
        }
        Ok(())
    }
    /// Publish a new ownership checkpoint only after it is durable.
    pub(crate) fn update_durable(&self, id: &str, update: impl FnOnce(&mut Task)) -> Result<()> {
        let _disk = self.inner.disk.lock().unwrap();
        let mut tasks = self.inner.tasks.lock().unwrap();
        let index = tasks.iter().position(|task| task.id == id)
            .ok_or_else(|| err("NOT_FOUND", "任务不存在"))?;
        let mut changed = tasks[index].clone();
        update(&mut changed);
        changed.updated_at = now();
        let original = std::mem::replace(&mut tasks[index], changed);
        let seq = self.mark_dirty();
        if let Err(error) = atomic_json(&self.inner.path, &*tasks) {
            tasks[index] = original;
            return Err(error);
        }
        self.mark_persisted(seq);
        tasks[index].view_revision = self.next_revision();
        self.inner.changed.notify_waiters();
        Ok(())
    }

    pub(crate) fn set_task_channel(
        &self,
        id: &str,
        channel: Option<&str>,
        fallback_reason: Option<&str>,
    ) {
        let _ = self.update(
            id,
            |t| {
                t.channel = channel.map(str::to_owned);
                t.fallback_reason = fallback_reason.map(str::to_owned);
            },
            false,
        );
    }

    // A cloud quota failure or fatal local filesystem condition (disk full,
    // read-only remount EROFS, unwritable directory) must not burn through a
    // whole queue of pending tasks. Keep other accounts, the opposite direction
    // and running tasks untouched.
    #[cfg(test)]
    fn pause_pending_for_capacity(&self, kind: &str, account: Option<&str>) -> usize {
        let reason = if kind == "upload" {
            "网盘空间不足，已暂停等待上传的任务"
        } else {
            "本地磁盘空间不足，已暂停等待下载的任务"
        };
        self.pause_pending_for_fatal_block(kind, account, reason)
    }

    fn fatal_download_block_reason(error: &Error) -> Option<&'static str> {
        match error.io_kind.as_deref() {
            Some("StorageFull") => Some("本地磁盘空间不足，已暂停等待下载的任务"),
            Some("ReadOnlyFilesystem") => Some("目标磁盘处于只读状态，已暂停等待下载的任务"),
            Some("PermissionDenied") => Some("目标目录无写入权限，已暂停等待下载的任务"),
            _ => None,
        }
    }

    fn pause_pending_for_fatal_block(
        &self,
        kind: &str,
        account: Option<&str>,
        reason: &str,
    ) -> usize {
        let mut paused = 0usize;
        {
            let mut tasks = self
                .inner
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ts = now();
            let rev = self.next_revision();
            for t in tasks.iter_mut() {
                if t.kind == kind && t.status == "pending" && t.account_key.as_deref() == account {
                    t.status = "paused".into();
                    t.error = Some(reason.to_owned());
                    t.updated_at = ts;
                    t.view_revision = rev;
                    paused += 1;
                }
            }
        }
        if paused > 0 {
            let seq = self.mark_dirty();
            self.inner.changed.notify_waiters();
            let _ = self.persist_group_at(seq);
        }
        paused
    }

    // A share-wide restriction (e.g. 403/41020 direct-download limit, expired/deleted
    // share) affects every remaining file from the same share link. Pause sibling
    // pending downloads for that `share_pwd_id` immediately instead of burning through
    // hundreds of guaranteed 403 errors.
    fn pause_pending_for_share(
        &self,
        pwd_id: &str,
        account: Option<&str>,
        error_code: &str,
        message: &str,
        clear_context: bool,
    ) -> usize {
        if pwd_id.is_empty() {
            return 0;
        }
        let mut paused = 0usize;
        {
            let mut tasks = self
                .inner
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ts = now();
            let rev = self.next_revision();
            for t in tasks.iter_mut() {
                if t.kind == "download"
                    && t.status == "pending"
                    && t.account_key.as_deref() == account
                    && t.share_pwd_id.as_deref() == Some(pwd_id)
                {
                    t.status = "paused".into();
                    t.error_code = Some(error_code.to_owned());
                    t.error = Some(message.to_owned());
                    if clear_context {
                        t.share_context = None;
                    }
                    t.updated_at = ts;
                    t.view_revision = rev;
                    paused += 1;
                }
            }
        }
        if paused > 0 {
            let seq = self.mark_dirty();
            self.inner.changed.notify_waiters();
            let _ = self.persist_group_at(seq);
        }
        paused
    }

    pub(crate) fn reset_sample(&self, id: &str) {
        if let Ok(mut tasks) = self.inner.tasks.lock() {
            if let Some(t) = tasks.iter_mut().find(|t| t.id == id) {
                t.sample = None;
            }
        }
    }
    pub(crate) fn progress(&self, id: &str, bytes: u64, total: u64) -> Result<()> {
        self.progress_with_telemetry(id, bytes, total, None)
    }
    pub(crate) fn progress_with_telemetry(
        &self,
        id: &str,
        bytes: u64,
        total: u64,
        tel: Option<&RunTelemetry>,
    ) -> Result<()> {
        let mut computed_bps = 0u64;
        {
            let mut tasks = self.inner.tasks.lock().unwrap();
            let t = tasks
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or_else(|| err("NOT_FOUND", "任务不存在"))?;
            let inst = std::time::Instant::now();
            if let Some((at, old)) = t.sample {
                let elapsed_ms = inst.duration_since(at).as_millis() as u64;
                if elapsed_ms >= 250 {
                    if bytes >= old {
                        let bps = bytes.saturating_sub(old).saturating_mul(1000) / elapsed_ms.max(1);
                        t.speed = bps;
                        computed_bps = bps;
                    }
                    t.sample = Some((inst, bytes));
                }
            } else {
                t.sample = Some((inst, bytes));
            }
            t.size = total;
            t.transferred = bytes;
            t.eta = if t.speed > 0 {
                // `checked_div` keeps the guard and the division in one expression, which
                // is also what makes the intent obvious to a reader.
                total
                    .saturating_sub(bytes)
                    .checked_div(t.speed)
                    .unwrap_or(0) as i64
            } else {
                -1
            };
            t.updated_at = now();
            t.view_revision = self.next_revision();
        }
        if let Some(tel) = tel {
            if computed_bps > 0 {
                tel.update_peak_bps(computed_bps);
            }
        }
        let now_ms = now();
        let prev = self.inner.last_progress_notify.load(Ordering::Relaxed);
        if bytes == 0 || bytes >= total || now_ms.saturating_sub(prev) >= 80 {
            self.inner.last_progress_notify.store(now_ms, Ordering::Relaxed);
            self.inner.changed.notify_waiters();
        }
        Ok(())
    }
    /// Persist per-task crash-recovery checkpoint to its own sidecar file so ongoing
    /// transfers avoid O(N^2) rewrites of the full queue file while staying crash-safe.
    pub(crate) fn checkpoint(&self, id: &str, checkpoint: Value) -> Result<()> {
        self.write_checkpoint_sidecar(id, &checkpoint)?;
        self.checkpoint_in_memory(id, checkpoint)
    }
    /// Update in-memory task checkpoint without creating a new disk sidecar file.
    /// If a durable sidecar already exists on disk (e.g. written by a mutating phase),
    /// update it too so crash recovery never reloads a stale earlier phase.
    pub(crate) fn checkpoint_in_memory(&self, id: &str, checkpoint: Value) -> Result<()> {
        if self
            .checkpoint_sidecar_path(id)
            .is_some_and(|p| p.exists())
        {
            self.write_checkpoint_sidecar(id, &checkpoint)?;
        }
        {
            let mut tasks = self.inner.tasks.lock().unwrap();
            let t = tasks
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or_else(|| err("NOT_FOUND", "任务不存在"))?;
            t.checkpoint = checkpoint;
            t.updated_at = now();
            t.view_revision = self.next_revision();
        }
        self.inner.changed.notify_waiters();
        Ok(())
    }
    fn persist(&self) -> Result<()> {
        self.persist_group(true)
    }
    fn persist_group(&self, force: bool) -> Result<()> {
        let target = if force {
            self.mark_dirty()
        } else {
            self.inner.persist_seq.load(Ordering::Acquire)
        };
        self.persist_group_at(target)
    }
    fn persist_group_at(&self, target: u64) -> Result<()> {
        let _disk = self.inner.disk.lock().unwrap();
        if target > 0 && self.inner.persisted_seq.load(Ordering::Acquire) >= target {
            return Ok(());
        }
        let (captured, snapshot) = {
            let tasks = self.inner.tasks.lock().unwrap();
            (self.inner.persist_seq.load(Ordering::Acquire), tasks.clone())
        };
        atomic_json(&self.inner.path, &snapshot)?;
        self.mark_persisted(captured);
        Ok(())
    }
    fn pump(&self) {
        let settings = self.inner.core.settings();
        let (generation, account, account_uid, member_tier) = self.inner.core.session_snapshot();
        let active_coupon = self.inner.core.active_coupon_info();
        let mut active = self.inner.active.lock().unwrap();
        let mut tasks = self.inner.tasks.lock().unwrap();
        let mut mutated = false;
        let mut account_changes = false;
        let mut active_uploads = active.values().filter(|worker| worker.kind == "upload").count();
        let mut active_large_uploads = active
            .values()
            .filter(|worker| worker.kind == "upload" && worker.is_large_upload)
            .count();
        let mut active_downloads = active.len() - active_uploads;
        let mut active_large_downloads = active
            .values()
            .filter(|worker| worker.kind == "download" && worker.is_large_download)
            .count();
        // Count eligible work, excluding completed history and tasks for other accounts.
        let mut queue_depth = tasks.iter().filter(|t| {
            t.status == "pending" && task_matches_account(t, account.as_deref(), account_uid.as_deref())
                && !active.contains_key(&t.id)
        }).count();
        let upload_base_limit = settings["uploadConcurrency"].as_u64().unwrap_or(2).max(1) as usize;
        let upload_small_limit = small_upload_concurrency_limit(upload_base_limit);
        let download_limit = settings["downloadConcurrency"].as_u64().unwrap_or(2).max(1) as usize;
        let download_small_limit = small_download_concurrency_limit(download_limit);
        let effective_large_download_limit = if self.inner.engine.has_capped_large_download() {
            1
        } else {
            download_limit
        };
        for task in tasks.iter_mut().filter(|t| t.status == "pending") {
            if !task_matches_account(task, account.as_deref(), account_uid.as_deref()) {
                task.status = "paused".into();
                task.share_context = None;
                task.error_code = Some("ACCOUNT_MISMATCH".into());
                task.error = Some("请登录创建此任务的账号后继续；旧版未绑定任务请重新创建".into());
                task.view_revision = self.next_revision();
                mutated = true;
                account_changes = true;
                continue;
            }
            if task.account_key != account {
                task.account_key = account.clone();
                if task.account_uid.is_none() {
                    task.account_uid = account_uid.clone();
                }
                account_changes = true;
            }
            if active.contains_key(&task.id) {
                continue;
            }
            let (limit, is_large_upload, is_large_download) = if task.kind == "upload" {
                let is_large = task.size > SMALL_UPLOAD_CONCURRENCY_THRESHOLD_BYTES;
                if active_uploads >= upload_small_limit
                    || (is_large && active_large_uploads >= upload_base_limit)
                {
                    continue;
                }
                active_uploads += 1;
                if is_large {
                    active_large_uploads += 1;
                }
                (upload_base_limit, is_large, false)
            } else {
                let is_large = !task.size_known || task.size > SMALL_DOWNLOAD_CONCURRENCY_THRESHOLD_BYTES;
                if active_downloads >= download_small_limit
                    || (is_large && active_large_downloads >= effective_large_download_limit)
                {
                    continue;
                }
                active_downloads += 1;
                if is_large {
                    active_large_downloads += 1;
                }
                (effective_large_download_limit, false, is_large)
            };
            let dispatch_at = now();
            let wait_ms = dispatch_at.saturating_sub(task.updated_at);
            task.status = "running".into();
            task.updated_at = dispatch_at;
            task.persistence_warning = false;
            task.error = None;
            task.error_code = None;
            task.attempts = task.attempts.saturating_add(1);
            task.sample = None;
            task.view_revision = self.next_revision();
            mutated = true;
            let token = CancellationToken::new();
            let done = Arc::new(Notify::new());
            let tel = RunTelemetry::new(
                task.attempts,
                limit.min(u16::MAX as usize) as u16,
                task.rate_limit_bps > 0,
            );
            tel.set_member_tier(&member_tier);
            tel.record_queue_dispatch(queue_depth, wait_ms);
            queue_depth = queue_depth.saturating_sub(1);
            if task.kind == "download" {
                if let Some((ratio, target_task_id)) = &active_coupon {
                    if target_task_id.as_deref().is_none_or(|tid| tid == task.id) {
                        tel.set_coupon_used(true, Some(*ratio));
                    }
                }
            }
            active.insert(
                task.id.clone(),
                Active {
                    token: token.clone(),
                    done: done.clone(),
                    kind: task.kind.clone(),
                    is_large_upload,
                    is_large_download,
                    tel: tel.clone(),
                },
            );
            let manager = Self {
                inner: self.inner.clone(),
                expected_generation: Some(generation),
            };
            let id = task.id.clone();
            let kind = task.kind.clone();
            tokio::spawn(async move {
                let _worker_guard = WorkerCleanupGuard {
                    manager: manager.clone(),
                    id: id.clone(),
                    done,
                };
                let result = if kind == "upload" {
                    crate::engine::run_upload(&manager, &id, &token, &tel).await
                } else {
                    crate::engine::run_download(&manager, &id, &token, &tel).await
                };
                let state_for_disk = manager.clone();
                let task_to_save = id.clone();
                let timing = tel.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    let manager = state_for_disk;
                    let id = task_to_save;
                    let tel = timing;
                    let started = std::time::Instant::now();
                    let mut outcome_opt: Option<(&'static str, Option<String>)> = None;
                    let download_block_reason = match &result {
                        Err(e) => TransferManager::fatal_download_block_reason(e),
                        Ok(()) => None,
                    };
                    let quota_full = matches!(&result, Err(e) if e.code == "NO_SPACE");
                    let mut blocked: Option<(String, Option<String>, &'static str)> = None;
                    let mut share_blocked: Option<(String, Option<String>, String, String, bool)> = None;
                    let saved_seq = manager.update_returning_seq(&id, |t| {
                        if t.status == "running" {
                            if t.kind == "download" {
                                if let Some(reason) = download_block_reason {
                                    blocked = Some((t.kind.clone(), t.account_key.clone(), reason));
                                }
                            } else if t.kind == "upload" && quota_full {
                                blocked = Some((
                                    t.kind.clone(),
                                    t.account_key.clone(),
                                    "网盘空间不足，已暂停等待上传的任务",
                                ));
                            }
                        }
                        match &result {
                            Ok(()) => {
                                // Even if pause raced right after final publication, never lose a completed transfer.
                                if t.status == "running" || t.status == "paused" {
                                    t.status = "done".into();
                                    t.transferred = t.size;
                                    t.eta = 0;
                                    t.checkpoint = compact_completed_checkpoint(&t.kind, &t.checkpoint);
                                    t.share_context = None;
                                    t.self_delivery = None;
                                    outcome_opt = Some(("done", None));
                                }
                            }
                            Err(e) => {
                                if let Some(st) = e.http_status {
                                    tel.set_http_status(st);
                                }
                                if let Some(ref ik) = e.io_kind {
                                    tel.set_io_kind(ik);
                                }
                                if let Some(eno) = e.os_errno {
                                    tel.set_os_errno(eno);
                                }
                                if let Some(code) = e.biz_code.filter(|&code| (-1_000_000_000..=1_000_000_000).contains(&code)) {
                                    if let Ok(mut value) = tel.upstream_biz_code.lock() {
                                        *value = Some(code);
                                    }
                                }
                                if t.status == "running" {
                                    t.status = "error".into();
                                    t.error = Some(e.message.clone());
                                    t.error_code = Some(e.code.clone());
                                    let clear_share_context = matches!(
                                        e.code.as_str(),
                                        "SHARE_EXPIRED"
                                            | "SHARE_ILLEGAL"
                                            | "SHARE_NOT_FOUND"
                                            | "SHARE_STOKEN_EXPIRED"
                                            | "SHARE_READER_LIMIT"
                                            | "SHARE_BAD_PASSCODE"
                                            | "SHARE_NEED_PASSCODE"
                                            | "SHARE_INVALID"
                                    ) || (e.code == "SHARE_FORBIDDEN" && e.biz_code != Some(41020));
                                    if clear_share_context {
                                        t.share_context = None;
                                    }
                                    if t.kind == "download" {
                                        if let Some(pwd_id) = t.share_pwd_id.as_ref().filter(|s| !s.is_empty()) {
                                            let is_share_wide = clear_share_context
                                                || (e.code == "SHARE_FORBIDDEN"
                                                    && matches!(e.biz_code, Some(41020 | 41060)));
                                            if is_share_wide {
                                                let hint = if e.code == "SHARE_FORBIDDEN" {
                                                    "该分享暂不支持直接下载（需先转存到网盘），已自动暂停同分享其余等待任务".to_owned()
                                                } else {
                                                    format!("{}；已自动暂停同分享其余等待任务", e.message)
                                                };
                                                share_blocked = Some((
                                                    pwd_id.clone(),
                                                    t.account_key.clone(),
                                                    e.code.clone(),
                                                    hint,
                                                    clear_share_context,
                                                ));
                                            }
                                        }
                                    }
                                    outcome_opt = Some(("error", Some(e.code.clone())));
                                } else if t.status == "canceled" {
                                    outcome_opt = Some(("canceled", None));
                                }
                            }
                        }
                        t.speed = 0;
                    });
                    if let Some((kind, account, reason)) = blocked {
                        manager.pause_pending_for_fatal_block(&kind, account.as_deref(), reason);
                    }
                    if let Some((pwd_id, account, err_code, hint, clear_ctx)) = share_blocked {
                        manager.pause_pending_for_share(
                            &pwd_id,
                            account.as_deref(),
                            &err_code,
                            &hint,
                            clear_ctx,
                        );
                    }
                    let has_more_work = {
                        let active_cnt = manager.inner.active.lock().unwrap().len();
                        let pending_cnt = manager
                            .inner
                            .tasks
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|t| t.status == "pending")
                            .count();
                        active_cnt > 1 || pending_cnt > 0
                    };
                    let terminal = matches!(outcome_opt, Some(("done", _)));
                    if let Ok(seq) = saved_seq {
                        if terminal {
                            manager
                                .inner
                                .pending_sidecar_cleanups
                                .lock()
                                .unwrap()
                                .push((seq, id.clone()));
                        }
                        if has_more_work {
                            manager.inner.flush_notify.notify_one();
                            tel.record_queue_persistence(started.elapsed(), true);
                        } else {
                            let mut persisted = manager.flush_dirty_sync().is_ok();
                            if !persisted && outcome_opt.is_some() {
                                for delay in [20, 80] {
                                    std::thread::sleep(std::time::Duration::from_millis(delay));
                                    persisted = manager.flush_dirty_sync().is_ok();
                                    if persisted {
                                        break;
                                    }
                                }
                                if !persisted {
                                    let _ = manager.update(&id, |task| task.persistence_warning = true, false);
                                }
                            }
                            tel.record_queue_persistence(started.elapsed(), persisted);
                        }
                    } else {
                        tel.record_queue_persistence(started.elapsed(), false);
                    }
                    outcome_opt
                }).await.ok().flatten();
                if let Some((outcome, err_code)) = outcome {
                    let sample = tel.to_sample(&kind, outcome, err_code.as_deref());
                    manager.emit_telemetry(sample);
                }
            });
        }
        drop(tasks);
        drop(active);
        // Both pending and running recover paused on restart. Engine checkpoints
        // independently persist before taking ownership of any remote/local file.
        if account_changes {
            self.mark_dirty();
            self.inner.flush_notify.notify_one();
        }
        if mutated {
            self.inner.changed.notify_waiters();
        }
    }
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        Box::pin(self.call_inner(method, params)).await
    }

    async fn call_inner(&self, method: &str, params: Value) -> Result<Value> {
        self.start_scheduler();
        match method {
            "transfer.list" => Ok(self.snapshot()),
            "transfer.sync" => Ok(self.snapshot_since(params["after"].as_u64())),
            "transfer.activity" => Ok(self.activity()),
            "transfer.upload" | "transfer.download" => {
                let expected_gen = match params.get("_expectedSessionGeneration") {
                    Some(value) => value.as_u64().ok_or_else(|| err("INVALID_ARG", "账号会话参数无效"))?,
                    None => self.inner.core.session_generation(),
                };
                self.inner.core.ensure_session(expected_gen)?;
                if self.inner.core.account_key().is_none()
                    && !self.inner.core.cookie_header().is_empty()
                {
                    self.inner
                        .core
                        .call("auth.getUserInfo", Value::Null)
                        .await?;
                }
                let account_key = self
                    .inner
                    .core
                    .account_key()
                    .ok_or_else(|| err("NEED_LOGIN", "请先登录并验证账号，再创建传输任务"))?;
                let account_uid = self.inner.core.account_user_id();
                self.inner.core.ensure_session(expected_gen)?;
                let upload = method == "transfer.upload";
                let key = if upload { "localPaths" } else { "fids" };
                let items = params[key]
                    .as_array()
                    .ok_or_else(|| err("INVALID_ARG", "缺少传输文件列表"))?;
                let settings = self.inner.core.settings();
                let default_dl_dir = settings["downloadDir"].as_str().unwrap_or("").to_string();
                let rate_limit = params["rateLimitBps"]
                    .as_u64()
                    .map(|v| if v == 0 { 0 } else { v.clamp(16 * 1024, 1_099_511_627_776) })
                    .unwrap_or(0);
                let detailed = params["detailed"].as_bool() == Some(true);
                let merge_duplicate_root_dirs =
                    params["mergeDuplicateRootDirs"].as_bool() == Some(true);

                let mut streamed_ids: Vec<String> = Vec::new();
                let mut additions = Vec::new();
                let mut created_dirs = 0_usize;
                let mut total_dirs = 0_usize;
                let mut skipped_count = 0_usize;
                let mut skipped_breakdown = json!({
                    "symlinks": 0,
                    "unreadable": 0,
                    "special": 0,
                });
                let mut skipped_items: Vec<Value> = Vec::new();
                let mut base_pdir_fid = String::new();

                if upload {
                    let mut raw_paths = Vec::with_capacity(items.len());
                    for item in items {
                        let value = item
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| err("INVALID_ARG", "文件参数无效"))?;
                        raw_paths.push(value.to_owned());
                    }
                    let prep_guard = self.begin_upload_prep();
                    let prep_id = prep_guard.prep_id;
                    self.set_upload_prep(prep_id, true, "scanning", 0, 0, 0);
                    let scan_mgr = self.clone();
                    let scan_core = self.inner.core.clone();
                    let plan = tokio::task::spawn_blocking(move || {
                        expand_upload_sources_with_options(
                            &raw_paths,
                            merge_duplicate_root_dirs,
                            || scan_core.ensure_session(expected_gen),
                            |dirs, files| {
                                scan_mgr.set_upload_prep(prep_id, true, "scanning", 0, dirs, files);
                            },
                        )
                    })
                    .await
                    .map_err(|e| err("LOCAL_IO", format!("扫描本地上传目录失败：{e}")))??;
                    total_dirs = plan.dirs_to_ensure.len();
                    let total_files = plan.files.len();
                    skipped_count = plan.skipped_count;
                    skipped_breakdown = json!({
                        "symlinks": plan.skipped_symlinks,
                        "unreadable": plan.skipped_unreadable,
                        "special": plan.skipped_special,
                    });
                    skipped_items = plan.skipped_samples;
                    self.set_upload_prep(prep_id, true, "mkdir", 0, total_dirs, total_files);

                    let mut files_by_dir: HashMap<Vec<String>, Vec<UploadItem>> = HashMap::new();
                    for entry in plan.files {
                        files_by_dir
                            .entry(entry.rel_dir.clone())
                            .or_default()
                            .push(entry);
                    }

                    let make_upload_task = |entry: UploadItem, target_fid: String, ids_out: &mut Vec<String>| {
                        let ts = now();
                        let id = Uuid::new_v4().to_string();
                        let name = entry.cloud_name.clone().unwrap_or_else(|| {
                            Path::new(&entry.local_path)
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned()
                        });
                        ids_out.push(id.clone());
                        Task {
                            id,
                            kind: "upload".into(),
                            name,
                            size: entry.size,
                            size_known: true,
                            transferred: 0,
                            status: "pending".into(),
                            attempts: 0,
                            created_at: ts,
                            updated_at: ts,
                            local_path: Some(entry.local_path),
                            local_dir: None,
                            fid: None,
                            pdir_fid: Some(target_fid),
                            error: None,
                            error_code: None,
                            speed: 0,
                            eta: -1,
                            checkpoint: json!({}),
                            account_key: Some(account_key.clone()),
                            account_uid: account_uid.clone(),
                            rate_limit_bps: rate_limit,
                            share_context: None,
                            share_pwd_id: None,
                            was_share: false,
                            self_delivery: None,
                            channel: None,
                            fallback_reason: None,
                            cloud_name: entry.cloud_name,
                            download_rel_base: None,
                            download_rel_sources: None,
                            sample: None,
                            view_revision: 0,
                            persistence_warning: false,
                        }
                    };

                    base_pdir_fid = params["pdirFid"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("0")
                        .to_owned();

                    if let Some(root_files) = files_by_dir.remove(&Vec::new()) {
                        let mut batch = Vec::with_capacity(root_files.len());
                        let mut root_ids = Vec::with_capacity(root_files.len());
                        for entry in root_files {
                            batch.push(make_upload_task(entry, base_pdir_fid.clone(), &mut root_ids));
                        }
                        self.commit_tasks_checked(expected_gen, &account_key, &mut batch)
                            .await?;
                        streamed_ids.extend(root_ids);
                    }

                    let core = self.inner.core.clone();
                    let prep_mgr = self.clone();
                    let partial_created = std::sync::atomic::AtomicUsize::new(0);
                    let files_by_dir_cell = tokio::sync::Mutex::new(files_by_dir);
                    let streamed_ids_cell = tokio::sync::Mutex::new(streamed_ids);
                    let dir_res = ensure_cloud_upload_dirs(
                        &base_pdir_fid,
                        &plan.dirs_to_ensure,
                        || core.ensure_session(expected_gen),
                        |m, mut p| {
                            let core = core.clone();
                            if let Some(obj) = p.as_object_mut() {
                                obj.insert("_expectedSessionGeneration".into(), json!(expected_gen));
                            } else if p.is_null() {
                                p = json!({ "_expectedSessionGeneration": expected_gen });
                            }
                            async move { core.call(m, p).await }
                        },
                        |done_dirs, total_dirs| {
                            prep_mgr.set_upload_prep(prep_id, true, "mkdir", done_dirs, total_dirs, total_files);
                        },
                        |level_resolved| {
                            let prep_mgr = prep_mgr.clone();
                            let account_key = account_key.clone();
                            let files_by_dir_cell = &files_by_dir_cell;
                            let streamed_ids_cell = &streamed_ids_cell;
                            let partial_created = &partial_created;
                            async move {
                                let fresh: HashSet<String> = level_resolved
                                    .iter()
                                    .filter(|(_, _, is_fresh)| *is_fresh)
                                    .map(|(_, fid, _)| fid.clone())
                                    .collect();
                                if !fresh.is_empty() {
                                    partial_created.fetch_add(fresh.len(), Ordering::Relaxed);
                                }
                                prep_mgr.register_fresh_upload_dirs(expected_gen, &fresh);

                                let mut level_batch = Vec::new();
                                let mut level_ids = Vec::new();
                                {
                                    let mut map = files_by_dir_cell.lock().await;
                                    for (rel_dir, target_fid, _) in level_resolved {
                                        if let Some(dir_files) = map.remove(&rel_dir) {
                                            for entry in dir_files {
                                                level_batch.push(make_upload_task(
                                                    entry,
                                                    target_fid.clone(),
                                                    &mut level_ids,
                                                ));
                                            }
                                        }
                                    }
                                }
                                prep_mgr
                                    .commit_tasks_checked(expected_gen, &account_key, &mut level_batch)
                                    .await?;
                                if !level_ids.is_empty() {
                                    streamed_ids_cell.lock().await.extend(level_ids);
                                }
                                Ok(())
                            }
                        },
                    )
                    .await;
                    let mut files_by_dir = files_by_dir_cell.into_inner();
                    streamed_ids = streamed_ids_cell.into_inner();
                    let dir_resolution = match dir_res {
                        Ok(res) => res,
                        Err(e) => {
                            if !streamed_ids.is_empty() {
                                let remaining_files: usize = files_by_dir.values().map(Vec::len).sum();
                                let partial_dirs = partial_created.load(Ordering::Relaxed);
                                if detailed {
                                    return Ok(json!({
                                        "taskIds": streamed_ids,
                                        "createdDirs": partial_dirs,
                                        "reusedDirs": total_dirs.saturating_sub(partial_dirs),
                                        "totalDirs": total_dirs,
                                        "pdirFid": base_pdir_fid,
                                        "fileCount": streamed_ids.len(),
                                        "skippedCount": skipped_count,
                                        "skippedBreakdown": skipped_breakdown,
                                        "skippedItems": skipped_items,
                                        "partial": true,
                                        "failedCount": remaining_files,
                                        "error": { "code": e.code, "message": e.message },
                                    }));
                                }
                                return Err(Error::new(
                                    &e.code,
                                    format!("{}（已有 {} 个文件加入上传队列）", e.message, streamed_ids.len()),
                                ));
                            }
                            return Err(e);
                        }
                    };
                    created_dirs = dir_resolution.created_dirs;

                    for (rel_dir, remaining_files) in files_by_dir.drain() {
                        let target_fid = dir_resolution
                            .resolved
                            .get(&rel_dir)
                            .cloned()
                            .unwrap_or_else(|| base_pdir_fid.clone());
                        for entry in remaining_files {
                            additions.push(make_upload_task(
                                entry,
                                target_fid.clone(),
                                &mut streamed_ids,
                            ));
                        }
                    }
                } else {
                    let share_base = if let Some(share) = params.get("share").and_then(Value::as_object) {
                        let pwd_id = share
                            .get("pwdId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| err("INVALID_ARG", "缺少分享 pwdId"))?
                            .to_owned();
                        let stoken = share
                            .get("stoken")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| err("INVALID_ARG", "缺少分享访问凭证 stoken"))?
                            .to_owned();
                        let passcode = share
                            .get("passcode")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        Some((pwd_id, stoken, passcode))
                    } else {
                        None
                    };
                    let base_local_dir = params["localDir"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(default_dl_dir.as_str())
                        .to_string();
                    if !Path::new(&base_local_dir).is_absolute() {
                        return Err(err("INVALID_ARG", "请选择下载目录"));
                    }
                    let base_local_path = PathBuf::from(&base_local_dir);
                    let mut raw_rel_batch: Vec<DownloadRelBatchItem> =
                        Vec::with_capacity(items.len());
                    for index in 0..items.len() {
                        let rel_entry = &params["relDirs"][index];
                        let fid_entry = &params["relDirFids"][index];
                        let dir_fids: Vec<Option<String>> = fid_entry
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .map(|v| {
                                        v.as_str()
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_owned)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let raw_segments: Vec<String> = if let Some(arr) = rel_entry.as_array() {
                            arr.iter()
                                .filter_map(|v| v.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .map(|s| s.to_owned())
                                .collect()
                        } else if let Some(s) = rel_entry.as_str() {
                            s.split(['/', '\\'])
                                .filter(|part| !part.trim().is_empty())
                                .map(|part| part.to_owned())
                                .collect()
                        } else {
                            Vec::new()
                        };
                        let pairs = raw_segments
                            .into_iter()
                            .enumerate()
                            .map(|(seg_idx, raw)| {
                                let dfid = dir_fids.get(seg_idx).cloned().flatten();
                                (raw, dfid)
                            })
                            .collect();
                        raw_rel_batch.push((base_local_path.clone(), pairs));
                    }
                    let resolved_rel_dirs = {
                        let mut dir_map = self.inner.download_dir_map.lock().unwrap();
                        dir_map.resolve_batch(&raw_rel_batch)?
                    };
                    let mut seen_batch_entries: HashSet<(String, String, String)> =
                        HashSet::with_capacity(items.len());
                    for (index, item) in items.iter().enumerate() {
                        let value = item
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| err("INVALID_ARG", "文件参数无效"))?;
                        let share_context = if let Some((pwd_id, stoken, passcode)) = &share_base {
                            let share_fid_token = params["fidTokens"][index]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .ok_or_else(|| err("INVALID_ARG", "缺少分享文件凭证，请刷新分享列表后重试"))?
                                .to_owned();
                            Some(ShareDownloadContext {
                                pwd_id: pwd_id.clone(),
                                stoken: stoken.clone(),
                                share_fid_token,
                                passcode: passcode.clone(),
                            })
                        } else {
                            None
                        };
                        let was_share = share_context.is_some();
                        let (resolved_dir_path, resolved_sources) = &resolved_rel_dirs[index];
                        let local_dir = resolved_dir_path.to_string_lossy().into_owned();
                        let name =
                            crate::protocol::safe_name(params["names"][index].as_str().unwrap_or(value));
                        if !seen_batch_entries.insert((
                            value.to_owned(),
                            local_dir.clone(),
                            name.clone(),
                        )) {
                            continue;
                        }
                        let ts = now();
                        let id = Uuid::new_v4().to_string();
                        let (download_rel_base, download_rel_sources) = if resolved_sources.is_empty() {
                            (None, None)
                        } else {
                            (Some(base_local_dir.clone()), Some(resolved_sources.clone()))
                        };
                        let seeded_size_opt = params["sizes"].get(index).and_then(Value::as_u64);
                        let explicit_known = params["sizeKnowns"].get(index).and_then(Value::as_bool);
                        let seeded_size = seeded_size_opt.unwrap_or(0);
                        let size_known = match explicit_known {
                            Some(known) => known && seeded_size_opt.is_some(),
                            None => seeded_size_opt.is_some_and(|s| s > 0),
                        };
                        additions.push(Task {
                            id,
                            kind: "download".into(),
                            name,
                            size: seeded_size,
                            size_known,
                            transferred: 0,
                            status: "pending".into(),
                            attempts: 0,
                            created_at: ts,
                            updated_at: ts,
                            local_path: None,
                            local_dir: Some(local_dir),
                            fid: Some(value.into()),
                            pdir_fid: None,
                            error: None,
                            error_code: None,
                            speed: 0,
                            eta: -1,
                            checkpoint: json!({}),
                            account_key: Some(account_key.clone()),
                            account_uid: account_uid.clone(),
                            rate_limit_bps: rate_limit,
                            share_pwd_id: share_context.as_ref().map(|sc| sc.pwd_id.clone()),
                            share_context,
                            was_share,
                            self_delivery: (!was_share && settings["downloadChannel"] == "fast"
                                && params["sendToSelf"] == true
                                && !(size_known && seeded_size <= SMALL_DOWNLOAD_CONCURRENCY_THRESHOLD_BYTES))
                                .then(|| "new".to_owned()),
                            channel: None,
                            fallback_reason: None,
                            cloud_name: None,
                            download_rel_base,
                            download_rel_sources,
                            sample: None,
                            view_revision: 0,
                            persistence_warning: false,
                        });
                    }
                }
                let ids: Vec<_> = if upload {
                    streamed_ids
                } else {
                    additions.iter().map(|t| t.id.clone()).collect()
                };
                self.commit_tasks_checked(expected_gen, &account_key, &mut additions)
                    .await?;
                if upload && detailed {
                    Ok(json!({
                        "taskIds": ids,
                        "createdDirs": created_dirs,
                        "reusedDirs": total_dirs.saturating_sub(created_dirs),
                        "totalDirs": total_dirs,
                        "pdirFid": base_pdir_fid,
                        "fileCount": ids.len(),
                        "skippedCount": skipped_count,
                        "skippedBreakdown": skipped_breakdown,
                        "skippedItems": skipped_items,
                    }))
                } else {
                    Ok(json!(ids))
                }
            }
            "transfer.saveShare" => {
                let id = param_id(&params)?;
                let to_pdir_fid = params["toPdirFid"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("0")
                    .to_owned();
                let generation = self.bound_generation()?;
                let (snap_gen, account_key, account_uid, _) = self.inner.core.session_snapshot();
                if snap_gen != generation {
                    return Err(err("ABORTED", "账号已切换，请重新执行操作"));
                }
                let t = self.task(&id)?;
                if !task_matches_account(&t, account_key.as_deref(), account_uid.as_deref()) {
                    return Err(err("ACCOUNT_MISMATCH", "请登录创建此任务的账号后继续"));
                }
                let sc = t.share_context.clone().ok_or_else(|| {
                    err("SHARE_EXPIRED", "当前任务缺少分享转存凭证，请重新导入分享链接")
                })?;
                let fid = t
                    .fid
                    .clone()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| err("INVALID_ARG", "分享文件标识无效"))?;
                let saved = self
                    .inner
                    .core
                    .call(
                        "share.save",
                        json!({
                            "_expectedSessionGeneration": generation,
                            "pwdId": sc.pwd_id,
                            "stoken": sc.stoken,
                            "fidList": [fid],
                            "fidTokenList": [sc.share_fid_token],
                            "toPdirFid": to_pdir_fid,
                            "pdirSaveAll": false,
                        }),
                    )
                    .await?;
                Ok(json!({
                    "saved": true,
                    "toPdirFid": to_pdir_fid,
                    "taskId": saved.get("taskId").cloned().unwrap_or(Value::Null),
                    "done": saved.get("done").and_then(Value::as_bool).unwrap_or(false),
                }))
            }
            "transfer.pause" | "transfer.cancel" => {
                let id = param_id(&params)?;
                self.stop_task(&id, method == "transfer.cancel").await?;
                Ok(Value::Null)
            }
            "transfer.resume" | "transfer.retry" => {
                let id = param_id(&params)?;
                self.requeue_task(&id, method == "transfer.retry", params["rateLimitBps"].as_u64())
                    .await?;
                Ok(Value::Null)
            }
            "transfer.pauseAll" => {
                self.pause_all().await?;
                Ok(Value::Null)
            }
            "transfer.resumeAll" => {
                let (count, skipped) = self.requeue_batch("paused").await?;
                Ok(json!({ "resumed": count, "skippedAccountMismatch": skipped }))
            }
            "transfer.retryFailed" => {
                let (count, skipped) = self.requeue_batch("error").await?;
                Ok(json!({ "retried": count, "skippedAccountMismatch": skipped }))
            }
            "transfer.clear" => {
                self.remove_records(&params, false).await?;
                Ok(Value::Null)
            }
            "transfer.remove" => Ok(self.remove_records(&params, true).await?.report()),
            _ => Err(err("INVALID_ARG", "未知的传输命令")),
        }
    }

    /// Commit queue removal before cleaning engine-owned partials or Web staging files.
    pub async fn remove_records(&self, params: &Value, include_paused: bool) -> Result<RemovedTransfers> {
        let all_finished = params["allFinished"].as_bool() == Some(true) && !include_paused;
        let requested: HashSet<String> = if all_finished {
            HashSet::new()
        } else {
            params
                .as_array()
                .or_else(|| params["ids"].as_array())
                .ok_or_else(|| err("INVALID_ARG", "缺少任务列表"))?
                .iter()
                .map(|id| id.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
                    .ok_or_else(|| err("INVALID_ARG", "任务标识无效")))
                .collect::<Result<_>>()?
        };
        let _control = self.inner.controls.lock().await;
        let stopping_ids: Vec<_> = {
            let active = self.inner.active.lock().unwrap();
            let tasks = self.inner.tasks.lock().unwrap();
            tasks.iter().filter(|t| eligible_task(t, &requested, all_finished, include_paused) && active.contains_key(&t.id))
                .map(|task| task.id.clone()).collect()
        };
        futures_util::future::join_all(stopping_ids.iter().map(|id| self.wait_stop(id))).await;

        let manager = self.clone();
        let requested_count = requested.len();
        let (removed, unreferenced_uploads) = tokio::task::spawn_blocking(move || {
            let _disk = manager.inner.disk.lock().unwrap();
            let active = manager.inner.active.lock().unwrap();
            let mut tasks = manager.inner.tasks.lock().unwrap();
            let remove = |task: &Task| {
                !active.contains_key(&task.id) && eligible_task(task, &requested, all_finished, include_paused)
            };
            let mut removed = Vec::new();
            let remaining: Vec<_> = tasks.iter().filter(|t| {
                if remove(t) {
                    removed.push((*t).clone());
                    false
                } else {
                    true
                }
            }).collect();
            if removed.is_empty() {
                return Ok::<_, Error>((removed, Vec::new()));
            }
            let retained_paths: HashSet<_> = remaining.iter().filter_map(|t| t.local_path.as_deref()).collect();
            let unreferenced_uploads = removed.iter().filter(|t| t.kind == "upload")
                .filter_map(|t| t.local_path.as_deref())
                .filter(|path| !retained_paths.contains(path))
                .map(str::to_owned).collect();
            let seq = manager.mark_dirty();
            atomic_json(&manager.inner.path, &remaining)?;
            manager.mark_persisted(seq);
            tasks.retain(|t| !remove(t));
            manager.reset_view();
            manager.inner.changed.notify_waiters();
            Ok((removed, unreferenced_uploads))
        }).await.map_err(|_| err("LOCAL_IO", "无法保存任务列表"))??;

        let mut cleanup_failed = 0;
        for task in &removed {
            self.remove_checkpoint_sidecar(&task.id);
            if task.kind == "download" && task.status != "done"
                && crate::engine::cleanup_download(task).await.is_err()
            {
                cleanup_failed += 1;
            }
        }
        Ok(RemovedTransfers {
            removed: removed.len(),
            skipped: requested_count.saturating_sub(removed.len()),
            cleanup_failed,
            unreferenced_uploads,
        })
    }

    fn cancel_worker(&self, id: &str) -> Option<Arc<Notify>> {
        self.inner.active.lock().unwrap().get(id).map(|worker| {
            worker.token.cancel();
            worker.done.clone()
        })
    }
    async fn wait_for_worker(&self, id: &str, done: Arc<Notify>) {
        let notified = done.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let still_active = self.inner.active.lock().unwrap().get(id)
            .is_some_and(|worker| Arc::ptr_eq(&worker.done, &done));
        if still_active {
            notified.await;
        }
    }
    async fn wait_stop(&self, id: &str) {
        if let Some(done) = self.cancel_worker(id) {
            self.wait_for_worker(id, done).await;
        }
    }
    async fn flush_control_change(&self) -> Result<()> {
        self.mark_dirty();
        self.inner.changed.notify_waiters();
        let persisted = self.flush_pending().await;
        if persisted.is_err() {
            self.inner.flush_notify.notify_one();
        }
        persisted
    }
    async fn commit_tasks_checked(
        &self,
        expected_gen: u64,
        account_key: &str,
        batch: &mut Vec<Task>,
    ) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let _control = self.inner.controls.lock().await;
        self.inner.core.ensure_session(expected_gen)?;
        let cur_key = self
            .inner
            .core
            .account_key()
            .ok_or_else(|| err("NEED_LOGIN", "请先登录并验证账号，再创建传输任务"))?;
        if cur_key != account_key {
            return Err(err("STALE_SESSION", "登录状态已变化，请重试"));
        }
        let manager = self.clone();
        let mut moved = std::mem::take(batch);
        tokio::task::spawn_blocking(move || manager.append_and_persist_tasks_inner(&mut moved, false))
            .await
            .map_err(|_| err("LOCAL_IO", "保存传输任务失败"))??;
        self.notify_scheduler();
        Ok(())
    }
    async fn stop_task(&self, id: &str, cancel: bool) -> Result<()> {
        let (kind, worker, mut persisted) = {
            let _control = self.inner.controls.lock().await;
            let (kind, applied) = {
                let mut tasks = self.inner.tasks.lock().unwrap();
                let Some(t) = tasks.iter_mut().find(|t| t.id == id) else {
                    return Ok(());
                };
                if t.status == "done" {
                    return Ok(());
                }
                let applied = t.status != "canceled";
                if applied {
                    t.status = if cancel { "canceled" } else { "paused" }.into();
                    if cancel {
                        t.share_context = None;
                    }
                    t.speed = 0;
                    t.eta = -1;
                    t.updated_at = now();
                    t.view_revision = self.next_revision();
                }
                (t.kind.clone(), applied)
            };
            // Signal the worker before touching the queue file. A storage error
            // must not leave a task writing data after a pause or cancel.
            let worker = self.cancel_worker(id);
            let persisted = if applied {
                self.flush_control_change().await
            } else {
                Ok(())
            };
            (kind, worker, persisted)
        };
        if let Some(done) = worker {
            self.wait_for_worker(id, done).await;
        }
        if cancel {
            let _control = self.inner.controls.lock().await;
            if let Ok(t) = self.task(id) {
                if t.status == "canceled" {
                    if kind == "download" {
                        crate::engine::cleanup_download(&t).await?;
                    }
                    let manager = self.clone();
                    let task_id = id.to_owned();
                    let cleared = tokio::task::spawn_blocking(move || {
                        manager.update_durable(&task_id, |task| {
                            task.checkpoint = json!({});
                        })
                    })
                    .await
                    .map_err(|_| err("LOCAL_IO", "保存已取消任务状态失败"))?;
                    cleared?;
                    self.remove_checkpoint_sidecar(id);
                    if persisted.is_err() {
                        persisted = Ok(());
                    }
                }
            }
        }
        persisted?;
        Ok(())
    }
    async fn requeue_task(&self, id: &str, retry: bool, rate_limit_bps: Option<u64>) -> Result<()> {
        let generation = self.bound_generation()?;
        let can_resume = |t: &Task| {
            matches!(t.status.as_str(), "paused" | "error") || (retry && t.status == "canceled")
        };
        {
            let mut control = self.inner.controls.lock().await;
            self.inner.core.ensure_session(generation)?;
            let t = self.task(id)?;
            if !self.task_belongs_to_current_account(&t) {
                return Err(err(
                    "ACCOUNT_MISMATCH",
                    "请登录创建此任务的账号后继续；旧版未绑定任务请重新创建",
                ));
            }
            if t.was_share && t.share_context.is_none() {
                return Err(err(
                    "SHARE_EXPIRED",
                    "分享下载任务已取消或凭证已清理，请重新导入分享链接",
                ));
            }
            if !can_resume(&t) {
                return Ok(());
            }
            if let Some(done) = self.cancel_worker(id) {
                drop(control);
                self.wait_for_worker(id, done).await;
                control = self.inner.controls.lock().await;
            }
            self.inner.core.ensure_session(generation)?;
            let latest = self.task(id)?;
            if !self.task_belongs_to_current_account(&latest) {
                return Err(err(
                    "ACCOUNT_MISMATCH",
                    "请登录创建此任务的账号后继续；旧版未绑定任务请重新创建",
                ));
            }
            if latest.was_share && latest.share_context.is_none() {
                return Err(err(
                    "SHARE_EXPIRED",
                    "分享下载任务已取消或凭证已清理，请重新导入分享链接",
                ));
            }
            if !can_resume(&latest) {
                return Ok(());
            }
            if self.inner.active.lock().unwrap().contains_key(id) {
                return Ok(());
            }
            // If retrying a canceled download whose prior cancel cleanup failed or left
            // temporary files behind, clean them up before wiping the checkpoint metadata.
            if latest.status == "canceled"
                && latest.kind == "download"
                && !latest.checkpoint.is_null()
                && latest.checkpoint != json!({})
            {
                crate::engine::cleanup_download(&latest).await?;
            }
            let manager = self.clone();
            let task_id = id.to_owned();
            let (snap_gen, cur_account, cur_uid, _) = self.inner.core.session_snapshot();
            if snap_gen != generation {
                return Err(err("ABORTED", "账号已切换，请重新执行操作"));
            }
            tokio::task::spawn_blocking(move || {
                manager.inner.core.ensure_session(generation)?;
                if manager.inner.active.lock().unwrap().contains_key(&task_id) {
                    return Ok(());
                }
                manager.update_durable(&task_id, |t| {
                    if t.status == "canceled" && t.kind == "download" {
                        t.checkpoint = json!({});
                        t.local_path = None;
                        t.transferred = 0;
                        t.size = 0;
                        t.size_known = false;
                    }
                    if let Some(rate) = rate_limit_bps {
                        t.rate_limit_bps = if rate == 0 {
                            0
                        } else {
                            rate.clamp(16 * 1024, 1_099_511_627_776)
                        };
                    }
                    if cur_account.is_some() && t.account_key != cur_account {
                        t.account_key = cur_account;
                    }
                    if t.account_uid.is_none() {
                        t.account_uid = cur_uid;
                    }
                    t.status = "pending".into();
                    t.error = None;
                    t.error_code = None;
                    t.channel = None;
                    t.fallback_reason = None;
                    t.sample = None;
                })
            })
            .await
            .map_err(|_| err("LOCAL_IO", "无法保存恢复后的任务列表"))??;
            if self.task(id).ok().is_some_and(|t| t.checkpoint == json!({})) {
                self.remove_checkpoint_sidecar(id);
            }
            drop(control);
        }
        self.notify_scheduler();
        Ok(())
    }
    /// Batched version of `requeue_task` for `transfer.resumeAll` / `transfer.retryFailed`:
    /// mutates a cloned snapshot, atomically persists before committing in-memory state,
    /// and notifies the scheduler once.
    async fn requeue_batch(&self, from_status: &str) -> Result<(usize, usize)> {
        let (generation, account, account_uid, _) = self.inner.core.session_snapshot();
        if account.is_none() {
            return Ok((0, 0));
        }
        let workers: Vec<_> = {
            let _control = self.inner.controls.lock().await;
            let active = self.inner.active.lock().unwrap();
            let tasks = self.inner.tasks.lock().unwrap();
            tasks
                .iter()
                .filter(|t| {
                    t.status == from_status
                        && task_matches_account(t, account.as_deref(), account_uid.as_deref())
                        && !(t.was_share && t.share_context.is_none())
                })
                .filter_map(|t| {
                    active.get(&t.id).map(|worker| {
                        worker.token.cancel();
                        (t.id.clone(), worker.done.clone())
                    })
                })
                .collect()
        };
        futures_util::future::join_all(workers.into_iter().map(|(id, done)| async move {
            self.wait_for_worker(&id, done).await;
        }))
        .await;
        let (count, skipped_mismatch) = {
            let _control = self.inner.controls.lock().await;
            self.inner.core.ensure_session(generation)?;
            // Workers also publish while a batch resumes. Serialize the read, edit
            // and durable write with worker checkpoints, including unrelated tasks.
            let manager = self.clone();
            let from_status = from_status.to_owned();
            tokio::task::spawn_blocking(move || -> Result<(usize, usize)> {
                let _disk = manager.inner.disk.lock().unwrap();
                manager.inner.core.ensure_session(generation)?;
                let active = manager.inner.active.lock().unwrap();
                let mut tasks = manager.inner.tasks.lock().unwrap();
                let mut candidate = tasks.clone();
                let mut changed = Vec::new();
                let mut skipped = 0;
                let ts = now();
                for (index, t) in candidate.iter_mut().enumerate() {
                    if t.status != from_status || active.contains_key(&t.id) {
                        continue;
                    }
                    if !task_matches_account(t, account.as_deref(), account_uid.as_deref()) {
                        skipped += 1;
                        continue;
                    }
                    if t.was_share && t.share_context.is_none() {
                        continue;
                    }
                    t.account_key.clone_from(&account);
                    if t.account_uid.is_none() {
                        t.account_uid.clone_from(&account_uid);
                    }
                    t.status = "pending".into();
                    t.error = None;
                    t.error_code = None;
                    t.channel = None;
                    t.fallback_reason = None;
                    t.sample = None;
                    t.updated_at = ts;
                    changed.push(index);
                }
                if !changed.is_empty() {
                    let seq = manager.mark_dirty();
                    atomic_json(&manager.inner.path, &candidate)?;
                    manager.mark_persisted(seq);
                    for &i in &changed {
                        candidate[i].view_revision = manager.next_revision();
                    }
                    *tasks = candidate;
                    drop(tasks);
                    drop(active);
                    manager.inner.changed.notify_waiters();
                }
                Ok((changed.len(), skipped))
            })
            .await
            .map_err(|_| err("LOCAL_IO", "无法保存批量恢复的任务列表"))??
        };
        if count > 0 {
            self.notify_scheduler();
        }
        Ok((count, skipped_mismatch))
    }
    pub async fn pause_all(&self) -> Result<()> {
        let _ = self.pause_all_returning_ids().await?;
        Ok(())
    }
    pub async fn pause_all_returning_ids(&self) -> Result<Vec<String>> {
        let (paused_ids, workers, persisted) = {
            let _control = self.inner.controls.lock().await;
            let paused_ids = {
                let mut tasks = self.inner.tasks.lock().unwrap();
                let mut ids = Vec::new();
                for t in tasks.iter_mut() {
                    if t.status == "pending" || t.status == "running" {
                        t.status = "paused".into();
                        t.speed = 0;
                        t.eta = -1;
                        t.updated_at = now();
                        t.view_revision = self.next_revision();
                        ids.push(t.id.clone());
                    }
                }
                ids
            };
            let workers: Vec<_> = {
                let active = self.inner.active.lock().unwrap();
                active
                    .iter()
                    .map(|(id, worker)| {
                        worker.token.cancel();
                        (id.clone(), worker.done.clone())
                    })
                    .collect()
            };
            let persisted = if !paused_ids.is_empty() {
                self.flush_control_change().await
            } else {
                Ok(())
            };
            (paused_ids, workers, persisted)
        };
        futures_util::future::join_all(workers.into_iter().map(|(id, done)| async move {
            self.wait_for_worker(&id, done).await;
        }))
        .await;
        persisted?;
        Ok(paused_ids)
    }
    pub async fn resume_ids(&self, ids: &[String]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let target_set: HashSet<String> = ids.iter().cloned().collect();
        let (generation, account, account_uid, _) = self.inner.core.session_snapshot();
        if account.is_none() {
            return Ok(0);
        }
        let count = {
            let _control = self.inner.controls.lock().await;
            self.inner.core.ensure_session(generation)?;
            let manager = self.clone();
            tokio::task::spawn_blocking(move || -> Result<usize> {
                let _disk = manager.inner.disk.lock().unwrap();
                manager.inner.core.ensure_session(generation)?;
                let active = manager.inner.active.lock().unwrap();
                let mut tasks = manager.inner.tasks.lock().unwrap();
                let ts = now();
                let mut candidate = tasks.clone();
                let mut n = 0usize;
                let base_rev = manager.inner.revision.load(Ordering::Acquire);
                let mut rev_bump = 0u64;
                for t in candidate.iter_mut() {
                    if target_set.contains(&t.id)
                        && t.status == "paused"
                        && !active.contains_key(&t.id)
                        && task_matches_account(t, account.as_deref(), account_uid.as_deref())
                        && !(t.was_share && t.share_context.is_none())
                    {
                        rev_bump += 1;
                        t.status = "pending".into();
                        t.error = None;
                        t.error_code = None;
                        t.channel = None;
                        t.fallback_reason = None;
                        t.sample = None;
                        t.updated_at = ts;
                        t.view_revision = base_rev + rev_bump;
                        n += 1;
                    }
                }
                if n > 0 {
                    let seq = manager.mark_dirty();
                    atomic_json(&manager.inner.path, &candidate)?;
                    manager.mark_persisted(seq);
                    manager.inner.revision.fetch_add(rev_bump, Ordering::AcqRel);
                    *tasks = candidate;
                    drop(tasks);
                    drop(active);
                    manager.inner.changed.notify_waiters();
                }
                Ok(n)
            })
            .await
            .map_err(|_| err("LOCAL_IO", "无法恢复暂挂的传输任务"))??
        };
        if count > 0 {
            self.notify_scheduler();
        }
        Ok(count)
    }
}
fn eligible_task(
    task: &Task,
    requested: &HashSet<String>,
    all_finished: bool,
    include_paused: bool,
) -> bool {
    (all_finished || requested.contains(&task.id))
        && (matches!(task.status.as_str(), "done" | "error" | "canceled")
            || (include_paused && task.status == "paused"))
}

fn public_task(task: &Task, account_match: bool) -> Value {
    let mut value = json!({
        "id": task.id, "kind": task.kind, "name": task.name, "size": task.size,
        "transferred": task.transferred, "status": task.status, "attempts": task.attempts,
        "createdAt": task.created_at, "updatedAt": task.updated_at,
        "speed": task.speed, "eta": task.eta, "rateLimitBps": task.rate_limit_bps,
        "accountMatch": account_match,
        "isShare": task.was_share || task.share_context.is_some(),
        "canSaveShare": task.share_context.is_some(),
    });
    for (key, text) in [
        ("localPath", &task.local_path), ("localDir", &task.local_dir), ("fid", &task.fid),
        ("pdirFid", &task.pdir_fid), ("error", &task.error), ("errorCode", &task.error_code),
        ("channel", &task.channel), ("fallbackReason", &task.fallback_reason),
        ("sharePwdId", &task.share_pwd_id),
    ] {
        if let Some(text) = text {
            value[key] = json!(text);
        }
    }
    if task.persistence_warning {
        value["persistenceWarning"] = json!(true);
    }
    value
}

pub struct RemovedTransfers {
    removed: usize,
    skipped: usize,
    pub cleanup_failed: usize,
    pub unreferenced_uploads: Vec<String>,
}
impl RemovedTransfers {
    pub fn report(&self) -> Value {
        json!({ "removed": self.removed, "skipped": self.skipped, "cleanupFailed": self.cleanup_failed })
    }
}

fn checkpoint_u128(v: &Value) -> Option<u128> {
    v.as_u64()
        .map(u128::from)
        .or_else(|| serde_json::from_value::<u128>(v.clone()).ok())
}
fn current_file_stamp(path: &str) -> Option<(u64, u128, Option<String>)> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        Some(format!("{}:{}", metadata.dev(), metadata.ino()))
    };
    #[cfg(not(unix))]
    let identity = None;
    Some((metadata.len(), modified, identity))
}
fn is_upload_checkpoint_fresh(task: &Task, current: Option<&(u64, u128, Option<String>)>) -> bool {
    if task.error_code.as_deref() == Some("CONFLICT") {
        return false;
    }
    let has_stamp = task.checkpoint.get("size").is_some()
        || task.checkpoint.get("modified").is_some()
        || task.checkpoint.get("identity").is_some();
    if !has_stamp {
        return true;
    }
    let Some((size, modified, identity)) = current else {
        return false;
    };
    let size_ok = task.checkpoint["size"].as_u64() == Some(*size);
    let modified_ok = checkpoint_u128(&task.checkpoint["modified"]) == Some(*modified);
    let identity_ok = task
        .checkpoint
        .get("identity")
        .and_then(Value::as_str)
        .is_none_or(|saved| identity.as_deref() == Some(saved));
    size_ok && modified_ok && identity_ok
}
fn param_id(params: &Value) -> Result<String> {
    params
        .as_str()
        .or_else(|| params["id"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| err("INVALID_ARG", "缺少任务 id"))
}

#[cfg(test)]
pub(crate) fn fixture(dir: &Path) -> (TransferManager, String) {
    let core = Core::open_no_proxy(dir.join("profile")).unwrap();
    // Synthetic local-only cookies must never be sent to the loopback download host.
    core.replace_cookies(json!([{"name":"fixture","value":"synthetic","domain":"quark.cn"}]))
        .unwrap();
    let m = TransferManager::open(core).unwrap();
    let id = Uuid::new_v4().to_string();
    let task: Task = serde_json::from_value(json!({
        "id":id,"kind":"download","name":"fixture.bin","size":0,"transferred":0,
        "status":"paused","attempts":0,"createdAt":now(),"updatedAt":now(),
        "localDir":dir.to_string_lossy(),"checkpoint":{}
    }))
    .unwrap();
    m.inner.tasks.lock().unwrap().push(task);
    m.persist().unwrap();
    (m, id)
}


#[cfg(test)]
mod tests;

#[cfg(test)]
mod batch_dedup_tests {
    use super::*;

    #[tokio::test]
    async fn ui03_transfer_download_deduplicates_batch_entries_and_preserves_distinct_destinations() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_no_proxy(dir.path().join("profile")).unwrap();
        core.replace_cookies(json!([{"name":"fixture","value":"synthetic","domain":"quark.cn"}]))
            .unwrap();
        core.set_settings(json!({"shareLinksEnabled": true})).unwrap();
        let manager = TransferManager::open(core).unwrap();
        manager.inner.started.store(true, Ordering::SeqCst);

        // 200 entries from a repeated 100-item share page collapse to 100 distinct pending tasks in order.
        let fids: Vec<String> = (0..200).map(|i| format!("file-{}", i % 100)).collect();
        let tokens: Vec<String> = (0..200).map(|i| format!("tok-{}", i % 100)).collect();
        let batch = manager
            .call(
                "transfer.download",
                json!({
                    "fids": fids,
                    "names": fids,
                    "fidTokens": tokens,
                    "share": { "pwdId": "sharePwd123", "stoken": "fake" },
                    "localDir": dir.path(),
                    "sizes": vec![3u64; 200],
                    "sizeKnowns": vec![true; 200],
                    "relDirs": vec![vec!["folder"]; 200],
                    "relDirFids": vec![vec!["parent"]; 200],
                }),
            )
            .await
            .unwrap();
        let ids: Vec<String> = batch
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids.len(), 100);
        for (idx, id) in ids.iter().enumerate() {
            let task = manager.task(id).unwrap();
            assert_eq!(task.status, "pending");
            assert!(task.was_share);
            assert_eq!(task.fid.as_deref(), Some(format!("file-{idx}").as_str()));
            assert_eq!(task.name, format!("file-{idx}"));
        }

        // Same fid targeting two different relDirs MUST remain 2 distinct tasks.
        let diff_dirs = manager
            .call(
                "transfer.download",
                json!({
                    "fids": ["same-fid", "same-fid"],
                    "names": ["doc.pdf", "doc.pdf"],
                    "localDir": dir.path(),
                    "sizes": [10u64, 10u64],
                    "sizeKnowns": [true, true],
                    "relDirs": [["dir-a"], ["dir-b"]],
                    "relDirFids": [["fa"], ["fb"]],
                }),
            )
            .await
            .unwrap();
        assert_eq!(diff_dirs.as_array().unwrap().len(), 2);

        // Same fid targeting two different names in the same dir MUST remain 2 distinct tasks.
        let diff_names = manager
            .call(
                "transfer.download",
                json!({
                    "fids": ["same-fid-2", "same-fid-2"],
                    "names": ["first.pdf", "second.pdf"],
                    "localDir": dir.path(),
                    "sizes": [10u64, 10u64],
                    "sizeKnowns": [true, true],
                }),
            )
            .await
            .unwrap();
        assert_eq!(diff_names.as_array().unwrap().len(), 2);

        // Two distinct fids sharing local_dir and name MUST remain 2 distinct tasks.
        let diff_fids = manager
            .call(
                "transfer.download",
                json!({
                    "fids": ["fid-x", "fid-y"],
                    "names": ["same.txt", "same.txt"],
                    "localDir": dir.path(),
                    "sizes": [10u64, 10u64],
                    "sizeKnowns": [true, true],
                }),
            )
            .await
            .unwrap();
        assert_eq!(diff_fids.as_array().unwrap().len(), 2);
    }
}
